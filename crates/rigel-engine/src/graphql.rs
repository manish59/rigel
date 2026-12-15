//! GraphQL tooling: schema introspection (and SDL parsing) into a compact
//! model, an in-memory per-URL cache, query completion and validation.
//!
//! Everything outside the network section is pure: it takes text and a byte
//! offset and returns byte ranges, so the editor layer stays thin.

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use rigel_model::{Body, KeyValue, Request};
use rigel_script::VariableScopes;
use serde_json::Value;
use thiserror::Error;

use crate::HttpClient;
use crate::auth::{self, AuthContext, TokenCache};
use crate::http::{HttpError, prepare, script_view};

// ---------------------------------------------------------------------------
// Schema model
// ---------------------------------------------------------------------------

/// A (possibly wrapped) reference to a named type, e.g. `[Foo!]!`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeRef {
    /// A plain named type.
    Named(String),
    /// `[T]`.
    List(Box<TypeRef>),
    /// `T!`.
    NonNull(Box<TypeRef>),
}

impl TypeRef {
    /// The innermost type name.
    pub fn named(&self) -> &str {
        match self {
            TypeRef::Named(n) => n,
            TypeRef::List(t) | TypeRef::NonNull(t) => t.named(),
        }
    }

    /// True for `T!`.
    pub fn is_non_null(&self) -> bool {
        matches!(self, TypeRef::NonNull(_))
    }

    /// Parse `[Foo!]!` style text.
    pub fn parse(s: &str) -> Option<TypeRef> {
        let mut c = Cur::new(s, lex(s));
        let t = c.type_ref()?;
        c.peek().is_none().then_some(t)
    }
}

impl std::fmt::Display for TypeRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TypeRef::Named(n) => f.write_str(n),
            TypeRef::List(t) => write!(f, "[{t}]"),
            TypeRef::NonNull(t) => write!(f, "{t}!"),
        }
    }
}

/// What a named type is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeKind {
    /// A leaf scalar.
    Scalar,
    /// An object type.
    Object,
    /// An interface.
    Interface,
    /// A union.
    Union,
    /// An enum.
    Enum,
    /// An input object.
    InputObject,
}

impl TypeKind {
    /// Lower-case label for display.
    pub fn label(self) -> &'static str {
        match self {
            TypeKind::Scalar => "scalar",
            TypeKind::Object => "type",
            TypeKind::Interface => "interface",
            TypeKind::Union => "union",
            TypeKind::Enum => "enum",
            TypeKind::InputObject => "input",
        }
    }

    /// Object, interface or union: types that take a selection set.
    pub fn is_composite(self) -> bool {
        matches!(
            self,
            TypeKind::Object | TypeKind::Interface | TypeKind::Union
        )
    }
}

/// A field argument or an input-object field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputValue {
    /// Name.
    pub name: String,
    /// Description, if any.
    pub description: Option<String>,
    /// Declared type.
    pub ty: TypeRef,
    /// Default value, as GraphQL text.
    pub default: Option<String>,
}

impl InputValue {
    /// Required: non-null with no default.
    pub fn is_required(&self) -> bool {
        self.ty.is_non_null() && self.default.is_none()
    }
}

/// An output field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDef {
    /// Name.
    pub name: String,
    /// Description, if any.
    pub description: Option<String>,
    /// Arguments.
    pub args: Vec<InputValue>,
    /// Return type.
    pub ty: TypeRef,
    /// `Some(reason)` when deprecated (reason may be empty).
    pub deprecated: Option<String>,
}

/// An enum value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumValue {
    /// Name.
    pub name: String,
    /// Description, if any.
    pub description: Option<String>,
    /// `Some(reason)` when deprecated.
    pub deprecated: Option<String>,
}

/// A named type definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeDef {
    /// Name.
    pub name: String,
    /// Kind.
    pub kind: TypeKind,
    /// Description, if any.
    pub description: Option<String>,
    /// Output fields (objects and interfaces).
    pub fields: Vec<FieldDef>,
    /// Input fields (input objects).
    pub input_fields: Vec<InputValue>,
    /// Enum values.
    pub enum_values: Vec<EnumValue>,
    /// Union members or interface implementers.
    pub possible_types: Vec<String>,
    /// Interfaces an object or interface implements.
    pub interfaces: Vec<String>,
}

impl TypeDef {
    fn new(name: &str, kind: TypeKind) -> Self {
        Self {
            name: name.to_owned(),
            kind,
            description: None,
            fields: vec![],
            input_fields: vec![],
            enum_values: vec![],
            possible_types: vec![],
            interfaces: vec![],
        }
    }

    /// Find a field by name.
    pub fn field(&self, name: &str) -> Option<&FieldDef> {
        self.fields.iter().find(|f| f.name == name)
    }

    fn set_description(&mut self, d: Option<String>) {
        if d.is_some() {
            self.description = d;
        }
    }
}

/// A directive definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectiveDef {
    /// Name without the `@`.
    pub name: String,
    /// Description, if any.
    pub description: Option<String>,
    /// Arguments.
    pub args: Vec<InputValue>,
    /// Locations such as `FIELD`.
    pub locations: Vec<String>,
}

/// A compact GraphQL schema.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Schema {
    /// Query root type name.
    pub query_type: Option<String>,
    /// Mutation root type name.
    pub mutation_type: Option<String>,
    /// Subscription root type name.
    pub subscription_type: Option<String>,
    /// All named types, in declaration order.
    pub types: IndexMap<String, TypeDef>,
    /// Directive definitions.
    pub directives: Vec<DirectiveDef>,
}

impl Schema {
    /// Look up a type by name.
    pub fn get(&self, name: &str) -> Option<&TypeDef> {
        self.types.get(name)
    }

    /// Look up a field on a type.
    pub fn field(&self, ty: &str, name: &str) -> Option<&FieldDef> {
        self.get(ty)?.field(name)
    }

    /// Number of user-visible types.
    pub fn type_count(&self) -> usize {
        self.types.keys().filter(|n| !n.starts_with("__")).count()
    }

    /// Types whose name contains `q` (case-insensitive), prefix matches first.
    /// An empty query lists everything. Introspection types are skipped.
    pub fn search_types(&self, q: &str) -> Vec<&TypeDef> {
        let q = q.trim().to_lowercase();
        let mut hits: Vec<(bool, &TypeDef)> = self
            .types
            .values()
            .filter(|t| !t.name.starts_with("__"))
            .filter_map(|t| {
                let n = t.name.to_lowercase();
                if q.is_empty() || n.starts_with(&q) {
                    Some((true, t))
                } else {
                    n.contains(&q).then_some((false, t))
                }
            })
            .collect();
        hits.sort_by(|a, b| (!a.0, &a.1.name).cmp(&(!b.0, &b.1.name)));
        hits.into_iter().map(|(_, t)| t).collect()
    }

    /// Text to insert for a field: its name, plus `(arg: )` placeholders
    /// for required arguments.
    pub fn field_snippet(f: &FieldDef) -> String {
        let req: Vec<String> = f
            .args
            .iter()
            .filter(|a| a.is_required())
            .map(|a| format!("{}: ", a.name))
            .collect();
        if req.is_empty() {
            f.name.clone()
        } else {
            format!("{}({})", f.name, req.join(", "))
        }
    }

    fn root_for(&self, op: &str) -> Option<&str> {
        match op {
            "mutation" => self.mutation_type.as_deref(),
            "subscription" => self.subscription_type.as_deref(),
            _ => self.query_type.as_deref(),
        }
    }

    /// Parse an introspection response (`{"data": {"__schema": ..}}`, a bare
    /// `{"__schema": ..}` or the schema object itself).
    pub fn from_introspection(v: &Value) -> Result<Schema, GraphqlError> {
        let root = v.get("data").unwrap_or(v);
        let s = root
            .get("__schema")
            .or_else(|| v.get("__schema"))
            .or_else(|| v.get("types").map(|_| v))
            .ok_or_else(|| GraphqlError::Parse("no __schema in the response".into()))?;
        let mut out = Schema {
            query_type: root_name(s, "queryType"),
            mutation_type: root_name(s, "mutationType"),
            subscription_type: root_name(s, "subscriptionType"),
            ..Schema::default()
        };
        for t in arr(s, "types") {
            let Some(name) = str_of(t, "name") else {
                continue;
            };
            let kind = match str_of(t, "kind").as_deref() {
                Some("SCALAR") => TypeKind::Scalar,
                Some("OBJECT") => TypeKind::Object,
                Some("INTERFACE") => TypeKind::Interface,
                Some("UNION") => TypeKind::Union,
                Some("ENUM") => TypeKind::Enum,
                Some("INPUT_OBJECT") => TypeKind::InputObject,
                _ => continue,
            };
            let mut d = TypeDef::new(&name, kind);
            d.description = non_empty(str_of(t, "description"));
            d.fields = arr(t, "fields")
                .iter()
                .filter_map(|f| {
                    Some(FieldDef {
                        name: str_of(f, "name")?,
                        description: non_empty(str_of(f, "description")),
                        args: arr(f, "args").iter().filter_map(input_value).collect(),
                        ty: type_ref(f.get("type")?)?,
                        deprecated: deprecation(f),
                    })
                })
                .collect();
            d.input_fields = arr(t, "inputFields")
                .iter()
                .filter_map(input_value)
                .collect();
            d.enum_values = arr(t, "enumValues")
                .iter()
                .filter_map(|e| {
                    Some(EnumValue {
                        name: str_of(e, "name")?,
                        description: non_empty(str_of(e, "description")),
                        deprecated: deprecation(e),
                    })
                })
                .collect();
            d.possible_types = arr(t, "possibleTypes")
                .iter()
                .filter_map(|p| str_of(p, "name"))
                .collect();
            d.interfaces = arr(t, "interfaces")
                .iter()
                .filter_map(|p| str_of(p, "name"))
                .collect();
            out.types.insert(name, d);
        }
        out.directives = arr(s, "directives")
            .iter()
            .filter_map(|d| {
                Some(DirectiveDef {
                    name: str_of(d, "name")?,
                    description: non_empty(str_of(d, "description")),
                    args: arr(d, "args").iter().filter_map(input_value).collect(),
                    locations: arr(d, "locations")
                        .iter()
                        .filter_map(|l| l.as_str().map(str::to_owned))
                        .collect(),
                })
            })
            .collect();
        Ok(out)
    }

    /// Parse SDL. Supports `schema`, `scalar`, `type`, `interface`, `union`,
    /// `enum`, `input`, `directive` and `extend` definitions with
    /// descriptions and `@deprecated`; other directives are ignored.
    pub fn from_sdl(sdl: &str) -> Result<Schema, GraphqlError> {
        let mut c = Cur::new(sdl, lex(sdl));
        let mut s = Schema::default();
        let mut schema_def = false;
        while c.peek().is_some() {
            let desc = c.description();
            let Some(mut kw) = c.take_name() else {
                c.bump();
                continue;
            };
            if kw == "extend" {
                match c.take_name() {
                    Some(k) => kw = k,
                    None => continue,
                }
            }
            match kw.as_str() {
                "schema" => {
                    schema_def = true;
                    c.skip_directives();
                    if c.eat_p(b'{') {
                        while c.peek().is_some() && !c.at_p(b'}') {
                            let Some(op) = c.take_name() else {
                                c.bump();
                                continue;
                            };
                            if c.eat_p(b':')
                                && let Some(t) = c.take_name()
                            {
                                match op.as_str() {
                                    "query" => s.query_type = Some(t),
                                    "mutation" => s.mutation_type = Some(t),
                                    "subscription" => s.subscription_type = Some(t),
                                    _ => {}
                                }
                            }
                        }
                        c.eat_p(b'}');
                    }
                }
                "scalar" => {
                    if let Some(n) = c.take_name() {
                        c.skip_directives();
                        s.entry(&n, TypeKind::Scalar).set_description(desc);
                    }
                }
                "type" | "interface" | "input" => {
                    let kind = match kw.as_str() {
                        "type" => TypeKind::Object,
                        "interface" => TypeKind::Interface,
                        _ => TypeKind::InputObject,
                    };
                    let Some(n) = c.take_name() else { continue };
                    let mut ifaces = vec![];
                    if c.name_text() == Some("implements") {
                        c.bump();
                        c.eat_p(b'&');
                        while let Some(i) = c.take_name() {
                            ifaces.push(i);
                            if !c.eat_p(b'&') {
                                break;
                            }
                        }
                    }
                    c.skip_directives();
                    let (mut fields, mut inputs) = (vec![], vec![]);
                    if c.eat_p(b'{') {
                        while c.peek().is_some() && !c.at_p(b'}') {
                            if kind == TypeKind::InputObject {
                                match c.input_value() {
                                    Some(v) => inputs.push(v),
                                    None => c.bump(),
                                }
                            } else {
                                match c.field_def() {
                                    Some(f) => fields.push(f),
                                    None => c.bump(),
                                }
                            }
                        }
                        c.eat_p(b'}');
                    }
                    let t = s.entry(&n, kind);
                    t.set_description(desc);
                    t.fields.extend(fields);
                    t.input_fields.extend(inputs);
                    t.interfaces.extend(ifaces);
                }
                "union" => {
                    let Some(n) = c.take_name() else { continue };
                    c.skip_directives();
                    let mut members = vec![];
                    if c.eat_p(b'=') {
                        c.eat_p(b'|');
                        while let Some(m) = c.take_name() {
                            members.push(m);
                            if !c.eat_p(b'|') {
                                break;
                            }
                        }
                    }
                    let t = s.entry(&n, TypeKind::Union);
                    t.set_description(desc);
                    t.possible_types.extend(members);
                }
                "enum" => {
                    let Some(n) = c.take_name() else { continue };
                    c.skip_directives();
                    let mut vals = vec![];
                    if c.eat_p(b'{') {
                        while c.peek().is_some() && !c.at_p(b'}') {
                            let d = c.description();
                            match c.take_name() {
                                Some(v) => {
                                    let dep = c.directives_deprecation();
                                    vals.push(EnumValue {
                                        name: v,
                                        description: d,
                                        deprecated: dep,
                                    });
                                }
                                None => c.bump(),
                            }
                        }
                        c.eat_p(b'}');
                    }
                    let t = s.entry(&n, TypeKind::Enum);
                    t.set_description(desc);
                    t.enum_values.extend(vals);
                }
                "directive" => {
                    if !c.eat_p(b'@') {
                        continue;
                    }
                    let Some(n) = c.take_name() else { continue };
                    let args = c.arg_defs();
                    if c.name_text() == Some("repeatable") {
                        c.bump();
                    }
                    let mut locations = vec![];
                    if c.name_text() == Some("on") {
                        c.bump();
                        c.eat_p(b'|');
                        while let Some(l) = c.take_name() {
                            locations.push(l);
                            if !c.eat_p(b'|') {
                                break;
                            }
                        }
                    }
                    s.directives.push(DirectiveDef {
                        name: n,
                        description: desc,
                        args,
                        locations,
                    });
                }
                _ => {}
            }
        }
        if !schema_def {
            let has = |n: &str| s.types.contains_key(n).then(|| n.to_owned());
            s.query_type = has("Query");
            s.mutation_type = has("Mutation");
            s.subscription_type = has("Subscription");
        }
        for n in ["String", "Int", "Float", "Boolean", "ID"] {
            s.entry(n, TypeKind::Scalar);
        }
        for name in ["skip", "include"] {
            if !s.directives.iter().any(|d| d.name == name) {
                s.directives.push(DirectiveDef {
                    name: name.into(),
                    description: None,
                    args: vec![InputValue {
                        name: "if".into(),
                        description: None,
                        ty: TypeRef::NonNull(Box::new(TypeRef::Named("Boolean".into()))),
                        default: None,
                    }],
                    locations: ["FIELD", "FRAGMENT_SPREAD", "INLINE_FRAGMENT"]
                        .map(String::from)
                        .to_vec(),
                });
            }
        }
        // Interface implementers.
        let impls: Vec<(String, Vec<String>)> = s
            .types
            .values()
            .map(|t| (t.name.clone(), t.interfaces.clone()))
            .collect();
        for (name, ifaces) in impls {
            for i in ifaces {
                if let Some(t) = s.types.get_mut(&i)
                    && !t.possible_types.contains(&name)
                {
                    t.possible_types.push(name.clone());
                }
            }
        }
        Ok(s)
    }

    fn entry(&mut self, name: &str, kind: TypeKind) -> &mut TypeDef {
        self.types
            .entry(name.to_owned())
            .or_insert_with(|| TypeDef::new(name, kind))
    }
}

fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.trim().is_empty())
}

fn root_name(s: &Value, key: &str) -> Option<String> {
    s.get(key).and_then(|t| str_of(t, "name"))
}

fn deprecation(v: &Value) -> Option<String> {
    v.get("isDeprecated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        .then(|| str_of(v, "deprecationReason").unwrap_or_default())
}

fn type_ref(v: &Value) -> Option<TypeRef> {
    match v.get("kind")?.as_str()? {
        "NON_NULL" => Some(TypeRef::NonNull(Box::new(type_ref(v.get("ofType")?)?))),
        "LIST" => Some(TypeRef::List(Box::new(type_ref(v.get("ofType")?)?))),
        _ => Some(TypeRef::Named(str_of(v, "name")?)),
    }
}

fn input_value(v: &Value) -> Option<InputValue> {
    Some(InputValue {
        name: str_of(v, "name")?,
        description: non_empty(str_of(v, "description")),
        ty: type_ref(v.get("type")?)?,
        default: str_of(v, "defaultValue"),
    })
}

// ---------------------------------------------------------------------------
// Lexer and cursor
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum K {
    Name,
    Str,
    Num,
    Spread,
    P(u8),
}

#[derive(Debug, Clone, Copy)]
struct Tok {
    k: K,
    s: usize,
    e: usize,
}

/// Tolerant tokenizer: never fails; commas and comments are skipped.
fn lex(text: &str) -> Vec<Tok> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\r' | b'\n' | b',' => i += 1,
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' => {
                let s = i;
                if text[i..].starts_with("\"\"\"") {
                    i += 3;
                    match text[i..].find("\"\"\"") {
                        Some(p) => i += p + 3,
                        None => i = b.len(),
                    }
                } else {
                    i += 1;
                    while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                        i += if b[i] == b'\\' { 2 } else { 1 };
                    }
                    if i < b.len() && b[i] == b'"' {
                        i += 1;
                    }
                }
                i = i.min(b.len());
                out.push(Tok { k: K::Str, s, e: i });
            }
            b'.' if text[i..].starts_with("...") => {
                out.push(Tok {
                    k: K::Spread,
                    s: i,
                    e: i + 3,
                });
                i += 3;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                out.push(Tok {
                    k: K::Name,
                    s,
                    e: i,
                });
            }
            c if c.is_ascii_digit()
                || (c == b'-' && b.get(i + 1).is_some_and(u8::is_ascii_digit)) =>
            {
                let s = i;
                i += 1;
                while i < b.len()
                    && (b[i].is_ascii_alphanumeric()
                        || b[i] == b'.'
                        || b[i] == b'+'
                        || b[i] == b'-')
                {
                    i += 1;
                }
                out.push(Tok { k: K::Num, s, e: i });
            }
            c if c.is_ascii() => {
                out.push(Tok {
                    k: K::P(c),
                    s: i,
                    e: i + 1,
                });
                i += 1;
            }
            _ => {
                // Non-ASCII outside strings: skip the whole char.
                i += text[i..].chars().next().map_or(1, char::len_utf8);
            }
        }
    }
    out
}

struct Cur<'a> {
    text: &'a str,
    toks: Vec<Tok>,
    i: usize,
}

impl<'a> Cur<'a> {
    fn new(text: &'a str, toks: Vec<Tok>) -> Self {
        Self { text, toks, i: 0 }
    }
    fn peek(&self) -> Option<Tok> {
        self.toks.get(self.i).copied()
    }
    fn peek_at(&self, n: usize) -> Option<Tok> {
        self.toks.get(self.i + n).copied()
    }
    fn bump(&mut self) {
        self.i += 1;
    }
    fn slice(&self, t: Tok) -> &'a str {
        &self.text[t.s..t.e]
    }
    fn at_p(&self, c: u8) -> bool {
        self.peek().is_some_and(|t| t.k == K::P(c))
    }
    fn eat_p(&mut self, c: u8) -> bool {
        let r = self.at_p(c);
        if r {
            self.bump();
        }
        r
    }
    fn name_text(&self) -> Option<&'a str> {
        self.peek()
            .filter(|t| t.k == K::Name)
            .map(|t| self.slice(t))
    }
    fn take_name(&mut self) -> Option<String> {
        let n = self.name_text()?.to_owned();
        self.bump();
        Some(n)
    }
    fn end_of_prev(&self) -> usize {
        self.i
            .checked_sub(1)
            .and_then(|i| self.toks.get(i))
            .map_or(0, |t| t.e)
    }

    /// Consume one value (scalar, variable, list or object); returns its end.
    fn skip_value(&mut self) -> usize {
        let Some(t) = self.peek() else {
            return self.text.len();
        };
        match t.k {
            K::P(b'$') => {
                self.bump();
                if self.name_text().is_some() {
                    self.bump();
                }
            }
            K::P(b'[' | b'{') => {
                let mut depth = 0usize;
                while let Some(t) = self.peek() {
                    self.bump();
                    match t.k {
                        K::P(b'[' | b'{') => depth += 1,
                        K::P(b']' | b'}') => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => self.bump(),
        }
        self.end_of_prev()
    }

    fn type_ref(&mut self) -> Option<TypeRef> {
        let t = if self.eat_p(b'[') {
            let inner = self.type_ref()?;
            self.eat_p(b']');
            TypeRef::List(Box::new(inner))
        } else {
            TypeRef::Named(self.take_name()?)
        };
        Some(if self.eat_p(b'!') {
            TypeRef::NonNull(Box::new(t))
        } else {
            t
        })
    }

    // ---- SDL helpers ----

    fn description(&mut self) -> Option<String> {
        let t = self.peek().filter(|t| t.k == K::Str)?;
        self.bump();
        let raw = self.slice(t);
        let inner = if let Some(b) = raw.strip_prefix("\"\"\"") {
            b.strip_suffix("\"\"\"").unwrap_or(b)
        } else {
            let b = raw.strip_prefix('"').unwrap_or(raw);
            b.strip_suffix('"').unwrap_or(b)
        };
        non_empty(Some(inner.trim().to_owned()))
    }

    fn skip_directives(&mut self) {
        let _ = self.directives_deprecation();
    }

    /// Consume `@dir(args)*`; returns the `@deprecated` reason if present.
    fn directives_deprecation(&mut self) -> Option<String> {
        let mut dep = None;
        while self.at_p(b'@') {
            self.bump();
            let name = self.take_name().unwrap_or_default();
            let mut reason = String::new();
            if self.eat_p(b'(') {
                while self.peek().is_some() && !self.at_p(b')') {
                    let an = self.take_name();
                    if self.eat_p(b':') {
                        let s = self.i;
                        self.skip_value();
                        if an.as_deref() == Some("reason")
                            && let Some(t) = self.toks.get(s).filter(|t| t.k == K::Str)
                        {
                            reason = self.slice(*t).trim_matches('"').to_owned();
                        }
                    } else if an.is_none() {
                        self.bump();
                    }
                }
                self.eat_p(b')');
            }
            if name == "deprecated" {
                dep = Some(reason);
            }
        }
        dep
    }

    fn input_value(&mut self) -> Option<InputValue> {
        let description = self.description();
        let name = self.take_name()?;
        if !self.eat_p(b':') {
            return None;
        }
        let ty = self.type_ref()?;
        let default = if self.eat_p(b'=') {
            let s = self.peek().map_or(self.text.len(), |t| t.s);
            let e = self.skip_value();
            Some(self.text[s..e].to_owned())
        } else {
            None
        };
        self.skip_directives();
        Some(InputValue {
            name,
            description,
            ty,
            default,
        })
    }

    fn arg_defs(&mut self) -> Vec<InputValue> {
        let mut args = vec![];
        if self.eat_p(b'(') {
            while self.peek().is_some() && !self.at_p(b')') {
                match self.input_value() {
                    Some(a) => args.push(a),
                    None => self.bump(),
                }
            }
            self.eat_p(b')');
        }
        args
    }

    fn field_def(&mut self) -> Option<FieldDef> {
        let description = self.description();
        let name = self.take_name()?;
        let args = self.arg_defs();
        if !self.eat_p(b':') {
            return None;
        }
        let ty = self.type_ref()?;
        let deprecated = self.directives_deprecation();
        Some(FieldDef {
            name,
            description,
            args,
            ty,
            deprecated,
        })
    }
}

// ---------------------------------------------------------------------------
// Query AST (tolerant, with spans)
// ---------------------------------------------------------------------------

struct Arg {
    name: String,
    name_span: Range<usize>,
    colon: usize,
    end: usize,
}

struct ArgList {
    open: usize,
    close: Option<usize>,
    args: Vec<Arg>,
}

fn inside(open: usize, close: Option<usize>, at: usize) -> bool {
    at > open && close.is_none_or(|c| at <= c)
}

struct FieldNode {
    name: String,
    name_span: Range<usize>,
    args: Option<ArgList>,
    sel: Option<SelSet>,
}

enum Sel {
    Field(FieldNode),
    Spread {
        name: String,
        span: Range<usize>,
    },
    Inline {
        on: Option<(String, Range<usize>)>,
        sel: Option<SelSet>,
    },
}

struct SelSet {
    open: usize,
    close: Option<usize>,
    items: Vec<Sel>,
}

impl SelSet {
    fn contains(&self, at: usize) -> bool {
        inside(self.open, self.close, at)
    }
}

struct VarDef {
    name: String,
    ty: String,
}

struct Op {
    kind: String,
    vars: Vec<VarDef>,
    var_list: Option<(usize, Option<usize>)>,
    sel: Option<SelSet>,
}

struct Frag {
    name: String,
    on: String,
    on_span: Range<usize>,
    sel: Option<SelSet>,
}

#[derive(Default)]
struct Doc {
    ops: Vec<Op>,
    frags: Vec<Frag>,
}

impl Cur<'_> {
    fn directives(&mut self) {
        while self.at_p(b'@') {
            self.bump();
            if self.name_text().is_some() {
                self.bump();
            }
            if self.at_p(b'(') {
                self.arg_list();
            }
        }
    }

    fn next_is_arg_name(&self) -> bool {
        self.peek().is_some_and(|v| v.k == K::Name)
            && self.peek_at(1).is_some_and(|n| n.k == K::P(b':'))
    }

    fn arg_list(&mut self) -> ArgList {
        let open = self.peek().map_or(0, |t| t.s);
        self.bump();
        let mut list = ArgList {
            open,
            close: None,
            args: vec![],
        };
        while let Some(t) = self.peek() {
            match t.k {
                K::P(b')') => {
                    list.close = Some(t.s);
                    self.bump();
                    break;
                }
                // An unclosed paren: leave the brace for the selection set.
                K::P(b'}') => break,
                K::Name if self.next_is_arg_name() => {
                    let colon = self.peek_at(1).map_or(t.e, |n| n.s);
                    let name = self.slice(t).to_owned();
                    self.bump();
                    self.bump();
                    let has_value = self
                        .peek()
                        .is_some_and(|v| v.k != K::P(b')') && v.k != K::P(b'}'))
                        && !self.next_is_arg_name();
                    let end = if has_value {
                        self.skip_value()
                    } else {
                        // Missing value: the arg extends to the next token.
                        self.peek().map_or(self.text.len(), |n| n.s)
                    };
                    list.args.push(Arg {
                        name,
                        name_span: t.s..t.e,
                        colon,
                        end,
                    });
                }
                _ => self.bump(),
            }
        }
        list
    }

    fn sel_set(&mut self) -> SelSet {
        let open = self.peek().map_or(0, |t| t.s);
        self.bump();
        let mut set = SelSet {
            open,
            close: None,
            items: vec![],
        };
        while let Some(t) = self.peek() {
            match t.k {
                K::P(b'}') => {
                    set.close = Some(t.s);
                    self.bump();
                    break;
                }
                K::Spread => {
                    self.bump();
                    match self.peek() {
                        Some(n) if n.k == K::Name && self.slice(n) == "on" => {
                            self.bump();
                            let on = self.peek().filter(|n| n.k == K::Name).map(|n| {
                                self.bump();
                                (self.slice(n).to_owned(), n.s..n.e)
                            });
                            self.directives();
                            let sel = self.at_p(b'{').then(|| self.sel_set());
                            set.items.push(Sel::Inline { on, sel });
                        }
                        Some(n) if n.k == K::Name => {
                            self.bump();
                            set.items.push(Sel::Spread {
                                name: self.slice(n).to_owned(),
                                span: n.s..n.e,
                            });
                            self.directives();
                        }
                        _ => {
                            self.directives();
                            let sel = self.at_p(b'{').then(|| self.sel_set());
                            set.items.push(Sel::Inline { on: None, sel });
                        }
                    }
                }
                K::Name => {
                    let mut name_tok = t;
                    self.bump();
                    if self.at_p(b':') {
                        self.bump();
                        match self.peek().filter(|n| n.k == K::Name) {
                            Some(n) => {
                                name_tok = n;
                                self.bump();
                            }
                            None => continue,
                        }
                    }
                    let args = self.at_p(b'(').then(|| self.arg_list());
                    self.directives();
                    let sel = self.at_p(b'{').then(|| self.sel_set());
                    set.items.push(Sel::Field(FieldNode {
                        name: self.slice(name_tok).to_owned(),
                        name_span: name_tok.s..name_tok.e,
                        args,
                        sel,
                    }));
                }
                _ => self.bump(),
            }
        }
        set
    }

    fn var_defs(&mut self) -> (Vec<VarDef>, (usize, Option<usize>)) {
        let open = self.peek().map_or(0, |t| t.s);
        self.bump();
        let (mut vars, mut close) = (vec![], None);
        while let Some(t) = self.peek() {
            match t.k {
                K::P(b')') => {
                    close = Some(t.s);
                    self.bump();
                    break;
                }
                K::P(b'{') => break,
                K::P(b'$') => {
                    self.bump();
                    let name = self.take_name().unwrap_or_default();
                    let mut ty = String::new();
                    if self.eat_p(b':')
                        && let Some(t) = self.type_ref()
                    {
                        ty = t.to_string();
                    }
                    if self.eat_p(b'=') {
                        self.skip_value();
                    }
                    self.directives();
                    vars.push(VarDef { name, ty });
                }
                _ => self.bump(),
            }
        }
        (vars, (open, close))
    }

    fn document(&mut self) -> Doc {
        let mut doc = Doc::default();
        while let Some(t) = self.peek() {
            match (t.k, self.slice(t)) {
                (K::Name, kw @ ("query" | "mutation" | "subscription")) => {
                    self.bump();
                    if self.name_text().is_some() {
                        self.bump();
                    }
                    let (mut vars, mut var_list) = (vec![], None);
                    if self.at_p(b'(') {
                        let (v, l) = self.var_defs();
                        vars = v;
                        var_list = Some(l);
                    }
                    self.directives();
                    let sel = self.at_p(b'{').then(|| self.sel_set());
                    doc.ops.push(Op {
                        kind: kw.to_owned(),
                        vars,
                        var_list,
                        sel,
                    });
                }
                (K::Name, "fragment") => {
                    self.bump();
                    let name = self.take_name().unwrap_or_default();
                    let (mut on, mut on_span) = (String::new(), 0..0);
                    if self.name_text() == Some("on") {
                        self.bump();
                        if let Some(n) = self.peek().filter(|n| n.k == K::Name) {
                            on = self.slice(n).to_owned();
                            on_span = n.s..n.e;
                            self.bump();
                        }
                    }
                    self.directives();
                    let sel = self.at_p(b'{').then(|| self.sel_set());
                    doc.frags.push(Frag {
                        name,
                        on,
                        on_span,
                        sel,
                    });
                }
                (K::P(b'{'), _) => {
                    let sel = Some(self.sel_set());
                    doc.ops.push(Op {
                        kind: "query".into(),
                        vars: vec![],
                        var_list: None,
                        sel,
                    });
                }
                _ => self.bump(),
            }
        }
        doc
    }
}

fn parse_doc(text: &str) -> Doc {
    Cur::new(text, lex(text)).document()
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// A validation problem with the byte range it applies to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Byte range in the query text.
    pub range: Range<usize>,
    /// Human-readable message.
    pub message: String,
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

fn did_you_mean<'a>(name: &str, cands: impl Iterator<Item = &'a str>) -> String {
    let max = if name.len() <= 3 { 1 } else { 2 };
    cands
        .map(|c| (edit_distance(name, c), c))
        .filter(|(d, _)| *d <= max)
        .min_by_key(|(d, _)| *d)
        .map_or(String::new(), |(_, c)| format!(" Did you mean `{c}`?"))
}

/// Validate `text` against `schema`: unknown fields and arguments, missing
/// required arguments, missing or needless selections, unknown fragments
/// and type conditions.
pub fn validate(schema: &Schema, text: &str) -> Vec<Diagnostic> {
    let doc = parse_doc(text);
    let frags: Vec<&str> = doc.frags.iter().map(|f| f.name.as_str()).collect();
    let mut out = Vec::new();
    for op in &doc.ops {
        if let Some(sel) = &op.sel {
            validate_set(schema, sel, schema.root_for(&op.kind), &frags, &mut out);
        }
    }
    for f in &doc.frags {
        let ty = if schema.get(&f.on).is_some() {
            Some(f.on.as_str())
        } else {
            if !f.on.is_empty() {
                out.push(Diagnostic {
                    range: f.on_span.clone(),
                    message: format!("Unknown type `{}`.", f.on),
                });
            }
            None
        };
        if let Some(sel) = &f.sel {
            validate_set(schema, sel, ty, &frags, &mut out);
        }
    }
    out.sort_by_key(|d| d.range.start);
    out
}

fn validate_set(
    schema: &Schema,
    set: &SelSet,
    ty: Option<&str>,
    frags: &[&str],
    out: &mut Vec<Diagnostic>,
) {
    let tdef = ty
        .and_then(|t| schema.get(t))
        .filter(|t| t.kind.is_composite());
    for item in &set.items {
        match item {
            Sel::Spread { name, span } => {
                if !frags.contains(&name.as_str()) {
                    out.push(Diagnostic {
                        range: span.clone(),
                        message: format!("Unknown fragment `{name}`."),
                    });
                }
            }
            Sel::Inline { on, sel } => {
                let mut inner = ty;
                if let Some((n, span)) = on {
                    if schema.get(n).is_some() {
                        inner = Some(n.as_str());
                    } else {
                        inner = None;
                        out.push(Diagnostic {
                            range: span.clone(),
                            message: format!("Unknown type `{n}`."),
                        });
                    }
                }
                if let Some(s) = sel {
                    validate_set(schema, s, inner, frags, out);
                }
            }
            Sel::Field(f) => validate_field(schema, f, tdef, frags, out),
        }
    }
}

fn validate_field(
    schema: &Schema,
    f: &FieldNode,
    parent: Option<&TypeDef>,
    frags: &[&str],
    out: &mut Vec<Diagnostic>,
) {
    let recurse_unknown = |out: &mut Vec<Diagnostic>| {
        if let Some(s) = &f.sel {
            validate_set(schema, s, None, frags, out);
        }
    };
    let Some(t) = parent else {
        return recurse_unknown(out);
    };
    if f.name == "__typename"
        || (matches!(f.name.as_str(), "__schema" | "__type")
            && schema.query_type.as_deref() == Some(t.name.as_str()))
    {
        return;
    }
    let Some(fd) = t.field(&f.name) else {
        let hint = did_you_mean(&f.name, t.fields.iter().map(|f| f.name.as_str()));
        out.push(Diagnostic {
            range: f.name_span.clone(),
            message: format!(
                "Cannot query field `{}` on type `{}`.{hint}",
                f.name, t.name
            ),
        });
        return recurse_unknown(out);
    };
    if let Some(al) = &f.args {
        for a in &al.args {
            if !fd.args.iter().any(|d| d.name == a.name) {
                let hint = did_you_mean(&a.name, fd.args.iter().map(|d| d.name.as_str()));
                out.push(Diagnostic {
                    range: a.name_span.clone(),
                    message: format!(
                        "Unknown argument `{}` on field `{}.{}`.{hint}",
                        a.name, t.name, fd.name
                    ),
                });
            }
        }
    }
    for d in fd.args.iter().filter(|d| d.is_required()) {
        let given = f
            .args
            .as_ref()
            .is_some_and(|al| al.args.iter().any(|a| a.name == d.name));
        if !given {
            out.push(Diagnostic {
                range: f.name_span.clone(),
                message: format!(
                    "Missing required argument `{}: {}` on field `{}`.",
                    d.name, d.ty, fd.name
                ),
            });
        }
    }
    let child = fd.ty.named();
    match (schema.get(child), &f.sel) {
        (Some(c), None) if c.kind.is_composite() => out.push(Diagnostic {
            range: f.name_span.clone(),
            message: format!(
                "Field `{}` returns `{}` and needs a selection of subfields.",
                fd.name, c.name
            ),
        }),
        (Some(c), Some(_)) if !c.kind.is_composite() => out.push(Diagnostic {
            range: f.name_span.clone(),
            message: format!(
                "Field `{}` returns `{}`, which has no subfields.",
                fd.name, c.name
            ),
        }),
        _ => {}
    }
    if let Some(s) = &f.sel {
        validate_set(schema, s, Some(child), frags, out);
    }
}

// ---------------------------------------------------------------------------
// Completion
// ---------------------------------------------------------------------------

/// What a completion item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    /// An output field.
    Field,
    /// A field or directive argument.
    Argument,
    /// An enum value (or `true`/`false`).
    EnumValue,
    /// A declared variable.
    Variable,
    /// A fragment name.
    Fragment,
    /// A type name.
    Type,
    /// A directive.
    Directive,
    /// A keyword such as `on`.
    Keyword,
}

/// One completion candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// Shown in the list.
    pub label: String,
    /// Text that replaces the word under the cursor.
    pub insert: String,
    /// Category.
    pub kind: CompletionKind,
    /// Type info, e.g. `[Character]` or `String!`.
    pub detail: String,
    /// Schema description, if any.
    pub doc: Option<String>,
    /// Deprecated in the schema.
    pub deprecated: bool,
}

/// Completion candidates and the byte range of the word they replace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completions {
    /// Start of the word being completed.
    pub start: usize,
    /// End of the word being completed.
    pub end: usize,
    /// Candidates, best first.
    pub items: Vec<Completion>,
}

fn item(label: &str, kind: CompletionKind, detail: String, doc: Option<String>) -> Completion {
    Completion {
        label: label.to_owned(),
        insert: label.to_owned(),
        kind,
        detail,
        doc,
        deprecated: false,
    }
}

fn field_item(f: &FieldDef) -> Completion {
    let mut c = item(
        &f.name,
        CompletionKind::Field,
        f.ty.to_string(),
        f.description.clone(),
    );
    c.insert = Schema::field_snippet(f);
    c.deprecated = f.deprecated.is_some();
    c
}

fn arg_item(a: &InputValue) -> Completion {
    let mut c = item(
        &a.name,
        CompletionKind::Argument,
        a.ty.to_string(),
        a.description.clone(),
    );
    c.insert = format!("{}: ", a.name);
    c
}

fn keyword(label: &str, detail: &str) -> Completion {
    item(label, CompletionKind::Keyword, detail.into(), None)
}

enum Ctx<'d> {
    Fields {
        ty: Option<String>,
        used: Vec<&'d str>,
    },
    ArgName {
        args: Vec<&'d InputValue>,
        used: Vec<&'d str>,
    },
    ArgValue {
        ty: Option<TypeRef>,
    },
    VarType,
    Nothing,
}

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Completions at byte offset `cursor` of `text`.
pub fn complete(schema: &Schema, text: &str, cursor: usize) -> Completions {
    let mut cursor = cursor.min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let start = text[..cursor]
        .char_indices()
        .rev()
        .take_while(|(_, c)| word_char(*c))
        .last()
        .map_or(cursor, |(i, _)| i);
    let end = cursor
        + text[cursor..]
            .char_indices()
            .find(|(_, c)| !word_char(*c))
            .map_or(text.len() - cursor, |(i, _)| i);
    let prefix = &text[start..cursor];
    let sigil = text[..start]
        .chars()
        .next_back()
        .filter(|c| matches!(c, '$' | '@'));
    let limit = start - usize::from(sigil.is_some());
    let toks = lex(text);
    let before: Vec<&str> = toks
        .iter()
        .filter(|t| t.e <= limit)
        .map(|t| &text[t.s..t.e])
        .collect();
    let back = |n: usize| before.iter().rev().nth(n).copied();
    let (prev, prev2, prev3) = (back(0), back(1), back(2));

    let doc = parse_doc(text);
    let mut items: Vec<Completion> = Vec::new();
    let vars: &[VarDef] = doc
        .ops
        .iter()
        .find(|o| {
            o.sel.as_ref().is_some_and(|s| s.contains(cursor))
                || o.var_list.is_some_and(|(a, b)| inside(a, b, cursor))
        })
        .map_or(&[], |o| o.vars.as_slice());
    let var_items = |sigil: bool| {
        vars.iter().map(move |v| {
            let mut c = item(&v.name, CompletionKind::Variable, v.ty.clone(), None);
            if sigil {
                c.label = format!("${}", v.name);
                c.insert = c.label.clone();
            }
            c
        })
    };

    if sigil == Some('$') {
        items.extend(var_items(false));
    } else if sigil == Some('@') {
        for d in &schema.directives {
            let sig = d
                .args
                .iter()
                .map(|a| format!("{}: {}", a.name, a.ty))
                .collect::<Vec<_>>()
                .join(", ");
            let mut c = item(
                &d.name,
                CompletionKind::Directive,
                sig,
                d.description.clone(),
            );
            if d.args.iter().any(InputValue::is_required) {
                c.insert = format!("{}(", d.name);
            }
            items.push(c);
        }
    } else if prev == Some("...") {
        for f in &doc.frags {
            items.push(item(
                &f.name,
                CompletionKind::Fragment,
                format!("on {}", f.on),
                None,
            ));
        }
        items.push(keyword("on", "inline fragment"));
    } else if prev == Some("on") && (prev2 == Some("...") || prev3 == Some("fragment")) {
        let parent = if prev2 == Some("...") {
            match context(schema, &doc, cursor, start, end) {
                Ctx::Fields { ty, .. } => ty,
                _ => None,
            }
        } else {
            None
        };
        let narrowed: Vec<&TypeDef> = parent
            .as_deref()
            .and_then(|p| schema.get(p))
            .filter(|p| p.kind != TypeKind::Object)
            .map(|p| {
                p.possible_types
                    .iter()
                    .filter_map(|n| schema.get(n))
                    .collect()
            })
            .unwrap_or_default();
        let list: Vec<&TypeDef> = if narrowed.is_empty() {
            schema
                .types
                .values()
                .filter(|t| t.kind.is_composite() && !t.name.starts_with("__"))
                .collect()
        } else {
            narrowed
        };
        for t in list {
            items.push(item(
                &t.name,
                CompletionKind::Type,
                t.kind.label().into(),
                t.description.clone(),
            ));
        }
    } else {
        match context(schema, &doc, cursor, start, end) {
            Ctx::Fields { ty, used } => match ty.as_deref().and_then(|t| schema.get(t)) {
                Some(t) => {
                    items.extend(
                        t.fields
                            .iter()
                            .filter(|f| !used.contains(&f.name.as_str()))
                            .map(field_item),
                    );
                    if t.kind.is_composite() && !used.contains(&"__typename") {
                        items.push(item(
                            "__typename",
                            CompletionKind::Field,
                            "String!".into(),
                            None,
                        ));
                    }
                    if schema.query_type.as_deref() == Some(t.name.as_str()) {
                        items.push(item(
                            "__schema",
                            CompletionKind::Field,
                            "__Schema!".into(),
                            None,
                        ));
                        items.push(item("__type", CompletionKind::Field, "__Type".into(), None));
                    }
                    if matches!(t.kind, TypeKind::Union | TypeKind::Interface) {
                        items.push(keyword("on", "inline fragment"));
                    }
                }
                None if ty.is_none() => items.push(item(
                    "__typename",
                    CompletionKind::Field,
                    "String!".into(),
                    None,
                )),
                None => {}
            },
            Ctx::ArgName { args, used } => {
                items.extend(
                    args.into_iter()
                        .filter(|a| !used.contains(&a.name.as_str()))
                        .map(arg_item),
                );
            }
            Ctx::ArgValue { ty } => {
                if let Some(t) = ty.as_ref().and_then(|t| schema.get(t.named())) {
                    if t.kind == TypeKind::Enum {
                        for v in &t.enum_values {
                            let mut c = item(
                                &v.name,
                                CompletionKind::EnumValue,
                                t.name.clone(),
                                v.description.clone(),
                            );
                            c.deprecated = v.deprecated.is_some();
                            items.push(c);
                        }
                    } else if t.name == "Boolean" {
                        for b in ["true", "false"] {
                            items.push(item(b, CompletionKind::EnumValue, "Boolean".into(), None));
                        }
                    }
                }
                items.extend(var_items(true));
            }
            Ctx::VarType => {
                for t in schema.types.values().filter(|t| {
                    matches!(
                        t.kind,
                        TypeKind::Scalar | TypeKind::Enum | TypeKind::InputObject
                    ) && !t.name.starts_with("__")
                }) {
                    items.push(item(
                        &t.name,
                        CompletionKind::Type,
                        t.kind.label().into(),
                        t.description.clone(),
                    ));
                }
            }
            Ctx::Nothing => {}
        }
    }

    // Filter and rank by the typed prefix; deprecated and `__` names last.
    let p = prefix.to_lowercase();
    let mut ranked: Vec<(u8, Completion)> = items
        .into_iter()
        .filter_map(|c| {
            let l = c.label.trim_start_matches('$').to_lowercase();
            let rank = if p.is_empty() || l.starts_with(&p) {
                0
            } else if l.contains(&p) {
                1
            } else {
                return None;
            };
            Some((rank + 2 * u8::from(c.deprecated), c))
        })
        .collect();
    ranked.sort_by_key(|(r, c)| (*r, c.label.starts_with("__")));
    Completions {
        start,
        end,
        items: ranked.into_iter().map(|(_, c)| c).collect(),
    }
}

fn context<'d>(schema: &'d Schema, doc: &'d Doc, cursor: usize, ws: usize, we: usize) -> Ctx<'d> {
    for op in &doc.ops {
        if let Some((a, b)) = op.var_list
            && inside(a, b, cursor)
        {
            return Ctx::VarType;
        }
        if let Some(sel) = op.sel.as_ref().filter(|s| s.contains(cursor)) {
            let root = schema.root_for(&op.kind).map(str::to_owned);
            return ctx_in_set(schema, sel, root, cursor, (ws, we));
        }
    }
    for f in &doc.frags {
        if let Some(sel) = f.sel.as_ref().filter(|s| s.contains(cursor)) {
            return ctx_in_set(schema, sel, Some(f.on.clone()), cursor, (ws, we));
        }
    }
    Ctx::Nothing
}

fn ctx_in_set<'d>(
    schema: &'d Schema,
    set: &'d SelSet,
    ty: Option<String>,
    cursor: usize,
    word: (usize, usize),
) -> Ctx<'d> {
    let is_word = |r: &Range<usize>| r.start >= word.0 && r.end <= word.1;
    let mut used = Vec::new();
    for it in &set.items {
        match it {
            Sel::Field(f) => {
                if let Some(al) = f.args.as_ref().filter(|a| inside(a.open, a.close, cursor)) {
                    let fd = ty.as_deref().and_then(|t| schema.field(t, &f.name));
                    if let Some(a) = al.args.iter().find(|a| cursor > a.colon && cursor <= a.end) {
                        let aty = fd
                            .and_then(|fd| fd.args.iter().find(|d| d.name == a.name))
                            .map(|d| d.ty.clone());
                        return Ctx::ArgValue { ty: aty };
                    }
                    return Ctx::ArgName {
                        args: fd.map_or(vec![], |fd| fd.args.iter().collect()),
                        used: al
                            .args
                            .iter()
                            .filter(|a| !is_word(&a.name_span))
                            .map(|a| a.name.as_str())
                            .collect(),
                    };
                }
                if let Some(s) = f.sel.as_ref().filter(|s| s.contains(cursor)) {
                    let child = ty
                        .as_deref()
                        .and_then(|t| schema.field(t, &f.name))
                        .map(|fd| fd.ty.named().to_owned());
                    return ctx_in_set(schema, s, child, cursor, word);
                }
                if !is_word(&f.name_span) {
                    used.push(f.name.as_str());
                }
            }
            Sel::Inline { on, sel } => {
                if let Some(s) = sel.as_ref().filter(|s| s.contains(cursor)) {
                    let inner = on.as_ref().map(|(n, _)| n.clone()).or_else(|| ty.clone());
                    return ctx_in_set(schema, s, inner, cursor, word);
                }
            }
            Sel::Spread { .. } => {}
        }
    }
    Ctx::Fields { ty, used }
}

// ---------------------------------------------------------------------------
// Introspection over HTTP, with a per-URL cache
// ---------------------------------------------------------------------------

/// Why a schema could not be loaded.
#[derive(Debug, Error)]
pub enum GraphqlError {
    /// Building or sending the request failed.
    #[error("{0}")]
    Http(#[from] HttpError),
    /// Applying auth failed.
    #[error("auth: {0}")]
    Auth(String),
    /// The server answered with an error status.
    #[error("the server answered {status}: {snippet}")]
    Status {
        /// HTTP status.
        status: u16,
        /// Start of the response body.
        snippet: String,
    },
    /// The server returned GraphQL errors and no schema.
    #[error("the server rejected the introspection query: {0}")]
    Server(String),
    /// The response was not a schema.
    #[error("cannot read the schema: {0}")]
    Parse(String),
}

/// The standard introspection query.
pub const INTROSPECTION_QUERY: &str = "query IntrospectionQuery { __schema { queryType { name } mutationType { name } subscriptionType { name } types { ...FullType } directives { name description locations args { ...InputValue } } } } fragment FullType on __Type { kind name description fields(includeDeprecated: true) { name description args { ...InputValue } type { ...TypeRef } isDeprecated deprecationReason } inputFields { ...InputValue } interfaces { ...TypeRef } enumValues(includeDeprecated: true) { name description isDeprecated deprecationReason } possibleTypes { ...TypeRef } } fragment InputValue on __InputValue { name description type { ...TypeRef } defaultValue } fragment TypeRef on __Type { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } } }";

/// Introspect the endpoint of `req` (its URL, params, headers and auth are
/// used; its method and body are replaced) and parse the result. `guard` is asked about
/// the introspection request and its OAuth 2.0 token request (host rules, not method
/// rules: introspection reads), and every redirect hop; in [`Trust::Restricted`] the
/// request's own proxy and TLS overrides are ignored (RIGEL-AUDIT-083).
pub async fn fetch_schema(
    client: &HttpClient,
    req: &Request,
    guard: Option<&Arc<dyn crate::single::SendGuard>>,
    trust: crate::Trust,
) -> Result<Schema, GraphqlError> {
    let mut r = req.clone();
    if trust == crate::Trust::Restricted {
        r.settings.network = None;
        r.settings.verify_tls = true;
    }
    r.method = "POST".into();
    let body =
        serde_json::json!({ "query": INTROSPECTION_QUERY, "operationName": "IntrospectionQuery" });
    r.body = Body::Json {
        text: body.to_string(),
    };
    if !r
        .headers
        .iter()
        .any(|h| h.key.eq_ignore_ascii_case("accept"))
    {
        r.headers.push(KeyValue::new("Accept", "application/json"));
    }
    let vars = VariableScopes::default();
    let view = script_view(&r);
    let (mut prepared, _) = prepare(&r, &view, &r.auth, &vars, Path::new("."), false).await?;
    let tokens = TokenCache::default();
    let ctx = AuthContext {
        http: client,
        tokens: &tokens,
        interactive: false,
        scope: "",
        guard,
    };
    auth::apply(&auth::resolve(&r.auth, &vars), &mut prepared, &ctx)
        .await
        .map_err(|e| GraphqlError::Auth(e.to_string()))?;
    let hook = |_: &str, url: &str, _: &[rigel_script::Header]| match guard {
        Some(g) => g.check_op("introspect", url),
        None => Ok(()),
    };
    let filter = guard.and_then(|g| g.address_filter("GET"));
    let resp = client
        .send_filtered(&prepared, &r.settings, &hook, filter)
        .await?;
    let snippet = || String::from_utf8_lossy(&resp.body[..resp.body.len().min(200)]).into_owned();
    match serde_json::from_slice::<Value>(&resp.body) {
        Ok(v) if v.get("data").is_some_and(|d| !d.is_null()) => Schema::from_introspection(&v),
        Ok(v) if v.get("errors").is_some() => Err(GraphqlError::Server(
            arr(&v, "errors")
                .iter()
                .filter_map(|e| str_of(e, "message"))
                .collect::<Vec<_>>()
                .join("; "),
        )),
        _ if !(200..300).contains(&resp.status) => Err(GraphqlError::Status {
            status: resp.status,
            snippet: snippet(),
        }),
        Ok(v) => Schema::from_introspection(&v),
        Err(e) => Err(GraphqlError::Parse(format!("{e}: {}", snippet()))),
    }
}

/// An in-memory schema cache keyed by endpoint URL. Cheap to clone.
#[derive(Clone, Default)]
pub struct SchemaCache {
    inner: Arc<Mutex<HashMap<String, Arc<Schema>>>>,
}

impl SchemaCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Schema>>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The cached schema for `url`.
    pub fn get(&self, url: &str) -> Option<Arc<Schema>> {
        self.lock().get(url.trim()).cloned()
    }

    /// Store a schema (e.g. one parsed from an SDL file) for `url`.
    pub fn insert(&self, url: &str, schema: Schema) -> Arc<Schema> {
        let s = Arc::new(schema);
        self.lock().insert(url.trim().to_owned(), s.clone());
        s
    }

    /// Forget `url`'s schema.
    pub fn remove(&self, url: &str) {
        self.lock().remove(url.trim());
    }

    /// The cached schema, or introspect. `refresh` forces a new fetch.
    pub async fn load(
        &self,
        client: &HttpClient,
        req: &Request,
        refresh: bool,
        guard: Option<&Arc<dyn crate::single::SendGuard>>,
        trust: crate::Trust,
    ) -> Result<Arc<Schema>, GraphqlError> {
        if !refresh && let Some(s) = self.get(&req.url) {
            return Ok(s);
        }
        let schema = fetch_schema(client, req, guard, trust).await?;
        Ok(self.insert(&req.url, schema))
    }
}

#[cfg(test)]
mod tests;
