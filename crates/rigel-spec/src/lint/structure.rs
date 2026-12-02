//! Structural validation: required fields, types, `$ref`s, duplicate ids,
//! path template parameters and response codes.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use super::Ctx;
use crate::model::{Dialect, METHODS, OperationRef, RefError, collect_refs, get_pointer};
use crate::source::escape;

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Names of `{param}` placeholders in a path template.
pub(crate) fn template_params(path: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = path;
    while let Some(i) = rest.find('{') {
        let after = &rest[i + 1..];
        match after.find('}') {
            Some(j) => {
                out.push(&after[..j]);
                rest = &after[j + 1..];
            }
            None => break,
        }
    }
    out
}

fn normalized_template(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut depth = false;
    for c in path.chars() {
        match c {
            '{' => {
                depth = true;
                out.push_str("{}");
            }
            '}' => depth = false,
            _ if depth => {}
            _ => out.push(c),
        }
    }
    out
}

pub(crate) fn run(cx: &mut Ctx) {
    let spec = cx.spec;
    let root = &spec.main.value;
    let Some(rootm) = root.as_object() else {
        cx.report(
            "invalid-type",
            "",
            "",
            format!("the document root must be a mapping, found {}", kind(root)),
        );
        return;
    };

    version(cx, rootm);
    info(cx, rootm);
    top_level_types(cx, rootm);
    paths(cx, rootm);
    operations(cx);
    components(cx);
    security(cx);
    refs(cx);
}

fn version(cx: &mut Ctx, root: &Map<String, Value>) {
    let spec = cx.spec;
    match (root.get("openapi"), root.get("swagger")) {
        (None, None) => cx.report(
            "spec-version",
            "",
            "",
            "missing `openapi` (3.x) or `swagger` (\"2.0\") field",
        ),
        (Some(v), _) => match v {
            Value::String(s) if s.starts_with("3.") => {}
            Value::String(s) => cx.report(
                "spec-version",
                "",
                "/openapi",
                format!("unsupported OpenAPI version {s:?} (3.0.x and 3.1.x are supported)"),
            ),
            other => cx.report(
                "spec-version",
                "",
                "/openapi",
                format!(
                    "`openapi` must be a string like \"3.0.3\", found {}",
                    kind(other)
                ),
            ),
        },
        (None, Some(v)) => {
            if v.as_str() != Some("2.0") {
                cx.report(
                    "spec-version",
                    "",
                    "/swagger",
                    "`swagger` must be the string \"2.0\"",
                );
            }
        }
    }
    let _ = spec;
}

fn info(cx: &mut Ctx, root: &Map<String, Value>) {
    match root.get("info") {
        None => cx.report("required-field", "", "", "missing required field `info`"),
        Some(Value::Object(info)) => {
            for f in ["title", "version"] {
                match info.get(f) {
                    None => cx.report(
                        "required-field",
                        "",
                        "/info",
                        format!("`info` is missing required field `{f}`"),
                    ),
                    Some(Value::String(_)) => {}
                    Some(other) => cx.report(
                        "invalid-type",
                        "",
                        &format!("/info/{f}"),
                        format!(
                            "`info.{f}` must be a string, found {} (quote it in YAML)",
                            kind(other)
                        ),
                    ),
                }
            }
        }
        Some(other) => cx.report(
            "invalid-type",
            "",
            "/info",
            format!("`info` must be an object, found {}", kind(other)),
        ),
    }
}

fn top_level_types(cx: &mut Ctx, root: &Map<String, Value>) {
    for (key, want_array) in [("servers", true), ("tags", true), ("security", true)] {
        if let Some(v) = root.get(key)
            && want_array
            && !v.is_array()
        {
            cx.report(
                "invalid-type",
                "",
                &format!("/{key}"),
                format!("`{key}` must be an array, found {}", kind(v)),
            );
        }
    }
    if let Some(v) = root.get("components")
        && !v.is_object()
    {
        cx.report(
            "invalid-type",
            "",
            "/components",
            format!("`components` must be an object, found {}", kind(v)),
        );
    }
    // servers
    if cx.spec.dialect.is_oas3()
        && let Some(Value::Array(servers)) = root.get("servers")
    {
        for (i, s) in servers.iter().enumerate() {
            match s.as_object() {
                Some(o) if o.get("url").is_some_and(Value::is_string) => {}
                Some(_) => cx.report(
                    "required-field",
                    "",
                    &format!("/servers/{i}"),
                    "server is missing required string field `url`",
                ),
                None => cx.report(
                    "invalid-type",
                    "",
                    &format!("/servers/{i}"),
                    format!("server must be an object, found {}", kind(s)),
                ),
            }
        }
    }
    // tags
    if let Some(Value::Array(tags)) = root.get("tags") {
        let mut seen = HashSet::new();
        for (i, t) in tags.iter().enumerate() {
            match t.get("name").and_then(Value::as_str) {
                Some(n) => {
                    if !seen.insert(n) {
                        cx.report(
                            "duplicate-tag",
                            "",
                            &format!("/tags/{i}"),
                            format!("tag {n:?} is defined more than once"),
                        );
                    }
                }
                None => cx.report(
                    "required-field",
                    "",
                    &format!("/tags/{i}"),
                    "tag is missing required string field `name`",
                ),
            }
        }
    }
}

fn paths(cx: &mut Ctx, root: &Map<String, Value>) {
    let dialect = cx.spec.dialect;
    let paths = match root.get("paths") {
        None => {
            let ok31 = dialect == Dialect::Oas31
                && (root.contains_key("components") || root.contains_key("webhooks"));
            if !ok31 {
                cx.report("required-field", "", "", "missing required field `paths`");
            }
            return;
        }
        Some(Value::Object(p)) => p,
        Some(other) => {
            cx.report(
                "invalid-type",
                "",
                "/paths",
                format!("`paths` must be an object, found {}", kind(other)),
            );
            return;
        }
    };
    let mut templates: HashMap<String, &str> = HashMap::new();
    for (path, item) in paths {
        if path.starts_with("x-") {
            continue;
        }
        let ptr = format!("/paths/{}", escape(path));
        if !path.starts_with('/') {
            cx.report(
                "path-format",
                "",
                &ptr,
                format!("path {path:?} must start with `/`"),
            );
        }
        if let Some(prev) = templates.insert(normalized_template(path), path) {
            cx.report(
                "duplicate-path",
                "",
                &ptr,
                format!("path {path:?} is equivalent to {prev:?} (only parameter names differ)"),
            );
        }
        let Some(obj) = item.as_object() else {
            cx.report(
                "invalid-type",
                "",
                &ptr,
                format!("path item must be an object, found {}", kind(item)),
            );
            continue;
        };
        for k in obj.keys() {
            let known = METHODS.contains(&k.as_str())
                || matches!(
                    k.as_str(),
                    "$ref" | "summary" | "description" | "servers" | "parameters"
                )
                || k.starts_with("x-");
            if !known {
                cx.report(
                    "unknown-path-item-key",
                    "",
                    &format!("{ptr}/{}", escape(k)),
                    format!("unknown key {k:?} in path item (methods are lower-case)"),
                );
            }
        }
        if let Some(params) = obj.get("parameters") {
            parameter_list(cx, "", &format!("{ptr}/parameters"), params, path);
        }
    }
}

/// Checks every parameter of a `parameters` array (type, name, in, required).
fn parameter_list(cx: &mut Ctx, file: &str, ptr: &str, list: &Value, _path: &str) {
    let spec = cx.spec;
    let Some(arr) = list.as_array() else {
        cx.report(
            "invalid-type",
            file,
            ptr,
            format!("`parameters` must be an array, found {}", kind(list)),
        );
        return;
    };
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for (i, p) in arr.iter().enumerate() {
        let pptr = format!("{ptr}/{i}");
        if !p.is_object() {
            cx.report(
                "invalid-type",
                file,
                &pptr,
                format!("parameter must be an object, found {}", kind(p)),
            );
            continue;
        }
        let (pfile, pv, ppointer) = match p.get("$ref").and_then(Value::as_str) {
            Some(r) => match spec.resolve_deep(file, r) {
                Ok(res) => (res.file, res.value, res.pointer),
                Err(_) => continue, // reported by the ref pass
            },
            None => (file.to_owned(), p, pptr.clone()),
        };
        let Some(po) = pv.as_object() else { continue };
        let name = po.get("name").and_then(Value::as_str);
        let loc = po.get("in").and_then(Value::as_str);
        if name.is_none() {
            cx.report(
                "required-field",
                &pfile,
                &ppointer,
                "parameter is missing required string field `name`",
            );
        }
        match loc {
            None => cx.report(
                "required-field",
                &pfile,
                &ppointer,
                "parameter is missing required string field `in`",
            ),
            Some(l) => {
                let valid: &[&str] = if spec.dialect.is_oas3() {
                    &["query", "header", "path", "cookie"]
                } else {
                    &["query", "header", "path", "formData", "body"]
                };
                if !valid.contains(&l) {
                    cx.report(
                        "invalid-parameter-location",
                        &pfile,
                        &format!("{ppointer}/in"),
                        format!("`in` is {l:?}; expected one of {}", valid.join(", ")),
                    );
                }
                if l == "path" && po.get("required") != Some(&Value::Bool(true)) {
                    cx.report(
                        "path-param-required",
                        &pfile,
                        &ppointer,
                        format!(
                            "path parameter {:?} must have `required: true`",
                            name.unwrap_or("?")
                        ),
                    );
                }
                if spec.dialect.is_oas3()
                    && !po.contains_key("schema")
                    && !po.contains_key("content")
                {
                    cx.report(
                        "required-field",
                        &pfile,
                        &ppointer,
                        "parameter must define `schema` or `content`",
                    );
                }
            }
        }
        if let (Some(n), Some(l)) = (name, loc)
            && !seen.insert((n.to_owned(), l.to_owned()))
        {
            cx.report(
                "duplicate-parameter",
                file,
                &pptr,
                format!("parameter {n:?} in {l:?} is declared more than once"),
            );
        }
    }
}

fn valid_response_code(code: &str, dialect: Dialect) -> bool {
    if code == "default" {
        return true;
    }
    let b = code.as_bytes();
    if b.len() != 3 || !(b'1'..=b'5').contains(&b[0]) {
        return false;
    }
    if b[1].is_ascii_digit() && b[2].is_ascii_digit() {
        return true;
    }
    dialect.is_oas3() && &code[1..] == "XX"
}

fn operations(cx: &mut Ctx) {
    let spec = cx.spec;
    let mut ids: HashMap<&str, String> = HashMap::new();
    for op in spec.operations() {
        // operationId
        if let Some(v) = op.op.get("operationId") {
            match v.as_str() {
                Some(id) => {
                    if let Some(prev) =
                        ids.insert(id, format!("{} {}", op.method.to_uppercase(), op.path))
                    {
                        cx.report(
                            "duplicate-operation-id",
                            &op.file,
                            &format!("{}/operationId", op.pointer),
                            format!("operationId {id:?} is already used by {prev}"),
                        );
                    }
                }
                None => cx.report(
                    "invalid-type",
                    &op.file,
                    &format!("{}/operationId", op.pointer),
                    format!("`operationId` must be a string, found {}", kind(v)),
                ),
            }
        }
        if let Some(t) = op.op.get("tags")
            && !t.is_array()
        {
            cx.report(
                "invalid-type",
                &op.file,
                &format!("{}/tags", op.pointer),
                format!("`tags` must be an array, found {}", kind(t)),
            );
        }
        if let Some(params) = op.op.get("parameters") {
            parameter_list(
                cx,
                &op.file,
                &format!("{}/parameters", op.pointer),
                params,
                op.path,
            );
        }
        path_params(cx, &op);
        responses(cx, &op);
        request_body(cx, &op);
    }
}

fn path_params(cx: &mut Ctx, op: &OperationRef) {
    let spec = cx.spec;
    let template: Vec<&str> = template_params(op.path);
    let declared: Vec<&Value> = spec.parameters_of(op);
    let declared_path: HashSet<&str> = declared
        .iter()
        .filter(|p| p.get("in").and_then(Value::as_str) == Some("path"))
        .filter_map(|p| p.get("name").and_then(Value::as_str))
        .collect();
    for t in &template {
        if !declared_path.contains(t) {
            cx.report(
                "path-param-undeclared",
                &op.file,
                &op.pointer,
                format!(
                    "path {:?} uses `{{{t}}}` but the operation declares no path parameter named {t:?}",
                    op.path
                ),
            );
        }
    }
    // Declared but not in the template: report on the operation's own parameters.
    if let Some(arr) = op.op.get("parameters").and_then(Value::as_array) {
        for (i, p) in arr.iter().enumerate() {
            let Ok((pfile, pv)) = spec.deref(&op.file, p) else {
                continue;
            };
            if pv.get("in").and_then(Value::as_str) == Some("path")
                && let Some(n) = pv.get("name").and_then(Value::as_str)
                && !template.contains(&n)
            {
                cx.report(
                    "path-param-not-in-template",
                    if p.get("$ref").is_some() {
                        &op.file
                    } else {
                        &pfile
                    },
                    &format!("{}/parameters/{i}", op.pointer),
                    format!("path parameter {n:?} does not appear in {:?}", op.path),
                );
            }
        }
    }
}

fn responses(cx: &mut Ctx, op: &OperationRef) {
    let spec = cx.spec;
    let rptr = format!("{}/responses", op.pointer);
    let Some(resp) = op.op.get("responses") else {
        cx.report(
            "required-field",
            &op.file,
            &op.pointer,
            "operation is missing required field `responses`",
        );
        return;
    };
    let Some(map) = resp.as_object() else {
        cx.report(
            "invalid-type",
            &op.file,
            &rptr,
            format!("`responses` must be an object, found {}", kind(resp)),
        );
        return;
    };
    if map.is_empty() {
        cx.report(
            "required-field",
            &op.file,
            &rptr,
            "`responses` must contain at least one response",
        );
    }
    for (code, r) in map {
        if code.starts_with("x-") {
            continue;
        }
        let cptr = format!("{rptr}/{}", escape(code));
        if !valid_response_code(code, spec.dialect) {
            cx.report(
                "invalid-response-code",
                &op.file,
                &cptr,
                format!("{code:?} is not a valid response code (use 100-599, 1XX-5XX or default)"),
            );
        }
        let Some(ro) = r.as_object() else {
            cx.report(
                "invalid-type",
                &op.file,
                &cptr,
                format!("response must be an object, found {}", kind(r)),
            );
            continue;
        };
        if ro.contains_key("$ref") {
            continue;
        }
        if !ro.contains_key("description") {
            cx.report(
                "required-field",
                &op.file,
                &cptr,
                format!("response {code:?} is missing required field `description`"),
            );
        }
        if let Some(c) = ro.get("content")
            && !c.is_object()
        {
            cx.report(
                "invalid-type",
                &op.file,
                &format!("{cptr}/content"),
                format!("`content` must be an object, found {}", kind(c)),
            );
        }
    }
}

fn request_body(cx: &mut Ctx, op: &OperationRef) {
    if !cx.spec.dialect.is_oas3() {
        return;
    }
    let Some(rb) = op.op.get("requestBody") else {
        return;
    };
    let ptr = format!("{}/requestBody", op.pointer);
    let Some(o) = rb.as_object() else {
        cx.report(
            "invalid-type",
            &op.file,
            &ptr,
            format!("`requestBody` must be an object, found {}", kind(rb)),
        );
        return;
    };
    if o.contains_key("$ref") {
        return;
    }
    match o.get("content") {
        None => cx.report(
            "required-field",
            &op.file,
            &ptr,
            "`requestBody` is missing required field `content`",
        ),
        Some(c) if !c.is_object() => cx.report(
            "invalid-type",
            &op.file,
            &format!("{ptr}/content"),
            format!("`content` must be an object, found {}", kind(c)),
        ),
        _ => {}
    }
}

fn components(cx: &mut Ctx) {
    if !cx.spec.dialect.is_oas3() {
        return;
    }
    let spec = cx.spec;
    for comp in spec.components() {
        let ok = !comp.name.is_empty()
            && comp
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        if !ok {
            cx.report(
                "component-name",
                "",
                &comp.pointer,
                format!(
                    "component name {:?} must match ^[a-zA-Z0-9._-]+$",
                    comp.name
                ),
            );
        }
    }
}

/// Security requirement names must refer to declared schemes.
fn security(cx: &mut Ctx) {
    let spec = cx.spec;
    let root = &spec.main.value;
    let schemes_ptr = if spec.dialect.is_oas3() {
        "/components/securitySchemes"
    } else {
        "/securityDefinitions"
    };
    let defined: HashSet<&str> = get_pointer(root, schemes_ptr)
        .and_then(Value::as_object)
        .map(|m| m.keys().map(String::as_str).collect())
        .unwrap_or_default();

    let check = |cx: &mut Ctx, ptr: String, req: &Value, global: bool| {
        let Some(arr) = req.as_array() else { return };
        for (i, r) in arr.iter().enumerate() {
            let Some(o) = r.as_object() else { continue };
            for name in o.keys() {
                if !defined.contains(name.as_str()) {
                    let msg = if global && defined.is_empty() {
                        format!(
                            "global `security` uses {name:?} but no security schemes are declared"
                        )
                    } else {
                        format!("security requirement {name:?} is not a declared security scheme")
                    };
                    cx.report(
                        "security-scheme-undefined",
                        "",
                        &format!("{ptr}/{i}/{}", escape(name)),
                        msg,
                    );
                }
            }
        }
    };
    if let Some(s) = root.get("security") {
        check(cx, "/security".into(), s, true);
    }
    for op in spec.operations() {
        if op.file.is_empty()
            && let Some(s) = op.op.get("security")
        {
            check(cx, format!("{}/security", op.pointer), s, false);
        }
    }
}

/// Every `$ref`: type, resolvability, alias cycles, recursion notes.
fn refs(cx: &mut Ctx) {
    let spec = cx.spec;
    let mut files: Vec<String> = vec![String::new()];
    files.extend(spec.external_files().map(str::to_owned));
    for file in files {
        let Some(doc) = spec.doc(&file) else { continue };
        for site in collect_refs(&doc.value) {
            let ptr = format!("{}/$ref", site.pointer);
            let Some(target) = site.target else {
                cx.report("invalid-type", &file, &ptr, "`$ref` must be a string");
                continue;
            };
            if let Err(e) = spec.resolve_deep(&file, &target) {
                let rule = match e {
                    RefError::AliasCycle(_) => "ref-alias-cycle",
                    _ => "unresolved-ref",
                };
                let msg = match &e {
                    RefError::Missing(_) => format!("unknown $ref {target:?}"),
                    other => other.to_string(),
                };
                cx.report(rule, &file, &ptr, msg);
            }
        }
    }
    for c in spec.ref_cycles() {
        if c.alias {
            continue; // reported above through resolve_deep
        }
        let names: Vec<String> = c.nodes.iter().map(|(f, p)| format!("{f}#{p}")).collect();
        cx.report(
            "circular-ref",
            &c.file,
            &format!("{}/$ref", c.pointer),
            format!("recursive reference: {}", names.join(" -> ")),
        );
    }
}
