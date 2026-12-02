//! Static documentation site generation: one self-contained, searchable HTML
//! page (no external assets, light/dark) plus a copy of the spec.
//!
//! Everything that comes from the spec is HTML-escaped; no spec text is ever
//! placed in a URL or event-handler attribute.

mod assets;
mod snippets;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Component, Path};

use serde_json::Value;

use crate::diag::SpecError;
use crate::model::{OperationRef, Spec};
use crate::sample::sample;
use crate::source::unescape;

/// A file of the generated site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteFile {
    /// Path relative to the site root.
    pub path: String,
    /// File contents.
    pub contents: String,
}

/// Options for [`render`].
#[derive(Debug, Clone, Default)]
pub struct DocsOptions {
    /// Page title; defaults to `info.title`.
    pub title: Option<String>,
}

/// Escape text for HTML content and attribute values.
pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            '\0' => {}
            c => o.push(c),
        }
    }
    o
}

/// Load a spec file, or export a Rigel collection directory (one with
/// `rigel.toml`) to OpenAPI and load that.
pub fn load_input(path: &Path) -> Result<Spec, SpecError> {
    if path.is_dir() {
        let collection = rigel_model::fs::load_collection(path)
            .map_err(|e| SpecError::Invalid(format!("{}: {e}", path.display())))?;
        let exported = rigel_import::export::openapi(&collection);
        Spec::from_text(&exported, None).map_err(|e| SpecError::Invalid(e.message))
    } else {
        Spec::load(path)
    }
}

/// Write `files` under `out`, creating directories. Refuses paths that
/// would leave `out`.
pub fn write_site(files: &[SiteFile], out: &Path) -> Result<(), SpecError> {
    for f in files {
        let rel = Path::new(&f.path);
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(SpecError::Invalid(format!("unsafe site path {:?}", f.path)));
        }
        let dest = out.join(rel);
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).map_err(|e| SpecError::Io {
                path: dir.display().to_string(),
                source: e,
            })?;
        }
        std::fs::write(&dest, &f.contents).map_err(|e| SpecError::Io {
            path: dest.display().to_string(),
            source: e,
        })?;
    }
    Ok(())
}

/// Generate the site.
pub fn render(spec: &Spec, opts: &DocsOptions) -> Vec<SiteFile> {
    let mut ids = IdGen::default();
    let title = opts
        .title
        .clone()
        .or_else(|| spec.title().map(str::to_owned))
        .unwrap_or_else(|| "API documentation".to_owned());
    let mut body = String::new();
    let mut nav = String::new();

    overview(spec, &mut body);

    // Group operations by their first tag.
    let ops = spec.operations();
    let mut tag_order: Vec<String> = spec
        .main
        .value
        .get("tags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let tag_of = |op: &OperationRef| -> String {
        op.op
            .get("tags")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or("Operations")
            .to_owned()
    };
    for op in &ops {
        let t = tag_of(op);
        if !tag_order.contains(&t) {
            tag_order.push(t);
        }
    }
    let schema_ids: Vec<(String, String)> = spec
        .components()
        .into_iter()
        .filter(|c| c.section == "schemas")
        .map(|c| (c.pointer.clone(), ids.make("schema", c.name)))
        .collect();

    for tag in &tag_order {
        let in_tag: Vec<&OperationRef> = ops.iter().filter(|o| &tag_of(o) == tag).collect();
        if in_tag.is_empty() {
            continue;
        }
        let tag_id = ids.make("tag", tag);
        let _ = write!(nav, "<div class=\"navgroup\"><h3>{}</h3>", esc(tag));
        let _ = write!(
            body,
            "<section class=\"tag\" id=\"{tag_id}\"><h2>{}</h2>",
            esc(tag)
        );
        if let Some(desc) = tag_description(spec, tag) {
            body.push_str(&text_html(&desc));
        }
        for op in in_tag {
            let oid = ids.make(
                "op",
                op.op
                    .get("operationId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{} {}", op.method, op.path))
                    .as_str(),
            );
            let summary = op.op.get("summary").and_then(Value::as_str).unwrap_or("");
            let _ = write!(
                nav,
                "<a href=\"#{oid}\" class=\"navop\" data-search=\"{}\"><span class=\"m m-{}\">{}</span> {}</a>",
                esc(&format!("{} {} {}", op.method, op.path, summary).to_lowercase()),
                op.method,
                op.method.to_uppercase(),
                esc(if summary.is_empty() { op.path } else { summary })
            );
            operation(spec, op, &oid, &schema_ids, &mut body);
        }
        nav.push_str("</div>");
        body.push_str("</section>");
    }

    schemas(spec, &schema_ids, &mut body, &mut nav);

    let spec_json = serde_json::to_string_pretty(&spec.main.value).unwrap_or_default();
    let mut html = String::with_capacity(body.len() + 8192);
    let _ = write!(
        html,
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:\">\
<title>{t}</title><style>{css}</style></head><body>\
<header><div class=\"brand\"><strong>{t}</strong>{ver}</div>\
<input id=\"q\" type=\"search\" placeholder=\"Search operations and schemas (press /)\" aria-label=\"Search\" autocomplete=\"off\">\
<span id=\"count\" aria-live=\"polite\"></span>\
<a class=\"dl\" href=\"openapi.json\" download>openapi.json</a>\
<button id=\"theme\" type=\"button\" aria-label=\"Toggle theme\">Theme</button></header>\
<div class=\"layout\"><nav id=\"nav\">{nav}</nav><main id=\"main\">{body}<p id=\"empty\" hidden>No matches.</p></main></div>\
<script>{js}</script></body></html>\n",
        t = esc(&title),
        css = assets::CSS,
        js = assets::JS,
        ver = spec
            .info()
            .and_then(|i| i.get("version"))
            .and_then(Value::as_str)
            .map(|v| format!(" <span class=\"ver\">v{}</span>", esc(v)))
            .unwrap_or_default(),
    );
    vec![
        SiteFile {
            path: "index.html".into(),
            contents: html,
        },
        SiteFile {
            path: "openapi.json".into(),
            contents: spec_json,
        },
    ]
}

#[derive(Default)]
struct IdGen {
    used: HashSet<String>,
}

impl IdGen {
    fn make(&mut self, prefix: &str, name: &str) -> String {
        let slug: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let slug = slug.trim_matches('-');
        let base = format!("{prefix}-{}", if slug.is_empty() { "x" } else { slug });
        let mut id = base.clone();
        let mut n = 2;
        while !self.used.insert(id.clone()) {
            id = format!("{base}-{n}");
            n += 1;
        }
        id
    }
}

/// Paragraphs and `code` spans from escaped text. No other markup is produced.
fn text_html(s: &str) -> String {
    let mut out = String::new();
    for para in s.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
        let escaped = esc(para);
        let mut p = String::with_capacity(escaped.len());
        let mut open = false;
        for part in escaped.replace('\n', " ").split('`') {
            if open {
                let _ = write!(p, "<code>{part}</code>");
            } else {
                p.push_str(part);
            }
            open = !open;
        }
        // An unmatched backtick leaves its tail as plain text: re-emit as is.
        if !open && escaped.matches('`').count() % 2 == 1 {
            p = esc(para).replace('\n', " ");
        }
        let _ = write!(out, "<p>{p}</p>");
    }
    out
}

fn tag_description(spec: &Spec, tag: &str) -> Option<String> {
    spec.main
        .value
        .get("tags")?
        .as_array()?
        .iter()
        .find(|t| t.get("name").and_then(Value::as_str) == Some(tag))?
        .get("description")?
        .as_str()
        .map(str::to_owned)
}

fn overview(spec: &Spec, out: &mut String) {
    out.push_str("<section id=\"overview\"><h1>");
    out.push_str(&esc(spec.title().unwrap_or("API")));
    out.push_str("</h1>");
    if let Some(info) = spec.info() {
        if let Some(d) = info.get("description").and_then(Value::as_str) {
            out.push_str(&text_html(d));
        }
        if let Some(n) = info
            .get("license")
            .and_then(|l| l.get("name"))
            .and_then(Value::as_str)
        {
            let _ = write!(out, "<p class=\"meta\">License: {}</p>", esc(n));
        }
    }
    let servers = spec.servers();
    if !servers.is_empty() {
        out.push_str("<h3>Servers</h3><ul>");
        for s in servers {
            let _ = write!(out, "<li><code>{}</code>", esc(&s.url));
            if let Some(d) = s.description {
                let _ = write!(out, " &mdash; {}", esc(&d));
            }
            out.push_str("</li>");
        }
        out.push_str("</ul>");
    }
    let schemes_ptr = if spec.dialect.is_oas3() {
        "/components/securitySchemes"
    } else {
        "/securityDefinitions"
    };
    if let Some(Value::Object(m)) = crate::model::get_pointer(&spec.main.value, schemes_ptr)
        && !m.is_empty()
    {
        out.push_str("<h3>Authentication</h3><ul>");
        for (name, s) in m {
            let ty = s.get("type").and_then(Value::as_str).unwrap_or("?");
            let detail = match ty {
                "http" => s
                    .get("scheme")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                "apiKey" => format!(
                    "{} {}",
                    s.get("in").and_then(Value::as_str).unwrap_or(""),
                    s.get("name").and_then(Value::as_str).unwrap_or("")
                ),
                _ => String::new(),
            };
            let _ = write!(
                out,
                "<li><code>{}</code>: {} {}</li>",
                esc(name),
                esc(ty),
                esc(detail.trim())
            );
        }
        out.push_str("</ul>");
    }
    out.push_str("</section>");
}

fn operation(
    spec: &Spec,
    op: &OperationRef,
    oid: &str,
    schema_ids: &[(String, String)],
    out: &mut String,
) {
    let o = op.op;
    let summary = o.get("summary").and_then(Value::as_str).unwrap_or("");
    let search = format!(
        "{} {} {} {} {}",
        op.method,
        op.path,
        summary,
        o.get("operationId").and_then(Value::as_str).unwrap_or(""),
        o.get("description")
            .and_then(Value::as_str)
            .map(|d| d.chars().take(300).collect::<String>())
            .unwrap_or_default()
    )
    .to_lowercase();
    let _ = write!(
        out,
        "<article class=\"op\" id=\"{oid}\" data-search=\"{}\"><h3><span class=\"m m-{}\">{}</span> <code class=\"path\">{}</code>{}</h3>",
        esc(&search),
        op.method,
        op.method.to_uppercase(),
        esc(op.path),
        if o.get("deprecated") == Some(&Value::Bool(true)) {
            " <span class=\"dep\">deprecated</span>"
        } else {
            ""
        }
    );
    if !summary.is_empty() {
        let _ = write!(out, "<p class=\"summary\">{}</p>", esc(summary));
    }
    if let Some(d) = o.get("description").and_then(Value::as_str) {
        out.push_str(&text_html(d));
    }

    // Parameters
    let params = spec.parameters_of(op);
    let (body_params, plain): (Vec<&Value>, Vec<&Value>) = params
        .into_iter()
        .partition(|p| p.get("in").and_then(Value::as_str) == Some("body"));
    if !plain.is_empty() {
        out.push_str(
            "<h4>Parameters</h4><table><thead><tr><th>Name</th><th>In</th><th>Type</th><th>Required</th><th>Description</th></tr></thead><tbody>",
        );
        for p in plain {
            let schema = p.get("schema").unwrap_or(p);
            let _ = write!(
                out,
                "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(p.get("name").and_then(Value::as_str).unwrap_or("")),
                esc(p.get("in").and_then(Value::as_str).unwrap_or("")),
                type_label(spec, &op.file, schema, schema_ids, 0),
                if p.get("required") == Some(&Value::Bool(true)) {
                    "yes"
                } else {
                    ""
                },
                esc(p.get("description").and_then(Value::as_str).unwrap_or("")),
            );
        }
        out.push_str("</tbody></table>");
    }

    // Request body
    let mut body_schemas: Vec<(String, &Value, String)> = Vec::new(); // (mime, schema, file)
    if let Some(rb) = o.get("requestBody")
        && let Ok((f, rb)) = spec.deref(&op.file, rb)
    {
        if let Some(d) = rb.get("description").and_then(Value::as_str) {
            let _ = d;
        }
        if let Some(Value::Object(c)) = rb.get("content") {
            for (mime, m) in c {
                if let Some(s) = m.get("schema") {
                    body_schemas.push((mime.clone(), s, f.clone()));
                }
            }
        }
    }
    for bp in body_params {
        if let Some(s) = bp.get("schema") {
            body_schemas.push(("application/json".into(), s, op.file.clone()));
        }
    }
    if !body_schemas.is_empty() {
        out.push_str("<h4>Request body</h4>");
        for (mime, schema, file) in &body_schemas {
            let _ = write!(out, "<p class=\"mime\"><code>{}</code></p>", esc(mime));
            out.push_str(&props_table(spec, file, schema, schema_ids));
            let ex = example_for(spec, file, schema, None);
            if let Some(ex) = ex {
                let _ = write!(out, "<pre class=\"ex\"><code>{}</code></pre>", esc(&ex));
            }
        }
    }

    // Responses
    if let Some(Value::Object(resps)) = o.get("responses") {
        out.push_str("<h4>Responses</h4>");
        for (code, r) in resps {
            let Ok((rf, rv)) = spec.deref(&op.file, r) else {
                continue;
            };
            let _ = write!(
                out,
                "<div class=\"resp\"><p><span class=\"code c{}\">{}</span> {}</p>",
                esc(&code.chars().take(1).collect::<String>()),
                esc(code),
                esc(rv.get("description").and_then(Value::as_str).unwrap_or(""))
            );
            let mut media: Vec<(String, &Value, Option<&Value>)> = Vec::new();
            if let Some(Value::Object(c)) = rv.get("content") {
                for (mime, m) in c {
                    if let Some(s) = m.get("schema") {
                        media.push((mime.clone(), s, m.get("example")));
                    }
                }
            } else if let Some(s) = rv.get("schema") {
                media.push(("application/json".into(), s, None));
            }
            for (mime, schema, ex) in media {
                let _ = write!(out, "<p class=\"mime\"><code>{}</code></p>", esc(&mime));
                out.push_str(&props_table(spec, &rf, schema, schema_ids));
                if let Some(ex) = example_for(spec, &rf, schema, ex) {
                    let _ = write!(out, "<pre class=\"ex\"><code>{}</code></pre>", esc(&ex));
                }
            }
            out.push_str("</div>");
        }
    }

    // Code snippets
    let snips = snippets::for_operation(spec, op);
    if !snips.is_empty() {
        out.push_str("<h4>Example request</h4><div class=\"tabs\">");
        for (i, (label, _)) in snips.iter().enumerate() {
            let _ = write!(
                out,
                "<button type=\"button\" class=\"tab{}\" data-tab=\"{i}\">{}</button>",
                if i == 0 { " on" } else { "" },
                esc(label)
            );
        }
        for (i, (_, code)) in snips.iter().enumerate() {
            let _ = write!(
                out,
                "<pre class=\"snip{}\" data-pane=\"{i}\"><code>{}</code></pre>",
                if i == 0 { " on" } else { "" },
                esc(code)
            );
        }
        out.push_str("</div>");
    }
    out.push_str("</article>");
}

/// A pretty example for a schema: explicit example, else a synthesized value.
fn example_for(
    spec: &Spec,
    file: &str,
    schema: &Value,
    explicit: Option<&Value>,
) -> Option<String> {
    let v = match explicit {
        Some(e) => e.clone(),
        None => sample(spec, file, schema),
    };
    if v.is_null() {
        return None;
    }
    match v {
        Value::String(s) => Some(s),
        other => serde_json::to_string_pretty(&other).ok(),
    }
}

fn schema_link(schema_ids: &[(String, String)], pointer: &str) -> Option<String> {
    schema_ids
        .iter()
        .find(|(p, _)| p == pointer)
        .map(|(_, id)| id.clone())
}

/// HTML-safe short description of a schema's type.
fn type_label(
    spec: &Spec,
    file: &str,
    schema: &Value,
    schema_ids: &[(String, String)],
    depth: usize,
) -> String {
    let Some(o) = schema.as_object() else {
        return "any".into();
    };
    if depth > 4 {
        return "...".into();
    }
    if let Some(Value::String(r)) = o.get("$ref") {
        let name = unescape(r.rsplit('/').next().unwrap_or(r));
        if let Ok(res) = spec.resolve(file, r)
            && res.file.is_empty()
            && let Some(id) = schema_link(schema_ids, &res.pointer)
        {
            return format!("<a href=\"#{id}\">{}</a>", esc(&name));
        }
        return esc(&name);
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(Value::Array(a)) = o.get(key) {
            let parts: Vec<String> = a
                .iter()
                .map(|s| type_label(spec, file, s, schema_ids, depth + 1))
                .collect();
            let sep = if key == "allOf" { " + " } else { " | " };
            return format!("{key}: {}", parts.join(sep));
        }
    }
    let ty = match o.get("type") {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" | "),
        _ => {
            if o.contains_key("properties") {
                "object".into()
            } else {
                "any".into()
            }
        }
    };
    let mut label = match ty.as_str() {
        "array" => {
            let inner = o
                .get("items")
                .map(|i| type_label(spec, file, i, schema_ids, depth + 1))
                .unwrap_or_else(|| "any".into());
            format!("array&lt;{inner}&gt;")
        }
        "object" => match o.get("additionalProperties") {
            Some(ap @ Value::Object(_)) => format!(
                "map&lt;string, {}&gt;",
                type_label(spec, file, ap, schema_ids, depth + 1)
            ),
            _ => "object".into(),
        },
        other => esc(other),
    };
    if let Some(f) = o.get("format").and_then(Value::as_str) {
        let _ = write!(label, " ({})", esc(f));
    }
    if let Some(Value::Array(e)) = o.get("enum") {
        let vals: Vec<String> = e
            .iter()
            .take(8)
            .map(|v| {
                esc(&v
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string()))
            })
            .collect();
        let _ = write!(label, " enum: {}", vals.join(" | "));
    }
    label
}

/// Property table for an object schema, or its type label otherwise.
fn props_table(spec: &Spec, file: &str, schema: &Value, schema_ids: &[(String, String)]) -> String {
    let mut props: Vec<(String, Value, String)> = Vec::new(); // name, schema, file
    let mut required: HashSet<String> = HashSet::new();
    collect_props(spec, file, schema, &mut props, &mut required, 0);
    if props.is_empty() {
        return format!(
            "<p class=\"type\">{}</p>",
            type_label(spec, file, schema, schema_ids, 0)
        );
    }
    let mut out = String::from(
        "<table><thead><tr><th>Property</th><th>Type</th><th>Required</th><th>Description</th></tr></thead><tbody>",
    );
    for (name, s, f) in &props {
        let _ = write!(
            out,
            "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td></tr>",
            esc(name),
            type_label(spec, f, s, schema_ids, 0),
            if required.contains(name) { "yes" } else { "" },
            esc(s.get("description").and_then(Value::as_str).unwrap_or("")),
        );
    }
    out.push_str("</tbody></table>");
    out
}

fn collect_props(
    spec: &Spec,
    file: &str,
    schema: &Value,
    props: &mut Vec<(String, Value, String)>,
    required: &mut HashSet<String>,
    depth: usize,
) {
    if depth > 6 {
        return;
    }
    let Ok((f, s)) = spec.deref(file, schema) else {
        return;
    };
    let Some(o) = s.as_object() else { return };
    if let Some(Value::Array(all)) = o.get("allOf") {
        for part in all {
            collect_props(spec, &f, part, props, required, depth + 1);
        }
    }
    if let Some(Value::Array(r)) = o.get("required") {
        required.extend(r.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    if let Some(Value::Object(p)) = o.get("properties") {
        for (k, v) in p {
            if !props.iter().any(|(n, _, _)| n == k) {
                props.push((k.clone(), v.clone(), f.clone()));
            }
        }
    }
}

fn schemas(spec: &Spec, schema_ids: &[(String, String)], body: &mut String, nav: &mut String) {
    if schema_ids.is_empty() {
        return;
    }
    nav.push_str("<div class=\"navgroup\"><h3>Schemas</h3>");
    body.push_str("<section class=\"tag\" id=\"schemas\"><h2>Schemas</h2>");
    for c in spec
        .components()
        .into_iter()
        .filter(|c| c.section == "schemas")
    {
        let Some(id) = schema_link(schema_ids, &c.pointer) else {
            continue;
        };
        let _ = write!(
            nav,
            "<a href=\"#{id}\" class=\"navop\" data-search=\"{}\">{}</a>",
            esc(&c.name.to_lowercase()),
            esc(c.name)
        );
        let desc = c
            .value
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let _ = write!(
            body,
            "<article class=\"op schema\" id=\"{id}\" data-search=\"{}\"><h3><code>{}</code></h3>",
            esc(&format!("{} {}", c.name, desc).to_lowercase()),
            esc(c.name)
        );
        body.push_str(&text_html(desc));
        body.push_str(&props_table(spec, "", c.value, schema_ids));
        if let Some(ex) = example_for(spec, "", c.value, None)
            && ex.len() < 4000
        {
            let _ = write!(body, "<pre class=\"ex\"><code>{}</code></pre>", esc(&ex));
        }
        body.push_str("</article>");
    }
    body.push_str("</section>");
    nav.push_str("</div>");
}
