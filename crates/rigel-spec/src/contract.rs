//! Contract testing: check exchanges (what the client sent, what the server
//! returned) against an OpenAPI/Swagger spec. Plugs into the engine through
//! [`ContractChecker`], so runs, single sends and the desktop all share it.

use std::path::Path;

use rigel_engine::contract::{ContractChecker, ContractReport, Exchange, Side, Violation};
use rigel_script::Header;
use serde_json::Value;

use crate::diag::SpecError;
use crate::model::{Dialect, Spec};
use crate::validate::validate;

/// One operation prepared for matching.
#[derive(Debug)]
struct Entry {
    method: &'static str,
    template: String,
    segments: Vec<Seg>,
    literals: usize,
    file: String,
    pointer: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Seg {
    Lit(String),
    Param,
}

/// A spec compiled for contract checks.
#[derive(Debug)]
pub struct SpecContract {
    spec: Spec,
    entries: Vec<Entry>,
    prefixes: Vec<String>,
}

impl SpecContract {
    /// Compile `spec`.
    pub fn new(spec: Spec) -> SpecContract {
        let mut entries: Vec<Entry> = spec
            .operations()
            .into_iter()
            .map(|o| {
                let segments: Vec<Seg> = split_path(o.path)
                    .into_iter()
                    .map(|s| {
                        if s.contains('{') {
                            Seg::Param
                        } else {
                            Seg::Lit(s.to_owned())
                        }
                    })
                    .collect();
                let literals = segments.iter().filter(|s| matches!(s, Seg::Lit(_))).count();
                Entry {
                    method: o.method,
                    template: o.path.to_owned(),
                    segments,
                    literals,
                    file: o.file.clone(),
                    pointer: o.pointer.clone(),
                }
            })
            .collect();
        // Most specific templates first, so `/pets/mine` beats `/pets/{id}`.
        entries.sort_by_key(|e| std::cmp::Reverse(e.literals));
        let mut prefixes: Vec<String> = spec.servers().iter().map(|s| base_path(&s.url)).collect();
        prefixes.push(String::new());
        prefixes.sort();
        prefixes.dedup();
        prefixes.sort_by_key(|p| std::cmp::Reverse(p.len()));
        SpecContract {
            spec,
            entries,
            prefixes,
        }
    }

    /// Read and compile a spec file.
    pub fn load(path: &Path) -> Result<SpecContract, SpecError> {
        Ok(SpecContract::new(Spec::load(path)?))
    }

    /// The compiled spec.
    pub fn spec(&self) -> &Spec {
        &self.spec
    }

    fn find(&self, method: &str, url_path: &str) -> Option<&Entry> {
        let m = method.to_ascii_lowercase();
        for prefix in &self.prefixes {
            let rest = if prefix.is_empty() {
                url_path
            } else if let Some(r) = url_path.strip_prefix(prefix.as_str()) {
                r
            } else {
                continue;
            };
            let segs = split_path(rest);
            let hit = self.entries.iter().find(|e| {
                e.method == m
                    && e.segments.len() == segs.len()
                    && e.segments.iter().zip(&segs).all(|(s, v)| match s {
                        Seg::Lit(l) => l == v,
                        Seg::Param => !v.is_empty(),
                    })
            });
            if hit.is_some() {
                return hit;
            }
        }
        None
    }

    /// Check one exchange; `None` when no operation matches.
    pub fn check_exchange(&self, ex: &Exchange<'_>) -> Option<ContractReport> {
        let (path, query) = url_parts(ex.url);
        let entry = self.find(ex.method, &path)?;
        let op = crate::model::get_pointer(&self.spec.doc(&entry.file)?.value, &entry.pointer)?;
        let mut v = Vec::new();
        self.check_request(entry, op, &query, ex, &mut v);
        self.check_response(entry, op, ex, &mut v);
        Some(ContractReport {
            operation: format!("{} {}", entry.method.to_ascii_uppercase(), entry.template),
            violations: v,
        })
    }

    fn params_of(&self, entry: &Entry, op: &Value) -> Vec<Value> {
        let Some(item_ptr) = entry.pointer.rsplit_once('/').map(|x| x.0) else {
            return Vec::new();
        };
        let item = self
            .spec
            .doc(&entry.file)
            .and_then(|d| crate::model::get_pointer(&d.value, item_ptr));
        let mut out: Vec<Value> = Vec::new();
        for list in [item.and_then(|i| i.get("parameters")), op.get("parameters")] {
            for p in list.and_then(Value::as_array).into_iter().flatten() {
                if let Ok((_, p)) = self.spec.deref(&entry.file, p) {
                    out.push(p.clone());
                }
            }
        }
        out
    }

    fn check_request(
        &self,
        entry: &Entry,
        op: &Value,
        query: &[(String, String)],
        ex: &Exchange<'_>,
        out: &mut Vec<Violation>,
    ) {
        let swagger = self.spec.dialect == Dialect::Swagger20;
        for p in self.params_of(entry, op) {
            let name = p.get("name").and_then(Value::as_str).unwrap_or("");
            let loc = p.get("in").and_then(Value::as_str).unwrap_or("");
            let required = p.get("required").and_then(Value::as_bool) == Some(true);
            let value: Option<String> = match loc {
                "query" => query
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.clone()),
                "header" => header(ex.request_headers, name).map(str::to_owned),
                _ => None,
            };
            if !matches!(loc, "query" | "header") {
                continue;
            }
            let Some(value) = value else {
                if required {
                    out.push(violation(
                        Side::Request,
                        "parameter",
                        name,
                        format!("required {loc} parameter {name:?} is missing"),
                    ));
                }
                continue;
            };
            let schema = if swagger { Some(&p) } else { p.get("schema") };
            if let Some(schema) = schema
                && let Err(e) = validate(&self.spec, &entry.file, schema, &typed(&value, schema))
            {
                out.push(violation(
                    Side::Request,
                    "parameter",
                    name,
                    format!("{loc} parameter {name:?} = {value:?}: {e}"),
                ));
            }
        }
        // Body.
        let (required, schemas) = self.request_body(entry, op, swagger);
        let body = ex.request_body.filter(|b| !b.is_empty());
        match body {
            None if required => out.push(violation(
                Side::Request,
                "body",
                "",
                "the request body is required but none was sent".into(),
            )),
            Some(bytes) if !schemas.is_empty() => {
                let ct = header(ex.request_headers, "content-type").unwrap_or("");
                if let Some(schema) = pick(&schemas, ct)
                    && is_json(ct_or(ct, &schemas))
                {
                    self.check_json(&entry.file, schema, bytes, Side::Request, out);
                }
            }
            _ => {}
        }
    }

    fn request_body(
        &self,
        entry: &Entry,
        op: &Value,
        swagger: bool,
    ) -> (bool, Vec<(String, Value)>) {
        if swagger {
            for p in self.params_of(entry, op) {
                if p.get("in").and_then(Value::as_str) == Some("body") {
                    let s = p.get("schema").cloned().unwrap_or(Value::Null);
                    return (
                        p.get("required").and_then(Value::as_bool) == Some(true),
                        vec![("application/json".into(), s)],
                    );
                }
            }
            return (false, Vec::new());
        }
        let Some(rb) = op.get("requestBody") else {
            return (false, Vec::new());
        };
        let Ok((_, rb)) = self.spec.deref(&entry.file, rb) else {
            return (false, Vec::new());
        };
        let required = rb.get("required").and_then(Value::as_bool) == Some(true);
        (required, content_schemas(rb))
    }

    fn check_response(
        &self,
        entry: &Entry,
        op: &Value,
        ex: &Exchange<'_>,
        out: &mut Vec<Violation>,
    ) {
        let swagger = self.spec.dialect == Dialect::Swagger20;
        let Some(responses) = op.get("responses").and_then(Value::as_object) else {
            return;
        };
        let code = ex.status.to_string();
        let range = format!("{}XX", ex.status / 100);
        let resp = responses
            .get(&code)
            .or_else(|| responses.get(&range))
            .or_else(|| responses.get(&range.to_ascii_lowercase()))
            .or_else(|| responses.get("default"));
        let Some(resp) = resp else {
            let mut documented: Vec<&str> = responses.keys().map(String::as_str).collect();
            documented.sort_unstable();
            out.push(violation(
                Side::Response,
                "status",
                "",
                format!(
                    "status {} is not documented (documented: {})",
                    ex.status,
                    documented.join(", ")
                ),
            ));
            return;
        };
        let Ok((file, resp)) = self.spec.deref(&entry.file, resp) else {
            return;
        };
        if let Some(h) = resp.get("headers").and_then(Value::as_object) {
            for (name, def) in h {
                let required = self
                    .spec
                    .deref(&file, def)
                    .ok()
                    .and_then(|(_, d)| d.get("required").and_then(Value::as_bool))
                    == Some(true);
                if required && header(ex.response_headers, name).is_none() {
                    out.push(violation(
                        Side::Response,
                        "header",
                        name,
                        format!("required response header {name:?} is missing"),
                    ));
                }
            }
        }
        let schemas = if swagger {
            resp.get("schema")
                .map(|s| vec![("application/json".to_owned(), s.clone())])
                .unwrap_or_default()
        } else {
            content_schemas(resp)
        };
        if schemas.is_empty() || ex.method.eq_ignore_ascii_case("HEAD") || ex.status == 204 {
            return;
        }
        let ct = header(ex.response_headers, "content-type").unwrap_or("");
        let Some(schema) = pick(&schemas, ct) else {
            if !ex.response_body.is_empty() {
                let doc: Vec<&str> = schemas.iter().map(|(m, _)| m.as_str()).collect();
                out.push(violation(
                    Side::Response,
                    "media-type",
                    "content-type",
                    format!(
                        "content type {ct:?} is not documented (documented: {})",
                        doc.join(", ")
                    ),
                ));
            }
            return;
        };
        if is_json(ct_or(ct, &schemas)) {
            self.check_json(&file, schema, ex.response_body, Side::Response, out);
        }
    }

    fn check_json(
        &self,
        file: &str,
        schema: &Value,
        bytes: &[u8],
        side: Side,
        out: &mut Vec<Violation>,
    ) {
        let who = if side == Side::Request {
            "request"
        } else {
            "response"
        };
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
            out.push(violation(
                side,
                "body",
                "$",
                format!("the {who} body is not valid JSON"),
            ));
            return;
        };
        if let Err(e) = validate(&self.spec, file, schema, &value) {
            let (path, msg) = match e.split_once(": ") {
                Some((p, m)) if p.starts_with('/') => (json_path(p), m.to_owned()),
                _ => ("$".to_owned(), e),
            };
            out.push(violation(side, "body", &path, msg));
        }
    }
}

impl ContractChecker for SpecContract {
    fn check(&self, exchange: &Exchange<'_>) -> Option<ContractReport> {
        self.check_exchange(exchange)
    }
}

// ----------------------------------------------------------------- utils --

fn violation(side: Side, kind: &str, path: &str, message: String) -> Violation {
    Violation {
        side,
        kind: kind.to_owned(),
        path: path.to_owned(),
        message,
    }
}

fn content_schemas(holder: &Value) -> Vec<(String, Value)> {
    holder
        .get("content")
        .and_then(Value::as_object)
        .map(|c| {
            c.iter()
                .map(|(mt, m)| {
                    (
                        mt.clone(),
                        m.get("schema").cloned().unwrap_or(Value::Bool(true)),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn header<'a>(headers: &'a [Header], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn essence(ct: &str) -> String {
    ct.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn is_json(mt: &str) -> bool {
    let m = essence(mt);
    m == "application/json" || m.ends_with("+json") || m == "*/*" || m.is_empty()
}

/// The documented media type that matches `ct` (a header value).
fn pick<'a>(schemas: &'a [(String, Value)], ct: &str) -> Option<&'a Value> {
    let e = essence(ct);
    if e.is_empty() {
        return schemas.first().map(|(_, s)| s);
    }
    let group = e.split('/').next().unwrap_or("");
    schemas
        .iter()
        .find(|(m, _)| essence(m) == e)
        .or_else(|| {
            schemas
                .iter()
                .find(|(m, _)| essence(m) == format!("{group}/*") || essence(m) == "*/*")
        })
        .map(|(_, s)| s)
}

/// The media type to treat the body as: the actual one, or the documented
/// one when the header is missing.
fn ct_or<'a>(ct: &'a str, schemas: &'a [(String, Value)]) -> &'a str {
    if ct.is_empty() {
        schemas.first().map(|(m, _)| m.as_str()).unwrap_or("")
    } else {
        ct
    }
}

fn split_path(p: &str) -> Vec<&str> {
    p.trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect()
}

fn base_path(server_url: &str) -> String {
    let rest = server_url.split_once("://").map_or(server_url, |x| x.1);
    let path = rest.find('/').map_or("", |i| &rest[i..]);
    path.trim_end_matches('/').to_owned()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Split a URL into its (decoded) path and query pairs.
fn url_parts(url: &str) -> (String, Vec<(String, String)>) {
    let no_frag = url.split('#').next().unwrap_or("");
    let (before, query) = no_frag.split_once('?').unwrap_or((no_frag, ""));
    let rest = before.split_once("://").map_or(before, |x| x.1);
    let path = rest.find('/').map_or("/", |i| &rest[i..]);
    let pairs = query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect();
    (path.to_owned(), pairs)
}

/// Convert a parameter string to the JSON type the schema asks for.
fn typed(value: &str, schema: &Value) -> Value {
    match schema.get("type").and_then(Value::as_str) {
        Some("integer") => value
            .parse::<i64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::String(value.to_owned())),
        Some("number") => value
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(value.to_owned())),
        Some("boolean") => match value {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => Value::String(value.to_owned()),
        },
        _ => Value::String(value.to_owned()),
    }
}

/// `/items/0/name` -> `$.items[0].name`.
fn json_path(pointer: &str) -> String {
    let mut out = String::from("$");
    for seg in pointer.split('/').filter(|s| !s.is_empty()) {
        if seg.chars().all(|c| c.is_ascii_digit()) {
            out.push_str(&format!("[{seg}]"));
        } else {
            out.push('.');
            out.push_str(seg);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = r##"
openapi: 3.0.3
info: {title: t, version: '1'}
servers: [{url: 'http://api.test/v1'}]
paths:
  /pets/{id}:
    get:
      parameters:
        - {name: id, in: path, required: true, schema: {type: integer}}
        - {name: fields, in: query, schema: {type: string, enum: [short, full]}}
        - {name: X-Tenant, in: header, required: true, schema: {type: string}}
      responses:
        '200':
          description: ok
          headers:
            X-Rate: {required: true, schema: {type: integer}}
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
            schema:
              type: object
              required: [name]
              properties: {name: {type: string}}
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
        tags: {type: array, items: {type: string}}
"##;

    fn h(k: &str, v: &str) -> Header {
        Header {
            key: k.into(),
            value: v.into(),
        }
    }

    fn get(url: &str, status: u16, rh: &[Header], body: &str) -> Option<ContractReport> {
        let c = SpecContract::new(Spec::from_text(SPEC, None).unwrap());
        let req = [h("X-Tenant", "a")];
        c.check_exchange(&Exchange {
            method: "GET",
            url,
            request_headers: &req,
            request_body: None,
            status,
            response_headers: rh,
            response_body: body.as_bytes(),
        })
    }

    fn json_h() -> Vec<Header> {
        vec![
            h("Content-Type", "application/json; charset=utf-8"),
            h("x-rate", "5"),
        ]
    }

    #[test]
    fn conforming_response_passes() {
        let r = get(
            "http://api.test/v1/pets/3?fields=full",
            200,
            &json_h(),
            r#"{"id":3,"name":"Rex"}"#,
        )
        .unwrap();
        assert_eq!(r.operation, "GET /pets/{id}");
        assert!(r.violations.is_empty(), "{:?}", r.violations);
        assert_eq!(r.to_test().status, rigel_script::TestStatus::Passed);
    }

    #[test]
    fn body_violation_has_json_path() {
        let r = get(
            "http://api.test/v1/pets/3",
            200,
            &json_h(),
            r#"{"id":3,"name":"Rex","tags":["a",7]}"#,
        )
        .unwrap();
        assert_eq!(r.violations.len(), 1);
        assert_eq!(r.violations[0].path, "$.tags[1]");
        assert!(r.violations[0].message.contains("expected string"));
        let t = r.to_test();
        assert_eq!(t.status, rigel_script::TestStatus::Failed);
        assert!(t.error.unwrap().contains("response body $.tags[1]"));
    }

    #[test]
    fn missing_required_property_and_bad_json() {
        let r = get("http://api.test/v1/pets/3", 200, &json_h(), r#"{"id":3}"#).unwrap();
        assert!(
            r.violations[0]
                .message
                .contains("missing required property")
        );
        let r = get("http://api.test/v1/pets/3", 200, &json_h(), "<html>").unwrap();
        assert!(r.violations[0].message.contains("not valid JSON"));
    }

    #[test]
    fn undocumented_status_missing_header_and_media_type() {
        let r = get("http://api.test/v1/pets/3", 500, &json_h(), "{}").unwrap();
        assert!(r.violations[0].message.contains("not documented"));
        let r = get(
            "http://api.test/v1/pets/3",
            200,
            &[h("content-type", "application/json")],
            r#"{"id":3,"name":"x"}"#,
        )
        .unwrap();
        assert_eq!(r.violations[0].kind, "header");
        let r = get(
            "http://api.test/v1/pets/3",
            200,
            &[h("content-type", "text/html"), h("x-rate", "1")],
            "<b>",
        )
        .unwrap();
        assert_eq!(r.violations[0].kind, "media-type");
    }

    #[test]
    fn consumer_side_checks_parameters_and_body() {
        let c = SpecContract::new(Spec::from_text(SPEC, None).unwrap());
        let ex =
            |url: &'static str, hdrs: &'static [Header], body: Option<&'static [u8]>| Exchange {
                method: if url.ends_with("/pets") {
                    "POST"
                } else {
                    "GET"
                },
                url,
                request_headers: hdrs,
                request_body: body,
                status: if url.ends_with("/pets") { 201 } else { 404 },
                response_headers: &[],
                response_body: b"",
            };
        let r = c
            .check_exchange(&ex("http://api.test/v1/pets/3?fields=huge", &[], None))
            .unwrap();
        let msgs: Vec<&str> = r.violations.iter().map(|v| v.message.as_str()).collect();
        assert!(msgs.iter().any(|m| m.contains("X-Tenant")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("fields")), "{msgs:?}");
        static JSON: [Header; 0] = [];
        let r = c
            .check_exchange(&ex("http://api.test/v1/pets", &JSON, None))
            .unwrap();
        assert!(r.violations[0].message.contains("required"));
        let r = c
            .check_exchange(&ex("http://api.test/v1/pets", &JSON, Some(b"{\"nope\":1}")))
            .unwrap();
        assert!(r.violations[0].message.contains("name"));
        let r = c
            .check_exchange(&ex(
                "http://api.test/v1/pets",
                &JSON,
                Some(b"{\"name\":\"a\"}"),
            ))
            .unwrap();
        assert!(r.violations.is_empty(), "{:?}", r.violations);
    }

    #[test]
    fn unknown_operations_are_not_covered() {
        assert!(get("http://api.test/v1/nope", 200, &[], "").is_none());
        let c = SpecContract::new(Spec::from_text(SPEC, None).unwrap());
        assert!(
            c.check_exchange(&Exchange {
                method: "DELETE",
                url: "http://api.test/v1/pets/1",
                request_headers: &[],
                request_body: None,
                status: 200,
                response_headers: &[],
                response_body: b"",
            })
            .is_none()
        );
    }
}
