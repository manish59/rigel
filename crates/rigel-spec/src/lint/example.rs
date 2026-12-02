//! `example-schema-mismatch`: examples must validate against their schema.

use serde_json::Value;

use super::Ctx;
use crate::source::escape;
use crate::validate::validate;

pub(crate) fn run(cx: &mut Ctx) {
    let spec = cx.spec;
    for op in spec.operations() {
        for (list_owner, list) in [
            (&op.path_pointer, op.path_item.get("parameters")),
            (&op.pointer, op.op.get("parameters")),
        ] {
            if let Some(arr) = list.and_then(Value::as_array) {
                for (i, p) in arr.iter().enumerate() {
                    if p.get("$ref").is_none() {
                        holder(cx, &op.file, &format!("{list_owner}/parameters/{i}"), p);
                    }
                }
            }
        }
        if let Some(rb) = op.op.get("requestBody")
            && let Ok((f, rb)) = spec.deref(&op.file, rb)
            && let Some(c) = rb.get("content")
        {
            let ptr = if op.op["requestBody"].get("$ref").is_some() {
                None
            } else {
                Some(format!("{}/requestBody/content", op.pointer))
            };
            if let Some(ptr) = ptr {
                media_map(cx, &f, &ptr, c);
            }
        }
        if let Some(Value::Object(resps)) = op.op.get("responses") {
            for (code, r) in resps {
                if r.get("$ref").is_some() {
                    continue;
                }
                let rptr = format!("{}/responses/{}", op.pointer, escape(code));
                response(cx, &op.file, &rptr, r);
            }
        }
    }
    for c in spec.components() {
        let f = "";
        match c.section {
            "schemas" => schema_walk(cx, f, &c.pointer, c.value, 0),
            "parameters" | "headers" if c.value.get("$ref").is_none() => {
                holder(cx, f, &c.pointer, c.value);
            }
            "requestBodies" => {
                if let Some(cc) = c.value.get("content") {
                    media_map(cx, f, &format!("{}/content", c.pointer), cc);
                }
            }
            "responses" if c.value.get("$ref").is_none() => response(cx, f, &c.pointer, c.value),
            _ => {}
        }
    }
}

fn response(cx: &mut Ctx, file: &str, ptr: &str, r: &Value) {
    if let Some(c) = r.get("content") {
        media_map(cx, file, &format!("{ptr}/content"), c);
    }
    // Swagger 2.0: `schema` plus `examples` keyed by media type
    if let (Some(schema), Some(Value::Object(ex))) = (r.get("schema"), r.get("examples")) {
        for (mime, v) in ex {
            check(
                cx,
                file,
                schema,
                v,
                &format!("{ptr}/examples/{}", escape(mime)),
            );
        }
    }
    if let Some(Value::Object(h)) = r.get("headers") {
        for (name, hv) in h {
            if hv.get("$ref").is_none() {
                holder(cx, file, &format!("{ptr}/headers/{}", escape(name)), hv);
            }
        }
    }
}

fn media_map(cx: &mut Ctx, file: &str, ptr: &str, content: &Value) {
    if let Value::Object(m) = content {
        for (mime, media) in m {
            holder(cx, file, &format!("{ptr}/{}", escape(mime)), media);
        }
    }
}

/// An object with `schema` and `example`/`examples`: media type, parameter or header.
fn holder(cx: &mut Ctx, file: &str, ptr: &str, v: &Value) {
    let spec = cx.spec;
    let Some(schema) = v.get("schema").filter(|s| s.is_object()) else {
        return;
    };
    if let Some(ex) = v.get("example") {
        check(cx, file, schema, ex, &format!("{ptr}/example"));
    }
    if let Some(Value::Object(exs)) = v.get("examples") {
        for (name, e) in exs {
            let Ok((_, ev)) = spec.deref(file, e) else {
                continue;
            };
            if e.get("$ref").is_some() {
                continue;
            }
            if let Some(val) = ev.get("value") {
                check(
                    cx,
                    file,
                    schema,
                    val,
                    &format!("{ptr}/examples/{}/value", escape(name)),
                );
            }
        }
    }
    if schema.get("$ref").is_none() {
        schema_walk(cx, file, &format!("{ptr}/schema"), schema, 0);
    }
}

fn check(cx: &mut Ctx, file: &str, schema: &Value, instance: &Value, ptr: &str) {
    if let Err(msg) = validate(cx.spec, file, schema, instance) {
        cx.report(
            "example-schema-mismatch",
            file,
            ptr,
            format!("example does not match its schema: {msg}"),
        );
    }
}

fn schema_walk(cx: &mut Ctx, file: &str, ptr: &str, schema: &Value, depth: usize) {
    let Some(o) = schema.as_object() else { return };
    if depth > 24 || o.contains_key("$ref") {
        return;
    }
    if let Some(ex) = o.get("example") {
        check(cx, file, schema, ex, &format!("{ptr}/example"));
    }
    if let Some(Value::Array(exs)) = o.get("examples") {
        for (i, ex) in exs.iter().enumerate() {
            check(cx, file, schema, ex, &format!("{ptr}/examples/{i}"));
        }
    }
    if let Some(Value::Object(props)) = o.get("properties") {
        for (k, v) in props {
            schema_walk(
                cx,
                file,
                &format!("{ptr}/properties/{}", escape(k)),
                v,
                depth + 1,
            );
        }
    }
    for key in ["items", "additionalProperties", "not"] {
        if let Some(v) = o.get(key) {
            schema_walk(cx, file, &format!("{ptr}/{key}"), v, depth + 1);
        }
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        if let Some(Value::Array(a)) = o.get(key) {
            for (i, v) in a.iter().enumerate() {
                schema_walk(cx, file, &format!("{ptr}/{key}/{i}"), v, depth + 1);
            }
        }
    }
}
