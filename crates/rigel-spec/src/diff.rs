//! Spec diff and breaking-change detection (`rigel spec diff old new`).
//!
//! Both specs are normalised per operation (references inlined, Swagger 2.0
//! body parameters and response schemas folded into the OpenAPI 3 shape) and
//! compared in the direction that matters: request schemas must keep
//! accepting what clients send, response schemas must keep promising what
//! clients read.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::model::{Dialect, Spec};

/// How a change affects existing clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Impact {
    /// Existing clients can break.
    Breaking,
    /// Safe additions and relaxations.
    NonBreaking,
    /// Worth knowing (deprecations).
    Info,
}

impl Impact {
    /// Lower-case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Impact::Breaking => "breaking",
            Impact::NonBreaking => "non-breaking",
            Impact::Info => "info",
        }
    }
}

/// One difference between two specs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// Stable id, e.g. `response-property-removed`.
    pub id: &'static str,
    /// Effect on clients.
    pub impact: Impact,
    /// `METHOD /path` of the operation, or empty for spec-level changes.
    pub operation: String,
    /// Where inside the operation (`response 200 application/json $.name`).
    pub location: String,
    /// Human-readable description.
    pub message: String,
}

/// All differences between two specs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DiffReport {
    /// Changes in a stable order (breaking first).
    pub changes: Vec<Change>,
}

impl DiffReport {
    /// Number of changes with `impact`.
    pub fn count(&self, impact: Impact) -> usize {
        self.changes.iter().filter(|c| c.impact == impact).count()
    }

    /// True when at least one change is breaking.
    pub fn has_breaking(&self) -> bool {
        self.changes.iter().any(|c| c.impact == Impact::Breaking)
    }

    /// Counts as JSON.
    pub fn summary(&self) -> Value {
        json!({
            "breaking": self.count(Impact::Breaking),
            "nonBreaking": self.count(Impact::NonBreaking),
            "info": self.count(Impact::Info),
            "total": self.changes.len(),
        })
    }

    /// The `--json` payload.
    pub fn to_json(&self) -> Value {
        json!({ "summary": self.summary(), "changes": self.changes })
    }

    /// One line per change, breaking first.
    pub fn render_human(&self) -> String {
        if self.changes.is_empty() {
            return "no differences\n".into();
        }
        let mut out = String::new();
        for c in &self.changes {
            let op = if c.operation.is_empty() {
                String::new()
            } else {
                format!("{}: ", c.operation)
            };
            let _ = writeln!(
                out,
                "{:<12} {:<30} {op}{}",
                c.impact.as_str(),
                c.id,
                c.message
            );
        }
        let _ = writeln!(
            out,
            "\n{} breaking, {} non-breaking, {} info",
            self.count(Impact::Breaking),
            self.count(Impact::NonBreaking),
            self.count(Impact::Info)
        );
        out
    }

    /// A Markdown report with a section per impact level.
    pub fn render_markdown(&self) -> String {
        let mut out = String::from("# API changes\n\n");
        let _ = writeln!(
            out,
            "**{} breaking**, {} non-breaking, {} info\n",
            self.count(Impact::Breaking),
            self.count(Impact::NonBreaking),
            self.count(Impact::Info)
        );
        if self.changes.is_empty() {
            out.push_str("No differences.\n");
            return out;
        }
        for (impact, title) in [
            (Impact::Breaking, "Breaking changes"),
            (Impact::NonBreaking, "Non-breaking changes"),
            (Impact::Info, "Notices"),
        ] {
            let rows: Vec<&Change> = self.changes.iter().filter(|c| c.impact == impact).collect();
            if rows.is_empty() {
                continue;
            }
            let _ = writeln!(out, "## {title}\n");
            out.push_str("| Operation | Change | Details |\n|---|---|---|\n");
            for c in rows {
                let op = if c.operation.is_empty() {
                    "-".to_owned()
                } else {
                    format!("`{}`", c.operation)
                };
                let _ = writeln!(
                    out,
                    "| {op} | `{}` | {} |",
                    c.id,
                    c.message.replace('|', "\\|")
                );
            }
            out.push('\n');
        }
        out
    }
}

// ----------------------------------------------------------------- model --

#[derive(Debug, Clone, Default)]
struct Param {
    required: bool,
    schema: Value,
}

#[derive(Debug, Clone, Default)]
struct Body {
    required: bool,
    content: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default)]
struct Resp {
    content: BTreeMap<String, Value>,
    headers: BTreeSet<String>,
}

#[derive(Debug, Clone, Default)]
struct Op {
    deprecated: bool,
    params: BTreeMap<String, Param>,
    body: Option<Body>,
    responses: BTreeMap<String, Resp>,
    security: Vec<BTreeSet<String>>,
}

const INLINE_DEPTH: usize = 24;

/// Replace `$ref`s by their targets; cycles become `{"x-recursive": ref}`.
fn inline(
    spec: &Spec,
    file: &str,
    v: &Value,
    depth: usize,
    stack: &mut Vec<(String, String)>,
) -> Value {
    match v {
        Value::Object(o) => {
            if let Some(Value::String(r)) = o.get("$ref") {
                return match spec.resolve_deep(file, r) {
                    Ok(res) => {
                        let node = (res.file.clone(), res.pointer.clone());
                        if depth >= INLINE_DEPTH || stack.contains(&node) {
                            return json!({ "x-recursive": r });
                        }
                        stack.push(node);
                        let out = inline(spec, &res.file, res.value, depth + 1, stack);
                        stack.pop();
                        out
                    }
                    Err(_) => json!({}),
                };
            }
            Value::Object(
                o.iter()
                    .map(|(k, x)| (k.clone(), inline(spec, file, x, depth, stack)))
                    .collect::<Map<_, _>>(),
            )
        }
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| inline(spec, file, x, depth, stack))
                .collect(),
        ),
        _ => v.clone(),
    }
}

fn inl(spec: &Spec, file: &str, v: &Value) -> Value {
    inline(spec, file, v, 0, &mut Vec::new())
}

/// `/pets/{id}` and `/pets/{petId}` are the same operation.
pub(crate) fn normalise_path(p: &str) -> String {
    let mut out = String::new();
    let mut in_brace = false;
    for ch in p.chars() {
        match ch {
            '{' => {
                in_brace = true;
                out.push_str("{}");
            }
            '}' => in_brace = false,
            c if !in_brace => out.push(c),
            _ => {}
        }
    }
    out
}

fn security_of(root: &Value, op: &Value) -> Vec<BTreeSet<String>> {
    let sec = op.get("security").or_else(|| root.get("security"));
    sec.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_object)
                .map(|o| o.keys().cloned().collect::<BTreeSet<_>>())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn media_of(op: &Value, field: &str, global: &[String]) -> Vec<String> {
    let own = strings(op.get(field));
    let v = if own.is_empty() { global.to_vec() } else { own };
    if v.is_empty() {
        vec!["application/json".to_owned()]
    } else {
        v
    }
}

fn build_ops(spec: &Spec) -> BTreeMap<String, (String, Op)> {
    let mut out = BTreeMap::new();
    let swagger = spec.dialect == Dialect::Swagger20;
    let consumes = strings(spec.main.value.get("consumes"));
    let produces = strings(spec.main.value.get("produces"));
    for o in spec.operations() {
        let mut op = Op {
            deprecated: o.op.get("deprecated").and_then(Value::as_bool) == Some(true),
            security: security_of(&spec.main.value, o.op),
            ..Op::default()
        };
        for p in spec.parameters_of(&o) {
            let name = p.get("name").and_then(Value::as_str).unwrap_or("");
            let loc = p.get("in").and_then(Value::as_str).unwrap_or("");
            let required =
                p.get("required").and_then(Value::as_bool) == Some(true) || loc == "path";
            if swagger && loc == "body" {
                let schema = p
                    .get("schema")
                    .map(|s| inl(spec, &o.file, s))
                    .unwrap_or(json!({}));
                let mut b = Body {
                    required,
                    ..Body::default()
                };
                for mt in media_of(o.op, "consumes", &consumes) {
                    b.content.insert(mt, schema.clone());
                }
                op.body = Some(b);
                continue;
            }
            let schema = if let Some(s) = p.get("schema") {
                inl(spec, &o.file, s)
            } else {
                let mut m = Map::new();
                for k in [
                    "type", "format", "enum", "minimum", "maximum", "items", "pattern",
                ] {
                    if let Some(x) = p.get(k) {
                        m.insert(k.to_owned(), x.clone());
                    }
                }
                Value::Object(m)
            };
            op.params
                .insert(format!("{loc}:{name}"), Param { required, schema });
        }
        if let Some(rb) = o.op.get("requestBody")
            && let Ok((f, rb)) = spec.deref(&o.file, rb)
        {
            let mut b = Body {
                required: rb.get("required").and_then(Value::as_bool) == Some(true),
                ..Body::default()
            };
            if let Some(c) = rb.get("content").and_then(Value::as_object) {
                for (mt, m) in c {
                    let s = m
                        .get("schema")
                        .map(|s| inl(spec, &f, s))
                        .unwrap_or(json!({}));
                    b.content.insert(mt.clone(), s);
                }
            }
            op.body = Some(b);
        }
        if let Some(rs) = o.op.get("responses").and_then(Value::as_object) {
            for (code, r) in rs {
                let Ok((f, r)) = spec.deref(&o.file, r) else {
                    continue;
                };
                let mut resp = Resp::default();
                if let Some(c) = r.get("content").and_then(Value::as_object) {
                    for (mt, m) in c {
                        let s = m
                            .get("schema")
                            .map(|s| inl(spec, &f, s))
                            .unwrap_or(json!({}));
                        resp.content.insert(mt.clone(), s);
                    }
                }
                if swagger && let Some(s) = r.get("schema") {
                    let s = inl(spec, &f, s);
                    for mt in media_of(o.op, "produces", &produces) {
                        resp.content.insert(mt, s.clone());
                    }
                }
                if let Some(h) = r.get("headers").and_then(Value::as_object) {
                    resp.headers = h.keys().map(|k| k.to_ascii_lowercase()).collect();
                }
                op.responses.insert(code.clone(), resp);
            }
        }
        let m = o.method.to_uppercase();
        out.insert(
            format!("{m} {}", normalise_path(o.path)),
            (format!("{m} {}", o.path), op),
        );
    }
    out
}

// ------------------------------------------------------------------ diff --

struct Sink<'a> {
    op: &'a str,
    out: &'a mut Vec<Change>,
}

impl Sink<'_> {
    fn push(&mut self, id: &'static str, impact: Impact, location: &str, message: String) {
        self.out.push(Change {
            id,
            impact,
            operation: self.op.to_owned(),
            location: location.to_owned(),
            message,
        });
    }
}

/// Compare two specs (`old` is the baseline clients were built against).
pub fn diff(old: &Spec, new: &Spec) -> DiffReport {
    let a = build_ops(old);
    let b = build_ops(new);
    let mut changes = Vec::new();
    for (k, (label, _)) in &a {
        if !b.contains_key(k) {
            changes.push(Change {
                id: "operation-removed",
                impact: Impact::Breaking,
                operation: label.clone(),
                location: String::new(),
                message: "operation was removed".into(),
            });
        }
    }
    for (k, (label, _)) in &b {
        if !a.contains_key(k) {
            changes.push(Change {
                id: "operation-added",
                impact: Impact::NonBreaking,
                operation: label.clone(),
                location: String::new(),
                message: "operation was added".into(),
            });
        }
    }
    for (k, (label, oa)) in &a {
        if let Some((_, ob)) = b.get(k) {
            let mut sink = Sink {
                op: label,
                out: &mut changes,
            };
            diff_op(oa, ob, &mut sink);
        }
    }
    changes.sort_by(|x, y| {
        (x.impact, &x.operation, &x.location).cmp(&(y.impact, &y.operation, &y.location))
    });
    DiffReport { changes }
}

fn diff_params(a: &Op, b: &Op, s: &mut Sink<'_>) {
    for (k, pa) in &a.params {
        let name = k.replace(':', " ");
        let loc = format!("parameter {name}");
        match b.params.get(k) {
            None => s.push(
                "request-parameter-removed",
                Impact::Breaking,
                &loc,
                format!("{name} parameter was removed"),
            ),
            Some(pb) => {
                if !pa.required && pb.required {
                    s.push(
                        "request-parameter-required",
                        Impact::Breaking,
                        &loc,
                        format!("{name} parameter became required"),
                    );
                } else if pa.required && !pb.required {
                    s.push(
                        "request-parameter-optional",
                        Impact::NonBreaking,
                        &loc,
                        format!("{name} parameter became optional"),
                    );
                }
                diff_schema(&pa.schema, &pb.schema, Dir::Request, &loc, "$", 0, s);
            }
        }
    }
    for (k, pb) in &b.params {
        if a.params.contains_key(k) {
            continue;
        }
        let name = k.replace(':', " ");
        let loc = format!("parameter {name}");
        if pb.required {
            s.push(
                "request-parameter-added-required",
                Impact::Breaking,
                &loc,
                format!("required {name} parameter was added"),
            );
        } else {
            s.push(
                "request-parameter-added",
                Impact::NonBreaking,
                &loc,
                format!("optional {name} parameter was added"),
            );
        }
    }
}

fn diff_body(a: &Option<Body>, b: &Option<Body>, s: &mut Sink<'_>) {
    match (a, b) {
        (Some(_), None) => s.push(
            "request-body-removed",
            Impact::Breaking,
            "request body",
            "request body was removed".into(),
        ),
        (None, Some(bb)) if bb.required => s.push(
            "request-body-added-required",
            Impact::Breaking,
            "request body",
            "a required request body was added".into(),
        ),
        (None, Some(_)) => s.push(
            "request-body-added",
            Impact::NonBreaking,
            "request body",
            "an optional request body was added".into(),
        ),
        (Some(ba), Some(bb)) => {
            if !ba.required && bb.required {
                s.push(
                    "request-body-required",
                    Impact::Breaking,
                    "request body",
                    "request body became required".into(),
                );
            }
            for (mt, sa) in &ba.content {
                let loc = format!("request body {mt}");
                match bb.content.get(mt) {
                    None => s.push(
                        "request-media-type-removed",
                        Impact::Breaking,
                        &loc,
                        format!("request media type {mt} is no longer accepted"),
                    ),
                    Some(sb) => diff_schema(sa, sb, Dir::Request, &loc, "$", 0, s),
                }
            }
            for mt in bb.content.keys().filter(|m| !ba.content.contains_key(*m)) {
                s.push(
                    "request-media-type-added",
                    Impact::NonBreaking,
                    &format!("request body {mt}"),
                    format!("request media type {mt} is now accepted"),
                );
            }
        }
        (None, None) => {}
    }
}

fn diff_responses(a: &Op, b: &Op, s: &mut Sink<'_>) {
    for (code, ra) in &a.responses {
        let Some(rb) = b.responses.get(code) else {
            s.push(
                "response-removed",
                Impact::Breaking,
                &format!("response {code}"),
                format!("response {code} was removed"),
            );
            continue;
        };
        for h in ra.headers.iter().filter(|h| !rb.headers.contains(*h)) {
            s.push(
                "response-header-removed",
                Impact::Breaking,
                &format!("response {code} header {h}"),
                format!("response {code} no longer sends header {h}"),
            );
        }
        for (mt, sa) in &ra.content {
            let loc = format!("response {code} {mt}");
            match rb.content.get(mt) {
                None => s.push(
                    "response-media-type-removed",
                    Impact::Breaking,
                    &loc,
                    format!("response {code} no longer returns {mt}"),
                ),
                Some(sb) => diff_schema(sa, sb, Dir::Response, &loc, "$", 0, s),
            }
        }
    }
    for code in b.responses.keys().filter(|c| !a.responses.contains_key(*c)) {
        s.push(
            "response-added",
            Impact::NonBreaking,
            &format!("response {code}"),
            format!("response {code} was added"),
        );
    }
}

fn diff_op(a: &Op, b: &Op, s: &mut Sink<'_>) {
    if !a.deprecated && b.deprecated {
        s.push(
            "operation-deprecated",
            Impact::Info,
            "",
            "operation is now deprecated".into(),
        );
    }
    if a.security.is_empty() && !b.security.is_empty() {
        s.push(
            "security-added",
            Impact::Breaking,
            "security",
            "operation now requires authentication".into(),
        );
    } else if !a.security.is_empty()
        && !b.security.is_empty()
        && !b.security.iter().any(|alt| a.security.contains(alt))
    {
        s.push(
            "security-changed",
            Impact::Breaking,
            "security",
            "none of the previous authentication alternatives is accepted any more".into(),
        );
    }
    diff_params(a, b, s);
    diff_body(&a.body, &b.body, s);
    diff_responses(a, b, s);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    /// Data flows from the client to the server.
    Request,
    /// Data flows from the server to the client.
    Response,
}

/// Flattened view of a schema (`allOf` merged).
#[derive(Default)]
struct Eff {
    types: Option<BTreeSet<String>>,
    props: BTreeMap<String, Value>,
    required: BTreeSet<String>,
    enums: Option<Vec<Value>>,
    items: Option<Value>,
    format: Option<String>,
    pattern: Option<String>,
    min: Option<f64>,
    max: Option<f64>,
    min_len: Option<f64>,
    max_len: Option<f64>,
    opaque: bool,
}

fn effective(s: &Value) -> Eff {
    let mut e = Eff::default();
    merge(&mut e, s, 0);
    e
}

fn merge(e: &mut Eff, s: &Value, depth: usize) {
    let Some(o) = s.as_object() else { return };
    if depth > 8
        || o.contains_key("x-recursive")
        || o.contains_key("oneOf")
        || o.contains_key("anyOf")
    {
        e.opaque = true;
        return;
    }
    if let Some(Value::Array(all)) = o.get("allOf") {
        for p in all {
            merge(e, p, depth + 1);
        }
    }
    match o.get("type") {
        Some(Value::String(t)) => {
            e.types.get_or_insert_with(BTreeSet::new).insert(t.clone());
        }
        Some(Value::Array(ts)) => {
            let set = e.types.get_or_insert_with(BTreeSet::new);
            set.extend(ts.iter().filter_map(Value::as_str).map(str::to_owned));
        }
        _ => {}
    }
    if o.get("nullable").and_then(Value::as_bool) == Some(true) {
        e.types
            .get_or_insert_with(BTreeSet::new)
            .insert("null".into());
    }
    if let Some(Value::Object(p)) = o.get("properties") {
        for (k, v) in p {
            e.props.insert(k.clone(), v.clone());
        }
    }
    if let Some(Value::Array(r)) = o.get("required") {
        e.required
            .extend(r.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    if let Some(Value::Array(v)) = o.get("enum") {
        e.enums = Some(v.clone());
    }
    if let Some(i) = o.get("items") {
        e.items = Some(i.clone());
    }
    if let Some(Value::String(f)) = o.get("format") {
        e.format = Some(f.clone());
    }
    if let Some(Value::String(f)) = o.get("pattern") {
        e.pattern = Some(f.clone());
    }
    let num = |k: &str| o.get(k).and_then(Value::as_f64);
    e.min = num("minimum").or(e.min);
    e.max = num("maximum").or(e.max);
    e.min_len = num("minLength").or(e.min_len);
    e.max_len = num("maxLength").or(e.max_len);
}

fn tyname(t: &Option<BTreeSet<String>>) -> String {
    match t {
        Some(s) => s.iter().cloned().collect::<Vec<_>>().join("|"),
        None => "any".into(),
    }
}

/// Do all types in `a` fit in `b` (integer fits number)?
fn types_fit(a: &BTreeSet<String>, b: &BTreeSet<String>) -> bool {
    a.iter()
        .all(|t| b.contains(t) || (t == "integer" && b.contains("number")))
}

fn list(v: &[&Value]) -> String {
    v.iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn diff_schema(
    a: &Value,
    b: &Value,
    dir: Dir,
    ctx: &str,
    path: &str,
    depth: usize,
    s: &mut Sink<'_>,
) {
    if depth > 16 {
        return;
    }
    let (ea, eb) = (effective(a), effective(b));
    if ea.opaque || eb.opaque {
        return;
    }
    let rq = dir == Dir::Request;
    let here = format!("{ctx} {path}");
    let id = |req: &'static str, res: &'static str| if rq { req } else { res };

    // Request: the new server must accept what old clients send (old fits new).
    // Response: what the new server sends must fit what old clients expect.
    if let (Some(ta), Some(tb)) = (&ea.types, &eb.types) {
        let fits = if rq {
            types_fit(ta, tb)
        } else {
            types_fit(tb, ta)
        };
        if !fits {
            s.push(
                id("request-type-changed", "response-type-changed"),
                Impact::Breaking,
                &here,
                format!(
                    "type at {path} changed from {} to {}",
                    tyname(&ea.types),
                    tyname(&eb.types)
                ),
            );
            return;
        }
    } else if ea.types.is_some() && eb.types.is_none() && !rq {
        s.push(
            "response-type-changed",
            Impact::Breaking,
            &here,
            format!(
                "type at {path} is no longer constrained (was {})",
                tyname(&ea.types)
            ),
        );
    } else if ea.types.is_none() && eb.types.is_some() && rq {
        s.push(
            "request-type-changed",
            Impact::Breaking,
            &here,
            format!("type at {path} is now constrained to {}", tyname(&eb.types)),
        );
    }
    if ea.format.is_some() && ea.format != eb.format {
        s.push(
            id("request-format-changed", "response-format-changed"),
            Impact::Breaking,
            &here,
            format!(
                "format at {path} changed from {} to {}",
                ea.format.as_deref().unwrap_or("none"),
                eb.format.as_deref().unwrap_or("none")
            ),
        );
    }
    if let (Some(pa), Some(pb)) = (&ea.pattern, &eb.pattern)
        && pa != pb
    {
        s.push(
            "pattern-changed",
            Impact::Breaking,
            &here,
            format!("pattern at {path} changed from {pa} to {pb}"),
        );
    }
    diff_enum(&ea, &eb, rq, &here, path, s);
    for (name, x, y, is_min) in [
        ("minimum", ea.min, eb.min, true),
        ("maximum", ea.max, eb.max, false),
        ("minLength", ea.min_len, eb.min_len, true),
        ("maxLength", ea.max_len, eb.max_len, false),
    ] {
        if let Some(msg) = bound_break(name, x, y, is_min, rq, path) {
            s.push(
                id(
                    "request-constraint-tightened",
                    "response-constraint-relaxed",
                ),
                Impact::Breaking,
                &here,
                msg,
            );
        }
    }
    diff_props(&ea, &eb, dir, ctx, path, depth, s);
    if let (Some(ia), Some(ib)) = (&ea.items, &eb.items) {
        diff_schema(ia, ib, dir, ctx, &format!("{path}[]"), depth + 1, s);
    }
}

fn diff_enum(ea: &Eff, eb: &Eff, rq: bool, here: &str, path: &str, s: &mut Sink<'_>) {
    match (&ea.enums, &eb.enums) {
        (Some(x), Some(y)) => {
            let removed: Vec<&Value> = x.iter().filter(|v| !y.contains(v)).collect();
            let added: Vec<&Value> = y.iter().filter(|v| !x.contains(v)).collect();
            if rq && !removed.is_empty() {
                s.push(
                    "request-enum-value-removed",
                    Impact::Breaking,
                    here,
                    format!("enum at {path} no longer accepts {}", list(&removed)),
                );
            }
            if rq && !added.is_empty() {
                s.push(
                    "request-enum-value-added",
                    Impact::NonBreaking,
                    here,
                    format!("enum at {path} now accepts {}", list(&added)),
                );
            }
            if !rq && !added.is_empty() {
                s.push(
                    "response-enum-value-added",
                    Impact::Breaking,
                    here,
                    format!("enum at {path} can now return {}", list(&added)),
                );
            }
            if !rq && !removed.is_empty() {
                s.push(
                    "response-enum-value-removed",
                    Impact::NonBreaking,
                    here,
                    format!("enum at {path} no longer returns {}", list(&removed)),
                );
            }
        }
        (None, Some(_)) if rq => s.push(
            "request-enum-added",
            Impact::Breaking,
            here,
            format!("value at {path} is now restricted to an enum"),
        ),
        (Some(_), None) if !rq => s.push(
            "response-enum-removed",
            Impact::Breaking,
            here,
            format!("value at {path} is no longer restricted to an enum"),
        ),
        _ => {}
    }
}

fn diff_props(ea: &Eff, eb: &Eff, dir: Dir, ctx: &str, path: &str, depth: usize, s: &mut Sink<'_>) {
    let rq = dir == Dir::Request;
    for (k, va) in &ea.props {
        let child = format!("{path}.{k}");
        let loc = format!("{ctx} {child}");
        match eb.props.get(k) {
            None if rq => s.push(
                "request-property-removed",
                Impact::NonBreaking,
                &loc,
                format!("property {child} is no longer part of the request"),
            ),
            None => s.push(
                "response-property-removed",
                Impact::Breaking,
                &loc,
                format!("property {child} was removed from the response"),
            ),
            Some(vb) => {
                let (ra, rb) = (ea.required.contains(k), eb.required.contains(k));
                if rq && !ra && rb {
                    s.push(
                        "request-property-required",
                        Impact::Breaking,
                        &loc,
                        format!("property {child} became required in the request"),
                    );
                }
                if !rq && ra && !rb {
                    s.push(
                        "response-property-optional",
                        Impact::Breaking,
                        &loc,
                        format!("property {child} is no longer always present in the response"),
                    );
                }
                diff_schema(va, vb, dir, ctx, &child, depth + 1, s);
            }
        }
    }
    for k in eb.props.keys().filter(|k| !ea.props.contains_key(*k)) {
        let child = format!("{path}.{k}");
        let loc = format!("{ctx} {child}");
        if rq && eb.required.contains(k) {
            s.push(
                "request-property-added-required",
                Impact::Breaking,
                &loc,
                format!("required property {child} was added to the request"),
            );
        } else {
            let id = if rq {
                "request-property-added"
            } else {
                "response-property-added"
            };
            s.push(
                id,
                Impact::NonBreaking,
                &loc,
                format!("property {child} was added"),
            );
        }
    }
}

/// A lower bound that rises or an upper bound that falls breaks requests;
/// the opposite moves break responses.
fn bound_break(
    name: &str,
    a: Option<f64>,
    b: Option<f64>,
    is_min: bool,
    rq: bool,
    path: &str,
) -> Option<String> {
    if a == b {
        return None;
    }
    let tighter = match (a, b) {
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (Some(x), Some(y)) => {
            if is_min {
                y > x
            } else {
                y < x
            }
        }
        (None, None) => return None,
    };
    if tighter != rq {
        return None;
    }
    let fmt = |v: Option<f64>| v.map_or("none".to_owned(), |n| n.to_string());
    Some(format!(
        "{name} at {path} changed from {} to {}",
        fmt(a),
        fmt(b)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(t: &str) -> Spec {
        Spec::from_text(t, None).unwrap()
    }

    const BASE: &str = r##"
openapi: 3.0.3
info: {title: t, version: '1'}
paths:
  /pets/{id}:
    get:
      parameters:
        - {name: id, in: path, required: true, schema: {type: integer}}
        - {name: expand, in: query, schema: {type: string}}
      responses:
        '200':
          description: ok
          content:
            application/json:
              schema: {$ref: '#/components/schemas/Pet'}
        '404': {description: nf}
  /pets:
    post:
      requestBody:
        required: true
        content:
          application/json:
            schema: {$ref: '#/components/schemas/NewPet'}
      responses:
        '201': {description: created}
components:
  schemas:
    Pet:
      type: object
      required: [id, name]
      properties:
        id: {type: integer}
        name: {type: string}
        status: {type: string, enum: [available, sold]}
    NewPet:
      type: object
      required: [name]
      properties:
        name: {type: string}
        tag: {type: string}
"##;

    fn ids(r: &DiffReport) -> Vec<&'static str> {
        r.changes.iter().map(|c| c.id).collect()
    }

    #[test]
    fn identical_specs_have_no_changes() {
        let r = diff(&spec(BASE), &spec(BASE));
        assert!(r.changes.is_empty());
        assert!(!r.has_breaking());
    }

    #[test]
    fn renamed_path_parameter_is_the_same_operation() {
        let new = BASE
            .replace("/pets/{id}", "/pets/{petId}")
            .replace("name: id,", "name: petId,");
        let r = diff(&spec(BASE), &spec(&new));
        assert!(!ids(&r).contains(&"operation-removed"), "{:?}", r.changes);
    }

    #[test]
    fn breaking_schema_changes_are_found() {
        let new = BASE
            .replace("        '404': {description: nf}\n", "")
            .replace("required: [id, name]", "required: [id]")
            .replace(
                "        id: {type: integer}\n        name: {type: string}\n",
                "        id: {type: integer}\n",
            )
            .replace(
                "enum: [available, sold]",
                "enum: [available, sold, pending]",
            )
            .replace(
                "required: [name]\n      properties:\n        name: {type: string}",
                "required: [name, tag]\n      properties:\n        name: {type: integer}",
            );
        let r = diff(&spec(BASE), &spec(&new));
        let got = ids(&r);
        for want in [
            "response-removed",
            "response-property-removed",
            "response-enum-value-added",
            "request-type-changed",
            "request-property-required",
        ] {
            assert!(got.contains(&want), "missing {want}: {:?}", r.changes);
        }
        assert!(r.has_breaking());
    }

    #[test]
    fn additive_changes_are_not_breaking() {
        let new = BASE
            .replace("        tag: {type: string}\n", "        tag: {type: string}\n        color: {type: string}\n")
            .replace("      responses:\n        '201'", "      responses:\n        '400': {description: bad}\n        '201'")
            .replace(
                "components:",
                "  /owners:\n    get:\n      responses:\n        '200': {description: ok}\ncomponents:",
            );
        let r = diff(&spec(BASE), &spec(&new));
        assert!(!r.has_breaking(), "{:?}", r.changes);
        let got = ids(&r);
        assert!(got.contains(&"operation-added"));
        assert!(got.contains(&"response-added"));
        assert!(got.contains(&"request-property-added"));
    }

    #[test]
    fn removed_operation_and_new_required_parameter_break() {
        let new = BASE.replace(
            "        - {name: expand, in: query, schema: {type: string}}",
            "        - {name: expand, in: query, required: true, schema: {type: string}}\n        - {name: tenant, in: header, required: true, schema: {type: string}}",
        );
        let r = diff(&spec(BASE), &spec(&new));
        assert!(ids(&r).contains(&"request-parameter-required"));
        assert!(ids(&r).contains(&"request-parameter-added-required"));
        let gone = diff(
            &spec(&new),
            &spec("openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths: {}\n"),
        );
        assert_eq!(gone.count(Impact::Breaking), 2);
        assert!(gone.changes.iter().all(|c| c.id == "operation-removed"));
    }

    #[test]
    fn security_and_deprecation() {
        let new = BASE.replace(
            "  /pets:\n    post:\n",
            "  /pets:\n    post:\n      deprecated: true\n      security: [{key: []}]\n",
        );
        let r = diff(&spec(BASE), &spec(&new));
        assert!(ids(&r).contains(&"security-added"));
        assert!(ids(&r).contains(&"operation-deprecated"));
    }

    #[test]
    fn renderers_cover_all_formats() {
        let new = BASE.replace("        '404': {description: nf}\n", "");
        let r = diff(&spec(BASE), &spec(&new));
        assert!(r.render_human().contains("response-removed"));
        let md = r.render_markdown();
        assert!(md.contains("## Breaking changes") && md.contains("`GET /pets/{id}`"));
        assert_eq!(r.to_json()["summary"]["breaking"], 1);
        assert_eq!(
            diff(&spec(BASE), &spec(BASE)).render_human(),
            "no differences\n"
        );
    }

    #[test]
    fn swagger2_body_and_responses_are_compared() {
        let a = r#"{"swagger":"2.0","info":{"title":"t","version":"1"},"paths":{"/a":{"post":{
          "parameters":[{"name":"b","in":"body","required":true,"schema":{"type":"object","properties":{"x":{"type":"string"}}}}],
          "responses":{"200":{"description":"ok","schema":{"type":"object","required":["y"],"properties":{"y":{"type":"string"}}}}}}}}}"#;
        let b = a.replace("\"y\":{\"type\":\"string\"}", "\"z\":{\"type\":\"string\"}");
        let r = diff(&spec(a), &spec(&b));
        assert!(
            ids(&r).contains(&"response-property-removed"),
            "{:?}",
            r.changes
        );
    }

    #[test]
    fn recursive_schemas_terminate() {
        let t = r##"
openapi: 3.0.3
info: {title: t, version: '1'}
paths:
  /n:
    get:
      responses:
        '200':
          description: ok
          content:
            application/json:
              schema: {$ref: '#/components/schemas/Node'}
components:
  schemas:
    Node:
      type: object
      properties:
        next: {$ref: '#/components/schemas/Node'}
"##;
        assert!(diff(&spec(t), &spec(t)).changes.is_empty());
    }

    #[test]
    fn bounds_break_in_the_right_direction() {
        let a = "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths:\n  /a:\n    get:\n      parameters:\n        - {name: n, in: query, schema: {type: integer, maximum: 100}}\n      responses:\n        '200':\n          description: ok\n          content:\n            application/json:\n              schema: {type: integer, maximum: 10}\n";
        let b = a
            .replace("maximum: 100", "maximum: 50")
            .replace("maximum: 10}", "maximum: 20}");
        let r = diff(&spec(a), &spec(&b));
        let got = ids(&r);
        assert!(
            got.contains(&"request-constraint-tightened"),
            "{:?}",
            r.changes
        );
        assert!(
            got.contains(&"response-constraint-relaxed"),
            "{:?}",
            r.changes
        );
        let ok = diff(&spec(&b), &spec(a));
        assert!(ok.changes.is_empty(), "{:?}", ok.changes);
    }
}
