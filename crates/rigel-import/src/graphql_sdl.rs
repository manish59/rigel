//! GraphQL SDL importer: one request per Query/Mutation field, with the
//! arguments as operation variables and a depth-limited default selection set.
//! Parsing reuses [`rigel_engine::graphql::Schema::from_sdl`].

use rigel_engine::graphql::{FieldDef, InputValue, Schema, TypeKind, TypeRef};
use rigel_model::{Body, KeyValue, Request, Variable};
use serde_json::{Map, Value, json};

use crate::tree::{number_items, place, warn};
use crate::{ImportError, Imported, Importer, empty_collection};

/// Importer for GraphQL schema definition files.
pub struct GraphqlSdlImporter;

/// Maximum nesting of the generated selection sets.
const MAX_DEPTH: usize = 2;
/// Maximum nesting of generated input-object placeholders.
const MAX_INPUT_DEPTH: usize = 3;

fn invalid(message: impl Into<String>) -> ImportError {
    ImportError::Invalid {
        format: "graphql",
        message: message.into(),
    }
}

impl Importer for GraphqlSdlImporter {
    fn id(&self) -> &'static str {
        "graphql"
    }

    fn detect(&self, input: &str) -> bool {
        let head: String = input.chars().take(16384).collect();
        let t = head.trim_start();
        if t.starts_with('{') || t.starts_with('<') || t.starts_with("#%RAML") {
            return false;
        }
        head.lines().any(|l| {
            let l = l.trim_start();
            [
                "type Query",
                "type Mutation",
                "extend type Query",
                "schema {",
                "schema{",
            ]
            .iter()
            .any(|p| l.starts_with(p))
        })
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        let schema = Schema::from_sdl(input).map_err(|e| invalid(e.to_string()))?;
        let mut c = empty_collection("GraphQL API");
        let variables = vec![Variable {
            key: "baseUrl".into(),
            value: "http://localhost:4000".into(),
            secret: false,
            enabled: true,
            description: Some("GraphQL endpoint host".into()),
            ..Default::default()
        }];
        let mut warnings = Vec::new();
        let mut items = Vec::new();
        let roots = [
            ("Query", "query", schema.query_type.clone()),
            ("Mutation", "mutation", schema.mutation_type.clone()),
        ];
        for (folder, keyword, root) in roots {
            let Some(root) = root else { continue };
            let Some(ty) = schema.get(&root) else {
                warn(
                    &mut warnings,
                    format!("{folder} type `{root}` is not defined"),
                );
                continue;
            };
            for f in &ty.fields {
                let (query, variables) = operation(&schema, keyword, f);
                let mut req = Request::new(f.name.clone(), "POST", "{{baseUrl}}/graphql");
                req.headers
                    .push(KeyValue::new("Content-Type", "application/json"));
                req.body = Body::Graphql {
                    query,
                    variables: variables
                        .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default()),
                };
                req.docs = f.description.clone();
                place(&mut items, std::slice::from_ref(&folder.to_owned()), req);
            }
        }
        if schema.subscription_type.is_some() {
            warn(
                &mut warnings,
                "Subscription fields were skipped (subscriptions are not supported over HTTP requests)",
            );
        }
        if items.is_empty() {
            return Err(invalid("no Query or Mutation fields found"));
        }
        number_items(&mut items);
        c.root.items = items;
        Ok(Imported {
            collection: c,
            warnings,
            variables,
        })
    }
}

/// Build the operation text and variables JSON for one root field.
fn operation(schema: &Schema, keyword: &str, f: &FieldDef) -> (String, Option<Value>) {
    let mut defs = Vec::new();
    let mut args = Vec::new();
    let mut vars = Map::new();
    for a in &f.args {
        let mut def = format!("${}: {}", a.name, a.ty);
        if let Some(d) = &a.default {
            def.push_str(&format!(" = {d}"));
        } else {
            vars.insert(a.name.clone(), placeholder(schema, &a.ty, 0));
        }
        defs.push(def);
        args.push(format!("{0}: ${0}", a.name));
    }
    let mut q = format!("{keyword} {}", capitalize(&f.name));
    if !defs.is_empty() {
        q.push_str(&format!("({})", defs.join(", ")));
    }
    q.push_str(" {\n  ");
    q.push_str(&f.name);
    if !args.is_empty() {
        q.push_str(&format!("({})", args.join(", ")));
    }
    let sel = selection(schema, f.ty.named(), 1, &mut vec![]);
    if !sel.is_empty() {
        q.push_str(" {\n");
        q.push_str(&sel);
        q.push_str("  }");
    }
    q.push_str("\n}\n");
    (q, (!vars.is_empty()).then_some(Value::Object(vars)))
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// Selection-set body (indented lines) for composite type `name`; empty for leaves.
fn selection(schema: &Schema, name: &str, depth: usize, seen: &mut Vec<String>) -> String {
    let Some(t) = schema.get(name) else {
        return String::new();
    };
    let pad = "  ".repeat(depth + 1);
    match t.kind {
        TypeKind::Object | TypeKind::Interface => {
            let mut out = String::new();
            let mut nested = Vec::new();
            for f in t
                .fields
                .iter()
                .filter(|f| f.args.iter().all(|a| !a.is_required()))
            {
                match schema.get(f.ty.named()).map(|x| x.kind) {
                    Some(k) if k.is_composite() => nested.push(f),
                    _ => out.push_str(&format!("{pad}{}\n", f.name)),
                }
            }
            if out.is_empty() && (depth > MAX_DEPTH || nested.is_empty()) {
                out.push_str(&format!("{pad}__typename\n"));
            }
            if depth <= MAX_DEPTH && !seen.iter().any(|s| s == name) {
                seen.push(name.to_owned());
                for f in nested.into_iter().take(2) {
                    let inner = selection(schema, f.ty.named(), depth + 1, seen);
                    if !inner.is_empty() {
                        out.push_str(&format!("{pad}{} {{\n{inner}{pad}}}\n", f.name));
                    }
                }
                seen.pop();
            }
            if t.kind == TypeKind::Interface {
                for p in t.possible_types.iter().take(3) {
                    let inner = selection(schema, p, depth + 1, seen);
                    if !inner.is_empty() && depth <= MAX_DEPTH {
                        out.push_str(&format!("{pad}... on {p} {{\n{inner}{pad}}}\n"));
                    }
                }
            }
            out
        }
        TypeKind::Union => {
            let mut out = format!("{pad}__typename\n");
            if depth <= MAX_DEPTH {
                for p in t.possible_types.iter().take(3) {
                    let inner = selection(schema, p, depth + 1, seen);
                    out.push_str(&format!("{pad}... on {p} {{\n{inner}{pad}}}\n"));
                }
            }
            out
        }
        _ => String::new(),
    }
}

/// A JSON placeholder value for an argument of type `ty`.
fn placeholder(schema: &Schema, ty: &TypeRef, depth: usize) -> Value {
    match ty {
        TypeRef::NonNull(t) => placeholder(schema, t, depth),
        TypeRef::List(t) => json!([placeholder(schema, t, depth)]),
        TypeRef::Named(n) => match n.as_str() {
            "String" => json!("string"),
            "ID" => json!("id"),
            "Int" => json!(0),
            "Float" => json!(0.0),
            "Boolean" => json!(false),
            other => match schema.get(other) {
                Some(t) if t.kind == TypeKind::Enum => {
                    t.enum_values.first().map_or(Value::Null, |v| json!(v.name))
                }
                Some(t) if t.kind == TypeKind::InputObject && depth < MAX_INPUT_DEPTH => {
                    let mut m = Map::new();
                    for f in t.input_fields.iter().filter(|f| f.is_required()) {
                        m.insert(f.name.clone(), input_placeholder(schema, f, depth + 1));
                    }
                    Value::Object(m)
                }
                Some(_) => json!({}),
                None => json!("string"),
            },
        },
    }
}

fn input_placeholder(schema: &Schema, f: &InputValue, depth: usize) -> Value {
    placeholder(schema, &f.ty, depth)
}
