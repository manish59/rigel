//! Export to Insomnia v4 JSON (`__export_format: 4`).
//!
//! The output imports into Insomnia and back through
//! [`crate::insomnia::InsomniaImporter`]. Variables are written in
//! Insomnia's `{{ _.name }}` syntax; anything the format cannot hold is
//! reported in [`Exported::warnings`].

use rigel_model::{
    ApiKeyLocation, Auth, Body, Collection, Folder, Item, KeyValue, OAuth2ClientAuth, OAuth2Grant,
    Request, Scripts,
};
use serde_json::{Map, Value, json};

use super::postman::Exported;

/// Serialize `c` as an Insomnia v4 export.
pub fn insomnia(c: &Collection) -> String {
    insomnia_with_warnings(c).text
}

/// Like [`insomnia`], also returning warnings for anything dropped.
pub fn insomnia_with_warnings(c: &Collection) -> Exported {
    let mut cx = Cx::default();
    let ws = "wrk_rigel".to_owned();
    let mut res: Vec<Value> = vec![json!({
        "_id": ws, "_type": "workspace", "parentId": null,
        "name": c.meta.name, "description": c.meta.description.clone().unwrap_or_default(),
        "scope": "collection",
    })];
    if !matches!(c.meta.auth, Auth::None | Auth::Inherit) {
        cx.warn("collection auth has no Insomnia equivalent; set it on folders or requests".into());
    }
    if !c.meta.scripts.is_empty() {
        cx.warn("collection scripts were dropped".into());
    }
    cx.items(&c.root.items, &ws, &mut res);

    let base_id = "env_rigel_base".to_owned();
    let base_data = cx.env_data(&[], "collection variables");
    res.push(json!({
        "_id": base_id, "_type": "environment", "parentId": ws,
        "name": "Base Environment", "data": base_data, "metaSortKey": 0,
    }));
    for (i, e) in c.environments.iter().enumerate() {
        let data = cx.env_data(&e.variables, &format!("environment \"{}\"", e.name));
        let mut v = json!({
            "_id": format!("env_rigel_{}", i + 1), "_type": "environment", "parentId": base_id,
            "name": e.name, "data": data, "metaSortKey": i + 1,
        });
        if let Some(col) = &e.color {
            v["color"] = col.clone().into();
        }
        res.push(v);
    }
    let doc = json!({
        "_type": "export",
        "__export_format": 4,
        "__export_date": "1970-01-01T00:00:00.000Z",
        "__export_source": "rigel",
        "resources": res,
    });
    Exported {
        text: serde_json::to_string_pretty(&doc).unwrap_or_default(),
        warnings: cx.warnings,
    }
}

#[derive(Default)]
struct Cx {
    warnings: Vec<String>,
    next: u32,
}

/// `{{name}}` to Insomnia's `{{ _.name }}` (or `_['name']` for odd names).
fn tpl(input: &str) -> String {
    if !input.contains("{{") {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len() + 8);
    let mut rest = input;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find("}}") else {
            out.push_str(tail);
            return out;
        };
        let name = tail[2..end].trim();
        if name.is_empty() || name.starts_with('$') || name.starts_with('_') {
            out.push_str(&tail[..end + 2]);
        } else if name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        {
            out.push_str(&format!("{{{{ _.{name} }}}}"));
        } else {
            out.push_str(&format!("{{{{ _['{}'] }}}}", name.replace('\'', "")));
        }
        rest = &tail[end + 2..];
    }
    out.push_str(rest);
    out
}

fn decode(s: &str) -> String {
    let probe = format!("k={s}");
    url::form_urlencoded::parse(probe.as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

fn pairs(list: &[KeyValue]) -> Vec<Value> {
    list.iter()
        .map(|k| {
            let mut m = json!({"name": tpl(&k.key), "value": tpl(&k.value)});
            if !k.enabled {
                m["disabled"] = true.into();
            }
            if let Some(d) = &k.description {
                m["description"] = d.clone().into();
            }
            m
        })
        .collect()
}

impl Cx {
    fn warn(&mut self, w: String) {
        if !self.warnings.contains(&w) {
            self.warnings.push(w);
        }
    }

    fn id(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}_rigel_{}", self.next)
    }

    fn env_data(&mut self, vars: &[rigel_model::Variable], label: &str) -> Value {
        let mut m = Map::new();
        for v in vars {
            if !v.enabled {
                self.warn(format!(
                    "{label}: disabled variable \"{}\" was skipped",
                    v.key
                ));
                continue;
            }
            if v.secret {
                if !v.value.is_empty() {
                    self.warn(format!(
                        "{label}: secret variable \"{}\" was exported blank",
                        v.key
                    ));
                }
                m.insert(v.key.clone(), "".into());
            } else {
                m.insert(v.key.clone(), tpl(&v.value).into());
            }
        }
        Value::Object(m)
    }

    fn items(&mut self, items: &[Item], parent: &str, out: &mut Vec<Value>) {
        for (i, item) in items.iter().enumerate() {
            let sort = (i as i64 + 1) * 1000;
            match item {
                Item::Folder(f) => self.folder(f, parent, sort, out),
                Item::Request(r) => {
                    if !matches!(
                        r.request.kind,
                        rigel_model::RequestKind::Http | rigel_model::RequestKind::Graphql
                    ) {
                        self.warn(format!(
                            "request \"{}\" is not an HTTP request and was skipped",
                            r.request.name
                        ));
                        continue;
                    }
                    let v = self.request(&r.request, parent, sort);
                    out.push(v);
                }
            }
        }
    }

    fn folder(&mut self, f: &Folder, parent: &str, sort: i64, out: &mut Vec<Value>) {
        let id = self.id("fld");
        let label = format!("folder \"{}\"", f.name);
        let mut v = json!({
            "_id": id, "_type": "request_group", "parentId": parent,
            "name": f.name, "metaSortKey": sort, "environment": {},
        });
        if let Some(a) = self.auth(&f.auth, &label) {
            v["authentication"] = a;
        }
        self.scripts(&f.scripts, &label, &mut v);
        out.push(v);
        self.items(&f.items, &id, out);
    }

    fn scripts(&mut self, s: &Scripts, label: &str, v: &mut Value) {
        if let Some(p) = &s.pre_request {
            v["preRequestScript"] = p.code.clone().into();
        }
        if let Some(t) = &s.tests {
            v["afterResponseScript"] = t.code.clone().into();
        }
        if s.pre_request.is_some() || s.tests.is_some() {
            self.warn(format!(
                "{label}: scripts use `pm.*`; Insomnia runs its own `insomnia.*` API, port them there"
            ));
        }
        if s.setup.is_some() || s.teardown.is_some() {
            self.warn(format!("{label}: setup/teardown hooks were dropped"));
        }
    }

    fn request(&mut self, r: &Request, parent: &str, sort: i64) -> Value {
        let label = format!("request \"{}\"", r.name);
        let mut url = tpl(&r.url);
        let q: Vec<String> = r
            .params
            .iter()
            .filter(|p| p.enabled)
            .map(|p| {
                if p.value.is_empty() && !p.key.is_empty() {
                    tpl(&p.key)
                } else {
                    format!("{}={}", tpl(&p.key), tpl(&p.value))
                }
            })
            .collect();
        if !q.is_empty() {
            url.push('?');
            url.push_str(&q.join("&"));
        }
        let disabled: Vec<KeyValue> = r
            .params
            .iter()
            .filter(|p| !p.enabled)
            .map(|p| KeyValue {
                key: decode(&p.key),
                value: decode(&p.value),
                enabled: false,
                description: p.description.clone(),
            })
            .collect();
        let mut v = json!({
            "_id": self.id("req"), "_type": "request", "parentId": parent,
            "name": r.name, "method": r.method, "url": url,
            "parameters": pairs(&disabled),
            "headers": pairs(&r.headers),
            "body": self.body(&r.body, &label),
            "metaSortKey": sort,
            "settingFollowRedirects": if r.settings.follow_redirects { "global" } else { "off" },
        });
        if let Some(d) = &r.docs {
            v["description"] = d.clone().into();
        }
        if !r.path_vars.is_empty() {
            v["pathParameters"] = Value::Array(pairs(&r.path_vars));
            self.warn(format!(
                "{label}: path parameters need Insomnia 10 or newer"
            ));
        }
        if let Some(a) = self.auth(&r.auth, &label) {
            v["authentication"] = a;
        }
        self.scripts(&r.scripts, &label, &mut v);
        if !r.examples.is_empty() {
            self.warn(format!("{label}: saved examples were dropped"));
        }
        v
    }

    fn body(&mut self, b: &Body, label: &str) -> Value {
        match b {
            Body::None => json!({}),
            Body::Json { text } => json!({"mimeType": "application/json", "text": tpl(text)}),
            Body::Raw { text, content_type } => json!({
                "mimeType": content_type.as_deref().unwrap_or("text/plain"),
                "text": tpl(text),
            }),
            Body::FormUrlencoded { fields } => json!({
                "mimeType": "application/x-www-form-urlencoded", "params": pairs(fields),
            }),
            Body::Multipart { parts } => {
                let params: Vec<Value> = parts
                    .iter()
                    .map(|p| {
                        let mut m = json!({"name": tpl(&p.key)});
                        match &p.file {
                            Some(f) => {
                                m["type"] = "file".into();
                                m["fileName"] = f.clone().into();
                            }
                            None => {
                                m["type"] = "text".into();
                                m["value"] = tpl(&p.value).into();
                            }
                        }
                        if !p.enabled {
                            m["disabled"] = true.into();
                        }
                        if let Some(ct) = &p.content_type {
                            m["contentType"] = ct.clone().into();
                        }
                        m
                    })
                    .collect();
                if parts.iter().any(|p| !p.more_files.is_empty()) {
                    self.warn(format!(
                        "{label}: extra files under one multipart key were dropped"
                    ));
                }
                json!({"mimeType": "multipart/form-data", "params": params})
            }
            Body::Graphql { query, variables } => {
                let vars = variables
                    .as_deref()
                    .map(|t| serde_json::from_str::<Value>(t).unwrap_or_else(|_| t.into()));
                let mut m = json!({"query": tpl(query)});
                if let Some(v) = vars {
                    m["variables"] = v;
                }
                json!({"mimeType": "application/graphql", "text": m.to_string()})
            }
            Body::Binary { path, content_type } => json!({
                "mimeType": content_type.as_deref().unwrap_or("application/octet-stream"),
                "fileName": path,
            }),
        }
    }

    /// `None` means inherit (field omitted).
    fn auth(&mut self, a: &Auth, label: &str) -> Option<Value> {
        let t = tpl;
        Some(match a {
            Auth::Inherit => return None,
            Auth::None => json!({"type": "none"}),
            Auth::Basic { username, password } => json!({
                "type": "basic", "username": t(username), "password": t(password), "disabled": false,
            }),
            Auth::Bearer { token } => json!({"type": "bearer", "token": t(token), "prefix": ""}),
            Auth::Digest(d) => json!({
                "type": "digest", "username": t(&d.username), "password": t(&d.password),
            }),
            Auth::Ntlm(n) => {
                if !n.domain.is_empty() || !n.workstation.is_empty() {
                    self.warn(format!("{label}: NTLM domain/workstation were dropped"));
                }
                json!({"type": "ntlm", "username": t(&n.username), "password": t(&n.password)})
            }
            Auth::ApiKey {
                key,
                value,
                location,
            } => json!({
                "type": "apikey", "key": t(key), "value": t(value),
                "addTo": if *location == ApiKeyLocation::Query { "queryParams" } else { "header" },
            }),
            Auth::AwsSigV4(x) => json!({
                "type": "iam", "accessKeyId": t(&x.access_key), "secretAccessKey": t(&x.secret_key),
                "region": t(&x.region), "service": t(&x.service),
                "sessionToken": x.session_token.as_deref().map(t).unwrap_or_default(),
            }),
            Auth::OAuth2(o) => {
                let grant = match o.grant {
                    OAuth2Grant::ClientCredentials => "client_credentials",
                    OAuth2Grant::Password => "password",
                    OAuth2Grant::AuthorizationCode => "authorization_code",
                    OAuth2Grant::Implicit => "implicit",
                    _ if o.client_auth == OAuth2ClientAuth::PrivateKeyJwt => {
                        self.warn(format!(
                            "{label}: OAuth 2.0 private_key_jwt is not supported by Insomnia; auth dropped"
                        ));
                        return None;
                    }
                    OAuth2Grant::JwtBearer => {
                        self.warn(format!(
                            "{label}: OAuth 2.0 JWT bearer (signed assertion) is not supported by Insomnia; auth dropped"
                        ));
                        return None;
                    }
                    OAuth2Grant::DeviceCode => {
                        self.warn(format!(
                            "{label}: OAuth 2.0 device code is not supported by Insomnia; auth dropped"
                        ));
                        return None;
                    }
                };
                let mut m = json!({
                    "type": "oauth2", "grantType": grant,
                    "accessTokenUrl": t(&o.token_url), "clientId": t(&o.client_id),
                    "clientSecret": t(&o.client_secret),
                    "credentialsInBody": o.client_auth == OAuth2ClientAuth::Body,
                    "usePkce": o.grant == OAuth2Grant::AuthorizationCode && !o.disable_pkce,
                });
                for (k, v) in [
                    ("scope", &o.scope),
                    ("audience", &o.audience),
                    ("username", &o.username),
                    ("password", &o.password),
                    ("authorizationUrl", &o.auth_url),
                    ("redirectUrl", &o.redirect_uri),
                ] {
                    if let Some(v) = v {
                        m[k] = t(v).into();
                    }
                }
                m
            }
            other => {
                self.warn(format!(
                    "{label}: auth type {} has no supported Insomnia mapping and was dropped",
                    auth_name(other)
                ));
                return None;
            }
        })
    }
}

fn auth_name(a: &Auth) -> &'static str {
    match a {
        Auth::Jwt(_) => "jwt",
        Auth::OAuth1(_) => "oauth1",
        Auth::Hawk(_) => "hawk",
        Auth::Akamai(_) => "akamai_edgegrid",
        Auth::Asap(_) => "asap",
        _ => "other",
    }
}
