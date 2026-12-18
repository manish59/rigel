//! Postman Collection Format v2.0 / v2.1.
//!
//! SPEC: docs/tasks/import-postman.md

use std::collections::HashMap;

use rigel_model::{
    AkamaiAuth, ApiKeyLocation, AsapAuth, Auth, AwsSigV4Auth, Body, DigestAuth, Example, Folder,
    HawkAlgorithm, HawkAuth, Item, JwtAlgorithm, JwtAuth, KeyValue, MultipartPart, NtlmAuth,
    OAuth1Auth, OAuth1Placement, OAuth1SignatureMethod, OAuth2Auth, OAuth2ClientAuth, OAuth2Grant,
    Request, RequestItem, RequestSnapshot, Script, ScriptLang, Scripts, Variable,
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
        if !head.trim_start().starts_with('{') {
            return false;
        }
        // `info.schema` is usually near the top, but some exports (Stripe's
        // official collection) put `info` last: fall back to a full scan.
        head.contains("schema.getpostman.com")
            || (input.contains("schema.getpostman.com/json/collection")
                && input.contains("\"item\""))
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
        let variables = obj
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

        Ok(Imported {
            collection,
            warnings: cx.warnings,
            variables,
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
        description: Default::default(),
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

/// One Postman saved response -> [`Example`].
fn example(v: &Value) -> Example {
    let headers = key_values(v.get("header"));
    let content_type = headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
        .map(|h| h.value.clone());
    let request_snapshot = v.get("originalRequest").filter(|o| o.is_object()).map(|o| {
        let (url, params, _) = url_and_params(o.get("url"));
        let mut url = url;
        let q: Vec<String> = params
            .iter()
            .filter(|p| p.enabled)
            .map(|p| format!("{}={}", p.key, p.value))
            .collect();
        if !q.is_empty() {
            url.push('?');
            url.push_str(&q.join("&"));
        }
        RequestSnapshot {
            method: non_empty(str_of(o, "method"))
                .map_or_else(|| "GET".into(), |m| m.to_uppercase()),
            url,
            headers: key_values(o.get("header")),
            body: o
                .get("body")
                .and_then(|b| b.get("raw"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        }
    });
    Example {
        name: non_empty(str_of(v, "name")).unwrap_or_else(|| "Example".into()),
        status: v
            .get("code")
            .and_then(Value::as_u64)
            .and_then(|c| u16::try_from(c).ok())
            .unwrap_or(200),
        headers,
        body: v.get("body").map(stringify).unwrap_or_default(),
        content_type,
        request_snapshot,
        ..Default::default()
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
        r.examples = item
            .get("response")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(example).collect())
            .unwrap_or_default();
        if !req.is_object() {
            return r;
        }
        r.path_vars = req
            .get("url")
            .and_then(|u| u.get("variable"))
            .map(|v| key_values(Some(v)))
            .unwrap_or_default();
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
                        content_type: None,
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

    fn part(&mut self, p: &Value, _label: &str) -> Option<MultipartPart> {
        let key = p.get("key").filter(|k| !k.is_null()).map(stringify)?;
        let mut part = if p.get("type").and_then(Value::as_str) == Some("file") {
            let mut files: Vec<String> = match p.get("src") {
                Some(Value::Array(list)) => list.iter().map(stringify).collect(),
                Some(v) if !v.is_null() => vec![stringify(v)],
                _ => Vec::new(),
            };
            let first = if files.is_empty() {
                String::new()
            } else {
                files.remove(0)
            };
            let mut part = MultipartPart::file(key, first);
            part.more_files = files;
            part
        } else {
            MultipartPart::text(key, str_of(p, "value").unwrap_or_default())
        };
        part.enabled = !flag(p, "disabled");
        part.content_type = non_empty(str_of(p, "contentType"));
        part.description = non_empty(str_of(p, "description"));
        Some(part)
    }

    fn auth(&mut self, auth: &Value, label: &str) -> Auth {
        let Some(ty) = auth.get("type").and_then(Value::as_str) else {
            return Auth::Inherit;
        };
        let mut p = auth_params(auth, ty);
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
            "oauth2" => self.auth_oauth2(&mut p, label),
            "oauth1" => self.auth_oauth1(&mut p, label),
            "hawk" => self.auth_hawk(&mut p, label),
            "ntlm" => self.auth_ntlm(&mut p, label),
            "edgegrid" => self.auth_edgegrid(&mut p, label),
            "asap" => self.auth_asap(&mut p, label),
            "jwt" => self.auth_jwt(&mut p, label),
            "awsv4" => Auth::AwsSigV4(AwsSigV4Auth {
                access_key: take("accessKey"),
                secret_key: take("secretKey"),
                region: take("region"),
                service: take("service"),
                session_token: non_empty(Some(take("sessionToken"))),
            }),
            other => {
                self.warnings.push(format!(
                    "{label}: auth type \"{other}\" is not supported, auth set to none"
                ));
                Auth::None
            }
        }
    }

    /// Warn about parameters of `ty` that were set but have no Rigel equivalent.
    fn warn_leftovers(&mut self, p: &HashMap<String, String>, label: &str, ty: &str) {
        let mut keys: Vec<&str> = p
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, _)| k.as_str())
            .collect();
        keys.sort_unstable();
        for k in keys {
            self.warnings.push(format!(
                "{label}: {ty} option \"{k}\" is not supported and was dropped"
            ));
        }
    }

    fn auth_oauth2(&mut self, p: &mut HashMap<String, String>, label: &str) -> Auth {
        let grant_raw = take(p, "grant_type");
        let mut disable_pkce = false;
        let grant = match grant_raw.as_str() {
            "client_credentials" => OAuth2Grant::ClientCredentials,
            "password_credentials" | "password" => OAuth2Grant::Password,
            "" | "authorization_code" => {
                // Postman's plain authorization_code has no PKCE.
                disable_pkce = true;
                OAuth2Grant::AuthorizationCode
            }
            "authorization_code_with_pkce" => OAuth2Grant::AuthorizationCode,
            "implicit" => OAuth2Grant::Implicit,
            "device_code" | "device" => OAuth2Grant::DeviceCode,
            other => {
                self.warnings.push(format!(
                    "{label}: OAuth 2.0 grant \"{other}\" is not supported, auth set to none"
                ));
                return Auth::None;
            }
        };
        let password_grant = grant == OAuth2Grant::Password;
        let username = non_empty(Some(take(p, "username")));
        let password = non_empty(Some(take(p, "password")));
        let token_url = take(p, "accessTokenUrl");
        let auth_url = non_empty(Some(take(p, "authUrl")));
        let refresh_url = take(p, "refreshTokenUrl");
        if !refresh_url.is_empty() && refresh_url != token_url {
            self.warnings.push(format!(
                "{label}: OAuth 2.0 refreshTokenUrl differs from the access token URL; Rigel refreshes at the token URL"
            ));
        }
        if take(p, "challengeAlgorithm") == "plain" {
            self.warnings.push(format!(
                "{label}: OAuth 2.0 PKCE method \"plain\" is not supported; S256 is used"
            ));
        }
        for k in ["state", "code_verifier"] {
            if !take(p, k).is_empty() {
                self.warnings.push(format!(
                    "{label}: OAuth 2.0 \"{k}\" is generated by Rigel and the imported value was dropped"
                ));
            }
        }
        let mut extra_params = Vec::new();
        for (key, to_extra) in [("authRequestParams", true), ("tokenRequestParams", false)] {
            let raw = take(p, key);
            let Ok(Value::Array(list)) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            for e in &list {
                let k = str_of(e, "key").unwrap_or_default();
                if k.is_empty() {
                    continue;
                }
                let enabled = e.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                if to_extra && enabled {
                    extra_params.push(KeyValue {
                        key: k,
                        value: str_of(e, "value").unwrap_or_default(),
                        enabled: true,
                        description: None,
                    });
                } else {
                    let what = if to_extra {
                        "disabled authorization"
                    } else {
                        "token"
                    };
                    self.warnings.push(format!(
                        "{label}: OAuth 2.0 {what} request parameter \"{k}\" is not supported and was dropped"
                    ));
                }
            }
        }
        let prefix = take(p, "headerPrefix");
        if !prefix.is_empty() && prefix != "Bearer" {
            self.warnings.push(format!(
                "{label}: OAuth 2.0 headerPrefix \"{prefix}\" is not supported; Bearer is used"
            ));
        }
        if take(p, "addTokenTo") == "queryParams" {
            self.warnings.push(format!(
                "{label}: OAuth 2.0 addTokenTo=queryParams is not supported; the token is sent in the Authorization header"
            ));
        }
        let (auth_url, device_auth_url) = match grant {
            OAuth2Grant::DeviceCode => (None, auth_url),
            OAuth2Grant::AuthorizationCode | OAuth2Grant::Implicit => (auth_url, None),
            _ => (None, None),
        };
        let a = OAuth2Auth {
            grant,
            token_url,
            client_id: take(p, "clientId"),
            client_secret: take(p, "clientSecret"),
            scope: non_empty(Some(take(p, "scope"))),
            audience: non_empty(Some(take(p, "audience"))),
            username: username.filter(|_| password_grant),
            password: password.filter(|_| password_grant),
            client_auth: if take(p, "client_authentication") == "body" {
                OAuth2ClientAuth::Body
            } else {
                OAuth2ClientAuth::BasicHeader
            },
            auth_url,
            device_auth_url,
            redirect_uri: non_empty(Some(take(p, "redirect_uri"))),
            disable_pkce: disable_pkce && grant == OAuth2Grant::AuthorizationCode,
            refresh_token: non_empty(Some(take(p, "refreshToken"))),
            extra_params,
            ..OAuth2Auth::default()
        };
        // Cached token state and UI-only fields; Rigel fetches its own tokens.
        for k in [
            "tokenName",
            "tokenType",
            "accessToken",
            "expiresIn",
            "useBrowser",
        ] {
            p.remove(k);
        }
        self.warn_leftovers(p, label, "OAuth 2.0");
        Auth::OAuth2(Box::new(a))
    }

    fn auth_jwt(&mut self, p: &mut HashMap<String, String>, label: &str) -> Auth {
        let algorithm = match take(p, "algorithm").as_str() {
            "" | "HS256" => JwtAlgorithm::HS256,
            "HS384" => JwtAlgorithm::HS384,
            "HS512" => JwtAlgorithm::HS512,
            other => match jwt_asym_alg(other) {
                Some(a) => a,
                None => {
                    self.warnings.push(format!(
                        "{label}: JWT algorithm \"{other}\" is not supported, auth set to none"
                    ));
                    return Auth::None;
                }
            },
        };
        let asym = !matches!(
            algorithm,
            JwtAlgorithm::HS256 | JwtAlgorithm::HS384 | JwtAlgorithm::HS512
        );
        if truthy(&take(p, "isSecretBase64Encoded")) {
            self.warnings.push(format!(
                "{label}: JWT secret is base64-encoded in Postman; decode it into the secret field manually"
            ));
        }
        let secret = take(p, "secret");
        let private_key = take(p, "privateKey");
        let secret = if asym && !private_key.is_empty() {
            private_key
        } else {
            secret
        };
        Auth::Jwt(JwtAuth {
            algorithm,
            secret,
            header: take(p, "header"),
            payload: take(p, "payload"),
            header_prefix: p.remove("headerPrefix"),
            location: if take(p, "addTokenTo") == "queryParam" {
                ApiKeyLocation::Query
            } else {
                ApiKeyLocation::Header
            },
            query_param: non_empty(Some(take(p, "queryParamKey"))),
        })
    }

    fn auth_oauth1(&mut self, p: &mut HashMap<String, String>, label: &str) -> Auth {
        let signature_method = match take(p, "signatureMethod").as_str() {
            "" | "HMAC-SHA1" => OAuth1SignatureMethod::HmacSha1,
            "HMAC-SHA256" => OAuth1SignatureMethod::HmacSha256,
            "HMAC-SHA512" => OAuth1SignatureMethod::HmacSha512,
            "RSA-SHA1" => OAuth1SignatureMethod::RsaSha1,
            "RSA-SHA256" => OAuth1SignatureMethod::RsaSha256,
            "RSA-SHA512" => OAuth1SignatureMethod::RsaSha512,
            "PLAINTEXT" => OAuth1SignatureMethod::Plaintext,
            other => {
                self.warnings.push(format!(
                    "{label}: OAuth 1.0 signature method \"{other}\" is not supported, auth set to none"
                ));
                return Auth::None;
            }
        };
        let placement = if truthy(&take(p, "addParamsToHeader")) {
            OAuth1Placement::Header
        } else {
            self.warnings.push(format!(
                "{label}: OAuth 1.0 parameters are not sent in the header in Postman; imported as query parameters (Postman uses the body for form requests)"
            ));
            OAuth1Placement::Query
        };
        if truthy(&take(p, "addEmptyParamsToSign")) {
            self.warnings.push(format!(
                "{label}: OAuth 1.0 \"addEmptyParamsToSign\" is not supported and was dropped"
            ));
        }
        let version = take(p, "version");
        if !version.is_empty() && version != "1.0" {
            self.warnings.push(format!(
                "{label}: OAuth version \"{version}\" ignored; Rigel signs as 1.0"
            ));
        }
        let a = OAuth1Auth {
            signature_method,
            consumer_key: take(p, "consumerKey"),
            consumer_secret: take(p, "consumerSecret"),
            token: take(p, "token"),
            token_secret: take(p, "tokenSecret"),
            realm: non_empty(Some(take(p, "realm"))),
            callback: non_empty(Some(take(p, "callback"))),
            verifier: non_empty(Some(take(p, "verifier"))),
            timestamp: non_empty(Some(take(p, "timestamp"))),
            nonce: non_empty(Some(take(p, "nonce"))),
            placement,
            include_body_hash: truthy(&take(p, "includeBodyHash")),
        };
        self.warn_leftovers(p, label, "OAuth 1.0");
        Auth::OAuth1(a)
    }

    fn auth_hawk(&mut self, p: &mut HashMap<String, String>, label: &str) -> Auth {
        let algorithm = match take(p, "algorithm").to_ascii_lowercase().as_str() {
            "" | "sha256" => HawkAlgorithm::Sha256,
            "sha1" => HawkAlgorithm::Sha1,
            other => {
                self.warnings.push(format!(
                    "{label}: Hawk algorithm \"{other}\" is not supported, auth set to none"
                ));
                return Auth::None;
            }
        };
        let a = HawkAuth {
            id: take(p, "authId"),
            key: take(p, "authKey"),
            algorithm,
            user: non_empty(Some(take(p, "user"))),
            ext: non_empty(Some(take(p, "extraData"))),
            app: non_empty(Some(take(p, "app"))),
            dlg: non_empty(Some(take(p, "delegation"))),
            nonce: non_empty(Some(take(p, "nonce"))),
            timestamp: non_empty(Some(take(p, "timestamp"))),
            include_payload_hash: truthy(&take(p, "includePayloadHash")),
        };
        self.warn_leftovers(p, label, "Hawk");
        Auth::Hawk(a)
    }

    fn auth_ntlm(&mut self, p: &mut HashMap<String, String>, label: &str) -> Auth {
        let a = NtlmAuth {
            username: take(p, "username"),
            password: take(p, "password"),
            domain: take(p, "domain"),
            workstation: take(p, "workstation"),
        };
        if truthy(&take(p, "disableRetryRequest")) {
            self.warnings.push(format!(
                "{label}: NTLM \"disableRetryRequest\" is not supported and was dropped"
            ));
        }
        self.warn_leftovers(p, label, "NTLM");
        Auth::Ntlm(a)
    }

    fn auth_edgegrid(&mut self, p: &mut HashMap<String, String>, label: &str) -> Auth {
        let headers_to_sign = take(p, "headersToSign")
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_owned)
            .collect();
        if !take(p, "baseURL").is_empty() {
            self.warnings.push(format!(
                "{label}: EdgeGrid \"baseURL\" is not supported; the request URL is used"
            ));
        }
        let a = AkamaiAuth {
            access_token: take(p, "accessToken"),
            client_token: take(p, "clientToken"),
            client_secret: take(p, "clientSecret"),
            headers_to_sign,
            max_body: None,
            nonce: non_empty(Some(take(p, "nonce"))),
            timestamp: non_empty(Some(take(p, "timestamp"))),
        };
        self.warn_leftovers(p, label, "EdgeGrid");
        Auth::Akamai(a)
    }

    fn auth_asap(&mut self, p: &mut HashMap<String, String>, label: &str) -> Auth {
        let algorithm = match take(p, "alg").as_str() {
            "" => JwtAlgorithm::RS256,
            other => match jwt_asym_alg(other) {
                Some(a) => a,
                None => {
                    self.warnings.push(format!(
                        "{label}: ASAP algorithm \"{other}\" is not supported, auth set to none"
                    ));
                    return Auth::None;
                }
            },
        };
        let exp = take(p, "exp");
        let expiry_secs = if exp.is_empty() {
            None
        } else if let Ok(n) = exp.trim().parse::<u64>() {
            Some(n)
        } else {
            self.warnings.push(format!(
                "{label}: ASAP expiry \"{exp}\" is not a number of seconds and was dropped"
            ));
            None
        };
        let a = AsapAuth {
            algorithm,
            issuer: take(p, "issuer"),
            audience: take(p, "audience"),
            key_id: take(p, "kid"),
            private_key: take(p, "privateKey"),
            subject: non_empty(Some(take(p, "subject"))),
            claims: take(p, "claims"),
            expiry_secs,
        };
        self.warn_leftovers(p, label, "ASAP");
        Auth::Asap(a)
    }
}

/// Remove and return a parameter (empty when absent).
fn take(p: &mut HashMap<String, String>, k: &str) -> String {
    p.remove(k).unwrap_or_default()
}

/// Postman booleans arrive as `true`/`false` (bool or string).
fn truthy(v: &str) -> bool {
    v == "true"
}

/// RS*/PS*/ES* algorithm names Rigel can sign with.
fn jwt_asym_alg(name: &str) -> Option<JwtAlgorithm> {
    Some(match name {
        "RS256" => JwtAlgorithm::RS256,
        "RS384" => JwtAlgorithm::RS384,
        "RS512" => JwtAlgorithm::RS512,
        "PS256" => JwtAlgorithm::PS256,
        "PS384" => JwtAlgorithm::PS384,
        "PS512" => JwtAlgorithm::PS512,
        "ES256" => JwtAlgorithm::ES256,
        "ES384" => JwtAlgorithm::ES384,
        _ => return None,
    })
}
