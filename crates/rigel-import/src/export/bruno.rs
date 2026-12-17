//! Export to a Bruno collection folder (`bruno.json`, `collection.bru`,
//! `folder.bru`, one `.bru` per request, `environments/*.bru`).
//!
//! [`bruno_files`] builds the files in memory; [`write_bruno`] writes them
//! under a directory. The result re-imports through
//! [`crate::bruno::import_dir`].

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;

use rigel_model::{
    ApiKeyLocation, Auth, Body, Collection, Environment, Folder, Item, KeyValue, OAuth2ClientAuth,
    OAuth2Grant, Request, Scripts,
};

use super::postman::Exported;

/// One file of the exported folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrunoFile {
    /// Path relative to the collection folder, `/`-separated.
    pub path: String,
    /// File text.
    pub content: String,
}

/// The exported folder, in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrunoExport {
    /// Files to write.
    pub files: Vec<BrunoFile>,
    /// Constructs that were dropped or approximated.
    pub warnings: Vec<String>,
}

/// Build the Bruno folder for `c` in memory.
pub fn bruno_files(c: &Collection) -> BrunoExport {
    let mut cx = Cx::default();
    let mut files = Vec::new();
    files.push(BrunoFile {
        path: "bruno.json".into(),
        content: serde_json::to_string_pretty(&serde_json::json!({
            "version": "1",
            "name": c.meta.name,
            "type": "collection",
            "ignore": ["node_modules", ".git"],
        }))
        .unwrap_or_default(),
    });
    let mut root = String::new();
    let auth = match &c.meta.auth {
        Auth::Inherit => &Auth::None,
        a => a,
    };
    cx.auth_blocks(auth, "collection", &mut root);
    cx.scripts(&c.meta.scripts, "collection", &mut root);
    if !root.is_empty() {
        files.push(BrunoFile {
            path: "collection.bru".into(),
            content: root,
        });
    }
    cx.items(&c.root.items, "", &mut files);
    let mut used = HashSet::new();
    for e in &c.environments {
        // The importer names an environment after its file stem.
        let stem = unique(&mut used, &e.name.replace(['/', '\\', ':'], "-"));
        files.push(BrunoFile {
            path: format!("environments/{stem}.bru"),
            content: cx.environment(e),
        });
    }
    BrunoExport {
        files,
        warnings: cx.warnings,
    }
}

/// Write the Bruno folder for `c` under `dir` (created if missing).
///
/// Returns the warnings. Existing files with the same names are replaced.
pub fn write_bruno(c: &Collection, dir: &Path) -> std::io::Result<Exported> {
    let out = bruno_files(c);
    for f in &out.files {
        let path = dir.join(&f.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, &f.content)?;
    }
    Ok(Exported {
        text: format!("{} files", out.files.len()),
        warnings: out.warnings,
    })
}

#[derive(Default)]
struct Cx {
    warnings: Vec<String>,
    warned_scripts: bool,
}

fn unique(used: &mut HashSet<String>, base: &str) -> String {
    let mut name = base.to_owned();
    let mut n = 2;
    while !used.insert(name.to_ascii_lowercase()) {
        name = format!("{base}-{n}");
        n += 1;
    }
    name
}

/// A `name { key: value }` block. Multi-line values use `'''`.
fn dict_block(name: &str, entries: &[(String, String, bool)]) -> String {
    let mut s = format!("{name} {{\n");
    for (k, v, on) in entries {
        let tilde = if *on { "" } else { "~" };
        if v.contains('\n') {
            let _ = writeln!(s, "  {tilde}{k}: '''");
            for l in v.split('\n') {
                let _ = writeln!(s, "  {l}");
            }
            s.push_str("  '''\n");
        } else {
            let _ = writeln!(s, "  {tilde}{k}: {v}");
        }
    }
    s.push_str("}\n\n");
    s
}

fn kv_block(name: &str, list: &[KeyValue]) -> String {
    let e: Vec<_> = list
        .iter()
        .map(|k| (k.key.clone(), k.value.clone(), k.enabled))
        .collect();
    dict_block(name, &e)
}

/// A block whose body is free text indented by two spaces.
fn text_block(name: &str, text: &str) -> String {
    let mut s = format!("{name} {{\n");
    for l in text.split('\n') {
        if l.is_empty() {
            s.push('\n');
        } else {
            let _ = writeln!(s, "  {l}");
        }
    }
    s.push_str("}\n\n");
    s
}

impl Cx {
    fn warn(&mut self, w: String) {
        if !self.warnings.contains(&w) {
            self.warnings.push(w);
        }
    }

    fn items(&mut self, items: &[Item], dir: &str, files: &mut Vec<BrunoFile>) {
        let mut used = HashSet::new();
        used.insert("environments".to_owned());
        used.insert("node_modules".to_owned());
        for (i, item) in items.iter().enumerate() {
            let seq = i as u32 + 1;
            match item {
                Item::Folder(f) => {
                    let name = unique(&mut used, &rigel_model::fs::slugify(&f.name));
                    let sub = if dir.is_empty() {
                        name
                    } else {
                        format!("{dir}/{name}")
                    };
                    files.push(BrunoFile {
                        path: format!("{sub}/folder.bru"),
                        content: self.folder(f, seq),
                    });
                    self.items(&f.items, &sub, files);
                }
                Item::Request(r) => {
                    let req = &r.request;
                    if !matches!(
                        req.kind,
                        rigel_model::RequestKind::Http | rigel_model::RequestKind::Graphql
                    ) {
                        self.warn(format!(
                            "request \"{}\" is not an HTTP request and was skipped",
                            req.name
                        ));
                        continue;
                    }
                    let stem = unique(&mut used, &rigel_model::fs::slugify(&req.name));
                    let path = if dir.is_empty() {
                        format!("{stem}.bru")
                    } else {
                        format!("{dir}/{stem}.bru")
                    };
                    files.push(BrunoFile {
                        path,
                        content: self.request(req, seq),
                    });
                }
            }
        }
    }

    fn folder(&mut self, f: &Folder, seq: u32) -> String {
        let label = format!("folder \"{}\"", f.name);
        let mut s = dict_block(
            "meta",
            &[
                ("name".into(), f.name.clone(), true),
                ("seq".into(), seq.to_string(), true),
            ],
        );
        self.auth_blocks(&f.auth, &label, &mut s);
        self.scripts(&f.scripts, &label, &mut s);
        s
    }

    fn scripts(&mut self, sc: &Scripts, label: &str, out: &mut String) {
        if let Some(p) = &sc.pre_request {
            out.push_str(&text_block("script:pre-request", &p.code));
        }
        if let Some(t) = &sc.tests {
            out.push_str(&text_block("tests", &t.code));
        }
        if (sc.pre_request.is_some() || sc.tests.is_some()) && !self.warned_scripts {
            self.warned_scripts = true;
            self.warn(format!(
                "{label}: scripts use `pm.*`; Bruno runs its own `bru`/`req`/`res` API, port them there"
            ));
        }
        if sc.setup.is_some() || sc.teardown.is_some() {
            self.warn(format!("{label}: setup/teardown hooks were dropped"));
        }
    }

    fn request(&mut self, r: &Request, seq: u32) -> String {
        let label = format!("request \"{}\"", r.name);
        let method = r.method.to_ascii_lowercase();
        let method = if [
            "get", "post", "put", "delete", "patch", "options", "head", "connect", "trace",
        ]
        .contains(&method.as_str())
        {
            method
        } else {
            self.warn(format!(
                "{label}: method \"{}\" is not supported by Bruno; GET is used",
                r.method
            ));
            "get".into()
        };
        let mut url = r.url.clone();
        let q: Vec<String> = r
            .params
            .iter()
            .filter(|p| p.enabled)
            .map(|p| format!("{}={}", p.key, p.value))
            .collect();
        if !q.is_empty() {
            url.push('?');
            url.push_str(&q.join("&"));
        }
        let (mode, body_blocks) = self.body(&r.body, &label);
        let (auth_mode, auth_blocks) = self.auth(&r.auth, &label);

        let mut s = dict_block(
            "meta",
            &[
                ("name".into(), r.name.clone(), true),
                (
                    "type".into(),
                    if matches!(r.body, Body::Graphql { .. }) {
                        "graphql"
                    } else {
                        "http"
                    }
                    .into(),
                    true,
                ),
                ("seq".into(), seq.to_string(), true),
            ],
        );
        s.push_str(&dict_block(
            &method,
            &[
                ("url".into(), url, true),
                ("body".into(), mode.into(), true),
                ("auth".into(), auth_mode.into(), true),
            ],
        ));
        if !r.params.is_empty() {
            s.push_str(&kv_block("params:query", &r.params));
        }
        if !r.path_vars.is_empty() {
            s.push_str(&kv_block("params:path", &r.path_vars));
        }
        if !r.headers.is_empty() {
            s.push_str(&kv_block("headers", &r.headers));
        }
        s.push_str(&auth_blocks);
        s.push_str(&body_blocks);
        self.scripts(&r.scripts, &label, &mut s);
        if let Some(d) = &r.docs {
            s.push_str(&text_block("docs", d));
        }
        if !r.examples.is_empty() {
            self.warn(format!("{label}: saved examples were dropped"));
        }
        s
    }

    /// Body mode name and its blocks.
    fn body(&mut self, b: &Body, label: &str) -> (&'static str, String) {
        match b {
            Body::None => ("none", String::new()),
            Body::Json { text } => ("json", text_block("body:json", text)),
            Body::Raw { text, content_type } => {
                let ct = content_type.as_deref().unwrap_or("text/plain");
                let lower = ct.to_ascii_lowercase();
                if lower.contains("xml") {
                    ("xml", text_block("body:xml", text))
                } else if lower.contains("sparql") {
                    ("sparql", text_block("body:sparql", text))
                } else if lower.contains("json") {
                    ("json", text_block("body:json", text))
                } else {
                    if lower != "text/plain" {
                        self.warn(format!(
                            "{label}: content type \"{ct}\" was dropped (body written as text)"
                        ));
                    }
                    ("text", text_block("body:text", text))
                }
            }
            Body::FormUrlencoded { fields } => {
                ("formUrlEncoded", kv_block("body:form-urlencoded", fields))
            }
            Body::Multipart { parts } => {
                let e: Vec<_> = parts
                    .iter()
                    .map(|p| {
                        let v = match &p.file {
                            Some(f) => format!("@file({f})"),
                            None => p.value.clone(),
                        };
                        (p.key.clone(), v, p.enabled)
                    })
                    .collect();
                if parts.iter().any(|p| !p.more_files.is_empty()) {
                    self.warn(format!(
                        "{label}: extra files under one multipart key were dropped"
                    ));
                }
                ("multipartForm", dict_block("body:multipart-form", &e))
            }
            Body::Graphql { query, variables } => {
                let mut s = text_block("body:graphql", query);
                if let Some(v) = variables {
                    s.push_str(&text_block("body:graphql:vars", v));
                }
                ("graphql", s)
            }
            Body::Binary { path, .. } => (
                "file",
                dict_block(
                    "body:file",
                    &[("file".into(), format!("@file({path})"), true)],
                ),
            ),
        }
    }

    /// Auth blocks for a folder or collection (`auth { mode }` plus detail).
    fn auth_blocks(&mut self, a: &Auth, label: &str, out: &mut String) {
        if matches!(a, Auth::Inherit | Auth::None) && label != "collection" {
            if matches!(a, Auth::None) {
                out.push_str(&dict_block("auth", &[("mode".into(), "none".into(), true)]));
            }
            return;
        }
        let (mode, blocks) = self.auth(a, label);
        if mode != "none" && mode != "inherit" {
            out.push_str(&dict_block("auth", &[("mode".into(), mode.into(), true)]));
            out.push_str(&blocks);
        }
    }

    /// Auth mode name and the detail block.
    fn auth(&mut self, a: &Auth, label: &str) -> (&'static str, String) {
        let d = |name: &str, e: Vec<(&str, String)>| {
            let e: Vec<_> = e
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v, true))
                .collect();
            dict_block(name, &e)
        };
        match a {
            Auth::Inherit => ("inherit", String::new()),
            Auth::None => ("none", String::new()),
            Auth::Basic { username, password } => (
                "basic",
                d(
                    "auth:basic",
                    vec![
                        ("username", username.clone()),
                        ("password", password.clone()),
                    ],
                ),
            ),
            Auth::Bearer { token } => ("bearer", d("auth:bearer", vec![("token", token.clone())])),
            Auth::Digest(x) => (
                "digest",
                d(
                    "auth:digest",
                    vec![
                        ("username", x.username.clone()),
                        ("password", x.password.clone()),
                    ],
                ),
            ),
            Auth::Ntlm(x) => (
                "ntlm",
                d(
                    "auth:ntlm",
                    vec![
                        ("username", x.username.clone()),
                        ("password", x.password.clone()),
                        ("domain", x.domain.clone()),
                    ],
                ),
            ),
            Auth::AwsSigV4(x) => (
                "awsv4",
                d(
                    "auth:awsv4",
                    vec![
                        ("accessKeyId", x.access_key.clone()),
                        ("secretAccessKey", x.secret_key.clone()),
                        ("sessionToken", x.session_token.clone().unwrap_or_default()),
                        ("service", x.service.clone()),
                        ("region", x.region.clone()),
                    ],
                ),
            ),
            Auth::ApiKey {
                key,
                value,
                location,
            } => (
                "apikey",
                d(
                    "auth:apikey",
                    vec![
                        ("key", key.clone()),
                        ("value", value.clone()),
                        (
                            "placement",
                            if *location == ApiKeyLocation::Query {
                                "queryparams"
                            } else {
                                "header"
                            }
                            .into(),
                        ),
                    ],
                ),
            ),
            Auth::OAuth2(o) => {
                let grant = match o.grant {
                    OAuth2Grant::ClientCredentials => "client_credentials",
                    OAuth2Grant::Password => "password",
                    OAuth2Grant::AuthorizationCode => "authorization_code",
                    OAuth2Grant::Implicit => "implicit",
                    _ if o.client_auth == OAuth2ClientAuth::PrivateKeyJwt => {
                        self.warn(format!(
                            "{label}: OAuth 2.0 private_key_jwt is not supported by Bruno; auth dropped"
                        ));
                        return ("none", String::new());
                    }
                    OAuth2Grant::JwtBearer => {
                        self.warn(format!(
                            "{label}: OAuth 2.0 JWT bearer (signed assertion) is not supported by Bruno; auth dropped"
                        ));
                        return ("none", String::new());
                    }
                    OAuth2Grant::DeviceCode => {
                        self.warn(format!(
                            "{label}: OAuth 2.0 device code is not supported by Bruno; auth dropped"
                        ));
                        return ("none", String::new());
                    }
                };
                let mut e = vec![
                    ("grant_type", grant.to_owned()),
                    ("access_token_url", o.token_url.clone()),
                    ("client_id", o.client_id.clone()),
                    ("client_secret", o.client_secret.clone()),
                    (
                        "credentials_placement",
                        if o.client_auth == OAuth2ClientAuth::Body {
                            "body"
                        } else {
                            "basic_auth_header"
                        }
                        .into(),
                    ),
                ];
                for (k, v) in [
                    ("scope", &o.scope),
                    ("username", &o.username),
                    ("password", &o.password),
                    ("authorization_url", &o.auth_url),
                    ("callback_url", &o.redirect_uri),
                ] {
                    if let Some(v) = v {
                        e.push((k, v.clone()));
                    }
                }
                if o.grant == OAuth2Grant::AuthorizationCode && !o.disable_pkce {
                    e.push(("pkce", "true".into()));
                }
                ("oauth2", d("auth:oauth2", e))
            }
            other => {
                let name = match other {
                    Auth::Jwt(_) => "jwt",
                    Auth::OAuth1(_) => "oauth1",
                    Auth::Hawk(_) => "hawk",
                    Auth::Akamai(_) => "akamai_edgegrid",
                    _ => "asap",
                };
                self.warn(format!(
                    "{label}: auth type {name} has no Bruno mapping and was dropped"
                ));
                ("none", String::new())
            }
        }
    }

    fn environment(&mut self, e: &Environment) -> String {
        let plain: Vec<_> = e
            .variables
            .iter()
            .filter(|v| !v.secret)
            .map(|v| (v.key.clone(), v.value.clone(), v.enabled))
            .collect();
        let mut s = dict_block("vars", &plain);
        let secrets: Vec<&rigel_model::Variable> =
            e.variables.iter().filter(|v| v.secret).collect();
        if !secrets.is_empty() {
            s.push_str("vars:secret [\n");
            for v in &secrets {
                let _ = writeln!(s, "  {}{},", if v.enabled { "" } else { "~" }, v.key);
                if !v.value.is_empty() {
                    self.warn(format!(
                        "environment \"{}\": secret variable \"{}\" was exported without its value",
                        e.name, v.key
                    ));
                }
            }
            s.push_str("]\n");
        }
        s
    }
}
