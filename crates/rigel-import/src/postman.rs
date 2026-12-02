//! Postman Collection Format v2.0 / v2.1.
//!
//! SPEC: docs/tasks/import-postman.md

use std::collections::HashMap;

use rigel_model::{
    ApiKeyLocation, Auth, AwsSigV4Auth, Body, DigestAuth, Folder, Item, JwtAlgorithm, JwtAuth,
    KeyValue, MultipartPart, OAuth2Auth, OAuth2ClientAuth, OAuth2Grant, Request, RequestItem,
    Script, ScriptLang, Scripts, Variable,
};
use serde_json::Value;

use crate::{ImportError, Imported, Importer, empty_collection};

/// Importer for Postman Collection v2.0 / v2.1 JSON.
pub struct PostmanImporter;

impl Importer for PostmanImporter {
    fn id(&self) -> &'static str {
        "postman"
    }

    fn detect(&self, input: &str) -> bool {
        let head: String = input.chars().take(4096).collect();
        head.trim_start().starts_with('{') && head.contains("schema.getpostman.com")
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        let doc: Value = serde_json::from_str(input).map_err(|e| invalid(e.to_string()))?;
        let obj = doc
            .as_object()
            .ok_or_else(|| invalid("top-level JSON value is not an object"))?;
        let info = obj
            .get("info")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("missing `info` object"))?;
        let items = obj
            .get("item")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("missing `item` array"))?;

        let name = info
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Untitled");
        let mut cx = Cx::default();
        let mut collection = empty_collection(name);

        collection.meta.description = info.get("description").and_then(description);
        collection.meta.variables = obj
            .get("variable")
            .and_then(Value::as_array)
            .map(|vars| vars.iter().filter_map(variable).collect())
            .unwrap_or_default();

        let auth = match obj.get("auth").filter(|a| !a.is_null()) {
            Some(a) => match cx.auth(a, "collection") {
                Auth::Inherit => Auth::None,
                other => other,
            },
            None => Auth::None,
        };
        let scripts = scripts(obj.get("event"));
        collection.meta.auth = auth.clone();
        collection.meta.scripts = scripts.clone();
        collection.root.auth = auth;
        collection.root.scripts = scripts;
        collection.root.items = cx.items(items);

        if cx.examples > 0 {
            cx.warnings.push(format!(
                "{} saved response example(s) were not imported",
                cx.examples
            ));
        }
        Ok(Imported {
            collection,
            warnings: cx.warnings,
        })
    }
}

fn invalid(message: impl Into<String>) -> ImportError {
    ImportError::Invalid {
        format: "postman",
        message: message.into(),
    }
}

#[derive(Default)]
struct Cx {
    warnings: Vec<String>,
    examples: usize,
}

/// Stringify a JSON scalar the way a user would expect to see it.
fn stringify(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).filter(|x| !x.is_null()).map(stringify)
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.is_empty())
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// A description given as a string or `{ content }`.
fn description(v: &Value) -> Option<String> {
    let text = match v {
        Value::String(s) => s.as_str(),
        Value::Object(o) => o.get("content")?.as_str()?,
        _ => return None,
    };
    (!text.is_empty()).then(|| text.to_owned())
}

fn variable(v: &Value) -> Option<Variable> {
    let key = v.get("key").and_then(Value::as_str)?;
    Some(Variable {
        key: key.to_owned(),
        value: v.get("value").map(stringify).unwrap_or_default(),
        secret: false,
        enabled: !flag(v, "disabled"),
    })
}

fn key_values(v: Option<&Value>) -> Vec<KeyValue> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|e| {
                    let key = e.get("key").filter(|k| !k.is_null()).map(stringify)?;
                    Some(KeyValue {
                        key,
                        value: str_of(e, "value").unwrap_or_default(),
                        enabled: !flag(e, "disabled"),
                        description: e.get("description").and_then(description),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn scripts(events: Option<&Value>) -> Scripts {
    let mut out = Scripts::default();
    let Some(events) = events.and_then(Value::as_array) else {
        return out;
    };
    for ev in events {
        if flag(ev, "disabled") {
            continue;
        }
        let Some(code) = ev
            .get("script")
            .and_then(|s| s.get("exec"))
            .map(|e| match e {
                Value::Array(lines) => lines.iter().map(stringify).collect::<Vec<_>>().join("\n"),
                other => stringify(other),
            })
        else {
            continue;
        };
        if code.trim().is_empty() {
            continue;
        }
        let script = Script {
            lang: ScriptLang::Js,
            code,
        };
        match ev.get("listen").and_then(Value::as_str) {
            Some("prerequest") => out.pre_request = Some(script),
            Some("test") => out.tests = Some(script),
            _ => {}
        }
    }
    out
}

/// Auth parameters from either the v2.1 array form or the v2.0 object form.
fn auth_params(auth: &Value, ty: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    match auth.get(ty) {
        Some(Value::Array(list)) => {
            for e in list {
                if let Some(k) = e.get("key").and_then(Value::as_str) {
                    map.insert(
                        k.to_owned(),
                        e.get("value").map(stringify).unwrap_or_default(),
                    );
                }
            }
        }
        Some(Value::Object(o)) => {
            for (k, v) in o {
                map.insert(k.clone(), stringify(v));
            }
        }
        _ => {}
    }
    map
}

/// Parsed URL parts: URL without query/fragment, params, dropped fragment.
type UrlParts = (String, Vec<KeyValue>, Option<String>);

/// Split `raw` into the URL without query or fragment, the `query`
/// key/values (wire form, not decoded) and the fragment (never sent).
fn split_raw(raw: &str) -> UrlParts {
    let (raw, fragment) = match raw.split_once('#') {
        Some((r, f)) => (r, Some(format!("#{f}"))),
        None => (raw, None),
    };
    let Some((base, query)) = raw.split_once('?') else {
        return (raw.to_owned(), vec![], fragment);
    };
    let params = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => KeyValue::new(k, v),
            None => KeyValue::new(p, ""),
        })
        .collect();
    (base.to_owned(), params, fragment)
}

fn join_segments(v: &Value, sep: &str) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|e| match e {
                Value::Object(o) => o.get("value").map(stringify).unwrap_or_default(),
                other => stringify(other),
            })
            .collect::<Vec<_>>()
            .join(sep),
        _ => String::new(),
    }
}

/// Returns the URL parts for a Postman `url` value.
fn url_and_params(url: Option<&Value>) -> UrlParts {
    match url {
        Some(Value::String(s)) => split_raw(s),
        Some(obj @ Value::Object(o)) => {
            let query = obj.get("query").filter(|q| q.is_array());
            let (base, from_raw, fragment) = match o.get("raw").and_then(Value::as_str) {
                Some(raw) => split_raw(raw),
                None => (rebuild_url(obj), vec![], None),
            };
            let params = match query {
                Some(q) => key_values(Some(q)),
                None => from_raw,
            };
            (base, params, fragment)
        }
        _ => (String::new(), vec![], None),
    }
}

fn rebuild_url(u: &Value) -> String {
    let mut out = String::new();
    if let Some(p) = non_empty(str_of(u, "protocol")) {
        out.push_str(&p);
        out.push_str("://");
    }
    if let Some(h) = u.get("host") {
        out.push_str(&join_segments(h, "."));
    }
    if let Some(p) = non_empty(str_of(u, "port")) {
        out.push(':');
        out.push_str(&p);
    }
    if let Some(p) = u.get("path") {
        let path = join_segments(p, "/");
        if !path.is_empty() {
            if !path.starts_with('/') {
                out.push('/');
            }
            out.push_str(&path);
        }
    }
    out
}

impl Cx {
    fn items(&mut self, items: &[Value]) -> Vec<Item> {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let seq = out.len() as u32 + 1;
            if let Some(i) = self.item(item, seq) {
                out.push(i);
            }
        }
        out
    }

    fn item(&mut self, item: &Value, seq: u32) -> Option<Item> {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .unwrap_or("Untitled")
            .to_owned();
        if let Some(children) = item.get("item").and_then(Value::as_array) {
            if item.get("description").and_then(description).is_some() {
                self.warnings
                    .push(format!("folder \"{name}\": description was not imported"));
            }
            let auth = match item.get("auth").filter(|a| !a.is_null()) {
                Some(a) => self.auth(a, &format!("folder \"{name}\"")),
                None => Auth::Inherit,
            };
            return Some(Item::Folder(Folder {
                seq,
                path: String::new(),
                auth,
                scripts: scripts(item.get("event")),
                items: self.items(children),
                name,
            }));
        }
        let Some(req) = item.get("request") else {
            self.warnings.push(format!(
                "item \"{name}\": neither folder nor request, skipped"
            ));
            return None;
        };
        let request = self.request(item, req, name, seq);
        Some(Item::Request(RequestItem {
            path: String::new(),
            request,
        }))
    }

    fn request(&mut self, item: &Value, req: &Value, name: String, seq: u32) -> Request {
        let label = format!("request \"{name}\"");
        if let Some(n) = item.get("response").and_then(Value::as_array) {
            self.examples += n.len();
        }

        let (method, url, params, fragment) = match req {
            Value::String(s) => {
                let (u, p, f) = split_raw(s);
                ("GET".to_owned(), u, p, f)
            }
            _ => {
                let method = non_empty(str_of(req, "method"))
                    .map_or_else(|| "GET".to_owned(), |m| m.to_uppercase());
                let (u, p, f) = url_and_params(req.get("url"));
                (method, u, p, f)
            }
        };
        if let Some(f) = fragment {
            self.warnings
                .push(format!("{label}: URL fragment \"{f}\" dropped"));
        }
        let mut r = Request::new(name, method, url);
        r.seq = seq;
        r.params = params;
        r.scripts = scripts(item.get("event"));
        r.docs = item.get("description").and_then(description);
        if !req.is_object() {
            return r;
        }
        r.headers = key_values(req.get("header"));
        r.body = self.body(req.get("body"), &label);
        r.auth = match req.get("auth").filter(|a| !a.is_null()) {
            Some(a) => self.auth(a, &label),
            None => Auth::Inherit,
        };
        if let Some(d) = req.get("description").and_then(description) {
            r.docs = Some(d);
        }

        for behavior in [
            item.get("protocolProfileBehavior"),
            req.get("protocolProfileBehavior"),
        ]
        .into_iter()
        .flatten()
        {
            if behavior.get("followRedirects").and_then(Value::as_bool) == Some(false) {
                r.settings.follow_redirects = false;
            }
            if behavior.get("strictSSL").and_then(Value::as_bool) == Some(false) {
                r.settings.verify_tls = false;
            }
        }
        r
    }

    fn body(&mut self, body: Option<&Value>, label: &str) -> Body {
        let Some(b) = body.filter(|b| b.is_object()) else {
            return Body::None;
        };
        if flag(b, "disabled") {
            return Body::None;
        }
        match b.get("mode").and_then(Value::as_str) {
            Some("raw") => {
                let text = str_of(b, "raw").unwrap_or_default();
                let lang = b
                    .get("options")
                    .and_then(|o| o.get("raw"))
                    .and_then(|r| r.get("language"))
                    .and_then(Value::as_str);
                let content_type = match lang {
                    Some("json") => return Body::Json { text },
                    Some("xml") => Some("application/xml"),
                    Some("html") => Some("text/html"),
                    Some("javascript") => Some("application/javascript"),
                    Some("text") => Some("text/plain"),
                    _ => None,
                };
                Body::Raw {
                    text,
                    content_type: content_type.map(str::to_owned),
                }
            }
            Some("urlencoded") => Body::FormUrlencoded {
                fields: key_values(b.get("urlencoded")),
            },
            Some("formdata") => {
                let parts = b
                    .get("formdata")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|p| self.part(p, label)).collect())
                    .unwrap_or_default();
                Body::Multipart { parts }
            }
            Some("graphql") => {
                let g = b.get("graphql");
                let query = g.and_then(|g| str_of(g, "query")).unwrap_or_default();
                let variables = g.and_then(|g| non_empty(str_of(g, "variables")));
                Body::Graphql { query, variables }
            }
            Some("file") => {
                match b
                    .get("file")
                    .and_then(|f| f.get("src"))
                    .filter(|s| s.is_string())
                {
                    Some(src) => Body::Binary {
                        path: stringify(src),
                    },
                    None => {
                        self.warnings
                            .push(format!("{label}: file body has no path, body dropped"));
                        Body::None
                    }
                }
            }
            _ => Body::None,
        }
    }

    fn part(&mut self, p: &Value, label: &str) -> Option<MultipartPart> {
        let key = p.get("key").filter(|k| !k.is_null()).map(stringify)?;
        let enabled = !flag(p, "disabled");
        if p.get("type").and_then(Value::as_str) == Some("file") {
            let file = match p.get("src") {
                Some(Value::Array(list)) => {
                    if list.len() > 1 {
                        self.warnings.push(format!(
                            "{label}: form field \"{key}\" has {} files, only the first was imported",
                            list.len()
                        ));
                    }
                    list.first().map(stringify)
                }
                Some(v) if !v.is_null() => Some(stringify(v)),
                _ => None,
            };
            return Some(MultipartPart {
                key,
                value: String::new(),
                file: Some(file.unwrap_or_default()),
                enabled,
            });
        }
        Some(MultipartPart {
            key,
            value: str_of(p, "value").unwrap_or_default(),
            file: None,
            enabled,
        })
    }

    fn auth(&mut self, auth: &Value, label: &str) -> Auth {
        let Some(ty) = auth.get("type").and_then(Value::as_str) else {
            return Auth::Inherit;
        };
        let mut p = auth_params(auth, ty);
        let header_prefix = p.get("headerPrefix").cloned();
        let b64 = p.get("isSecretBase64Encoded").is_some_and(|v| v == "true");
        let mut take = |k: &str| p.remove(k).unwrap_or_default();
        match ty {
            "inherit" => Auth::Inherit,
            "noauth" => Auth::None,
            "basic" => Auth::Basic {
                username: take("username"),
                password: take("password"),
            },
            "bearer" => Auth::Bearer {
                token: take("token"),
            },
            "apikey" => Auth::ApiKey {
                key: take("key"),
                value: take("value"),
                location: if take("in") == "query" {
                    ApiKeyLocation::Query
                } else {
                    ApiKeyLocation::Header
                },
            },
            "digest" => Auth::Digest(DigestAuth {
                username: take("username"),
                password: take("password"),
            }),
            "oauth2" => {
                let grant = take("grant_type");
                let grant = match grant.as_str() {
                    "client_credentials" => OAuth2Grant::ClientCredentials,
                    "password_credentials" | "password" => OAuth2Grant::Password,
                    other => {
                        let shown = if other.is_empty() {
                            "authorization_code"
                        } else {
                            other
                        };
                        self.warnings.push(format!(
                            "{label}: OAuth 2.0 grant \"{shown}\" is not supported, auth set to none"
                        ));
                        return Auth::None;
                    }
                };
                let password_grant = grant == OAuth2Grant::Password;
                let username = non_empty(Some(take("username")));
                let password = non_empty(Some(take("password")));
                Auth::OAuth2(OAuth2Auth {
                    grant,
                    token_url: take("accessTokenUrl"),
                    client_id: take("clientId"),
                    client_secret: take("clientSecret"),
                    scope: non_empty(Some(take("scope"))),
                    audience: non_empty(Some(take("audience"))),
                    username: username.filter(|_| password_grant),
                    password: password.filter(|_| password_grant),
                    client_auth: if take("client_authentication") == "body" {
                        OAuth2ClientAuth::Body
                    } else {
                        OAuth2ClientAuth::BasicHeader
                    },
                    ..Default::default()
                })
            }
            "awsv4" => Auth::AwsSigV4(AwsSigV4Auth {
                access_key: take("accessKey"),
                secret_key: take("secretKey"),
                region: take("region"),
                service: take("service"),
                session_token: non_empty(Some(take("sessionToken"))),
            }),
            "jwt" => {
                let algorithm = match take("algorithm").as_str() {
                    "" | "HS256" => JwtAlgorithm::HS256,
                    "HS384" => JwtAlgorithm::HS384,
                    "HS512" => JwtAlgorithm::HS512,
                    other => {
                        self.warnings.push(format!(
                            "{label}: JWT algorithm \"{other}\" is not supported, auth set to none"
                        ));
                        return Auth::None;
                    }
                };
                if b64 {
                    self.warnings.push(format!(
                        "{label}: JWT secret is base64-encoded in Postman; decode it into the secret field manually"
                    ));
                }
                Auth::Jwt(JwtAuth {
                    algorithm,
                    secret: take("secret"),
                    payload: take("payload"),
                    header_prefix,
                    location: if take("addTokenTo") == "queryParam" {
                        ApiKeyLocation::Query
                    } else {
                        ApiKeyLocation::Header
                    },
                    query_param: non_empty(Some(take("queryParamKey"))),
                    ..Default::default()
                })
            }
            other => {
                self.warnings.push(format!(
                    "{label}: auth type \"{other}\" is not supported, auth set to none"
                ));
                Auth::None
            }
        }
    }
}
