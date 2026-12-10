//! Insomnia importer: v4 exports (JSON or YAML, `_type: export`) and the
//! v5 YAML collection format (`type: collection.insomnia.rest/5.0`).
//!
//! `{{ _.var }}` becomes `{{var}}`. Template tags (`{% ... %}`) and other
//! dynamic expressions are kept verbatim and reported as warnings.

use std::collections::HashMap;

use rigel_model::{
    ApiKeyLocation, AsapAuth, Auth, AwsSigV4Auth, Body, DigestAuth, Folder, HawkAlgorithm,
    HawkAuth, Item, JwtAlgorithm, KeyValue, MultipartPart, NtlmAuth, OAuth1Auth,
    OAuth1SignatureMethod, OAuth2Auth, OAuth2ClientAuth, OAuth2Grant, Request, RequestItem, Script,
    ScriptLang, Scripts, Variable,
};
use serde_json::Value;

use crate::{ImportError, Imported, Importer, empty_collection};

/// Importer for Insomnia v4/v5 exports.
pub struct InsomniaImporter;

impl Importer for InsomniaImporter {
    fn id(&self) -> &'static str {
        "insomnia"
    }

    fn detect(&self, input: &str) -> bool {
        let head: String = input.chars().take(8192).collect();
        head.contains("__export_format")
            || head.contains("collection.insomnia.rest/")
            || (head.contains("\"_type\"") && head.contains("\"resources\""))
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        let doc = parse(input)?;
        if doc.get("__export_format").and_then(Value::as_u64) == Some(1) {
            return Err(invalid(
                "this is an Insomnia 1 (Chrome app, 2016) export, which is not supported; \
                 open it in a current Insomnia and export again",
            ));
        }
        let mut cx = Cx::default();
        let collection = if doc
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.starts_with("collection.insomnia.rest/"))
        {
            cx.v5(&doc)?
        } else {
            cx.v4(&doc)?
        };
        Ok(Imported {
            collection,
            warnings: cx.warnings,
            variables: cx.variables,
        })
    }
}

fn invalid(message: impl Into<String>) -> ImportError {
    ImportError::Invalid {
        format: "insomnia",
        message: message.into(),
    }
}

fn parse(input: &str) -> Result<Value, ImportError> {
    let t = input.trim_start();
    if t.starts_with('{') {
        serde_json::from_str(t).map_err(|e| invalid(e.to_string()))
    } else {
        serde_saphyr::from_str::<Value>(input).map_err(|e| invalid(format!("invalid YAML: {e}")))
    }
}

#[derive(Default)]
struct Cx {
    warnings: Vec<String>,
    /// The base environment's values (into every environment).
    variables: Vec<rigel_model::Variable>,
    warned_script_api: bool,
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn flag(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn opt(v: &Value, k: &str) -> Option<String> {
    Some(s(v, k)).filter(|x| !x.is_empty()).map(str::to_owned)
}

/// Percent-encode `x` into wire form, leaving `{{...}}` references intact.
fn wire(x: &str) -> String {
    let mut out = String::with_capacity(x.len());
    let mut rest = x;
    while !rest.is_empty() {
        if rest.starts_with("{{")
            && let Some(end) = rest.find("}}")
        {
            out.push_str(&rest[..end + 2]);
            rest = &rest[end + 2..];
            continue;
        }
        let ch = rest.chars().next().unwrap_or(' ');
        let len = ch.len_utf8();
        if ch.is_ascii_alphanumeric() || "-._~".contains(ch) {
            out.push(ch);
        } else {
            for b in &rest.as_bytes()[..len] {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        rest = &rest[len..];
    }
    out
}

impl Cx {
    /// Convert Insomnia template syntax in `input` to Rigel `{{var}}`.
    fn tpl(&mut self, input: &str, label: &str) -> String {
        if !input.contains("{{") && !input.contains("{%") {
            return input.to_owned();
        }
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(i) = rest.find('{') {
            let tail = &rest[i..];
            let (close, is_tag) = if tail.starts_with("{{") {
                ("}}", false)
            } else if tail.starts_with("{%") {
                ("%}", true)
            } else {
                out.push_str(&rest[..i + 1]);
                rest = &rest[i + 1..];
                continue;
            };
            out.push_str(&rest[..i]);
            let Some(end) = tail[2..].find(close).map(|e| e + 2) else {
                out.push_str(tail);
                rest = "";
                break;
            };
            let whole = &tail[..end + 2];
            let inner = tail[2..end].trim();
            if is_tag {
                self.warnings.push(format!(
                    "{label}: template tag {whole} is not supported and was kept as text"
                ));
                out.push_str(whole);
            } else if let Some(name) = var_name(inner) {
                out.push_str("{{");
                out.push_str(&name);
                out.push_str("}}");
            } else {
                self.warnings.push(format!(
                    "{label}: template expression {whole} is not supported and was kept as text"
                ));
                out.push_str(whole);
            }
            rest = &tail[end + 2..];
        }
        out.push_str(rest);
        out
    }

    fn kvs(&mut self, list: Option<&Value>, label: &str, encode: bool) -> Vec<KeyValue> {
        let Some(list) = list.and_then(Value::as_array) else {
            return vec![];
        };
        list.iter()
            .filter(|e| !s(e, "name").is_empty())
            .map(|e| {
                let name = self.tpl(s(e, "name"), label);
                let value = self.tpl(s(e, "value"), label);
                KeyValue {
                    key: if encode { wire(&name) } else { name },
                    value: if encode { wire(&value) } else { value },
                    enabled: !flag(e, "disabled"),
                    description: opt(e, "description"),
                }
            })
            .collect()
    }

    fn scripts(&mut self, pre: Option<&str>, post: Option<&str>, label: &str) -> Scripts {
        let mk = |c: Option<&str>| {
            c.filter(|c| !c.trim().is_empty()).map(|code| Script {
                lang: ScriptLang::Js,
                code: code.to_owned(),
            })
        };
        let scripts = Scripts {
            pre_request: mk(pre),
            tests: mk(post),
            ..Default::default()
        };
        if !scripts.is_empty() && !self.warned_script_api {
            self.warned_script_api = true;
            self.warnings.push(format!(
                "{label}: scripts use the `insomnia.*` API; port them to `pm.*` before running"
            ));
        }
        scripts
    }

    fn request(&mut self, r: &Value, seq: u32) -> Request {
        let name = match s(r, "name") {
            "" => "Untitled",
            n => n,
        };
        let label = format!("request \"{name}\"");
        let method = match s(r, "method") {
            "" => "GET".to_owned(),
            m => m.to_uppercase(),
        };
        let raw_url = self.tpl(s(r, "url"), &label);
        let raw_url = raw_url.split('#').next().unwrap_or("").to_owned();
        let (base, query) = match raw_url.split_once('?') {
            Some((b, q)) => (b.to_owned(), q.to_owned()),
            None => (raw_url, String::new()),
        };
        let mut req = Request::new(name, method, base);
        req.seq = seq;
        req.params = query
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| match p.split_once('=') {
                Some((k, v)) => KeyValue::new(k, v),
                None => KeyValue::new(p, ""),
            })
            .collect();
        req.params
            .extend(self.kvs(r.get("parameters"), &label, true));
        req.headers = self.kvs(r.get("headers"), &label, false);
        req.docs =
            opt(r, "description").or_else(|| r.get("meta").and_then(|m| opt(m, "description")));
        req.body = self.body(r.get("body"), &label);
        req.auth = self.auth(r.get("authentication"), &label);
        let (pre, post) = match r.get("scripts") {
            Some(sc) => (opt(sc, "preRequest"), opt(sc, "afterResponse")),
            None => (opt(r, "preRequestScript"), opt(r, "afterResponseScript")),
        };
        req.scripts = self.scripts(pre.as_deref(), post.as_deref(), &label);
        let follow = r
            .get("settingFollowRedirects")
            .or_else(|| r.get("settings").and_then(|x| x.get("followRedirects")));
        if matches!(follow, Some(Value::String(f)) if f == "off")
            || follow == Some(&Value::Bool(false))
        {
            req.settings.follow_redirects = false;
        }
        req
    }

    fn body(&mut self, body: Option<&Value>, label: &str) -> Body {
        let Some(b) = body.filter(|b| b.is_object()) else {
            return Body::None;
        };
        let mime = s(b, "mimeType");
        let text = s(b, "text");
        let params = b.get("params");
        if mime.is_empty() && text.is_empty() && params.is_none() && s(b, "fileName").is_empty() {
            return Body::None;
        }
        if let Some(path) = opt(b, "fileName")
            && !mime.starts_with("multipart/")
            && !mime.starts_with("application/x-www-form-urlencoded")
        {
            return Body::Binary {
                path,
                content_type: (!mime.is_empty()).then(|| mime.to_owned()),
            };
        }
        let lower = mime.to_ascii_lowercase();
        if lower.starts_with("application/x-www-form-urlencoded") {
            return Body::FormUrlencoded {
                fields: self.kvs(params, label, false),
            };
        }
        if lower.starts_with("multipart/form-data") {
            let parts = params
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|p| !s(p, "name").is_empty())
                .map(|p| {
                    let is_file = s(p, "type") == "file";
                    MultipartPart {
                        key: s(p, "name").to_owned(),
                        value: if is_file {
                            String::new()
                        } else {
                            self.tpl(s(p, "value"), label)
                        },
                        file: is_file.then(|| s(p, "fileName").to_owned()),
                        enabled: !flag(p, "disabled"),
                        content_type: opt(p, "contentType"),
                        description: opt(p, "description"),
                        ..MultipartPart::text("", "")
                    }
                })
                .collect();
            return Body::Multipart { parts };
        }
        let text = self.tpl(text, label);
        if lower.starts_with("application/graphql") {
            return match serde_json::from_str::<Value>(&text) {
                Ok(v) if v.get("query").is_some() => Body::Graphql {
                    query: s(&v, "query").to_owned(),
                    variables: match v.get("variables") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(x)) => Some(x.clone()),
                        Some(other) => Some(other.to_string()),
                    },
                },
                _ => Body::Graphql {
                    query: text,
                    variables: None,
                },
            };
        }
        if lower.contains("json") {
            return Body::Json { text };
        }
        Body::Raw {
            text,
            content_type: (!mime.is_empty()).then(|| mime.to_owned()),
        }
    }

    fn auth(&mut self, a: Option<&Value>, label: &str) -> Auth {
        let Some(a) = a.filter(|a| a.is_object()) else {
            return Auth::Inherit;
        };
        let ty = s(a, "type");
        if ty.is_empty() {
            return Auth::Inherit;
        }
        if flag(a, "disabled") {
            return Auth::None;
        }
        let t = |k: &str, cx: &mut Cx| cx.tpl(s(a, k), label);
        match ty {
            "none" => Auth::None,
            "inherit" => Auth::Inherit,
            "basic" => Auth::Basic {
                username: t("username", self),
                password: t("password", self),
            },
            "bearer" => {
                let prefix = s(a, "prefix");
                if !prefix.is_empty() && prefix != "Bearer" {
                    self.warnings.push(format!(
                        "{label}: bearer prefix \"{prefix}\" is not supported; Bearer is used"
                    ));
                }
                Auth::Bearer {
                    token: t("token", self),
                }
            }
            "digest" => Auth::Digest(DigestAuth {
                username: t("username", self),
                password: t("password", self),
            }),
            "ntlm" => Auth::Ntlm(NtlmAuth {
                username: t("username", self),
                password: t("password", self),
                domain: String::new(),
                workstation: String::new(),
            }),
            "apikey" => Auth::ApiKey {
                key: t("key", self),
                value: t("value", self),
                location: if s(a, "addTo") == "queryParams" {
                    ApiKeyLocation::Query
                } else {
                    ApiKeyLocation::Header
                },
            },
            "iam" => Auth::AwsSigV4(AwsSigV4Auth {
                access_key: t("accessKeyId", self),
                secret_key: t("secretAccessKey", self),
                region: t("region", self),
                service: t("service", self),
                session_token: Some(t("sessionToken", self)).filter(|x| !x.is_empty()),
            }),
            "hawk" => {
                let algorithm = if s(a, "algorithm").eq_ignore_ascii_case("sha1") {
                    HawkAlgorithm::Sha1
                } else {
                    HawkAlgorithm::Sha256
                };
                Auth::Hawk(HawkAuth {
                    id: t("id", self),
                    key: t("key", self),
                    algorithm,
                    ext: opt(a, "ext"),
                    ..Default::default()
                })
            }
            "asap" => Auth::Asap(AsapAuth {
                algorithm: JwtAlgorithm::RS256,
                issuer: t("issuer", self),
                audience: t("audience", self),
                key_id: t("keyId", self),
                private_key: t("privateKey", self),
                subject: opt(a, "subject"),
                claims: match a.get("additionalClaims") {
                    Some(Value::String(c)) => c.clone(),
                    Some(Value::Null) | None => String::new(),
                    Some(other) => other.to_string(),
                },
                expiry_secs: None,
            }),
            "oauth1" => {
                let method = match s(a, "signatureMethod") {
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
                Auth::OAuth1(OAuth1Auth {
                    signature_method: method,
                    consumer_key: t("consumerKey", self),
                    consumer_secret: t("consumerSecret", self),
                    token: t("tokenKey", self),
                    token_secret: t("tokenSecret", self),
                    realm: opt(a, "realm"),
                    callback: opt(a, "callback"),
                    verifier: opt(a, "verifier"),
                    timestamp: opt(a, "timestamp"),
                    nonce: opt(a, "nonce"),
                    ..Default::default()
                })
            }
            "oauth2" => {
                let grant = match s(a, "grantType") {
                    "" | "authorization_code" => OAuth2Grant::AuthorizationCode,
                    "client_credentials" => OAuth2Grant::ClientCredentials,
                    "password" => OAuth2Grant::Password,
                    "implicit" => OAuth2Grant::Implicit,
                    other => {
                        self.warnings.push(format!(
                            "{label}: OAuth 2.0 grant \"{other}\" is not supported, auth set to none"
                        ));
                        return Auth::None;
                    }
                };
                let pw = grant == OAuth2Grant::Password;
                Auth::OAuth2(OAuth2Auth {
                    grant,
                    token_url: t("accessTokenUrl", self),
                    client_id: t("clientId", self),
                    client_secret: t("clientSecret", self),
                    scope: opt(a, "scope"),
                    audience: opt(a, "audience"),
                    username: opt(a, "username").filter(|_| pw),
                    password: opt(a, "password").filter(|_| pw),
                    client_auth: if flag(a, "credentialsInBody") {
                        OAuth2ClientAuth::Body
                    } else {
                        OAuth2ClientAuth::BasicHeader
                    },
                    auth_url: opt(a, "authorizationUrl"),
                    redirect_uri: opt(a, "redirectUrl"),
                    disable_pkce: grant == OAuth2Grant::AuthorizationCode && !flag(a, "usePkce"),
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

    /// Environment `data` flattened to variables (`a.b` for nested objects).
    fn env_vars(&mut self, data: Option<&Value>, label: &str) -> Vec<Variable> {
        fn walk(cx: &mut Cx, prefix: &str, v: &Value, label: &str, out: &mut Vec<Variable>) {
            let Some(o) = v.as_object() else { return };
            for (k, val) in o {
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                let value = match val {
                    Value::Object(_) => {
                        walk(cx, &key, val, label, out);
                        continue;
                    }
                    Value::String(x) => cx.tpl(x, label),
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                out.push(Variable {
                    description: Default::default(),
                    key,
                    value,
                    secret: false,
                    enabled: true,
                    ..Default::default()
                });
            }
        }
        let mut out = Vec::new();
        if let Some(d) = data {
            walk(self, "", d, label, &mut out);
        }
        out
    }

    // ---- v4 ---------------------------------------------------------------

    fn v4(&mut self, doc: &Value) -> Result<rigel_model::Collection, ImportError> {
        let resources = doc
            .get("resources")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("missing `resources` array"))?;
        let mut children: HashMap<&str, Vec<&Value>> = HashMap::new();
        for r in resources {
            if let Some(p) = r.get("parentId").and_then(Value::as_str) {
                children.entry(p).or_default().push(r);
            }
        }
        for list in children.values_mut() {
            list.sort_by(|a, b| {
                let ka = a.get("metaSortKey").and_then(Value::as_f64).unwrap_or(0.0);
                let kb = b.get("metaSortKey").and_then(Value::as_f64).unwrap_or(0.0);
                ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        let workspaces: Vec<&Value> = resources
            .iter()
            .filter(|r| s(r, "_type") == "workspace")
            .collect();
        let Some(first) = workspaces.first() else {
            // Older exports (format 2/3) may carry requests without a
            // workspace: everything whose parent is not in the file is a root.
            let ids: std::collections::HashSet<&str> =
                resources.iter().map(|r| s(r, "_id")).collect();
            let roots: Vec<&Value> = resources
                .iter()
                .filter(|r| matches!(s(r, "_type"), "request" | "request_group"))
                .filter(|r| {
                    r.get("parentId")
                        .and_then(Value::as_str)
                        .is_none_or(|p| !ids.contains(p))
                })
                .collect();
            if roots.is_empty() || doc.get("__export_format").and_then(Value::as_u64).is_none() {
                return Err(invalid("no workspace or requests found"));
            }
            children.insert("\u{0}root", roots);
            let mut collection = empty_collection("Insomnia import");
            collection.root.items = self.v4_items(&children, "\u{0}root");
            return Ok(collection);
        };

        let mut skipped: Vec<(String, usize)> = Vec::new();
        for r in resources {
            let ty = s(r, "_type");
            let silent = [
                "workspace",
                "request_group",
                "request",
                "environment",
                "workspace_meta",
                "request_meta",
                "request_group_meta",
                "git_repository",
                "cookie_jar",
            ];
            if !silent.contains(&ty) {
                match skipped.iter_mut().find(|(t, _)| t == ty) {
                    Some((_, n)) => *n += 1,
                    None => skipped.push((ty.to_owned(), 1)),
                }
            }
        }
        for (ty, n) in skipped {
            self.warnings.push(format!(
                "{n} `{ty}` resource(s) are not supported and were skipped"
            ));
        }

        let name = match s(first, "name") {
            "" => "Insomnia import",
            n => n,
        };
        let mut collection = empty_collection(name);
        collection.meta.description = opt(first, "description");
        collection.root.items = self.v4_items(&children, s(first, "_id"));

        for (i, ws) in workspaces.iter().enumerate() {
            let id = s(ws, "_id");
            let envs = children
                .get(id)
                .into_iter()
                .flatten()
                .filter(|r| s(r, "_type") == "environment");
            let base = envs.clone().next();
            let ws_label = format!("workspace \"{}\"", s(ws, "name"));
            if i > 0 {
                // Additional workspaces become folders; their base variables
                // have no per-folder home in Rigel.
                let mut folder = Folder {
                    name: s(ws, "name").to_owned(),
                    seq: collection.root.items.len() as u32 + 1,
                    path: String::new(),
                    auth: Auth::Inherit,
                    scripts: Scripts::default(),
                    items: self.v4_items(&children, id),
                };
                if folder.name.is_empty() {
                    folder.name = format!("Workspace {}", i + 1);
                }
                collection.root.items.push(Item::Folder(folder));
                if base.is_some() {
                    self.warnings.push(format!(
                        "{ws_label}: environments of additional workspaces were not imported"
                    ));
                }
                continue;
            }
            let Some(base) = base else { continue };
            self.variables = self.env_vars(base.get("data"), "base environment");
            let base_id = s(base, "_id");
            for sub in children.get(base_id).into_iter().flatten() {
                if s(sub, "_type") != "environment" {
                    continue;
                }
                let label = format!("environment \"{}\"", s(sub, "name"));
                let variables = self.env_vars(sub.get("data"), &label);
                if children
                    .get(s(sub, "_id"))
                    .is_some_and(|c| c.iter().any(|e| s(e, "_type") == "environment"))
                {
                    self.warnings.push(format!(
                        "{label}: nested sub-environments are not supported and were skipped"
                    ));
                }
                collection.environments.push(rigel_model::Environment {
                    color: Default::default(),
                    name: match s(sub, "name") {
                        "" => "Environment".to_owned(),
                        n => n.to_owned(),
                    },
                    variables,
                    hosts: Default::default(),
                });
            }
        }
        Ok(collection)
    }

    fn v4_items(&mut self, children: &HashMap<&str, Vec<&Value>>, parent: &str) -> Vec<Item> {
        let mut out = Vec::new();
        for r in children.get(parent).into_iter().flatten() {
            let seq = out.len() as u32 + 1;
            match s(r, "_type") {
                "request" => out.push(Item::Request(RequestItem {
                    path: String::new(),
                    request: self.request(r, seq),
                })),
                "request_group" => {
                    let name = match s(r, "name") {
                        "" => "Folder",
                        n => n,
                    };
                    let label = format!("folder \"{name}\"");
                    if r.get("environment")
                        .and_then(Value::as_object)
                        .is_some_and(|e| !e.is_empty())
                    {
                        self.warnings.push(format!(
                            "{label}: folder environment variables were not imported"
                        ));
                    }
                    let scripts = self.scripts(
                        opt(r, "preRequestScript").as_deref(),
                        opt(r, "afterResponseScript").as_deref(),
                        &label,
                    );
                    out.push(Item::Folder(Folder {
                        name: name.to_owned(),
                        seq,
                        path: String::new(),
                        auth: self.auth(r.get("authentication"), &label),
                        scripts,
                        items: self.v4_items(children, s(r, "_id")),
                    }));
                }
                _ => {}
            }
        }
        out
    }

    // ---- v5 ---------------------------------------------------------------

    fn v5(&mut self, doc: &Value) -> Result<rigel_model::Collection, ImportError> {
        let items = doc
            .get("collection")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("missing `collection` list"))?;
        let name = match s(doc, "name") {
            "" => "Insomnia import",
            n => n,
        };
        let mut collection = empty_collection(name);
        collection.meta.description = doc.get("meta").and_then(|m| opt(m, "description"));
        collection.root.items = self.v5_items(items);
        if let Some(env) = doc.get("environments").filter(|e| e.is_object()) {
            self.variables = self.env_vars(env.get("data"), "base environment");
            for sub in env
                .get("subEnvironments")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let label = format!("environment \"{}\"", s(sub, "name"));
                collection.environments.push(rigel_model::Environment {
                    color: Default::default(),
                    name: match s(sub, "name") {
                        "" => "Environment".to_owned(),
                        n => n.to_owned(),
                    },
                    variables: self.env_vars(sub.get("data"), &label),
                    hosts: Default::default(),
                });
            }
        }
        Ok(collection)
    }

    fn v5_items(&mut self, items: &[Value]) -> Vec<Item> {
        let mut sorted: Vec<&Value> = items.iter().collect();
        sorted.sort_by(|a, b| {
            let k = |v: &Value| {
                v.get("meta")
                    .and_then(|m| m.get("sortKey"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
            };
            k(a).partial_cmp(&k(b)).unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut out = Vec::new();
        for r in sorted {
            let seq = out.len() as u32 + 1;
            if let Some(kids) = r.get("children").and_then(Value::as_array) {
                let name = match s(r, "name") {
                    "" => "Folder",
                    n => n,
                };
                let label = format!("folder \"{name}\"");
                let (pre, post) = match r.get("scripts") {
                    Some(sc) => (opt(sc, "preRequest"), opt(sc, "afterResponse")),
                    None => (None, None),
                };
                let scripts = self.scripts(pre.as_deref(), post.as_deref(), &label);
                out.push(Item::Folder(Folder {
                    name: name.to_owned(),
                    seq,
                    path: String::new(),
                    auth: self.auth(r.get("authentication"), &label),
                    scripts,
                    items: self.v5_items(kids),
                }));
            } else if r.get("url").is_some() || r.get("method").is_some() {
                out.push(Item::Request(RequestItem {
                    path: String::new(),
                    request: self.request(r, seq),
                }));
            } else {
                self.warnings.push(format!(
                    "item \"{}\" is not an HTTP request or folder and was skipped",
                    s(r, "name")
                ));
            }
        }
        out
    }
}

/// Variable name for an expression inside `{{ }}`, if it is a plain reference.
///
/// Accepts `_.a.b`, `_['a b'].c`, `_["a"]` and bare `name`.
fn var_name(expr: &str) -> Option<String> {
    let Some(mut rest) = expr.strip_prefix('_').filter(|r| r.starts_with(['.', '['])) else {
        let ok = !expr.is_empty()
            && expr
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-'));
        return ok.then(|| expr.to_owned());
    };
    let mut parts: Vec<&str> = Vec::new();
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('.') {
            let end = r.find(['.', '[']).unwrap_or(r.len());
            if end == 0 {
                return None;
            }
            parts.push(&r[..end]);
            rest = &r[end..];
            continue;
        }
        let r = rest
            .strip_prefix("['")
            .or_else(|| rest.strip_prefix("[\""))?;
        let quote = if rest.starts_with("['") { "']" } else { "\"]" };
        let end = r.find(quote)?;
        parts.push(&r[..end]);
        rest = &r[end + 2..];
    }
    (!parts.is_empty() && parts.iter().all(|p| !p.is_empty())).then(|| parts.join("."))
}
