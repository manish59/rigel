//! Bruno importer: a collection directory of `.bru` files (plus
//! `bruno.json`, `collection.bru`, `folder.bru`, `environments/*.bru`), or
//! a single `.bru` request passed as text.

use std::path::Path;

use rigel_model::{
    ApiKeyLocation, Auth, AwsSigV4Auth, Body, DigestAuth, Environment, Folder, Item, KeyValue,
    MultipartPart, NtlmAuth, OAuth2Auth, OAuth2ClientAuth, OAuth2Grant, Request, RequestItem,
    Script, ScriptLang, Scripts, Variable,
};

use crate::{ImportError, Imported, Importer, empty_collection};

/// Importer for a single `.bru` request file (use [`import_dir`] for a collection).
pub struct BrunoImporter;

impl Importer for BrunoImporter {
    fn id(&self) -> &'static str {
        "bruno"
    }

    fn detect(&self, input: &str) -> bool {
        let t = input.trim_start();
        t.starts_with("meta {") && !t.starts_with('{')
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        let mut cx = Cx::default();
        let blocks = parse_blocks(input).map_err(invalid)?;
        let request = cx
            .request(&blocks, "request", 1)
            .ok_or_else(|| invalid("not an HTTP request (no method block)"))?;
        let mut collection = empty_collection(request.name.clone());
        collection.root.items.push(Item::Request(RequestItem {
            path: String::new(),
            request,
        }));
        Ok(Imported {
            variables: Vec::new(),
            collection,
            warnings: cx.warnings,
        })
    }
}

fn invalid(message: impl Into<String>) -> ImportError {
    ImportError::Invalid {
        format: "bruno",
        message: message.into(),
    }
}

/// Import the Bruno collection rooted at `dir`.
pub fn import_dir(dir: &Path) -> Result<Imported, ImportError> {
    let config = dir.join("bruno.json");
    let cfg_text = std::fs::read_to_string(&config)
        .map_err(|e| invalid(format!("reading {}: {e}", config.display())))?;
    let cfg: serde_json::Value = serde_json::from_str(&cfg_text)
        .map_err(|e| invalid(format!("{}: {e}", config.display())))?;
    let name = cfg
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "Bruno import".to_owned());

    let mut cx = Cx::default();
    let mut collection = empty_collection(name);

    let root_bru = dir.join("collection.bru");
    if root_bru.is_file() {
        let blocks = read_blocks(&root_bru)?;
        let (auth, scripts) = cx.container(&blocks, "collection");
        collection.meta.auth = match auth {
            Auth::Inherit => Auth::None,
            a => a,
        };
        collection.meta.scripts = scripts.clone();
        collection.root.auth = collection.meta.auth.clone();
        collection.root.scripts = scripts;
    }
    collection.root.items = cx.walk(dir)?;

    let env_dir = dir.join("environments");
    if env_dir.is_dir() {
        let mut files = list(&env_dir)?;
        files.retain(|p| p.extension().is_some_and(|e| e == "bru"));
        for f in files {
            let blocks = read_blocks(&f)?;
            let name = f
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            collection.environments.push(env(&blocks, name));
        }
    }
    Ok(Imported {
        variables: Vec::new(),
        collection,
        warnings: cx.warnings,
    })
}

fn env(blocks: &[Block], name: String) -> Environment {
    let mut variables: Vec<Variable> = blocks
        .iter()
        .filter(|b| b.name == "vars")
        .flat_map(|b| dict(&b.lines))
        .map(|(key, value, enabled)| Variable {
            description: Default::default(),
            key,
            value,
            secret: false,
            enabled,
            ..Default::default()
        })
        .collect();
    for b in blocks.iter().filter(|b| b.name == "vars:secret") {
        for line in &b.lines {
            let key = line.trim().trim_end_matches(',').trim();
            if key.is_empty() {
                continue;
            }
            let (key, enabled) = match key.strip_prefix('~') {
                Some(k) => (k, false),
                None => (key, true),
            };
            variables.push(Variable {
                description: Default::default(),
                key: key.to_owned(),
                value: String::new(),
                secret: true,
                enabled,
                ..Default::default()
            });
        }
    }
    Environment {
        color: Default::default(),
        name,
        variables,
        hosts: Default::default(),
    }
}

fn list(dir: &Path) -> Result<Vec<std::path::PathBuf>, ImportError> {
    let rd =
        std::fs::read_dir(dir).map_err(|e| invalid(format!("reading {}: {e}", dir.display())))?;
    let mut v: Vec<_> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    v.sort();
    Ok(v)
}

/// Largest `.bru` / config file read.
const MAX_BRU_BYTES: u64 = 4 * 1024 * 1024;
/// Deepest folder nesting walked.
const MAX_DEPTH: usize = 32;

fn read_blocks(path: &Path) -> Result<Vec<Block>, ImportError> {
    use std::io::Read;
    let bad = |e: String| invalid(format!("reading {}: {e}", path.display()));
    let meta = std::fs::symlink_metadata(path).map_err(|e| bad(e.to_string()))?;
    if !meta.is_file() {
        return Err(bad("not a regular file (symlinks are not followed)".into()));
    }
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| bad(e.to_string()))?
        .take(MAX_BRU_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| bad(e.to_string()))?;
    if buf.len() as u64 > MAX_BRU_BYTES {
        return Err(bad("file too large".into()));
    }
    let text = String::from_utf8(buf).map_err(|e| bad(e.to_string()))?;
    parse_blocks(&text).map_err(|e| invalid(format!("{}: {e}", path.display())))
}

// ---- .bru block parser ------------------------------------------------------

/// One `name { ... }` (or `name [ ... ]`) block with its raw inner lines.
#[derive(Debug)]
struct Block {
    name: String,
    lines: Vec<String>,
}

fn parse_blocks(src: &str) -> Result<Vec<Block>, String> {
    let mut blocks = Vec::new();
    let mut cur: Option<(String, char, Vec<String>)> = None;
    for (n, line) in src.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        match &mut cur {
            None => {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                let open = if t.ends_with('{') {
                    '}'
                } else if t.ends_with('[') {
                    ']'
                } else {
                    return Err(format!(
                        "line {}: expected a block header, got `{t}`",
                        n + 1
                    ));
                };
                let name = t[..t.len() - 1].trim().to_owned();
                cur = Some((name, open, Vec::new()));
            }
            Some((_, close, lines)) => {
                if line.len() == 1 && line.starts_with(*close) {
                    if let Some((name, _, lines)) = cur.take() {
                        blocks.push(Block { name, lines });
                    }
                } else {
                    lines.push(line.to_owned());
                }
            }
        }
    }
    if let Some((name, _, _)) = cur {
        return Err(format!("block `{name}` is not closed"));
    }
    Ok(blocks)
}

/// `key: value` lines; `~key` disables; `'''` opens a multi-line value.
fn dict(lines: &[String]) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        i += 1;
        if line.is_empty() {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let k = k.trim();
        let (k, enabled) = match k.strip_prefix('~') {
            Some(k) => (k, false),
            None => (k, true),
        };
        let mut v = v.trim().to_owned();
        if v == "'''" {
            let mut buf = Vec::new();
            while i < lines.len() && lines[i].trim() != "'''" {
                buf.push(lines[i].strip_prefix("  ").unwrap_or(&lines[i]).to_owned());
                i += 1;
            }
            i += 1;
            v = buf.join("\n");
        }
        out.push((k.to_owned(), v, enabled));
    }
    out
}

/// Text blocks: strip the two-space indent.
fn text(lines: &[String]) -> String {
    lines
        .iter()
        .map(|l| l.strip_prefix("  ").unwrap_or(l))
        .collect::<Vec<_>>()
        .join("\n")
}

fn find<'a>(blocks: &'a [Block], name: &str) -> Option<&'a Block> {
    blocks.iter().find(|b| b.name == name)
}

fn get(d: &[(String, String, bool)], key: &str) -> String {
    d.iter()
        .find(|(k, _, _)| k == key)
        .map(|(_, v, _)| v.clone())
        .unwrap_or_default()
}

fn some(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

fn kvs(lines: &[String]) -> Vec<KeyValue> {
    dict(lines)
        .into_iter()
        .map(|(key, value, enabled)| KeyValue {
            key,
            value,
            enabled,
            description: None,
        })
        .collect()
}

// ---- conversion -------------------------------------------------------------

#[derive(Default)]
struct Cx {
    warnings: Vec<String>,
    warned_api: bool,
    depth: usize,
}

const METHODS: &[&str] = &[
    "get", "post", "put", "delete", "patch", "options", "head", "connect", "trace",
];

impl Cx {
    fn walk(&mut self, dir: &Path) -> Result<Vec<Item>, ImportError> {
        // (seq, name, item)
        let mut found: Vec<(Option<u32>, String, Item)> = Vec::new();
        if self.depth >= MAX_DEPTH {
            self.warnings
                .push(format!("{}: nested too deeply, skipped", dir.display()));
            return Ok(Vec::new());
        }
        for path in list(dir)? {
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                self.warnings
                    .push(format!("{}: symlink skipped", path.display()));
                continue;
            }
            let fname = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if meta.is_dir() {
                if fname.starts_with('.') || fname == "node_modules" || fname == "environments" {
                    continue;
                }
                let mut folder = Folder {
                    name: fname.clone(),
                    seq: 0,
                    path: String::new(),
                    auth: Auth::Inherit,
                    scripts: Scripts::default(),
                    items: vec![],
                };
                let mut seq = None;
                let folder_bru = path.join("folder.bru");
                if folder_bru.is_file() {
                    let blocks = read_blocks(&folder_bru)?;
                    if let Some(meta) = find(&blocks, "meta") {
                        let d = dict(&meta.lines);
                        if let Some(n) = some(get(&d, "name")) {
                            folder.name = n;
                        }
                        seq = get(&d, "seq").parse().ok();
                    }
                    let (auth, scripts) = self.container(&blocks, &format!("folder \"{fname}\""));
                    folder.auth = auth;
                    folder.scripts = scripts;
                }
                self.depth += 1;
                let items = self.walk(&path);
                self.depth -= 1;
                folder.items = items?;
                found.push((seq, folder.name.clone(), Item::Folder(folder)));
            } else if fname.ends_with(".bru") && fname != "collection.bru" && fname != "folder.bru"
            {
                let blocks = read_blocks(&path)?;
                let label = path.display().to_string();
                match self.request(&blocks, &label, 0) {
                    Some(r) => {
                        let seq = find(&blocks, "meta")
                            .and_then(|m| get(&dict(&m.lines), "seq").parse().ok());
                        found.push((
                            seq,
                            r.name.clone(),
                            Item::Request(RequestItem {
                                path: String::new(),
                                request: r,
                            }),
                        ));
                    }
                    None => self.warnings.push(format!(
                        "{label}: not an HTTP request (gRPC/other), skipped"
                    )),
                }
            }
        }
        found.sort_by(|a, b| {
            (a.0.unwrap_or(u32::MAX), a.1.as_str()).cmp(&(b.0.unwrap_or(u32::MAX), b.1.as_str()))
        });
        let mut out = Vec::with_capacity(found.len());
        for (i, (_, _, mut item)) in found.into_iter().enumerate() {
            match &mut item {
                Item::Folder(f) => f.seq = i as u32 + 1,
                Item::Request(r) => r.request.seq = i as u32 + 1,
            }
            out.push(item);
        }
        Ok(out)
    }

    /// Auth and scripts of a `collection.bru` / `folder.bru`.
    fn container(&mut self, blocks: &[Block], label: &str) -> (Auth, Scripts) {
        let mode = find(blocks, "auth")
            .map(|b| get(&dict(&b.lines), "mode"))
            .unwrap_or_default();
        let auth = self.auth(blocks, &mode, label);
        if find(blocks, "headers").is_some() {
            self.warnings.push(format!(
                "{label}: headers set on a collection/folder cannot be inherited and were dropped"
            ));
        }
        for extra in ["vars:pre-request", "vars:post-response", "assert"] {
            if find(blocks, extra).is_some() {
                self.warnings.push(format!(
                    "{label}: `{extra}` block is not supported and was dropped"
                ));
            }
        }
        (auth, self.scripts(blocks, label))
    }

    fn scripts(&mut self, blocks: &[Block], label: &str) -> Scripts {
        let body = |name: &str| find(blocks, name).map(|b| text(&b.lines));
        let pre = body("script:pre-request").filter(|s| !s.trim().is_empty());
        let post = body("script:post-response").filter(|s| !s.trim().is_empty());
        let tests = body("tests").filter(|s| !s.trim().is_empty());
        let combined = match (post, tests) {
            (Some(p), Some(t)) => Some(format!("{p}\n{t}")),
            (p, t) => p.or(t),
        };
        let mk = |code: Option<String>| {
            code.map(|code| Script {
                lang: ScriptLang::Js,
                code,
            })
        };
        let scripts = Scripts {
            pre_request: mk(pre),
            tests: mk(combined),
            ..Default::default()
        };
        if !scripts.is_empty() && !self.warned_api {
            self.warned_api = true;
            self.warnings.push(format!(
                "{label}: scripts use Bruno's `bru`/`req`/`res`/`test` API; port them to `pm.*` before running"
            ));
        }
        scripts
    }

    fn request(&mut self, blocks: &[Block], label: &str, seq: u32) -> Option<Request> {
        let meta = find(blocks, "meta")
            .map(|b| dict(&b.lines))
            .unwrap_or_default();
        if let Some(ty) = some(get(&meta, "type"))
            && ty != "http"
            && ty != "graphql"
        {
            return None;
        }
        let (method, mblock) = blocks.iter().find_map(|b| {
            METHODS
                .contains(&b.name.as_str())
                .then_some((b.name.as_str(), b))
        })?;
        let m = dict(&mblock.lines);
        let name = some(get(&meta, "name")).unwrap_or_else(|| "Untitled".to_owned());
        let label = format!("request \"{name}\" ({label})");

        let raw_url = get(&m, "url");
        let (base, query) = match raw_url.split_once('?') {
            Some((b, q)) => (b.to_owned(), q.to_owned()),
            None => (raw_url, String::new()),
        };
        let mut r = Request::new(name, method.to_uppercase(), base);
        r.seq = get(&meta, "seq").parse().unwrap_or(seq);
        r.params = match find(blocks, "params:query") {
            Some(b) => kvs(&b.lines),
            None => query
                .split('&')
                .filter(|p| !p.is_empty())
                .map(|p| match p.split_once('=') {
                    Some((k, v)) => KeyValue::new(k, v),
                    None => KeyValue::new(p, ""),
                })
                .collect(),
        };
        if let Some(b) = find(blocks, "params:path") {
            r.path_vars = kvs(&b.lines);
        }
        if let Some(b) = find(blocks, "headers") {
            r.headers = kvs(&b.lines);
        }
        r.docs = find(blocks, "docs")
            .map(|b| text(&b.lines))
            .filter(|d| !d.trim().is_empty());
        r.body = self.body(blocks, &get(&m, "body"), &label);
        let mode = get(&m, "auth");
        r.auth = self.auth(blocks, &mode, &label);
        r.scripts = self.scripts(blocks, &label);
        for extra in ["vars:pre-request", "vars:post-response", "assert"] {
            if find(blocks, extra).is_some() {
                self.warnings.push(format!(
                    "{label}: `{extra}` block is not supported and was dropped"
                ));
            }
        }
        Some(r)
    }

    fn body(&mut self, blocks: &[Block], mode: &str, label: &str) -> Body {
        let t = |name: &str| {
            find(blocks, name)
                .map(|b| text(&b.lines))
                .unwrap_or_default()
        };
        match mode {
            "" | "none" => Body::None,
            "json" => Body::Json {
                text: t("body:json"),
            },
            "text" => Body::Raw {
                text: t("body:text"),
                content_type: Some("text/plain".into()),
            },
            "xml" => Body::Raw {
                text: t("body:xml"),
                content_type: Some("application/xml".into()),
            },
            "sparql" => Body::Raw {
                text: t("body:sparql"),
                content_type: Some("application/sparql-query".into()),
            },
            "graphql" => Body::Graphql {
                query: t("body:graphql"),
                variables: some(t("body:graphql:vars")),
            },
            "formUrlEncoded" | "form-urlencoded" => Body::FormUrlencoded {
                fields: find(blocks, "body:form-urlencoded")
                    .map(|b| kvs(&b.lines))
                    .unwrap_or_default(),
            },
            "multipartForm" | "multipart-form" => {
                let parts = find(blocks, "body:multipart-form")
                    .map(|b| dict(&b.lines))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(key, value, enabled)| {
                        let file = value
                            .strip_prefix("@file(")
                            .and_then(|v| v.strip_suffix(')'))
                            .map(|v| v.split('|').next().unwrap_or(v).to_owned());
                        MultipartPart {
                            key,
                            value: if file.is_some() { String::new() } else { value },
                            file,
                            enabled,
                            ..MultipartPart::text("", "")
                        }
                    })
                    .collect();
                Body::Multipart { parts }
            }
            "file" => {
                let path = find(blocks, "body:file").and_then(|b| {
                    dict(&b.lines).into_iter().find_map(|(_, v, _)| {
                        v.strip_prefix("@file(")
                            .and_then(|v| v.strip_suffix(')'))
                            .map(str::to_owned)
                    })
                });
                match path {
                    Some(path) => Body::Binary {
                        path,
                        content_type: None,
                    },
                    None => {
                        self.warnings
                            .push(format!("{label}: file body has no path, body dropped"));
                        Body::None
                    }
                }
            }
            other => {
                self.warnings.push(format!(
                    "{label}: body mode \"{other}\" is not supported, body dropped"
                ));
                Body::None
            }
        }
    }

    fn auth(&mut self, blocks: &[Block], mode: &str, label: &str) -> Auth {
        let d = |name: &str| {
            find(blocks, name)
                .map(|b| dict(&b.lines))
                .unwrap_or_default()
        };
        match mode {
            "" | "inherit" => Auth::Inherit,
            "none" => Auth::None,
            "basic" => {
                let a = d("auth:basic");
                Auth::Basic {
                    username: get(&a, "username"),
                    password: get(&a, "password"),
                }
            }
            "bearer" => Auth::Bearer {
                token: get(&d("auth:bearer"), "token"),
            },
            "digest" => {
                let a = d("auth:digest");
                Auth::Digest(DigestAuth {
                    username: get(&a, "username"),
                    password: get(&a, "password"),
                })
            }
            "ntlm" => {
                let a = d("auth:ntlm");
                Auth::Ntlm(NtlmAuth {
                    username: get(&a, "username"),
                    password: get(&a, "password"),
                    domain: get(&a, "domain"),
                    workstation: String::new(),
                })
            }
            "awsv4" => {
                let a = d("auth:awsv4");
                Auth::AwsSigV4(AwsSigV4Auth {
                    access_key: get(&a, "accessKeyId"),
                    secret_key: get(&a, "secretAccessKey"),
                    region: get(&a, "region"),
                    service: get(&a, "service"),
                    session_token: some(get(&a, "sessionToken")),
                })
            }
            "apikey" => {
                let a = d("auth:apikey");
                Auth::ApiKey {
                    key: get(&a, "key"),
                    value: get(&a, "value"),
                    location: if get(&a, "placement") == "queryparams" {
                        ApiKeyLocation::Query
                    } else {
                        ApiKeyLocation::Header
                    },
                }
            }
            "oauth2" => {
                let a = d("auth:oauth2");
                let grant = match get(&a, "grant_type").as_str() {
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
                    token_url: get(&a, "access_token_url"),
                    client_id: get(&a, "client_id"),
                    client_secret: get(&a, "client_secret"),
                    scope: some(get(&a, "scope")),
                    username: some(get(&a, "username")).filter(|_| pw),
                    password: some(get(&a, "password")).filter(|_| pw),
                    client_auth: if get(&a, "credentials_placement") == "body" {
                        OAuth2ClientAuth::Body
                    } else {
                        OAuth2ClientAuth::BasicHeader
                    },
                    auth_url: some(get(&a, "authorization_url")),
                    redirect_uri: some(get(&a, "callback_url")),
                    disable_pkce: grant == OAuth2Grant::AuthorizationCode
                        && get(&a, "pkce") != "true",
                    ..Default::default()
                })
            }
            other => {
                self.warnings.push(format!(
                    "{label}: auth mode \"{other}\" is not supported, auth set to none"
                ));
                Auth::None
            }
        }
    }
}
