//! Export to Postman Collection v2.1 (and Postman environments).
//!
//! The output imports back through [`crate::postman::PostmanImporter`]
//! without loss for everything Rigel can represent; anything Postman's
//! format cannot hold is reported in [`Exported::warnings`].

use rigel_model::{
    ApiKeyLocation, Auth, Body, Collection, Environment, Example, Folder, HawkAlgorithm, Item,
    JwtAlgorithm, KeyValue, OAuth1Placement, OAuth1SignatureMethod, OAuth2ClientAuth, OAuth2Grant,
    Request, Script, ScriptLang, Scripts,
};
use serde_json::{Map, Value, json};

/// Exported text plus things that could not be represented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    /// The serialized document.
    pub text: String,
    /// Constructs that were dropped or approximated.
    pub warnings: Vec<String>,
}

const SCHEMA: &str = "https://schema.getpostman.com/json/collection/v2.1.0/collection.json";

/// Serialize `c` as Postman Collection v2.1 JSON.
pub fn postman(c: &Collection) -> String {
    postman_with_warnings(c).text
}

/// Like [`postman`], also returning warnings for anything dropped.
pub fn postman_with_warnings(c: &Collection) -> Exported {
    let mut cx = Cx::default();
    let mut info = Map::new();
    info.insert("name".into(), c.meta.name.clone().into());
    info.insert("schema".into(), SCHEMA.into());
    if let Some(d) = &c.meta.description {
        info.insert("description".into(), d.clone().into());
    }
    let mut doc = Map::new();
    doc.insert("info".into(), Value::Object(info));
    doc.insert("item".into(), Value::Array(cx.items(&c.root.items)));
    // The importer reads absent auth as `none` at collection level.
    if !matches!(c.meta.auth, Auth::None | Auth::Inherit) {
        doc.insert("auth".into(), cx.auth(&c.meta.auth, "collection"));
    }
    events(&c.meta.scripts, "collection", &mut cx.warnings, &mut doc);
    if !c.environments.is_empty() {
        cx.warnings.push(format!(
            "{} environment(s) are not part of a Postman collection; export each with the postman-env format",
            c.environments.len()
        ));
    }
    Exported {
        text: to_pretty(&Value::Object(doc)),
        warnings: cx.warnings,
    }
}

/// Serialize `env` as a Postman environment JSON file.
pub fn postman_environment(env: &Environment) -> String {
    postman_environment_with_warnings(env).text
}

/// Like [`postman_environment`], also returning warnings.
pub fn postman_environment_with_warnings(env: &Environment) -> Exported {
    let mut warnings = Vec::new();
    let values: Vec<Value> = env
        .variables
        .iter()
        .map(|v| {
            if v.secret && !v.value.is_empty() {
                warnings.push(format!(
                    "environment variable \"{}\" is secret: its value was not exported",
                    v.key
                ));
            }
            json!({
                "key": v.key,
                "value": if v.secret { "" } else { v.value.as_str() },
                "type": if v.secret { "secret" } else { "default" },
                "enabled": v.enabled,
            })
        })
        .collect();
    let doc = json!({
        "name": env.name,
        "values": values,
        "_postman_variable_scope": "environment",
    });
    Exported {
        text: to_pretty(&doc),
        warnings,
    }
}

fn to_pretty(v: &Value) -> String {
    // Serializing a `Value` cannot fail.
    serde_json::to_string_pretty(v).unwrap_or_default()
}

#[derive(Default)]
struct Cx {
    warnings: Vec<String>,
}

fn kv(k: &KeyValue) -> Value {
    let mut m = Map::new();
    m.insert("key".into(), k.key.clone().into());
    m.insert("value".into(), k.value.clone().into());
    if !k.enabled {
        m.insert("disabled".into(), true.into());
    }
    if let Some(d) = &k.description {
        m.insert("description".into(), d.clone().into());
    }
    Value::Object(m)
}

fn kvs(list: &[KeyValue]) -> Value {
    Value::Array(list.iter().map(kv).collect())
}

fn events(s: &Scripts, label: &str, warnings: &mut Vec<String>, out: &mut Map<String, Value>) {
    let mut evs = Vec::new();
    for (listen, script) in [("prerequest", &s.pre_request), ("test", &s.tests)] {
        let Some(Script { lang, code }) = script else {
            continue;
        };
        if *lang != ScriptLang::Js {
            warnings.push(format!(
                "{label}: {listen} script is not JavaScript and was dropped"
            ));
            continue;
        }
        // Postman only knows `pm`: Rigel's own name `rigel` (the same object) is
        // written as `pm` (see `rigel_script::api_name::to_pm` for the limits).
        let code = rigel_script::api_name::to_pm(code, false);
        let exec: Vec<&str> = code.split('\n').collect();
        evs.push(json!({
            "listen": listen,
            "script": {"type": "text/javascript", "exec": exec},
        }));
    }
    if !evs.is_empty() {
        out.insert("event".into(), Value::Array(evs));
    }
}

fn key(i: &Item) -> (u32, &str) {
    match i {
        Item::Folder(f) => (f.seq, f.name.as_str()),
        Item::Request(r) => (r.request.seq, r.request.name.as_str()),
    }
}

impl Cx {
    fn items(&mut self, items: &[Item]) -> Vec<Value> {
        // Same order as the model: by `seq`, then name (stable).
        let mut sorted: Vec<&Item> = items.iter().collect();
        sorted.sort_by(|a, b| key(a).cmp(&key(b)));
        sorted
            .into_iter()
            .map(|i| match i {
                Item::Folder(f) => self.folder(f),
                Item::Request(r) => self.request(&r.request),
            })
            .collect()
    }

    fn folder(&mut self, f: &Folder) -> Value {
        let label = format!("folder \"{}\"", f.name);
        let mut m = Map::new();
        m.insert("name".into(), f.name.clone().into());
        if !f.auth.is_inherit() {
            m.insert("auth".into(), self.auth(&f.auth, &label));
        }
        events(&f.scripts, &label, &mut self.warnings, &mut m);
        m.insert("item".into(), Value::Array(self.items(&f.items)));
        Value::Object(m)
    }

    fn request(&mut self, r: &Request) -> Value {
        let label = format!("request \"{}\"", r.name);
        let mut item = Map::new();
        item.insert("name".into(), r.name.clone().into());
        events(&r.scripts, &label, &mut self.warnings, &mut item);

        let mut req = Map::new();
        req.insert("method".into(), r.method.clone().into());
        req.insert("header".into(), kvs(&r.headers));
        req.insert("url".into(), url_value(r));
        if let Some(b) = self.body(&r.body, &label) {
            req.insert("body".into(), b);
        }
        if !r.auth.is_inherit() {
            req.insert("auth".into(), self.auth(&r.auth, &label));
        }
        if let Some(d) = &r.docs {
            req.insert("description".into(), d.clone().into());
        }
        item.insert("request".into(), Value::Object(req));

        let mut behavior = Map::new();
        if !r.settings.follow_redirects {
            behavior.insert("followRedirects".into(), false.into());
        }
        if !r.settings.verify_tls {
            behavior.insert("strictSSL".into(), false.into());
        }
        if !behavior.is_empty() {
            item.insert("protocolProfileBehavior".into(), Value::Object(behavior));
        }
        if r.settings.timeout_ms.is_some() {
            self.warnings
                .push(format!("{label}: per-request timeout was not exported"));
        }
        if !r.settings.disabled_auto_headers.is_empty() {
            self.warnings.push(format!(
                "{label}: disabled automatic headers ({}) have no Postman equivalent and were not exported",
                r.settings.disabled_auto_headers.join(", ")
            ));
        }
        let responses: Vec<Value> = r.examples.iter().map(example).collect();
        item.insert("response".into(), Value::Array(responses));
        Value::Object(item)
    }

    fn body(&mut self, b: &Body, label: &str) -> Option<Value> {
        Some(match b {
            Body::None => return None,
            Body::Json { text } => raw_body(text, Some("json")),
            Body::Raw { text, content_type } => {
                let lang = match content_type.as_deref() {
                    None => None,
                    Some("application/xml") => Some("xml"),
                    Some("text/html") => Some("html"),
                    Some("application/javascript") => Some("javascript"),
                    Some("text/plain") => Some("text"),
                    Some(other) => {
                        self.warnings.push(format!(
                            "{label}: body content type \"{other}\" has no Postman language; add it as a header"
                        ));
                        None
                    }
                };
                raw_body(text, lang)
            }
            Body::FormUrlencoded { fields } => {
                json!({"mode": "urlencoded", "urlencoded": kvs(fields)})
            }
            Body::Multipart { parts } => {
                let list: Vec<Value> = parts
                    .iter()
                    .map(|p| {
                        let mut m = Map::new();
                        m.insert("key".into(), p.key.clone().into());
                        match &p.file {
                            Some(f) => {
                                m.insert("type".into(), "file".into());
                                if p.more_files.is_empty() {
                                    m.insert("src".into(), f.clone().into());
                                } else {
                                    m.insert(
                                        "src".into(),
                                        p.all_files().cloned().collect::<Vec<_>>().into(),
                                    );
                                }
                            }
                            None => {
                                m.insert("type".into(), "text".into());
                                m.insert("value".into(), p.value.clone().into());
                            }
                        }
                        if let Some(ct) = &p.content_type {
                            m.insert("contentType".into(), ct.clone().into());
                        }
                        if let Some(d) = &p.description {
                            m.insert("description".into(), d.clone().into());
                        }
                        if !p.enabled {
                            m.insert("disabled".into(), true.into());
                        }
                        Value::Object(m)
                    })
                    .collect();
                json!({"mode": "formdata", "formdata": list})
            }
            Body::Graphql { query, variables } => {
                let mut g = Map::new();
                g.insert("query".into(), query.clone().into());
                if let Some(v) = variables {
                    g.insert("variables".into(), v.clone().into());
                }
                json!({"mode": "graphql", "graphql": g})
            }
            Body::Binary { path, .. } => json!({"mode": "file", "file": {"src": path}}),
        })
    }

    fn auth(&mut self, a: &Auth, label: &str) -> Value {
        let mut p = Params::default();
        let ty = match a {
            Auth::Inherit => return json!({"type": "inherit"}),
            Auth::None => return json!({"type": "noauth"}),
            Auth::Basic { username, password } => {
                p.nz("username", username);
                p.nz("password", password);
                "basic"
            }
            Auth::Bearer { token } => {
                p.nz("token", token);
                "bearer"
            }
            Auth::ApiKey {
                key,
                value,
                location,
            } => {
                p.nz("key", key);
                p.nz("value", value);
                p.nz(
                    "in",
                    match location {
                        ApiKeyLocation::Header => "header",
                        ApiKeyLocation::Query => "query",
                    },
                );
                "apikey"
            }
            Auth::Digest(d) => {
                p.nz("username", &d.username);
                p.nz("password", &d.password);
                "digest"
            }
            Auth::OAuth2(o)
                if o.grant == OAuth2Grant::JwtBearer
                    || o.client_auth == OAuth2ClientAuth::PrivateKeyJwt =>
            {
                self.warnings.push(format!(
                    "{label}: OAuth 2.0 with a signed client assertion (private_key_jwt / \
                     jwt_bearer) is not supported by Postman; auth dropped"
                ));
                return json!({"type": "noauth"});
            }
            Auth::OAuth2(o) => {
                let grant = match (o.grant, o.disable_pkce) {
                    (OAuth2Grant::ClientCredentials, _) => "client_credentials",
                    (OAuth2Grant::Password, _) => "password_credentials",
                    (OAuth2Grant::AuthorizationCode, true) => "authorization_code",
                    (OAuth2Grant::AuthorizationCode, false) => "authorization_code_with_pkce",
                    (OAuth2Grant::Implicit, _) => "implicit",
                    (OAuth2Grant::DeviceCode, _) => "device_code",
                    (OAuth2Grant::JwtBearer, _) => "client_credentials",
                };
                p.nz("grant_type", grant);
                p.nz("accessTokenUrl", &o.token_url);
                p.nz("clientId", &o.client_id);
                p.nz("clientSecret", &o.client_secret);
                p.opt("scope", o.scope.as_deref());
                p.opt("audience", o.audience.as_deref());
                if o.grant == OAuth2Grant::Password {
                    p.opt("username", o.username.as_deref());
                    p.opt("password", o.password.as_deref());
                }
                p.nz(
                    "client_authentication",
                    match o.client_auth {
                        OAuth2ClientAuth::BasicHeader => "header",
                        OAuth2ClientAuth::Body | OAuth2ClientAuth::PrivateKeyJwt => "body",
                    },
                );
                let url = match o.grant {
                    OAuth2Grant::DeviceCode => o.device_auth_url.as_deref(),
                    _ => o.auth_url.as_deref(),
                };
                p.opt("authUrl", url);
                p.opt("redirect_uri", o.redirect_uri.as_deref());
                p.opt("refreshToken", o.refresh_token.as_deref());
                if !o.extra_params.is_empty() {
                    let list: Vec<Value> = o
                        .extra_params
                        .iter()
                        .map(|e| json!({"key": e.key, "value": e.value, "enabled": e.enabled}))
                        .collect();
                    p.nz("authRequestParams", &Value::Array(list).to_string());
                }
                "oauth2"
            }
            Auth::AwsSigV4(s) => {
                p.nz("accessKey", &s.access_key);
                p.nz("secretKey", &s.secret_key);
                p.nz("region", &s.region);
                p.nz("service", &s.service);
                p.opt("sessionToken", s.session_token.as_deref());
                "awsv4"
            }
            Auth::Jwt(j) => {
                p.nz("algorithm", jwt_alg(j.algorithm));
                if matches!(
                    j.algorithm,
                    JwtAlgorithm::HS256 | JwtAlgorithm::HS384 | JwtAlgorithm::HS512
                ) {
                    p.nz("secret", &j.secret);
                } else {
                    p.nz("privateKey", &j.secret);
                }
                p.nz("header", &j.header);
                p.nz("payload", &j.payload);
                p.opt("headerPrefix", j.header_prefix.as_deref());
                p.nz(
                    "addTokenTo",
                    match j.location {
                        ApiKeyLocation::Header => "header",
                        ApiKeyLocation::Query => "queryParam",
                    },
                );
                p.opt("queryParamKey", j.query_param.as_deref());
                "jwt"
            }
            Auth::OAuth1(o) => {
                p.nz(
                    "signatureMethod",
                    match o.signature_method {
                        OAuth1SignatureMethod::HmacSha1 => "HMAC-SHA1",
                        OAuth1SignatureMethod::HmacSha256 => "HMAC-SHA256",
                        OAuth1SignatureMethod::HmacSha512 => "HMAC-SHA512",
                        OAuth1SignatureMethod::RsaSha1 => "RSA-SHA1",
                        OAuth1SignatureMethod::RsaSha256 => "RSA-SHA256",
                        OAuth1SignatureMethod::RsaSha512 => "RSA-SHA512",
                        OAuth1SignatureMethod::Plaintext => "PLAINTEXT",
                    },
                );
                p.nz("consumerKey", &o.consumer_key);
                p.nz("consumerSecret", &o.consumer_secret);
                p.nz("token", &o.token);
                p.nz("tokenSecret", &o.token_secret);
                p.opt("realm", o.realm.as_deref());
                p.opt("callback", o.callback.as_deref());
                p.opt("verifier", o.verifier.as_deref());
                p.opt("timestamp", o.timestamp.as_deref());
                p.opt("nonce", o.nonce.as_deref());
                let header = o.placement == OAuth1Placement::Header;
                p.nz("addParamsToHeader", if header { "true" } else { "false" });
                if o.placement == OAuth1Placement::Body {
                    self.warnings.push(format!(
                        "{label}: OAuth 1.0 body placement is exported as query placement"
                    ));
                }
                if o.include_body_hash {
                    p.nz("includeBodyHash", "true");
                }
                "oauth1"
            }
            Auth::Ntlm(n) => {
                p.nz("username", &n.username);
                p.nz("password", &n.password);
                p.nz("domain", &n.domain);
                p.nz("workstation", &n.workstation);
                "ntlm"
            }
            Auth::Hawk(h) => {
                p.nz("authId", &h.id);
                p.nz("authKey", &h.key);
                p.nz(
                    "algorithm",
                    match h.algorithm {
                        HawkAlgorithm::Sha256 => "sha256",
                        HawkAlgorithm::Sha1 => "sha1",
                    },
                );
                p.opt("user", h.user.as_deref());
                p.opt("extraData", h.ext.as_deref());
                p.opt("app", h.app.as_deref());
                p.opt("delegation", h.dlg.as_deref());
                p.opt("nonce", h.nonce.as_deref());
                p.opt("timestamp", h.timestamp.as_deref());
                if h.include_payload_hash {
                    p.nz("includePayloadHash", "true");
                }
                "hawk"
            }
            Auth::Akamai(k) => {
                p.nz("accessToken", &k.access_token);
                p.nz("clientToken", &k.client_token);
                p.nz("clientSecret", &k.client_secret);
                p.nz("headersToSign", &k.headers_to_sign.join(","));
                p.opt("nonce", k.nonce.as_deref());
                p.opt("timestamp", k.timestamp.as_deref());
                if k.max_body.is_some() {
                    self.warnings.push(format!(
                        "{label}: EdgeGrid max body size has no Postman equivalent and was dropped"
                    ));
                }
                "edgegrid"
            }
            Auth::Asap(s) => {
                p.nz("alg", jwt_alg(s.algorithm));
                p.nz("issuer", &s.issuer);
                p.nz("audience", &s.audience);
                p.nz("kid", &s.key_id);
                p.nz("privateKey", &s.private_key);
                p.opt("subject", s.subject.as_deref());
                p.nz("claims", &s.claims);
                if let Some(n) = s.expiry_secs {
                    p.nz("exp", &n.to_string());
                }
                "asap"
            }
        };
        let mut m = Map::new();
        m.insert("type".into(), ty.into());
        m.insert(ty.into(), Value::Array(p.0));
        Value::Object(m)
    }
}

fn jwt_alg(a: JwtAlgorithm) -> &'static str {
    match a {
        JwtAlgorithm::HS256 => "HS256",
        JwtAlgorithm::HS384 => "HS384",
        JwtAlgorithm::HS512 => "HS512",
        JwtAlgorithm::RS256 => "RS256",
        JwtAlgorithm::RS384 => "RS384",
        JwtAlgorithm::RS512 => "RS512",
        JwtAlgorithm::PS256 => "PS256",
        JwtAlgorithm::PS384 => "PS384",
        JwtAlgorithm::PS512 => "PS512",
        JwtAlgorithm::ES256 => "ES256",
        JwtAlgorithm::ES384 => "ES384",
    }
}

/// Postman auth parameter list (`[{key, value, type}]`).
#[derive(Default)]
struct Params(Vec<Value>);

impl Params {
    fn push(&mut self, k: &str, v: &str) {
        self.0.push(json!({"key": k, "value": v, "type": "string"}));
    }
    /// Push when non-empty.
    fn nz(&mut self, k: &str, v: &str) {
        if !v.is_empty() {
            self.push(k, v);
        }
    }
    /// Push when present (even if empty).
    fn opt(&mut self, k: &str, v: Option<&str>) {
        if let Some(v) = v {
            self.push(k, v);
        }
    }
}

fn raw_body(text: &str, lang: Option<&str>) -> Value {
    let mut m = Map::new();
    m.insert("mode".into(), "raw".into());
    m.insert("raw".into(), text.into());
    if let Some(l) = lang {
        m.insert("options".into(), json!({"raw": {"language": l}}));
    }
    Value::Object(m)
}

/// Postman URL object: `raw` (with enabled query), split parts, query, variables.
/// A saved example as a Postman `response` entry.
fn example(e: &Example) -> Value {
    // Only emitted when known, so import -> export -> import is lossless.
    let orig = e.request_snapshot.as_ref().map(|s| {
        let mut orig = Map::new();
        orig.insert("method".into(), s.method.clone().into());
        orig.insert("header".into(), kvs(&s.headers));
        orig.insert("url".into(), json!({"raw": s.url}));
        if let Some(b) = &s.body {
            orig.insert("body".into(), raw_body(b, None));
        }
        Value::Object(orig)
    });
    let status = match e.status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "",
    };
    let mut m = Map::new();
    m.insert("name".into(), e.name.clone().into());
    if let Some(o) = orig {
        m.insert("originalRequest".into(), o);
    }
    m.insert("status".into(), status.into());
    m.insert("code".into(), e.status.into());
    m.insert("header".into(), kvs(&e.headers));
    m.insert("cookie".into(), json!([]));
    m.insert("body".into(), e.body.clone().into());
    Value::Object(m)
}

fn url_value(r: &Request) -> Value {
    let mut raw = r.url.clone();
    let enabled: Vec<String> = r
        .params
        .iter()
        .filter(|p| p.enabled)
        .map(|p| {
            if p.value.is_empty() {
                p.key.clone()
            } else {
                format!("{}={}", p.key, p.value)
            }
        })
        .collect();
    if !enabled.is_empty() {
        raw.push('?');
        raw.push_str(&enabled.join("&"));
    }
    let mut m = Map::new();
    m.insert("raw".into(), raw.into());
    let (protocol, rest) = match r.url.split_once("://") {
        Some((p, rest)) => (Some(p), rest),
        None => (None, r.url.as_str()),
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => (h, Some(p)),
        _ => (authority, None),
    };
    if let Some(p) = protocol {
        m.insert("protocol".into(), p.into());
    }
    if !host.is_empty() {
        let parts: Vec<&str> = host.split('.').collect();
        m.insert("host".into(), json!(parts));
    }
    if let Some(p) = port {
        m.insert("port".into(), p.into());
    }
    if !path.is_empty() {
        let parts: Vec<&str> = path.split('/').collect();
        m.insert("path".into(), json!(parts));
    }
    if !r.params.is_empty() {
        m.insert("query".into(), kvs(&r.params));
    }
    if !r.path_vars.is_empty() {
        m.insert("variable".into(), kvs(&r.path_vars));
    }
    Value::Object(m)
}
