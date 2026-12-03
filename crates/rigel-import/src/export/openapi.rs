//! Export to OpenAPI 3.1.
//!
//! Requests are merged into operations by method + path template. The
//! output re-imports through [`crate::openapi::OpenApiImporter`] with the
//! same methods, paths and parameters. Secrets are never written: auth
//! becomes a security *scheme*, not a credential.

use std::collections::BTreeMap;

use rigel_model::{
    ApiKeyLocation, Auth, Body, Collection, Folder, Item, KeyValue, OAuth2Grant, Request,
};
use serde_json::{Map, Value, json};

use super::postman::Exported;

/// Serialize `c` as an OpenAPI 3.1 JSON document.
pub fn openapi(c: &Collection) -> String {
    openapi_with_warnings(c).text
}

/// Like [`openapi`], also returning warnings for anything dropped.
pub fn openapi_with_warnings(c: &Collection) -> Exported {
    let mut cx = Cx::default();
    let root_auth = match &c.meta.auth {
        Auth::Inherit => Auth::None,
        a => a.clone(),
    };
    let global = cx.scheme_for(&root_auth);
    let mut stack: Vec<&Auth> = vec![&root_auth];
    walk(c, &c.root, &mut stack, &mut cx);

    let mut info = Map::new();
    info.insert("title".into(), c.meta.name.clone().into());
    info.insert("version".into(), "1.0.0".into());
    if let Some(d) = &c.meta.description {
        info.insert("description".into(), d.clone().into());
    }
    let mut doc = Map::new();
    doc.insert("openapi".into(), "3.1.0".into());
    doc.insert("info".into(), Value::Object(info));
    if !cx.servers.is_empty() {
        let servers: Vec<Value> = cx.servers.iter().map(|u| json!({ "url": u })).collect();
        doc.insert("servers".into(), Value::Array(servers));
    }
    let mut paths = Map::new();
    for (path, ops) in cx.paths {
        paths.insert(path, Value::Object(ops));
    }
    doc.insert("paths".into(), Value::Object(paths));
    if !cx.schemes.is_empty() {
        let schemes: Map<String, Value> = cx.schemes.into_iter().collect();
        doc.insert(
            "components".into(),
            json!({ "securitySchemes": Value::Object(schemes) }),
        );
    }
    if let Some(name) = global {
        doc.insert("security".into(), json!([{ name: [] }]));
    }
    Exported {
        text: serde_json::to_string_pretty(&Value::Object(doc)).unwrap_or_else(|_| "{}".to_owned()),
        warnings: cx.warnings,
    }
}

#[derive(Default)]
struct Cx {
    servers: Vec<String>,
    /// path template -> lowercase method -> operation.
    paths: BTreeMap<String, Map<String, Value>>,
    schemes: BTreeMap<String, Value>,
    warnings: Vec<String>,
}

/// Like [`openapi_with_warnings`], with the document written as YAML.
pub fn openapi_yaml_with_warnings(c: &Collection) -> Exported {
    let mut e = openapi_with_warnings(c);
    if let Ok(v) = serde_json::from_str::<Value>(&e.text) {
        match serde_saphyr::to_string(&v) {
            Ok(y) => e.text = y,
            Err(err) => e
                .warnings
                .push(format!("YAML serialization failed, JSON written: {err}")),
        }
    }
    e
}

fn walk<'a>(c: &'a Collection, f: &'a Folder, stack: &mut Vec<&'a Auth>, cx: &mut Cx) {
    let pushed = !f.auth.is_inherit() && !f.path.is_empty();
    if pushed {
        stack.push(&f.auth);
    }
    for item in &f.items {
        match item {
            Item::Folder(sub) => walk(c, sub, stack, cx),
            Item::Request(r) => {
                let mut effective = stack.last().copied().unwrap_or(&Auth::None);
                if !r.request.auth.is_inherit() {
                    effective = &r.request.auth;
                }
                let global = stack.first().copied().unwrap_or(&Auth::None);
                cx.request(c, &r.request, effective, same_scheme(effective, global));
            }
        }
    }
    if pushed {
        stack.pop();
    }
}

/// Whether two auths map to the same security requirement.
fn same_scheme(a: &Auth, b: &Auth) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
        && match (a, b) {
            (
                Auth::ApiKey {
                    key: k1,
                    location: l1,
                    ..
                },
                Auth::ApiKey {
                    key: k2,
                    location: l2,
                    ..
                },
            ) => k1 == k2 && l1 == l2,
            _ => true,
        }
}

impl Cx {
    fn warn(&mut self, m: String) {
        if !self.warnings.contains(&m) {
            self.warnings.push(m);
        }
    }

    /// Register the security scheme for `auth`; returns its component name.
    fn scheme_for(&mut self, auth: &Auth) -> Option<String> {
        let (name, scheme) = match auth {
            Auth::Basic { .. } => ("basicAuth", json!({"type": "http", "scheme": "basic"})),
            Auth::Bearer { .. } => ("bearerAuth", json!({"type": "http", "scheme": "bearer"})),
            Auth::Digest(_) => ("digestAuth", json!({"type": "http", "scheme": "digest"})),
            Auth::ApiKey { key, location, .. } => (
                "apiKeyAuth",
                json!({
                    "type": "apiKey",
                    "name": key,
                    "in": match location {
                        ApiKeyLocation::Header => "header",
                        ApiKeyLocation::Query => "query",
                    },
                }),
            ),
            Auth::OAuth2(o) => {
                let scopes: Map<String, Value> = o
                    .scope
                    .as_deref()
                    .unwrap_or("")
                    .split_whitespace()
                    .map(|s| (s.to_owned(), Value::String(String::new())))
                    .collect();
                let auth_url = o.auth_url.clone().unwrap_or_default();
                let flows = match o.grant {
                    OAuth2Grant::ClientCredentials => json!({"clientCredentials":
                        {"tokenUrl": o.token_url, "scopes": scopes}}),
                    OAuth2Grant::Password => json!({"password":
                        {"tokenUrl": o.token_url, "scopes": scopes}}),
                    OAuth2Grant::Implicit => json!({"implicit":
                        {"authorizationUrl": auth_url, "scopes": scopes}}),
                    _ => json!({"authorizationCode": {"authorizationUrl": auth_url,
                        "tokenUrl": o.token_url, "scopes": scopes}}),
                };
                ("oauth2Auth", json!({"type": "oauth2", "flows": flows}))
            }
            Auth::Inherit | Auth::None => return None,
            _ => {
                self.warn("an auth type with no OpenAPI equivalent was omitted".into());
                return None;
            }
        };
        self.schemes.entry(name.to_owned()).or_insert(scheme);
        Some(name.to_owned())
    }

    fn request(&mut self, c: &Collection, r: &Request, auth: &Auth, same_as_global: bool) {
        let (base, raw_path) = split_url(&r.url);
        if let Some(b) = base.and_then(|b| resolve_base(c, &b))
            && !self.servers.contains(&b)
        {
            self.servers.push(b);
        }
        let (path, path_names) = to_template(&raw_path);
        let method = r.method.to_ascii_lowercase();
        if !matches!(
            method.as_str(),
            "get" | "put" | "post" | "delete" | "options" | "head" | "patch" | "trace"
        ) {
            self.warn(format!(
                "{}: method {} is not representable in OpenAPI; skipped",
                r.name, r.method
            ));
            return;
        }

        let mut parameters: Vec<Value> = Vec::new();
        for name in &path_names {
            let declared = r.path_vars.iter().find(|v| &sanitize(&v.key) == name);
            let mut p = json!({
                "name": name, "in": "path", "required": true,
                "schema": {"type": "string"},
            });
            if let Some(v) = declared {
                if let Some(d) = &v.description {
                    p["description"] = d.clone().into();
                }
                if !v.value.is_empty() && !v.value.contains("{{") {
                    p["example"] = v.value.clone().into();
                }
            }
            parameters.push(p);
        }
        for kv in &r.params {
            parameters.push(kv_param(kv, "query", &decode(&kv.key), decode(&kv.value)));
        }
        for kv in &r.headers {
            let k = kv.key.to_ascii_lowercase();
            if matches!(k.as_str(), "content-type" | "accept" | "authorization") {
                continue;
            }
            parameters.push(kv_param(kv, "header", &kv.key, kv.value.clone()));
        }

        let mut op = Map::new();
        op.insert("summary".into(), r.name.clone().into());
        if let Some(d) = &r.docs {
            op.insert("description".into(), d.clone().into());
        }
        if !parameters.is_empty() {
            op.insert("parameters".into(), Value::Array(parameters));
        }
        if let Some(rb) = request_body(r) {
            op.insert("requestBody".into(), rb);
        }
        op.insert("responses".into(), responses(r));
        if !same_as_global {
            match self.scheme_for(auth) {
                Some(n) => {
                    op.insert("security".into(), json!([{ n: [] }]));
                }
                None if matches!(auth, Auth::None) => {
                    op.insert("security".into(), json!([]));
                }
                None => {}
            }
        }

        let ops = self.paths.entry(path).or_default();
        match ops.get_mut(&method) {
            Some(Value::Object(existing)) => merge_op(existing, op),
            _ => {
                ops.insert(method, Value::Object(op));
            }
        }
    }
}

/// Responses for `r`. Saved examples are not part of the model yet, so every
/// request documents a single generic response.
fn responses(_r: &Request) -> Value {
    json!({ "default": { "description": "Response" } })
}

fn kv_param(kv: &KeyValue, loc: &str, name: &str, value: String) -> Value {
    let mut p = json!({
        "name": name, "in": loc, "required": kv.enabled,
        "schema": {"type": "string"},
    });
    if let Some(d) = &kv.description {
        p["description"] = d.clone().into();
    }
    if !value.is_empty() && !value.contains("{{") {
        p["example"] = value.into();
    }
    p
}

fn merge_op(existing: &mut Map<String, Value>, new: Map<String, Value>) {
    for (k, v) in new {
        match (k.as_str(), existing.get_mut(&k)) {
            ("parameters", Some(Value::Array(have))) => {
                if let Value::Array(add) = v {
                    for p in add {
                        let key = |p: &Value| (p["name"].clone(), p["in"].clone());
                        if !have.iter().any(|h| key(h) == key(&p)) {
                            have.push(p);
                        }
                    }
                }
            }
            ("requestBody", Some(Value::Object(have))) => {
                if let (Some(Value::Object(hc)), Some(Value::Object(ac))) =
                    (have.get_mut("content"), v.get("content"))
                {
                    for (mime, m) in ac {
                        hc.entry(mime.clone()).or_insert_with(|| m.clone());
                    }
                }
            }
            (_, Some(_)) => {}
            (_, None) => {
                existing.insert(k, v);
            }
        }
    }
}

fn request_body(r: &Request) -> Option<Value> {
    let (mime, mut media): (String, Value) = match &r.body {
        Body::None => return None,
        Body::Json { text } => match serde_json::from_str::<Value>(text) {
            Ok(v) => (
                "application/json".into(),
                json!({"schema": infer(&v), "example": v}),
            ),
            Err(_) => ("application/json".into(), json!({"schema": {}})),
        },
        Body::Raw { text, content_type } => {
            let m = content_type
                .clone()
                .unwrap_or_else(|| "text/plain".to_owned());
            let m = m
                .split(';')
                .next()
                .unwrap_or("text/plain")
                .trim()
                .to_owned();
            let mut media = json!({"schema": {"type": "string"}});
            if !text.is_empty() && !text.contains("{{") {
                media["example"] = text.clone().into();
            }
            (m, media)
        }
        Body::FormUrlencoded { fields } => {
            let props: Map<String, Value> = fields
                .iter()
                .map(|f| (f.key.clone(), json!({"type": "string"})))
                .collect();
            (
                "application/x-www-form-urlencoded".into(),
                json!({"schema": {"type": "object", "properties": props}}),
            )
        }
        Body::Multipart { parts } => {
            let props: Map<String, Value> = parts
                .iter()
                .map(|p| {
                    let s = if p.file.is_some() {
                        json!({"type": "string", "format": "binary"})
                    } else {
                        json!({"type": "string"})
                    };
                    (p.key.clone(), s)
                })
                .collect();
            (
                "multipart/form-data".into(),
                json!({"schema": {"type": "object", "properties": props}}),
            )
        }
        Body::Graphql { .. } => (
            "application/json".into(),
            json!({"schema": {"type": "object", "properties": {
                "query": {"type": "string"},
                "variables": {"type": "object"},
            }, "required": ["query"]}}),
        ),
        Body::Binary { .. } => (
            "application/octet-stream".into(),
            json!({"schema": {"type": "string", "format": "binary"}}),
        ),
    };
    if media.get("schema").is_none() {
        media["schema"] = json!({});
    }
    Some(json!({ "content": { mime: media } }))
}

/// Infer a JSON Schema from an example value.
fn infer(v: &Value) -> Value {
    match v {
        Value::Null => json!({"type": "null"}),
        Value::Bool(_) => json!({"type": "boolean"}),
        Value::Number(n) if n.is_f64() => json!({"type": "number"}),
        Value::Number(_) => json!({"type": "integer"}),
        Value::String(_) => json!({"type": "string"}),
        Value::Array(a) => match a.first() {
            Some(first) => json!({"type": "array", "items": infer(first)}),
            None => json!({"type": "array"}),
        },
        Value::Object(o) => {
            let props: Map<String, Value> = o.iter().map(|(k, v)| (k.clone(), infer(v))).collect();
            let mut s = json!({"type": "object", "properties": props});
            if !o.is_empty() {
                s["required"] = o.keys().cloned().collect::<Vec<_>>().into();
            }
            s
        }
    }
}

/// Split a request URL into its base (`{{var}}` or `scheme://host`) and path.
fn split_url(url: &str) -> (Option<String>, String) {
    let url = url.split(['?', '#']).next().unwrap_or(url);
    let (base, rest) = if url.starts_with("{{") {
        match url.find("}}") {
            Some(i) => (Some(url[..i + 2].to_owned()), &url[i + 2..]),
            None => (None, url),
        }
    } else if let Some(i) = url.find("://") {
        let after = i + 3;
        match url[after..].find('/') {
            Some(j) => (Some(url[..after + j].to_owned()), &url[after + j..]),
            None => (Some(url.to_owned()), ""),
        }
    } else {
        (None, url)
    };
    let path = if rest.starts_with('/') {
        rest.to_owned()
    } else {
        format!("/{rest}")
    };
    (base, path)
}

/// Server URL for a base: a literal origin, or a collection variable's value.
fn resolve_base(c: &Collection, base: &str) -> Option<String> {
    let Some(name) = base.strip_prefix("{{").and_then(|b| b.strip_suffix("}}")) else {
        return Some(base.to_owned());
    };
    let name = name.trim();
    let from_meta = c.meta.variables.iter().find(|v| v.key == name);
    let from_env = c
        .environments
        .iter()
        .flat_map(|e| e.variables.iter())
        .find(|v| v.key == name);
    let v = from_meta.or(from_env)?;
    let value = v.value.trim_end_matches('/');
    (!value.is_empty() && !value.contains("{{")).then(|| value.to_owned())
}

/// Convert `:param` and `{{var}}` path syntax to `{param}`; returns the
/// template and the parameter names in order.
fn to_template(path: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(path.len());
    let mut names: Vec<String> = Vec::new();
    let mut push = |out: &mut String, name: String| {
        out.push('{');
        out.push_str(&name);
        out.push('}');
        if !names.contains(&name) {
            names.push(name);
        }
    };
    let chars: Vec<char> = path.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '{' && next == Some('{') {
            if let Some(end) = find_close(&chars, i + 2) {
                let inner: String = chars[i + 2..end].iter().collect();
                push(&mut out, sanitize(inner.trim()));
                i = end + 2;
                continue;
            }
        } else if c == '{' {
            if let Some(end) = chars[i..].iter().position(|&x| x == '}') {
                let inner: String = chars[i + 1..i + end].iter().collect();
                push(&mut out, sanitize(&inner));
                i += end + 1;
                continue;
            }
        } else if c == ':' && (i == 0 || chars[i - 1] == '/') {
            let end = chars[i + 1..]
                .iter()
                .position(|x| !(x.is_ascii_alphanumeric() || *x == '_' || *x == '-'))
                .map_or(chars.len(), |p| i + 1 + p);
            if end > i + 1 {
                let name: String = chars[i + 1..end].iter().collect();
                push(&mut out, name);
                i = end;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    (out, names)
}

fn find_close(chars: &[char], from: usize) -> Option<usize> {
    (from..chars.len().saturating_sub(1)).find(|&j| chars[j] == '}' && chars[j + 1] == '}')
}

fn sanitize(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() { "param".into() } else { s }
}

fn decode(s: &str) -> String {
    let probe = format!("k={s}");
    url::form_urlencoded::parse(probe.as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Importer, openapi::OpenApiImporter};
    use rigel_model::{CollectionMeta, Variable};

    fn coll(reqs: Vec<Request>) -> Collection {
        let mut c = crate::empty_collection("API");
        c.meta = CollectionMeta {
            variables: vec![Variable {
                key: "baseUrl".into(),
                value: "https://api.example.com/".into(),
                secret: false,
                enabled: true,
                description: None,
                ..Default::default()
            }],
            ..c.meta
        };
        c.root.items = reqs
            .into_iter()
            .enumerate()
            .map(|(i, request)| {
                Item::Request(rigel_model::RequestItem {
                    path: format!("r{i}.req.toml"),
                    request,
                })
            })
            .collect();
        c
    }

    fn doc(c: &Collection) -> Value {
        serde_json::from_str(&openapi(c)).unwrap()
    }

    #[test]
    fn paths_params_and_merge() {
        let mut a = Request::new("Get user", "GET", "{{baseUrl}}/users/:id");
        a.params = vec![KeyValue::new("verbose", "true")];
        a.path_vars = vec![KeyValue::new("id", "7")];
        let mut b = Request::new("Get user 2", "GET", "{{baseUrl}}/users/{{id}}");
        b.headers = vec![KeyValue::new("X-Trace", "1")];
        let d = doc(&coll(vec![a, b]));
        assert_eq!(d["openapi"], "3.1.0");
        assert_eq!(d["servers"][0]["url"], "https://api.example.com");
        let op = &d["paths"]["/users/{id}"]["get"];
        assert_eq!(d["paths"].as_object().unwrap().len(), 1);
        let params = op["parameters"].as_array().unwrap();
        let names: Vec<_> = params.iter().map(|p| p["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["id", "verbose", "X-Trace"]);
        assert_eq!(params[0]["in"], "path");
        assert_eq!(params[0]["example"], "7");
    }

    #[test]
    fn json_body_schema_inferred() {
        let mut r = Request::new("Create", "POST", "{{baseUrl}}/items");
        r.body = Body::Json {
            text: r#"{"name":"a","qty":2,"price":1.5,"tags":["x"],"ok":true}"#.into(),
        };
        let d = doc(&coll(vec![r]));
        let s =
            &d["paths"]["/items"]["post"]["requestBody"]["content"]["application/json"]["schema"];
        assert_eq!(s["properties"]["qty"]["type"], "integer");
        assert_eq!(s["properties"]["price"]["type"], "number");
        assert_eq!(s["properties"]["tags"]["items"]["type"], "string");
        assert_eq!(s["required"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn security_schemes() {
        let mut b = Request::new("B", "GET", "{{baseUrl}}/b");
        b.auth = Auth::None;
        let mut cr = Request::new("C", "GET", "{{baseUrl}}/c");
        cr.auth = Auth::ApiKey {
            key: "X-Key".into(),
            value: "hunter2".into(),
            location: ApiKeyLocation::Header,
        };
        let mut c = coll(vec![Request::new("A", "GET", "{{baseUrl}}/a"), b, cr]);
        c.meta.auth = Auth::Bearer {
            token: "s3cr3t".into(),
        };
        let text = openapi(&c);
        assert!(!text.contains("s3cr3t") && !text.contains("hunter2"));
        let d: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(d["security"][0]["bearerAuth"], json!([]));
        assert_eq!(
            d["components"]["securitySchemes"]["apiKeyAuth"]["name"],
            "X-Key"
        );
        assert_eq!(d["paths"]["/b"]["get"]["security"], json!([]));
        assert_eq!(
            d["paths"]["/c"]["get"]["security"][0]["apiKeyAuth"],
            json!([])
        );
        assert!(d["paths"]["/a"]["get"].get("security").is_none());
    }

    #[test]
    fn round_trips_through_importer() {
        let mut a = Request::new("List", "GET", "{{baseUrl}}/users/:id/posts");
        a.params = vec![KeyValue::new("page", "1")];
        a.path_vars = vec![KeyValue::new("id", "")];
        let mut b = Request::new("Create", "POST", "{{baseUrl}}/users");
        b.body = Body::Json {
            text: r#"{"n":1}"#.into(),
        };
        let c = coll(vec![a, b]);
        let back = OpenApiImporter.import(&openapi(&c)).unwrap();
        let flat = back.collection.flatten();
        assert_eq!(flat.len(), 2);
        let find = |m: &str| {
            flat.iter()
                .map(|(_, r)| &r.request)
                .find(|r| r.method == m)
                .unwrap()
        };
        let get = find("GET");
        assert_eq!(get.url, "{{baseUrl}}/users/:id/posts");
        assert_eq!(get.params[0].key, "page");
        assert_eq!(get.path_vars[0].key, "id");
        let post = find("POST");
        assert_eq!(post.url, "{{baseUrl}}/users");
        assert!(matches!(post.body, Body::Json { .. }));
    }

    #[test]
    fn template_conversion() {
        let (t, n) = to_template("/a/:id/b/{{x y}}/c/{z}");
        assert_eq!(t, "/a/{id}/b/{x_y}/c/{z}");
        assert_eq!(n, ["id", "x_y", "z"]);
    }

    #[test]
    fn empty_collection_is_valid() {
        let d = doc(&coll(vec![]));
        assert_eq!(d["paths"], json!({}));
    }
}
