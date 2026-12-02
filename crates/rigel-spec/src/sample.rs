//! Synthesize a sample JSON value from a schema (used for documentation
//! examples and snippets; reusable by test generation).

use serde_json::{Map, Value, json};

use crate::model::Spec;

const MAX_DEPTH: usize = 8;

/// A representative value for `schema` (found in file `file`). Uses
/// `example`, `default` and `enum` when present; recursion through `$ref`
/// cycles is cut off.
pub fn sample(spec: &Spec, file: &str, schema: &Value) -> Value {
    let mut stack = Vec::new();
    gen_value(spec, file, schema, 0, &mut stack)
}

fn gen_value(
    spec: &Spec,
    file: &str,
    schema: &Value,
    depth: usize,
    stack: &mut Vec<(String, String)>,
) -> Value {
    let Some(o) = schema.as_object() else {
        return Value::Null;
    };
    if depth > MAX_DEPTH {
        return Value::Null;
    }
    if let Some(Value::String(r)) = o.get("$ref") {
        return match spec.resolve_deep(file, r) {
            Ok(res) => {
                let node = (res.file.clone(), res.pointer.clone());
                if stack.contains(&node) {
                    return Value::Null;
                }
                stack.push(node);
                let v = gen_value(spec, &res.file, res.value, depth + 1, stack);
                stack.pop();
                v
            }
            Err(_) => Value::Null,
        };
    }
    if let Some(e) = o.get("example") {
        return e.clone();
    }
    if let Some(Value::Array(e)) = o.get("examples")
        && let Some(first) = e.first()
    {
        return first.clone();
    }
    if let Some(d) = o.get("default") {
        return d.clone();
    }
    if let Some(c) = o.get("const") {
        return c.clone();
    }
    if let Some(Value::Array(e)) = o.get("enum")
        && let Some(first) = e.first()
    {
        return first.clone();
    }
    if let Some(Value::Array(all)) = o.get("allOf") {
        let mut merged = Map::new();
        let mut last = Value::Null;
        for s in all {
            match gen_value(spec, file, s, depth + 1, stack) {
                Value::Object(m) => merged.extend(m),
                other => last = other,
            }
        }
        if !merged.is_empty() || last.is_null() {
            return Value::Object(merged);
        }
        return last;
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(Value::Array(a)) = o.get(key)
            && let Some(first) = a.first()
        {
            return gen_value(spec, file, first, depth + 1, stack);
        }
    }
    let ty = match o.get("type") {
        Some(Value::String(t)) => Some(t.as_str()),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).find(|t| *t != "null"),
        _ => None,
    }
    .or_else(|| {
        if o.contains_key("properties") {
            Some("object")
        } else if o.contains_key("items") {
            Some("array")
        } else {
            None
        }
    });
    match ty {
        Some("string") => json!(match o.get("format").and_then(Value::as_str) {
            Some("date-time") => "2024-01-01T00:00:00Z",
            Some("date") => "2024-01-01",
            Some("uuid") => "3fa85f64-5717-4562-b3fc-2c963f66afa6",
            Some("email") => "user@example.com",
            Some("uri" | "url") => "https://example.com",
            Some("byte") => "c3RyaW5n",
            Some("password") => "********",
            _ => "string",
        }),
        Some("integer") => json!(o.get("minimum").and_then(Value::as_i64).unwrap_or(0)),
        Some("number") => json!(o.get("minimum").and_then(Value::as_f64).unwrap_or(0.0)),
        Some("boolean") => json!(true),
        Some("array") => match o.get("items") {
            Some(items) => json!([gen_value(spec, file, items, depth + 1, stack)]),
            None => json!([]),
        },
        Some("object") => {
            let mut m = Map::new();
            if let Some(Value::Object(props)) = o.get("properties") {
                for (k, v) in props {
                    if v.get("readOnly") == Some(&Value::Bool(true)) {
                        continue;
                    }
                    m.insert(k.clone(), gen_value(spec, file, v, depth + 1, stack));
                }
            }
            if m.is_empty()
                && let Some(ap @ Value::Object(_)) = o.get("additionalProperties")
            {
                m.insert("key".into(), gen_value(spec, file, ap, depth + 1, stack));
            }
            Value::Object(m)
        }
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_follow_refs_and_cut_cycles() {
        let spec = Spec::from_text(
            r##"{"openapi":"3.0.0","components":{"schemas":{
              "Node":{"type":"object","properties":{"name":{"type":"string"},"next":{"$ref":"#/components/schemas/Node"},
                "kind":{"type":"string","enum":["a","b"]},"n":{"type":"integer","example":7}}}}}}"##,
            None,
        )
        .unwrap();
        let v = sample(&spec, "", &json!({"$ref": "#/components/schemas/Node"}));
        assert_eq!(v["name"], "string");
        assert_eq!(v["kind"], "a");
        assert_eq!(v["n"], 7);
        assert!(v["next"].is_null());
    }
}
