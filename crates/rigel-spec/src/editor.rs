//! Backend of the desktop spec editor: pure functions over the editor's text
//! buffer. All of them tolerate half-typed documents (positions come from the
//! tolerant [`SourceMap`] scanner, not from a successful parse).

use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use crate::diag::Diagnostic;
use crate::lint::{LintConfig, lint_text};
use crate::model::{METHODS, Spec, percent_decode, read_confined, ref_target_key, split_ref};
use crate::source::{SourceMap, escape};

/// Diagnostics (parse errors, validation, lint) for the buffer.
pub fn diagnostics_for_text(
    text: &str,
    base_dir: Option<&Path>,
    cfg: &LintConfig,
) -> Vec<Diagnostic> {
    lint_text(text, base_dir, cfg)
}

// ------------------------------------------------------------- outline --

/// One node of the document outline.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OutlineItem {
    /// `info`, `server`, `tag`, `path`, `operation`, `section` or `component`.
    pub kind: &'static str,
    /// Display label.
    pub label: String,
    /// Secondary text (summary, operationId, ...).
    pub detail: Option<String>,
    /// JSON pointer of the node.
    pub pointer: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column.
    pub column: u32,
    /// Nested items.
    pub children: Vec<OutlineItem>,
}

/// Outline of paths, operations and components. Empty when the text does not parse.
pub fn outline(text: &str) -> Vec<OutlineItem> {
    let Ok(spec) = Spec::from_text(text, None) else {
        return Vec::new();
    };
    let map = &spec.main.map;
    let item =
        |kind: &'static str, label: String, detail: Option<String>, pointer: String, children| {
            let p = map.pos_or_ancestor(&pointer);
            OutlineItem {
                kind,
                label,
                detail,
                pointer,
                line: p.line,
                column: p.column,
                children,
            }
        };
    let root = &spec.main.value;
    let mut out = Vec::new();
    if let Some(info) = spec.info() {
        let title = info.get("title").and_then(Value::as_str).unwrap_or("info");
        let ver = info
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_owned);
        out.push(item("info", title.to_owned(), ver, "/info".into(), vec![]));
    }
    let servers = spec.servers();
    if !servers.is_empty() {
        let kids = servers
            .iter()
            .enumerate()
            .map(|(i, s)| {
                item(
                    "server",
                    s.url.clone(),
                    s.description.clone(),
                    if spec.dialect.is_oas3() {
                        format!("/servers/{i}")
                    } else {
                        "/host".into()
                    },
                    vec![],
                )
            })
            .collect();
        out.push(item(
            "section",
            "Servers".into(),
            None,
            "/servers".into(),
            kids,
        ));
    }
    if let Some(Value::Array(tags)) = root.get("tags") {
        let kids = tags
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                let n = t.get("name")?.as_str()?;
                Some(item(
                    "tag",
                    n.to_owned(),
                    None,
                    format!("/tags/{i}"),
                    vec![],
                ))
            })
            .collect();
        out.push(item("section", "Tags".into(), None, "/tags".into(), kids));
    }
    if let Some(Value::Object(paths)) = root.get("paths") {
        let mut kids = Vec::new();
        for (path, pi) in paths {
            let pptr = format!("/paths/{}", escape(path));
            let ops: Vec<OutlineItem> = METHODS
                .iter()
                .filter_map(|m| {
                    let op = pi.get(*m)?.as_object()?;
                    let detail = op
                        .get("summary")
                        .or_else(|| op.get("operationId"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    Some(item(
                        "operation",
                        m.to_uppercase(),
                        detail,
                        format!("{pptr}/{m}"),
                        vec![],
                    ))
                })
                .collect();
            kids.push(item("path", path.clone(), None, pptr, ops));
        }
        out.push(item("section", "Paths".into(), None, "/paths".into(), kids));
    }
    let mut sections: Vec<(&'static str, Vec<OutlineItem>)> = Vec::new();
    for c in spec.components() {
        let it = item(
            "component",
            c.name.to_owned(),
            None,
            c.pointer.clone(),
            vec![],
        );
        match sections.iter_mut().find(|(s, _)| *s == c.section) {
            Some((_, v)) => v.push(it),
            None => sections.push((c.section, vec![it])),
        }
    }
    if !sections.is_empty() {
        let prefix = if spec.dialect.is_oas3() {
            "/components"
        } else {
            ""
        };
        let kids = sections
            .into_iter()
            .map(|(s, v)| item("section", s.to_owned(), None, format!("{prefix}/{s}"), v))
            .collect();
        out.push(item(
            "section",
            "Components".into(),
            None,
            "/components".into(),
            kids,
        ));
    }
    out
}

// --------------------------------------------------------- completions --

/// One completion candidate.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Completion {
    /// Text shown and inserted.
    pub label: String,
    /// `keyword`, `reference`, `status-code`, `media-type` or `value`.
    pub kind: &'static str,
    /// Short explanation.
    pub detail: Option<String>,
}

/// Completions plus where the word being replaced starts.
#[derive(Debug, Clone, Serialize, PartialEq, Eq, Default)]
pub struct CompletionList {
    /// 1-based column where the replaced prefix starts on the cursor's line.
    pub replace_from_column: u32,
    /// Candidates, filtered by the typed prefix.
    pub items: Vec<Completion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Node {
    Root,
    Info,
    Paths,
    PathItem,
    Operation,
    Params,
    Parameter,
    RequestBody,
    Responses,
    Response,
    Content,
    MediaType,
    Schema,
    SchemaProps,
    SchemaList,
    Components,
    /// A map of named components whose entries are of the given node.
    CompMap(&'static str),
    Other,
}

fn comp_child(kind: &str) -> Node {
    match kind {
        "schemas" => Node::Schema,
        "responses" => Node::Response,
        "parameters" => Node::Parameter,
        "requestBodies" => Node::RequestBody,
        _ => Node::Other,
    }
}

fn node_of(path: &[String]) -> Node {
    let mut n = Node::Root;
    for seg in path {
        let s = seg.as_str();
        n = match (n, s) {
            (Node::Root, "info") => Node::Info,
            (Node::Root, "paths") => Node::Paths,
            (Node::Root, "components") => Node::Components,
            (Node::Root, "definitions") => Node::SchemaProps,
            (Node::Root, "responses") => Node::CompMap("responses"),
            (Node::Root, "parameters") => Node::CompMap("parameters"),
            (Node::Paths, _) => Node::PathItem,
            (Node::PathItem, "parameters") | (Node::Operation, "parameters") => Node::Params,
            (Node::PathItem, m) if METHODS.contains(&m) => Node::Operation,
            (Node::Operation, "requestBody") => Node::RequestBody,
            (Node::Operation, "responses") => Node::Responses,
            (Node::Params, "[]") => Node::Parameter,
            (Node::Parameter, "schema") => Node::Schema,
            (Node::Parameter, "content") => Node::Content,
            (Node::RequestBody, "content") | (Node::Response, "content") => Node::Content,
            (Node::Responses, _) => Node::Response,
            (Node::Response, "schema") => Node::Schema,
            (Node::Content, _) => Node::MediaType,
            (Node::MediaType, "schema") => Node::Schema,
            (Node::Schema, "properties") => Node::SchemaProps,
            (Node::Schema, "items" | "additionalProperties" | "not") => Node::Schema,
            (Node::Schema, "allOf" | "anyOf" | "oneOf") => Node::SchemaList,
            (Node::SchemaProps, _) => Node::Schema,
            (Node::SchemaList, "[]") => Node::Schema,
            (Node::Components, c @ ("schemas" | "responses" | "parameters" | "requestBodies")) => {
                Node::CompMap(match c {
                    "schemas" => "schemas",
                    "responses" => "responses",
                    "parameters" => "parameters",
                    _ => "requestBodies",
                })
            }
            (Node::CompMap(k), _) => comp_child(k),
            _ => Node::Other,
        };
    }
    n
}

#[derive(Debug, PartialEq, Eq)]
enum Slot {
    Key,
    Value(String),
}

#[derive(Debug)]
struct Cursor {
    path: Vec<String>,
    slot: Slot,
    prefix: String,
}

fn yaml_cursor(text: &str, line: u32, col: u32) -> Cursor {
    let lines: Vec<&str> = text.lines().collect();
    let li = (line.max(1) as usize - 1).min(lines.len().saturating_sub(1));
    let mut stack: Vec<(usize, String)> = Vec::new();
    for l in lines.iter().take(li) {
        let indent = l.len() - l.trim_start_matches(' ').len();
        let mut content = &l[indent..];
        if content.trim().is_empty() || content.starts_with('#') {
            continue;
        }
        let mut ind = indent;
        while stack.last().is_some_and(|(i, _)| *i >= ind) {
            stack.pop();
        }
        while content.starts_with("- ") || content == "-" {
            stack.push((ind, "[]".into()));
            let rest = content[1..].trim_start();
            ind += content.len() - rest.len();
            content = rest;
        }
        if let Some((k, _)) = split_yaml_key(content) {
            stack.push((ind, k));
        }
    }
    let cur_line = lines.get(li).copied().unwrap_or("");
    let before: String = cur_line
        .chars()
        .take(col.saturating_sub(1) as usize)
        .collect();
    let indent = before.len() - before.trim_start_matches(' ').len();
    let mut content = &before[indent..];
    let mut ind = indent;
    while stack.last().is_some_and(|(i, _)| *i >= ind) {
        stack.pop();
    }
    while content.starts_with("- ") || content == "-" {
        stack.push((ind, "[]".into()));
        let rest = content[1..].trim_start();
        ind += content.len() - rest.len();
        content = rest;
    }
    let path: Vec<String> = stack.into_iter().map(|(_, s)| s).collect();
    match split_yaml_key(content) {
        Some((k, rest)) => Cursor {
            path,
            slot: Slot::Value(k),
            prefix: rest.trim_start().trim_start_matches(['"', '\'']).to_owned(),
        },
        None => Cursor {
            path,
            slot: Slot::Key,
            prefix: content.trim_start_matches(['"', '\'']).to_owned(),
        },
    }
}

fn split_yaml_key(s: &str) -> Option<(String, &str)> {
    let t = s.trim_start_matches(['"', '\'']);
    let mut i = 0;
    let b = t.as_bytes();
    while i < b.len() {
        if b[i] == b':' && (i + 1 == b.len() || b[i + 1] == b' ') {
            let key = t[..i].trim_end_matches(['"', '\'']).trim().to_owned();
            return Some((key, &t[i + 1..]));
        }
        i += 1;
    }
    None
}

fn json_cursor(text: &str, line: u32, col: u32, off: usize) -> Cursor {
    let _ = (line, col);
    struct Frame {
        obj: bool,
        key: String,
        expect_key: bool,
    }
    let mut stack: Vec<Frame> = Vec::new();
    let b = text.as_bytes();
    let mut i = 0;
    let mut cur_str: Option<String> = None;
    let mut str_start = 0;
    while i < off.min(b.len()) {
        let c = b[i];
        if let Some(s) = cur_str.as_mut() {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == b'"' {
                let done = std::mem::take(s);
                cur_str = None;
                if let Some(f) = stack.last_mut()
                    && f.obj
                    && f.expect_key
                {
                    f.key = done;
                    f.expect_key = false;
                    // the colon follows; value slot starts after it
                    f.expect_key = false;
                }
                let _ = str_start;
            } else {
                s.push(c as char);
            }
            i += 1;
            continue;
        }
        match c {
            b'"' => {
                cur_str = Some(String::new());
                str_start = i;
            }
            b'{' => stack.push(Frame {
                obj: true,
                key: String::new(),
                expect_key: true,
            }),
            b'[' => stack.push(Frame {
                obj: false,
                key: String::new(),
                expect_key: false,
            }),
            b'}' | b']' => {
                stack.pop();
            }
            b',' => {
                if let Some(f) = stack.last_mut()
                    && f.obj
                {
                    f.expect_key = true;
                    f.key.clear();
                }
            }
            _ => {}
        }
        i += 1;
    }
    let in_string = cur_str.clone();
    // Build the path from the enclosing frames.
    let mut path = Vec::new();
    for f in stack.iter().take(stack.len().saturating_sub(1)) {
        path.push(if f.obj {
            f.key.clone()
        } else {
            "[]".to_owned()
        });
    }
    if let Some(last) = stack.last()
        && !last.obj
    {
        // inside an array: the array itself is named by the parent's key
        // (already in `path`), items are "[]" entries.
        path.push("[]".to_owned());
    }
    let (slot, prefix) = match (stack.last(), in_string) {
        (Some(f), Some(s)) if f.obj && f.expect_key => (Slot::Key, s),
        (Some(f), Some(s)) if f.obj => (Slot::Value(f.key.clone()), s),
        (Some(f), Some(s)) if !f.obj => (Slot::Value(String::new()), s),
        (Some(f), None) if f.obj && f.expect_key => (Slot::Key, String::new()),
        (Some(f), None) if f.obj => (Slot::Value(f.key.clone()), String::new()),
        (_, s) => (Slot::Key, s.unwrap_or_default()),
    };
    // A JSON key that has just been closed (`"in"` followed by cursor) is a value slot.
    Cursor { path, slot, prefix }
}

const ROOT_KEYS_3: &[(&str, &str)] = &[
    ("openapi", "OpenAPI version"),
    ("info", "API metadata"),
    ("servers", "Server list"),
    ("paths", "Available paths and operations"),
    ("webhooks", "Incoming webhooks (3.1)"),
    ("components", "Reusable objects"),
    ("security", "Global security requirements"),
    ("tags", "Tag definitions"),
    ("externalDocs", "Additional documentation"),
];
const ROOT_KEYS_2: &[(&str, &str)] = &[
    ("swagger", "Swagger version"),
    ("info", "API metadata"),
    ("host", "API host"),
    ("basePath", "Base path"),
    ("schemes", "Transfer protocols"),
    ("consumes", "Default request media types"),
    ("produces", "Default response media types"),
    ("paths", "Available paths and operations"),
    ("definitions", "Schema definitions"),
    ("parameters", "Shared parameters"),
    ("responses", "Shared responses"),
    ("securityDefinitions", "Security schemes"),
    ("security", "Global security requirements"),
    ("tags", "Tag definitions"),
    ("externalDocs", "Additional documentation"),
];

fn keys_for(node: Node, swagger2: bool) -> Vec<(&'static str, &'static str)> {
    let list: &[(&str, &str)] = match node {
        Node::Root => {
            if swagger2 {
                ROOT_KEYS_2
            } else {
                ROOT_KEYS_3
            }
        }
        Node::Info => &[
            ("title", "API title"),
            ("version", "API version"),
            ("description", "Description (CommonMark)"),
            ("summary", "Short summary (3.1)"),
            ("termsOfService", "Terms of service URL"),
            ("contact", "Contact information"),
            ("license", "License information"),
        ],
        Node::PathItem => &[
            ("summary", "Path summary"),
            ("description", "Path description"),
            ("get", "GET operation"),
            ("put", "PUT operation"),
            ("post", "POST operation"),
            ("delete", "DELETE operation"),
            ("options", "OPTIONS operation"),
            ("head", "HEAD operation"),
            ("patch", "PATCH operation"),
            ("trace", "TRACE operation"),
            ("servers", "Path-level servers"),
            ("parameters", "Parameters shared by all operations"),
        ],
        Node::Operation => &[
            ("tags", "Grouping tags"),
            ("summary", "Short summary"),
            ("description", "Description"),
            ("operationId", "Unique operation id"),
            ("parameters", "Parameters"),
            ("requestBody", "Request body"),
            ("responses", "Responses"),
            ("callbacks", "Callbacks"),
            ("deprecated", "Mark deprecated"),
            ("security", "Security requirements"),
            ("servers", "Operation servers"),
            ("consumes", "Request media types (2.0)"),
            ("produces", "Response media types (2.0)"),
        ],
        Node::Parameter => &[
            ("name", "Parameter name"),
            ("in", "query, header, path or cookie"),
            ("description", "Description"),
            ("required", "Whether it is required"),
            ("deprecated", "Mark deprecated"),
            ("schema", "Schema of the value"),
            ("style", "Serialization style"),
            ("explode", "Explode arrays/objects"),
            ("example", "Example value"),
            ("examples", "Named examples"),
            ("content", "Media type map"),
        ],
        Node::RequestBody => &[
            ("description", "Description"),
            ("required", "Whether the body is required"),
            ("content", "Media types"),
        ],
        Node::Response => &[
            ("description", "Description (required)"),
            ("headers", "Response headers"),
            ("content", "Media types"),
            ("links", "Links"),
            ("schema", "Schema (2.0)"),
            ("examples", "Examples (2.0)"),
        ],
        Node::MediaType => &[
            ("schema", "Schema of the payload"),
            ("example", "Example payload"),
            ("examples", "Named examples"),
            ("encoding", "Encoding of properties"),
        ],
        Node::Schema => &[
            ("$ref", "Reference to another schema"),
            ("type", "Data type"),
            ("format", "Format hint"),
            ("description", "Description"),
            ("properties", "Object properties"),
            ("required", "Required property names"),
            ("items", "Array item schema"),
            ("enum", "Allowed values"),
            ("default", "Default value"),
            ("example", "Example value"),
            ("nullable", "Allows null (3.0)"),
            ("allOf", "All of these schemas"),
            ("anyOf", "Any of these schemas"),
            ("oneOf", "Exactly one of these schemas"),
            ("not", "Not this schema"),
            ("additionalProperties", "Schema of extra properties"),
            ("minimum", "Minimum value"),
            ("maximum", "Maximum value"),
            ("minLength", "Minimum length"),
            ("maxLength", "Maximum length"),
            ("pattern", "Regex pattern"),
            ("minItems", "Minimum items"),
            ("maxItems", "Maximum items"),
            ("readOnly", "Only in responses"),
            ("writeOnly", "Only in requests"),
            ("deprecated", "Mark deprecated"),
            ("discriminator", "Polymorphism discriminator"),
        ],
        Node::Components => &[
            ("schemas", "Reusable schemas"),
            ("responses", "Reusable responses"),
            ("parameters", "Reusable parameters"),
            ("examples", "Reusable examples"),
            ("requestBodies", "Reusable request bodies"),
            ("headers", "Reusable headers"),
            ("securitySchemes", "Security schemes"),
            ("links", "Reusable links"),
            ("callbacks", "Reusable callbacks"),
            ("pathItems", "Reusable path items (3.1)"),
        ],
        _ => &[],
    };
    list.to_vec()
}

const STATUS_CODES: &[(&str, &str)] = &[
    ("200", "OK"),
    ("201", "Created"),
    ("202", "Accepted"),
    ("204", "No Content"),
    ("301", "Moved Permanently"),
    ("302", "Found"),
    ("304", "Not Modified"),
    ("400", "Bad Request"),
    ("401", "Unauthorized"),
    ("403", "Forbidden"),
    ("404", "Not Found"),
    ("405", "Method Not Allowed"),
    ("409", "Conflict"),
    ("410", "Gone"),
    ("415", "Unsupported Media Type"),
    ("422", "Unprocessable Entity"),
    ("429", "Too Many Requests"),
    ("500", "Internal Server Error"),
    ("502", "Bad Gateway"),
    ("503", "Service Unavailable"),
    ("504", "Gateway Timeout"),
    ("2XX", "Any 2xx"),
    ("4XX", "Any 4xx"),
    ("5XX", "Any 5xx"),
    ("default", "Default response"),
];

const MEDIA_TYPES: &[&str] = &[
    "application/json",
    "application/xml",
    "application/x-www-form-urlencoded",
    "multipart/form-data",
    "text/plain",
    "text/html",
    "text/csv",
    "application/octet-stream",
    "application/pdf",
    "application/problem+json",
    "application/json-patch+json",
    "application/vnd.api+json",
    "image/png",
    "image/jpeg",
    "*/*",
];

fn value_choices(key: &str) -> &'static [&'static str] {
    match key {
        "in" => &["query", "header", "path", "cookie"],
        "type" => &[
            "string", "integer", "number", "boolean", "array", "object", "null",
        ],
        "format" => &[
            "int32",
            "int64",
            "float",
            "double",
            "date",
            "date-time",
            "uuid",
            "email",
            "uri",
            "byte",
            "binary",
            "password",
            "hostname",
            "ipv4",
            "ipv6",
        ],
        "style" => &[
            "form",
            "simple",
            "matrix",
            "label",
            "spaceDelimited",
            "pipeDelimited",
            "deepObject",
        ],
        "openapi" => &["3.1.0", "3.0.3"],
        "swagger" => &["\"2.0\""],
        "required" | "deprecated" | "nullable" | "readOnly" | "writeOnly" | "explode"
        | "uniqueItems" | "allowEmptyValue" => &["true", "false"],
        _ => &[],
    }
}

/// Completions at a 1-based line/column: keywords for the surrounding object,
/// `$ref` targets, status codes under `responses`, media types under `content`,
/// and enumerated values (`in`, `type`, `format`, ...).
pub fn completions(text: &str, line: u32, column: u32) -> CompletionList {
    let map = SourceMap::scan(text.to_owned());
    let off = map.offset_of(line, column);
    let t = text.trim_start();
    let is_json = t.starts_with('{');
    let cur = if is_json {
        json_cursor(text, line, column, off)
    } else {
        yaml_cursor(text, line, column)
    };
    let swagger2 = text
        .lines()
        .any(|l| l.starts_with("swagger:") || l.trim_start().starts_with("\"swagger\""));
    let prefix = cur.prefix.clone();
    let prefix_chars = prefix.chars().count() as u32;
    let node = node_of(&cur.path);
    let mut items: Vec<Completion> = Vec::new();
    let lc = prefix.to_ascii_lowercase();
    let matches = |label: &str| lc.is_empty() || label.to_ascii_lowercase().contains(&lc);

    match &cur.slot {
        Slot::Key => {
            let container: Option<String> = if cur.path.iter().any(|s| s == "[]") {
                None
            } else {
                Some(
                    cur.path
                        .iter()
                        .map(|s| format!("/{}", escape(s)))
                        .collect::<String>(),
                )
            };
            let present = |k: &str| {
                container
                    .as_ref()
                    .is_some_and(|c| map.contains(&format!("{c}/{}", escape(k))))
            };
            match node {
                Node::Responses => {
                    for (code, d) in STATUS_CODES {
                        if matches(code) && !present(code) {
                            items.push(Completion {
                                label: (*code).into(),
                                kind: "status-code",
                                detail: Some((*d).into()),
                            });
                        }
                    }
                }
                Node::Content => {
                    for m in MEDIA_TYPES {
                        if matches(m) && !present(m) {
                            items.push(Completion {
                                label: (*m).into(),
                                kind: "media-type",
                                detail: None,
                            });
                        }
                    }
                }
                other => {
                    for (k, d) in keys_for(other, swagger2) {
                        if matches(k) && !present(k) {
                            items.push(Completion {
                                label: k.into(),
                                kind: "keyword",
                                detail: Some(d.into()),
                            });
                        }
                    }
                }
            }
        }
        Slot::Value(key) if key == "$ref" => {
            for target in ref_targets(&map, node) {
                if matches(&target) {
                    items.push(Completion {
                        label: target,
                        kind: "reference",
                        detail: None,
                    });
                }
            }
        }
        Slot::Value(key) => {
            for v in value_choices(key) {
                if matches(v) {
                    items.push(Completion {
                        label: (*v).into(),
                        kind: "value",
                        detail: None,
                    });
                }
            }
            // operation tags: names from the global `tags`
            if cur.path.last().map(String::as_str) == Some("[]")
                && cur.path.iter().rev().nth(1).map(String::as_str) == Some("tags")
                && let Ok(spec) = Spec::from_text(text, None)
                && let Some(Value::Array(tags)) = spec.main.value.get("tags")
            {
                for n in tags
                    .iter()
                    .filter_map(|t| t.get("name").and_then(Value::as_str))
                {
                    if matches(n) {
                        items.push(Completion {
                            label: n.to_owned(),
                            kind: "value",
                            detail: Some("defined tag".into()),
                        });
                    }
                }
            }
        }
    }
    CompletionList {
        replace_from_column: column.saturating_sub(prefix_chars).max(1),
        items,
    }
}

/// `#/components/...` (or Swagger 2.0 equivalents) targets present in the text.
fn ref_targets(map: &SourceMap, node: Node) -> Vec<String> {
    let want: &[&str] = match node {
        Node::Schema | Node::SchemaList | Node::SchemaProps => &["schemas", "definitions"],
        Node::Parameter | Node::Params => &["parameters"],
        Node::Response | Node::Responses => &["responses"],
        Node::RequestBody => &["requestBodies"],
        _ => &[],
    };
    let mut out: Vec<String> = map
        .pointers()
        .filter_map(|p| {
            let segs: Vec<&str> = p.strip_prefix('/')?.split('/').collect();
            let (section, depth_ok) = match segs.as_slice() {
                ["components", s, _] => (*s, true),
                ["definitions", _] => ("definitions", true),
                ["parameters", _] => ("parameters", true),
                ["responses", _] => ("responses", true),
                _ => ("", false),
            };
            if !depth_ok || (!want.is_empty() && !want.contains(&section)) {
                return None;
            }
            Some(format!("#{p}"))
        })
        .collect();
    out.sort();
    out
}

// ---------------------------------------------------------- definition --

/// Where a `$ref` points.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Definition {
    /// File key relative to the spec directory; empty for the same buffer.
    pub file: String,
    /// JSON pointer of the target.
    pub pointer: String,
    /// 1-based line of the target.
    pub line: u32,
    /// 1-based column of the target.
    pub column: u32,
}

fn ref_on_line(line_text: &str) -> Option<(usize, usize, String)> {
    let at = line_text.find("$ref")?;
    let after = &line_text[at + 4..];
    let colon = after.find(':')?;
    let rest = &after[colon + 1..];
    let trimmed = rest.trim_start();
    let skipped = rest.len() - trimmed.len();
    let start = at + 4 + colon + 1 + skipped;
    let (value, vlen) = match trimmed.chars().next()? {
        q @ ('"' | '\'') => {
            let inner = &trimmed[1..];
            let end = inner.find(q)?;
            (inner[..end].to_owned(), end + 2)
        }
        _ => {
            let end = trimmed
                .find(|c: char| c.is_whitespace() || c == ',' || c == '}')
                .unwrap_or(trimmed.len());
            (trimmed[..end].to_owned(), end)
        }
    };
    Some((at, start + vlen, value))
}

/// Jump from a `$ref` on the cursor's line to its target. File refs are
/// followed only inside `base_dir`.
pub fn definition(
    text: &str,
    line: u32,
    column: u32,
    base_dir: Option<&Path>,
) -> Option<Definition> {
    let line_text = text.lines().nth(line.max(1) as usize - 1)?;
    let (start, end, reference) = ref_on_line(line_text)?;
    let col0 = column.max(1) as usize - 1;
    let char_idx = |byte: usize| line_text[..byte.min(line_text.len())].chars().count();
    if col0 < char_idx(start) || col0 > char_idx(end) {
        return None;
    }
    let (file_part, frag) = split_ref(&reference);
    let frag = percent_decode(frag);
    if file_part.is_empty() {
        let map = SourceMap::scan(text.to_owned());
        let pos = map.pos(&frag)?;
        return Some(Definition {
            file: String::new(),
            pointer: frag,
            line: pos.line,
            column: pos.column,
        });
    }
    let base = std::fs::canonicalize(base_dir?).ok()?;
    let key = ref_target_key("", file_part).ok()?;
    let doc = read_confined(&base, &key).ok()?;
    let pos = doc.map.pos(&frag)?;
    Some(Definition {
        file: key,
        pointer: frag,
        line: pos.line,
        column: pos.column,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAML: &str = "openapi: 3.0.3\ninfo:\n  title: T\n  version: '1'\npaths:\n  /pets:\n    get:\n      parameters:\n        - name: limit\n          in: query\n          schema:\n            $ref: '#/components/schemas/Pet'\n      responses:\n        '200':\n          description: ok\n          content:\n            application/json:\n              schema:\n                $ref: '#/components/schemas/Pet'\ncomponents:\n  schemas:\n    Pet:\n      type: object\n    Owner:\n      type: object\n";

    #[test]
    fn outline_lists_paths_operations_components() {
        let o = outline(YAML);
        let paths = o.iter().find(|i| i.label == "Paths").unwrap();
        assert_eq!(paths.children[0].label, "/pets");
        assert_eq!(paths.children[0].children[0].label, "GET");
        assert_eq!(paths.children[0].children[0].line, 7);
        let comps = o.iter().find(|i| i.label == "Components").unwrap();
        assert_eq!(comps.children[0].children.len(), 2);
        assert!(outline("{ not json").is_empty());
    }

    #[test]
    fn completes_ref_targets() {
        // cursor after `$ref: '#/` on line 12
        let l = completions(YAML, 12, 22);
        let labels: Vec<_> = l.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["#/components/schemas/Owner", "#/components/schemas/Pet"]
        );
        assert!(l.items.iter().all(|i| i.kind == "reference"));
    }

    #[test]
    fn completes_keys_status_codes_and_values() {
        let text = "openapi: 3.0.3\ninfo:\n  ti\n";
        let l = completions(text, 3, 5);
        assert!(l.items.iter().any(|i| i.label == "title"));
        assert!(
            l.items
                .iter()
                .all(|i| i.label != "title" || i.kind == "keyword")
        );
        assert_eq!(l.replace_from_column, 3);

        let text = "paths:\n  /a:\n    get:\n      responses:\n        4\n";
        let l = completions(text, 5, 10);
        assert!(
            l.items
                .iter()
                .any(|i| i.label == "404" && i.kind == "status-code")
        );

        let text =
            "paths:\n  /a:\n    get:\n      parameters:\n        - name: x\n          in: \n";
        let l = completions(text, 6, 15);
        let labels: Vec<_> = l.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["query", "header", "path", "cookie"]);

        let text =
            "paths:\n  /a:\n    post:\n      requestBody:\n        content:\n          app\n";
        let l = completions(text, 6, 14);
        assert!(l.items.iter().any(|i| i.label == "application/json"));
    }

    #[test]
    fn completes_in_json() {
        let text = "{\n  \"openapi\": \"3.0.3\",\n  \"info\": {\n    \"ti\n";
        let l = completions(text, 4, 8);
        assert!(l.items.iter().any(|i| i.label == "title"));
    }

    #[test]
    fn jumps_to_ref_target() {
        let d = definition(YAML, 12, 20, None).unwrap();
        assert_eq!(d.pointer, "/components/schemas/Pet");
        assert_eq!(d.line, 22);
        assert!(definition(YAML, 3, 5, None).is_none());
    }
}
