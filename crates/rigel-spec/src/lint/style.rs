//! Governance rules inspired by Spectral's OAS ruleset.

use std::collections::HashSet;

use serde_json::Value;

use super::Ctx;
use crate::model::{collect_refs, split_ref};
use crate::source::{escape, unescape};

fn non_empty(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

pub(crate) fn run(cx: &mut Ctx) {
    info(cx);
    servers(cx);
    operations(cx);
    parameters(cx);
    if cx.enabled("unused-component") {
        unused(cx);
    }
}

fn info(cx: &mut Ctx) {
    let Some(info) = cx.spec.info() else { return };
    if !non_empty(info.get("description")) {
        cx.report(
            "info-description",
            "",
            "/info",
            "`info.description` is missing",
        );
    }
    if !info.get("contact").is_some_and(Value::is_object) {
        cx.report("info-contact", "", "/info", "`info.contact` is missing");
    }
}

fn servers(cx: &mut Ctx) {
    if cx.spec.dialect.is_oas3()
        && let Some(Value::Array(a)) = cx.spec.main.value.get("servers")
        && a.is_empty()
    {
        cx.report(
            "servers-not-empty",
            "",
            "/servers",
            "`servers` is empty; omit it or list at least one server",
        );
    }
}

fn case_ok(style: &str, s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return true;
    };
    let alnum = |c: char| c.is_ascii_alphanumeric();
    match style {
        "kebab" => s.split('-').all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        }),
        "snake" => s.split('_').all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        }),
        "camel" => first.is_ascii_lowercase() && s.chars().all(alnum),
        "pascal" => first.is_ascii_uppercase() && s.chars().all(alnum),
        _ => true,
    }
}

fn operations(cx: &mut Ctx) {
    let spec = cx.spec;
    let global_tags: HashSet<&str> = spec
        .main
        .value
        .get("tags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let path_style = cx.cfg.style("path-case").unwrap_or("kebab").to_owned();
    let id_style = cx
        .cfg
        .style("operation-id-case")
        .unwrap_or("camel")
        .to_owned();

    if cx.enabled("path-case")
        && let Some(paths) = spec.main.value.get("paths").and_then(Value::as_object)
    {
        for path in paths.keys() {
            for seg in path
                .split('/')
                .filter(|s| !s.is_empty() && !s.starts_with('{'))
            {
                if !case_ok(&path_style, seg) {
                    cx.report(
                        "path-case",
                        "",
                        &format!("/paths/{}", escape(path)),
                        format!("path segment {seg:?} is not {path_style}-case"),
                    );
                    break;
                }
            }
        }
    }

    for op in spec.operations() {
        let o = op.op;
        let at = |suffix: &str| format!("{}{suffix}", op.pointer);
        if !non_empty(o.get("summary")) {
            cx.report(
                "operation-summary",
                &op.file,
                &op.pointer,
                format!("{} {} has no summary", op.method.to_uppercase(), op.path),
            );
        }
        if !non_empty(o.get("description")) {
            cx.report(
                "operation-description",
                &op.file,
                &op.pointer,
                format!(
                    "{} {} has no description",
                    op.method.to_uppercase(),
                    op.path
                ),
            );
        }
        match o.get("operationId").and_then(Value::as_str) {
            None => cx.report(
                "operation-operationId",
                &op.file,
                &op.pointer,
                format!(
                    "{} {} has no operationId",
                    op.method.to_uppercase(),
                    op.path
                ),
            ),
            Some(id) => {
                if cx.enabled("operation-id-case") && !case_ok(&id_style, id) {
                    cx.report(
                        "operation-id-case",
                        &op.file,
                        &at("/operationId"),
                        format!("operationId {id:?} is not {id_style}-case"),
                    );
                }
            }
        }
        match o.get("tags").and_then(Value::as_array) {
            Some(t) if !t.is_empty() => {
                for (i, tag) in t.iter().enumerate() {
                    if let Some(n) = tag.as_str()
                        && !global_tags.contains(n)
                    {
                        cx.report(
                            "operation-tag-defined",
                            &op.file,
                            &at(&format!("/tags/{i}")),
                            format!("tag {n:?} is not defined in the global `tags`"),
                        );
                    }
                }
            }
            _ => cx.report(
                "operation-tags",
                &op.file,
                &op.pointer,
                format!("{} {} has no tags", op.method.to_uppercase(), op.path),
            ),
        }
        if let Some(Value::Object(resp)) = o.get("responses") {
            let ok = resp.keys().any(|k| {
                matches!(k.as_bytes().first(), Some(b'2' | b'3'))
                    && k.len() == 3
                    && !k.starts_with("x-")
            });
            if !ok && !resp.is_empty() {
                cx.report(
                    "operation-success-response",
                    &op.file,
                    &at("/responses"),
                    format!(
                        "{} {} defines no 2xx or 3xx response",
                        op.method.to_uppercase(),
                        op.path
                    ),
                );
            }
        }
    }
}

fn parameters(cx: &mut Ctx) {
    let spec = cx.spec;
    let mut lists: Vec<(String, String)> = Vec::new();
    if let Some(paths) = spec.main.value.get("paths").and_then(Value::as_object) {
        for path in paths.keys() {
            lists.push((String::new(), format!("/paths/{}/parameters", escape(path))));
        }
    }
    for op in spec.operations() {
        lists.push((op.file.clone(), format!("{}/parameters", op.pointer)));
    }
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for (file, ptr) in lists {
        let Some(arr) = spec
            .doc(&file)
            .and_then(|d| crate::model::get_pointer(&d.value, &ptr))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for (i, p) in arr.iter().enumerate() {
            if p.get("$ref").is_some() || !p.is_object() {
                continue;
            }
            if !non_empty(p.get("description")) && seen.insert((file.clone(), format!("{ptr}/{i}")))
            {
                let name = p.get("name").and_then(Value::as_str).unwrap_or("?");
                cx.report(
                    "parameter-description",
                    &file,
                    &format!("{ptr}/{i}"),
                    format!("parameter {name:?} has no description"),
                );
            }
        }
    }
    for c in spec.components() {
        if c.section == "parameters"
            && c.value.get("$ref").is_none()
            && !non_empty(c.value.get("description"))
        {
            cx.report(
                "parameter-description",
                "",
                &c.pointer,
                format!("parameter {:?} has no description", c.name),
            );
        }
    }
}

fn unused(cx: &mut Ctx) {
    let spec = cx.spec;
    let mut used: HashSet<(String, String)> = HashSet::new();
    let mut files: Vec<String> = vec![String::new()];
    files.extend(spec.external_files().map(str::to_owned));
    for file in &files {
        let Some(doc) = spec.doc(file) else { continue };
        for site in collect_refs(&doc.value) {
            if let Some(t) = site.target
                && let Ok(res) = spec.resolve(file, &t)
            {
                used.insert((res.file, res.pointer));
            }
        }
        // discriminator.mapping values name schemas or are references
        mark_mappings(spec, file, &doc.value, &mut used);
    }
    // security requirement names
    let mut scheme_names: HashSet<String> = HashSet::new();
    let mut add_reqs = |v: Option<&Value>| {
        if let Some(a) = v.and_then(Value::as_array) {
            for r in a {
                if let Some(o) = r.as_object() {
                    scheme_names.extend(o.keys().cloned());
                }
            }
        }
    };
    add_reqs(spec.main.value.get("security"));
    for op in spec.operations() {
        add_reqs(op.op.get("security"));
    }
    for c in spec.components() {
        let referenced = used.contains(&(String::new(), c.pointer.clone()))
            || (c.section == "securitySchemes" && scheme_names.contains(c.name));
        if !referenced {
            cx.report(
                "unused-component",
                "",
                &c.pointer,
                format!("{} component {:?} is never referenced", c.section, c.name),
            );
        }
    }
}

fn mark_mappings(
    spec: &crate::model::Spec,
    file: &str,
    v: &Value,
    used: &mut HashSet<(String, String)>,
) {
    match v {
        Value::Object(m) => {
            if let Some(Value::Object(map)) = m.get("mapping") {
                for val in map.values().filter_map(Value::as_str) {
                    if val.contains('#') || val.contains('/') {
                        if let Ok(r) = spec.resolve(file, val) {
                            used.insert((r.file, r.pointer));
                        }
                    } else {
                        used.insert((
                            String::new(),
                            format!("/components/schemas/{}", escape(&unescape(val))),
                        ));
                    }
                }
            }
            for c in m.values() {
                mark_mappings(spec, file, c, used);
            }
        }
        Value::Array(a) => {
            for c in a {
                mark_mappings(spec, file, c, used);
            }
        }
        _ => {}
    }
    let _ = split_ref;
}
