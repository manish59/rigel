//! RAML 1.0 importer: resources (nested), methods, parameters, bodies with
//! examples, traits and resource types (simple cases) and security schemes.
//!
//! `!include` files are read only through [`RamlImporter::import_file`] /
//! [`RamlImporter::import_with_base`], confined to the importing directory.

use std::path::{Path, PathBuf};

use rigel_model::{
    ApiKeyLocation, Auth, Body, Item, KeyValue, MultipartPart, OAuth2Auth, OAuth2Grant, Request,
    Variable,
};
use serde_json::{Map, Value, json};

use crate::tree::{Sandbox, number_items, place, warn};
use crate::{ImportError, Imported, Importer, empty_collection};

/// Importer for RAML 1.0 API descriptions.
pub struct RamlImporter;

const METHODS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "options"];
const INCLUDE_MARK: &str = "__rigel_include__:";
const MAX_INCLUDE_DEPTH: usize = 4;
const MAX_TYPE_DEPTH: usize = 5;

fn invalid(message: impl Into<String>) -> ImportError {
    ImportError::Invalid {
        format: "raml",
        message: message.into(),
    }
}

impl Importer for RamlImporter {
    fn id(&self) -> &'static str {
        "raml"
    }

    fn detect(&self, input: &str) -> bool {
        input.trim_start().starts_with("#%RAML")
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        self.import_with_base(input, None)
    }
}

impl RamlImporter {
    /// Import `input`; `!include` files resolve inside `base_dir`.
    pub fn import_with_base(
        &self,
        input: &str,
        base_dir: Option<&Path>,
    ) -> Result<Imported, ImportError> {
        if !self.detect(input) {
            return Err(invalid("missing `#%RAML 1.0` header"));
        }
        if !input.trim_start().starts_with("#%RAML 1.0") {
            return Err(invalid("only RAML 1.0 is supported"));
        }
        let mut warnings = Vec::new();
        let sb = Sandbox::new(base_dir);
        let dir = base_dir.and_then(|d| d.canonicalize().ok());
        let mut doc = parse_yaml(input).map_err(invalid)?;
        resolve_includes(&mut doc, &sb, dir.as_deref(), 0, &mut warnings);
        let Value::Object(root) = doc else {
            return Err(invalid("top-level value is not a mapping"));
        };
        let mut cx = Cx {
            root: &root,
            warnings,
            media: root
                .get("mediaType")
                .and_then(first_str)
                .unwrap_or_else(|| "application/json".into()),
        };
        Ok(cx.convert())
    }

    /// Read and import a RAML file; includes resolve next to it.
    pub fn import_file(&self, path: &Path) -> Result<Imported, ImportError> {
        let text = std::fs::read_to_string(path).map_err(|e| invalid(e.to_string()))?;
        self.import_with_base(&text, path.parent())
    }
}

fn parse_yaml(input: &str) -> Result<Value, String> {
    // `!include` is a YAML tag the parser would reject; turn it into a marker string.
    let mut text = String::with_capacity(input.len());
    for line in input.lines() {
        match line.find("!include") {
            Some(at) => {
                let path = line[at + 8..].trim();
                text.push_str(&line[..at]);
                text.push_str(&format!("\"{INCLUDE_MARK}{path}\"\n"));
            }
            None => {
                text.push_str(line);
                text.push('\n');
            }
        }
    }
    serde_saphyr::from_str::<Value>(&text).map_err(|e| e.to_string())
}

fn resolve_includes(
    v: &mut Value,
    sb: &Sandbox,
    dir: Option<&Path>,
    depth: usize,
    warnings: &mut Vec<String>,
) {
    match v {
        Value::String(s) if s.starts_with(INCLUDE_MARK) => {
            let rel = s[INCLUDE_MARK.len()..].to_owned();
            *v = load_include(&rel, sb, dir, depth, warnings).unwrap_or(Value::Null);
        }
        Value::Array(a) => {
            for x in a {
                resolve_includes(x, sb, dir, depth, warnings);
            }
        }
        Value::Object(o) => {
            for (_, x) in o.iter_mut() {
                resolve_includes(x, sb, dir, depth, warnings);
            }
        }
        _ => {}
    }
}

fn load_include(
    rel: &str,
    sb: &Sandbox,
    dir: Option<&Path>,
    depth: usize,
    warnings: &mut Vec<String>,
) -> Option<Value> {
    if depth >= MAX_INCLUDE_DEPTH {
        warn(
            warnings,
            format!("`!include {rel}` is nested too deeply; skipped"),
        );
        return None;
    }
    let from = dir.unwrap_or_else(|| Path::new("."));
    let path: PathBuf = match sb.resolve(from, rel) {
        Ok(p) => p,
        Err(e) => {
            warn(warnings, format!("!include: {e}"));
            return None;
        }
    };
    let text = match sb.read(&path) {
        Ok(t) => t,
        Err(e) => {
            warn(warnings, format!("!include `{rel}`: {e}"));
            return None;
        }
    };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    match ext.as_str() {
        "raml" | "yaml" | "yml" => match parse_yaml(&text) {
            Ok(mut v) => {
                let parent = path.parent().map(Path::to_path_buf);
                resolve_includes(&mut v, sb, parent.as_deref(), depth + 1, warnings);
                Some(v)
            }
            Err(e) => {
                warn(warnings, format!("!include `{rel}`: {e}"));
                None
            }
        },
        "json" => serde_json::from_str(&text)
            .map_err(|e| warn(warnings, format!("!include `{rel}`: {e}")))
            .ok(),
        _ => Some(Value::String(text)),
    }
}

fn first_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => a.first().and_then(first_str),
        _ => None,
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn is_method_key(k: &str) -> Option<&str> {
    let k = k.strip_suffix('?').unwrap_or(k);
    METHODS.contains(&k).then_some(k)
}

/// Add every key of `src` missing in `dst` (objects merge recursively).
fn merge_missing(dst: &mut Value, src: &Value) {
    match (dst, src) {
        (Value::Object(d), Value::Object(s)) => {
            for (k, v) in s {
                match d.get_mut(k) {
                    Some(existing) => merge_missing(existing, v),
                    None => {
                        d.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (d @ Value::Null, s) => *d = s.clone(),
        _ => {}
    }
}

fn substitute(v: &Value, params: &Map<String, Value>) -> Value {
    let mut s = v.to_string();
    for (k, val) in params {
        s = s.replace(&format!("<<{k}>>"), text(val).replace('"', "\\\"").as_str());
    }
    serde_json::from_str(&s).unwrap_or_else(|_| v.clone())
}

struct Cx<'a> {
    root: &'a Map<String, Value>,
    warnings: Vec<String>,
    media: String,
}

/// Parameters in effect while expanding a resource.
struct Frame {
    path: String,
    name: String,
    uri_params: Map<String, Value>,
}

impl Cx<'_> {
    fn convert(&mut self) -> Imported {
        let title = self
            .root
            .get("title")
            .map_or_else(|| "RAML API".to_owned(), text);
        let mut c = empty_collection(title);
        c.meta.description = self
            .root
            .get("description")
            .map(text)
            .filter(|d| !d.is_empty());
        let version = self.root.get("version").map(text).unwrap_or_default();
        let mut base = self
            .root
            .get("baseUri")
            .map_or_else(|| "http://localhost".to_owned(), text)
            .replace("{version}", &version);
        let bup = self
            .root
            .get("baseUriParameters")
            .and_then(Value::as_object);
        let mut variables = Vec::new();
        for name in template_names(&base) {
            let default = bup
                .and_then(|m| m.get(&name))
                .map(param_value)
                .unwrap_or_default();
            variables.push(var(&name, &default));
        }
        base = base.replace('{', "{{").replace('}', "}}");
        variables.push(var("baseUri", &base));
        if let Some(Value::Array(docs)) = self.root.get("documentation") {
            let md: Vec<String> = docs
                .iter()
                .map(|d| {
                    format!(
                        "## {}\n\n{}",
                        d.get("title").map(text).unwrap_or_default(),
                        d.get("content").map(text).unwrap_or_default()
                    )
                })
                .collect();
            let joined = md.join("\n\n");
            let desc = c.meta.description.take().unwrap_or_default();
            c.meta.description =
                Some(format!("{desc}\n\n{joined}").trim().to_owned()).filter(|s| !s.is_empty());
        }
        if self.root.contains_key("uses") {
            warn(
                &mut self.warnings,
                "`uses` libraries are not resolved; types from libraries are missing",
            );
        }
        if self.root.keys().any(|k| k.starts_with('(')) {
            warn(&mut self.warnings, "annotations are ignored");
        }
        if let Some(sb) = self.root.get("securedBy") {
            let a = self.secured(sb).unwrap_or(Auth::None);
            c.meta.auth = a.clone();
            c.root.auth = a;
        }
        let mut items = Vec::new();
        for (k, v) in self.root {
            if k.starts_with('/') {
                self.resource(
                    k,
                    v,
                    &Frame {
                        path: String::new(),
                        name: String::new(),
                        uri_params: Map::new(),
                    },
                    &[],
                    &mut items,
                );
            }
        }
        if items.is_empty() {
            return Imported {
                collection: c,
                variables,
                warnings: {
                    let mut w = std::mem::take(&mut self.warnings);
                    warn(&mut w, "no resources found");
                    w
                },
            };
        }
        number_items(&mut items);
        c.root.items = items;
        Imported {
            collection: c,
            warnings: std::mem::take(&mut self.warnings),
            variables,
        }
    }

    fn lookup(&self, section: &str, name: &str) -> Option<&Value> {
        self.root.get(section)?.get(name)
    }

    /// Resource: its methods go in `out`, nested resources in a folder.
    fn resource(
        &mut self,
        key: &str,
        node: &Value,
        parent: &Frame,
        folders: &[String],
        out: &mut Vec<Item>,
    ) {
        let path = format!("{}{key}", parent.path);
        let name = key
            .trim_start_matches('/')
            .split('/')
            .next_back()
            .unwrap_or("")
            .trim_matches(|c| c == '{' || c == '}')
            .to_owned();
        let mut uri_params = parent.uri_params.clone();
        let mut node = node.clone();
        if node.is_null() {
            node = json!({});
        }
        let probe = Frame {
            path: path.clone(),
            name: name.clone(),
            uri_params: Map::new(),
        };
        self.apply_resource_type(&mut node, &probe);
        if let Some(u) = node.get("uriParameters").and_then(Value::as_object) {
            uri_params.extend(u.clone());
        }
        let frame = Frame {
            path,
            name,
            uri_params,
        };
        let has_children = node
            .as_object()
            .is_some_and(|o| o.keys().any(|k| k.starts_with('/')));
        let mut inner_folders = folders.to_vec();
        if has_children {
            inner_folders.push(key.to_owned());
        }
        let Some(obj) = node.as_object() else { return };
        let res_traits = obj.get("is").cloned();
        let res_secured = obj.get("securedBy").cloned();
        for (k, v) in obj {
            if let Some(m) = is_method_key(k) {
                let mut req =
                    self.method(m, v, obj, res_traits.as_ref(), res_secured.as_ref(), &frame);
                if req.docs.is_none() {
                    req.docs = obj.get("description").map(text).filter(|d| !d.is_empty());
                }
                place(out, &inner_folders, req);
            }
        }
        for (k, v) in obj {
            if k.starts_with('/') {
                self.resource(k, v, &frame, &inner_folders, out);
            } else if k.starts_with('(') {
                warn(&mut self.warnings, "annotations are ignored");
            }
        }
    }

    fn apply_resource_type(&mut self, node: &mut Value, frame: &Frame) {
        let Some(t) = node.get("type").cloned() else {
            return;
        };
        let (name, args) = match &t {
            Value::String(s) => (s.clone(), Map::new()),
            Value::Object(o) => match o.iter().next() {
                Some((k, v)) => (k.clone(), v.as_object().cloned().unwrap_or_default()),
                None => return,
            },
            _ => return,
        };
        let Some(def) = self.lookup("resourceTypes", &name).cloned() else {
            warn(
                &mut self.warnings,
                format!("resource type `{name}` is not defined"),
            );
            return;
        };
        let mut params = args;
        params.insert("resourcePath".into(), json!(frame.path));
        params.insert("resourcePathName".into(), json!(frame.name));
        let def = substitute(&def, &params);
        if def.to_string().contains("| !") {
            warn(
                &mut self.warnings,
                format!(
                    "resource type `{name}`: parameter functions (`| !singularize`) are not supported"
                ),
            );
        }
        if let Some(o) = node.as_object_mut() {
            o.remove("type");
        }
        // Optional methods (`get?`) from the type apply only when the resource defines them.
        if let (Some(def_obj), Some(node_obj)) = (def.as_object(), node.as_object_mut()) {
            for (k, v) in def_obj {
                let optional = k.ends_with('?');
                let Some(m) = is_method_key(k) else {
                    if !node_obj.contains_key(k) {
                        node_obj.insert(k.clone(), v.clone());
                    } else if let Some(existing) = node_obj.get_mut(k) {
                        merge_missing(existing, v);
                    }
                    continue;
                };
                if optional && !node_obj.contains_key(m) {
                    continue;
                }
                match node_obj.get_mut(m) {
                    Some(existing) => {
                        if let (Some(Value::Array(a)), Some(Value::Array(b))) =
                            (existing.get_mut("is"), v.get("is"))
                        {
                            a.extend(b.iter().cloned());
                        }
                        merge_missing(existing, v);
                    }
                    None => {
                        node_obj.insert(m.to_owned(), v.clone());
                    }
                }
            }
        }
    }

    fn apply_traits(&mut self, method: &mut Value, is: &Value, frame: &Frame) {
        let list: Vec<&Value> = match is {
            Value::Array(a) => a.iter().collect(),
            Value::Null => vec![],
            other => vec![other],
        };
        for t in list {
            let (name, args) = match t {
                Value::String(s) => (s.clone(), Map::new()),
                Value::Object(o) => match o.iter().next() {
                    Some((k, v)) => (k.clone(), v.as_object().cloned().unwrap_or_default()),
                    None => continue,
                },
                _ => continue,
            };
            let Some(def) = self.lookup("traits", &name).cloned() else {
                warn(&mut self.warnings, format!("trait `{name}` is not defined"));
                continue;
            };
            let mut params = args;
            params.insert("resourcePath".into(), json!(frame.path));
            params.insert("resourcePathName".into(), json!(frame.name));
            let def = substitute(&def, &params);
            if def.to_string().contains("<<") {
                warn(
                    &mut self.warnings,
                    format!("trait `{name}`: some `<<parameters>>` could not be resolved"),
                );
            }
            merge_missing(method, &def);
        }
    }

    fn method(
        &mut self,
        m: &str,
        node: &Value,
        resource: &Map<String, Value>,
        res_traits: Option<&Value>,
        res_secured: Option<&Value>,
        frame: &Frame,
    ) -> Request {
        let mut node = if node.is_null() {
            json!({})
        } else {
            node.clone()
        };
        if let Some(is) = node.get("is").cloned() {
            self.apply_traits(&mut node, &is, frame);
        }
        if let Some(is) = res_traits {
            self.apply_traits(&mut node, is, frame);
        }
        let method = m.to_uppercase();
        let name = node
            .get("displayName")
            .map(text)
            .unwrap_or_else(|| format!("{method} {}", frame.path));
        let (url_path, mut path_vars) = path_to_url(&frame.path);
        let _ = resource;
        for pv in &mut path_vars {
            if let Some(p) = frame.uri_params.get(&pv.key) {
                pv.value = param_value(p);
            }
        }
        let mut req = Request::new(name, method, format!("{{{{baseUri}}}}{url_path}"));
        req.path_vars = path_vars;
        if let Some(q) = node.get("queryParameters").and_then(Value::as_object) {
            for (k, p) in q {
                let mut kv = KeyValue::new(k.trim_end_matches('?'), param_value(p));
                kv.enabled = param_required(k, p);
                kv.description = p.get("description").map(text);
                req.params.push(kv);
            }
        }
        if let Some(h) = node.get("headers").and_then(Value::as_object) {
            for (k, p) in h {
                let mut kv = KeyValue::new(k.trim_end_matches('?'), param_value(p));
                kv.enabled = param_required(k, p);
                kv.description = p.get("description").map(text);
                req.headers.push(kv);
            }
        }
        if let Some(b) = node.get("body") {
            self.body(b, &mut req);
        }
        let secured = node.get("securedBy").or(res_secured);
        if let Some(s) = secured {
            if let Some(a) = self.secured(s) {
                req.auth = a;
            } else {
                req.auth = Auth::None;
            }
            self.security_params(s, &mut req);
        }
        let mut docs = node.get("description").map(text).unwrap_or_default();
        if node.get("responses").is_some() {
            warn(
                &mut self.warnings,
                "responses are not imported as saved examples",
            );
        }
        if let Some(d) = node
            .get("displayName")
            .map(text)
            .filter(|_| docs.is_empty())
        {
            docs = d;
        }
        req.docs = Some(docs).filter(|d| !d.is_empty());
        req
    }

    fn body(&mut self, b: &Value, req: &mut Request) {
        let Some(obj) = b.as_object() else { return };
        // Either `{ media/type: {...} }` or a direct type declaration.
        let media_keys: Vec<&String> = obj.keys().filter(|k| k.contains('/')).collect();
        let (media, decl) = match media_keys.first() {
            Some(k) => ((*k).clone(), obj[*k].clone()),
            None => (self.media.clone(), b.clone()),
        };
        let decl = if decl.is_null() { json!({}) } else { decl };
        let example = declared_example(&decl);
        let lower = media.to_lowercase();
        if lower.contains("x-www-form-urlencoded") || lower.contains("multipart/form-data") {
            let props = decl
                .get("properties")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if lower.contains("multipart") {
                req.body = Body::Multipart {
                    parts: props
                        .iter()
                        .map(|(k, p)| MultipartPart {
                            key: k.trim_end_matches('?').to_owned(),
                            value: param_value(p),
                            file: None,
                            enabled: true,
                            ..MultipartPart::text("", "")
                        })
                        .collect(),
                };
            } else {
                req.body = Body::FormUrlencoded {
                    fields: props
                        .iter()
                        .map(|(k, p)| KeyValue::new(k.trim_end_matches('?'), param_value(p)))
                        .collect(),
                };
            }
            return;
        }
        if lower.contains("json") {
            let sample = example.or_else(|| self.sample(&decl, 0));
            if decl.get("schema").is_some() && sample.is_none() {
                warn(
                    &mut self.warnings,
                    "JSON schema bodies without an example are not sampled",
                );
            }
            let text = sample.map_or_else(String::new, |v| match v {
                Value::String(s) if serde_json::from_str::<Value>(&s).is_ok() => s,
                other => serde_json::to_string_pretty(&other).unwrap_or_default(),
            });
            req.body = Body::Json { text };
            return;
        }
        let text_body = example.map(|v| match v {
            Value::String(s) => s,
            other => other.to_string(),
        });
        req.body = match text_body {
            Some(t) => Body::Raw {
                text: t,
                content_type: Some(media),
            },
            None => {
                req.headers.push(KeyValue::new("Content-Type", media));
                Body::None
            }
        };
    }

    /// Placeholder JSON value for a RAML type declaration.
    fn sample(&mut self, decl: &Value, depth: usize) -> Option<Value> {
        if depth > MAX_TYPE_DEPTH {
            return Some(Value::Null);
        }
        if let Some(e) = declared_example(decl) {
            return Some(e);
        }
        let ty = decl
            .get("type")
            .or_else(|| decl.get("schema"))
            .map(|t| match t {
                Value::String(s) => s.clone(),
                _ => "object".to_owned(),
            })
            .unwrap_or_else(|| {
                if decl.get("properties").is_some() {
                    "object".into()
                } else {
                    "string".into()
                }
            });
        if let Some(props) = decl.get("properties").and_then(Value::as_object) {
            let mut m = Map::new();
            for (k, p) in props {
                let v = self.sample(
                    &if p.is_object() {
                        p.clone()
                    } else {
                        json!({ "type": p })
                    },
                    depth + 1,
                );
                m.insert(k.trim_end_matches('?').to_owned(), v.unwrap_or(Value::Null));
            }
            return Some(Value::Object(m));
        }
        if let Some(inner) = ty.strip_suffix("[]") {
            let item = self.sample(&json!({ "type": inner }), depth + 1)?;
            return Some(json!([item]));
        }
        if ty == "array" {
            let item = decl
                .get("items")
                .and_then(|i| {
                    self.sample(
                        &if i.is_object() {
                            i.clone()
                        } else {
                            json!({ "type": i })
                        },
                        depth + 1,
                    )
                })
                .unwrap_or(json!("string"));
            return Some(json!([item]));
        }
        match ty.as_str() {
            "string" | "any" => Some(json!("string")),
            "integer" => Some(json!(0)),
            "number" => Some(json!(0.0)),
            "boolean" => Some(json!(false)),
            "nil" | "null" => Some(Value::Null),
            "datetime" | "datetime-only" => Some(json!("2024-01-01T00:00:00Z")),
            "date-only" => Some(json!("2024-01-01")),
            "time-only" => Some(json!("00:00:00")),
            "object" => Some(json!({})),
            named if named.trim_start().starts_with('{') || named.trim_start().starts_with('<') => {
                None
            }
            named => match self.lookup("types", named).cloned() {
                Some(t) => self.sample(&t, depth + 1),
                None => {
                    warn(&mut self.warnings, format!("type `{named}` is not defined"));
                    Some(json!("string"))
                }
            },
        }
    }

    /// Map a `securedBy` list to an auth config (`None` = no scheme applies).
    fn secured(&mut self, sb: &Value) -> Option<Auth> {
        let first = match sb {
            Value::Array(a) => a.iter().find(|x| !x.is_null()),
            Value::Null => None,
            other => Some(other),
        }?;
        let name = match first {
            Value::String(s) => s.clone(),
            Value::Object(o) => o.keys().next()?.clone(),
            _ => return None,
        };
        let Some(scheme) = self.lookup("securitySchemes", &name).cloned() else {
            warn(
                &mut self.warnings,
                format!("security scheme `{name}` is not defined"),
            );
            return None;
        };
        let ty = scheme.get("type").map(text).unwrap_or_default();
        let settings = scheme.get("settings").cloned().unwrap_or(Value::Null);
        match ty.as_str() {
            "Basic Authentication" => Some(Auth::Basic {
                username: "{{username}}".into(),
                password: "{{password}}".into(),
            }),
            "Digest Authentication" => Some(Auth::Digest(rigel_model::DigestAuth {
                username: "{{username}}".into(),
                password: "{{password}}".into(),
            })),
            "OAuth 2.0" => {
                let grants = settings
                    .get("authorizationGrants")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(text).collect::<Vec<_>>())
                    .unwrap_or_default();
                let grant = match grants.first().map(String::as_str) {
                    Some("authorization_code") => OAuth2Grant::AuthorizationCode,
                    Some("implicit") => OAuth2Grant::Implicit,
                    Some("password") => OAuth2Grant::Password,
                    _ => OAuth2Grant::ClientCredentials,
                };
                let scopes = settings
                    .get("scopes")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(text).collect::<Vec<_>>().join(" "))
                    .filter(|s| !s.is_empty());
                Some(Auth::OAuth2(OAuth2Auth {
                    grant,
                    token_url: settings.get("accessTokenUri").map(text).unwrap_or_default(),
                    auth_url: settings.get("authorizationUri").map(text),
                    client_id: "{{clientId}}".into(),
                    client_secret: "{{clientSecret}}".into(),
                    scope: scopes,
                    ..OAuth2Auth::default()
                }))
            }
            "Pass Through" => {
                let db = scheme.get("describedBy");
                if let Some(h) = db.and_then(|d| d.get("headers")).and_then(Value::as_object)
                    && let Some(k) = h.keys().next()
                {
                    return Some(Auth::ApiKey {
                        key: k.trim_end_matches('?').to_owned(),
                        value: "{{apiKey}}".into(),
                        location: ApiKeyLocation::Header,
                    });
                }
                if let Some(q) = db
                    .and_then(|d| d.get("queryParameters"))
                    .and_then(Value::as_object)
                    && let Some(k) = q.keys().next()
                {
                    return Some(Auth::ApiKey {
                        key: k.trim_end_matches('?').to_owned(),
                        value: "{{apiKey}}".into(),
                        location: ApiKeyLocation::Query,
                    });
                }
                warn(
                    &mut self.warnings,
                    format!(
                        "security scheme `{name}` (Pass Through) has no header or query parameter"
                    ),
                );
                None
            }
            other => {
                warn(
                    &mut self.warnings,
                    format!(
                        "security scheme `{name}` of type `{other}` is not supported; the request has no auth"
                    ),
                );
                None
            }
        }
    }

    /// Custom schemes (`x-...`) may still describe headers; nothing to add here.
    fn security_params(&mut self, _sb: &Value, _req: &mut Request) {}
}

fn var(key: &str, value: &str) -> Variable {
    Variable {
        key: key.into(),
        value: value.into(),
        secret: false,
        enabled: true,
        description: None,
        ..Default::default()
    }
}

fn template_names(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(a) = rest.find('{') {
        let Some(b) = rest[a..].find('}') else { break };
        out.push(rest[a + 1..a + b].to_owned());
        rest = &rest[a + b + 1..];
    }
    out
}

/// `/users/{id}` -> (`/users/:id`, path variables).
fn path_to_url(path: &str) -> (String, Vec<KeyValue>) {
    let mut vars = Vec::new();
    let mut out = String::new();
    let mut rest = path;
    while let Some(a) = rest.find('{') {
        out.push_str(&rest[..a]);
        let Some(b) = rest[a..].find('}') else { break };
        let name = &rest[a + 1..a + b];
        out.push(':');
        out.push_str(name);
        vars.push(KeyValue::new(name, ""));
        rest = &rest[a + b + 1..];
    }
    out.push_str(rest);
    (out, vars)
}

fn param_required(key: &str, p: &Value) -> bool {
    match p.get("required") {
        Some(Value::Bool(b)) => *b,
        _ => !key.ends_with('?'),
    }
}

fn param_value(p: &Value) -> String {
    p.get("example")
        .map(example_text)
        .or_else(|| p.get("default").map(example_text))
        .or_else(|| {
            p.get("examples")
                .and_then(Value::as_object)
                .and_then(|m| m.values().next())
                .map(example_text)
        })
        .unwrap_or_default()
}

fn example_text(v: &Value) -> String {
    match v.get("value") {
        Some(x) if v.is_object() => text(x),
        _ => text(v),
    }
}

/// The `example`, or first of `examples`, of a type declaration.
fn declared_example(decl: &Value) -> Option<Value> {
    if let Some(e) = decl.get("example") {
        return Some(
            e.get("value")
                .filter(|_| e.is_object() && e.get("value").is_some())
                .unwrap_or(e)
                .clone(),
        );
    }
    let first = decl.get("examples")?.as_object()?.values().next()?;
    Some(
        first
            .get("value")
            .filter(|_| first.is_object())
            .unwrap_or(first)
            .clone(),
    )
}
