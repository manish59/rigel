//! A small JSON Schema checker for OpenAPI schemas (3.0 and 3.1 flavours),
//! used to validate examples. It covers `type`, `enum`, `const`, `nullable`,
//! `required`, `properties`, `additionalProperties`, `items`, numeric and
//! length bounds, `pattern`, and `allOf`/`anyOf`/`oneOf`/`not`. `$ref`s are
//! followed through the [`Spec`]; unresolvable ones are skipped (they are
//! reported elsewhere).

use regex::RegexBuilder;
use serde_json::Value;

use crate::model::Spec;

const MAX_DEPTH: usize = 48;

/// Check `instance` against `schema` (found in file `file`). On failure the
/// message starts with the location inside the instance, e.g. `/name: expected string`.
pub fn validate(spec: &Spec, file: &str, schema: &Value, instance: &Value) -> Result<(), String> {
    check(spec, file, schema, instance, 0).map_err(|(path, msg)| {
        if path.is_empty() {
            msg
        } else {
            format!("{path}: {msg}")
        }
    })
}

type Fail = (String, String);

fn fail(msg: impl Into<String>) -> Fail {
    (String::new(), msg.into())
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn type_matches(t: &str, v: &Value) -> bool {
    match t {
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        "number" => v.is_number(),
        "integer" => match v {
            Value::Number(n) => {
                n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.fract() == 0.0)
            }
            _ => false,
        },
        _ => true,
    }
}

fn check(spec: &Spec, file: &str, schema: &Value, inst: &Value, depth: usize) -> Result<(), Fail> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    let obj = match schema {
        Value::Bool(true) => return Ok(()),
        Value::Bool(false) => return Err(fail("no value is allowed here")),
        Value::Object(o) => o,
        _ => return Ok(()),
    };
    if let Some(Value::String(r)) = obj.get("$ref") {
        return match spec.resolve_deep(file, r) {
            Ok(res) => check(spec, &res.file, res.value, inst, depth + 1),
            Err(_) => Ok(()),
        };
    }
    if inst.is_null() && obj.get("nullable") == Some(&Value::Bool(true)) {
        return Ok(());
    }
    if let Some(Value::Array(all)) = obj.get("allOf") {
        for s in all {
            check(spec, file, s, inst, depth + 1)?;
        }
    }
    if let Some(Value::Array(any)) = obj.get("anyOf")
        && !any.is_empty()
        && !any
            .iter()
            .any(|s| check(spec, file, s, inst, depth + 1).is_ok())
    {
        return Err(fail("does not match any of the `anyOf` schemas"));
    }
    if let Some(Value::Array(one)) = obj.get("oneOf")
        && !one.is_empty()
    {
        let n = one
            .iter()
            .filter(|s| check(spec, file, s, inst, depth + 1).is_ok())
            .count();
        if n != 1 {
            return Err(fail(format!(
                "matches {n} of the `oneOf` schemas, expected exactly 1"
            )));
        }
    }
    if let Some(not) = obj.get("not")
        && check(spec, file, not, inst, depth + 1).is_ok()
    {
        return Err(fail("matches a schema in `not`"));
    }

    match obj.get("type") {
        Some(Value::String(t)) => {
            if !type_matches(t, inst) {
                return Err(fail(format!("expected {t}, found {}", kind(inst))));
            }
        }
        Some(Value::Array(ts)) => {
            let names: Vec<&str> = ts.iter().filter_map(Value::as_str).collect();
            if !names.is_empty() && !names.iter().any(|t| type_matches(t, inst)) {
                return Err(fail(format!(
                    "expected {}, found {}",
                    names.join(" or "),
                    kind(inst)
                )));
            }
        }
        _ => {}
    }
    if let Some(Value::Array(e)) = obj.get("enum")
        && !e.iter().any(|x| x == inst)
    {
        return Err(fail(format!(
            "{} is not one of the allowed `enum` values",
            short(inst)
        )));
    }
    if let Some(c) = obj.get("const")
        && c != inst
    {
        return Err(fail(format!("must equal {}", short(c))));
    }

    match inst {
        Value::String(s) => {
            let len = s.chars().count() as u64;
            if let Some(m) = obj.get("minLength").and_then(Value::as_u64)
                && len < m
            {
                return Err(fail(format!("shorter than minLength {m}")));
            }
            if let Some(m) = obj.get("maxLength").and_then(Value::as_u64)
                && len > m
            {
                return Err(fail(format!("longer than maxLength {m}")));
            }
            if let Some(p) = obj.get("pattern").and_then(Value::as_str)
                && let Ok(re) = RegexBuilder::new(p).size_limit(1 << 20).build()
                && !re.is_match(s)
            {
                return Err(fail(format!("does not match pattern {p:?}")));
            }
        }
        Value::Number(n) => {
            if let Some(x) = n.as_f64() {
                number_bounds(obj, x)?;
            }
        }
        Value::Array(a) => {
            if let Some(m) = obj.get("minItems").and_then(Value::as_u64)
                && (a.len() as u64) < m
            {
                return Err(fail(format!("fewer than minItems {m}")));
            }
            if let Some(m) = obj.get("maxItems").and_then(Value::as_u64)
                && (a.len() as u64) > m
            {
                return Err(fail(format!("more than maxItems {m}")));
            }
            if let Some(items) = obj.get("items") {
                for (i, v) in a.iter().enumerate() {
                    check(spec, file, items, v, depth + 1)
                        .map_err(|(p, m)| (format!("/{i}{p}"), m))?;
                }
            }
        }
        Value::Object(m) => {
            if let Some(Value::Array(req)) = obj.get("required") {
                for r in req.iter().filter_map(Value::as_str) {
                    if !m.contains_key(r) {
                        return Err(fail(format!("missing required property {r:?}")));
                    }
                }
            }
            let props = obj.get("properties").and_then(Value::as_object);
            for (k, v) in m {
                if let Some(ps) = props.and_then(|p| p.get(k)) {
                    check(spec, file, ps, v, depth + 1)
                        .map_err(|(p, msg)| (format!("/{k}{p}"), msg))?;
                } else {
                    match obj.get("additionalProperties") {
                        Some(Value::Bool(false)) => {
                            return Err(fail(format!("unexpected property {k:?}")));
                        }
                        Some(s @ Value::Object(_)) => {
                            check(spec, file, s, v, depth + 1)
                                .map_err(|(p, msg)| (format!("/{k}{p}"), msg))?;
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn number_bounds(obj: &serde_json::Map<String, Value>, x: f64) -> Result<(), Fail> {
    let num = |k: &str| obj.get(k).and_then(Value::as_f64);
    let flag = |k: &str| obj.get(k) == Some(&Value::Bool(true));
    if let Some(m) = num("minimum")
        && (x < m || (flag("exclusiveMinimum") && x <= m))
    {
        return Err(fail(format!("{x} is below the minimum {m}")));
    }
    if let Some(m) = num("maximum")
        && (x > m || (flag("exclusiveMaximum") && x >= m))
    {
        return Err(fail(format!("{x} is above the maximum {m}")));
    }
    if let Some(m) = num("exclusiveMinimum")
        && x <= m
    {
        return Err(fail(format!("{x} must be greater than {m}")));
    }
    if let Some(m) = num("exclusiveMaximum")
        && x >= m
    {
        return Err(fail(format!("{x} must be less than {m}")));
    }
    Ok(())
}

fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 40 {
        format!("{}...", s.chars().take(40).collect::<String>())
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec::from_text(r#"{"openapi":"3.0.0"}"#, None).unwrap()
    }

    #[test]
    fn checks_types_required_and_nesting() {
        let s = spec();
        let schema: Value = serde_json::from_str(
            r#"{"type":"object","required":["id"],"properties":{"id":{"type":"integer","minimum":1},
                "tags":{"type":"array","items":{"type":"string"}}},"additionalProperties":false}"#,
        )
        .unwrap();
        let ok: Value = serde_json::from_str(r#"{"id":3,"tags":["a"]}"#).unwrap();
        assert!(validate(&s, "", &schema, &ok).is_ok());
        let bad: Value = serde_json::from_str(r#"{"id":3,"tags":["a",2]}"#).unwrap();
        assert_eq!(
            validate(&s, "", &schema, &bad).unwrap_err(),
            "/tags/1: expected string, found integer"
        );
        let missing: Value = serde_json::from_str(r#"{"tags":[]}"#).unwrap();
        assert!(
            validate(&s, "", &schema, &missing)
                .unwrap_err()
                .contains("id")
        );
        let extra: Value = serde_json::from_str(r#"{"id":1,"x":1}"#).unwrap();
        assert!(validate(&s, "", &schema, &extra).is_err());
    }

    #[test]
    fn one_of_nullable_and_enum() {
        let s = spec();
        let one: Value =
            serde_json::from_str(r#"{"oneOf":[{"type":"string"},{"type":"integer"}]}"#).unwrap();
        assert!(validate(&s, "", &one, &Value::from(1)).is_ok());
        assert!(validate(&s, "", &one, &Value::Bool(true)).is_err());
        let nullable: Value = serde_json::from_str(r#"{"type":"string","nullable":true}"#).unwrap();
        assert!(validate(&s, "", &nullable, &Value::Null).is_ok());
        let en: Value = serde_json::from_str(r#"{"enum":["a","b"]}"#).unwrap();
        assert!(validate(&s, "", &en, &Value::from("c")).is_err());
    }
}
