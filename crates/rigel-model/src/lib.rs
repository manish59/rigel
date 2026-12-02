//! Rigel's data model: collections, folders, requests, environments.
//!
//! This crate is the contract every other crate builds on. It has no I/O
//! beyond the [`fs`] module (reading/writing the on-disk format) and no
//! async or network dependencies, so UIs, the server and the CLI can all
//! depend on it cheaply.

pub mod fs;

use serde::{Deserialize, Serialize};

/// Version of the on-disk format. Bump on breaking changes.
pub const FORMAT_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Small building blocks
// ---------------------------------------------------------------------------

fn yes() -> bool {
    true
}
fn is_true(b: &bool) -> bool {
    *b
}
fn is_false(b: &bool) -> bool {
    !*b
}

/// A header, query param or form field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyValue {
    pub key: String,
    #[serde(default)]
    pub value: String,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl KeyValue {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            enabled: true,
            description: None,
        }
    }
}

/// A variable in a collection or environment.
///
/// A `secret` variable's value is never written to shared files; it is
/// resolved at runtime from the local vault, CLI flags or the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variable {
    pub key: String,
    #[serde(default)]
    pub value: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub secret: bool,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
}

// ---------------------------------------------------------------------------
// Scripts
// ---------------------------------------------------------------------------

/// Scripting language. Only `Js` is executed today; the enum exists so the
/// file format already supports adding Python without a migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScriptLang {
    #[default]
    Js,
    Python,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Script {
    #[serde(default)]
    pub lang: ScriptLang,
    pub code: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scripts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_request: Option<Script>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<Script>,
}

impl Scripts {
    pub fn is_empty(&self) -> bool {
        self.pre_request.is_none() && self.tests.is_none()
    }
}

// ---------------------------------------------------------------------------
// Auth
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApiKeyLocation {
    #[default]
    Header,
    Query,
}

/// Authentication. `Inherit` (the default) walks up folder → collection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Auth {
    #[default]
    Inherit,
    None,
    Basic {
        username: String,
        #[serde(default)]
        password: String,
    },
    Bearer {
        token: String,
    },
    ApiKey {
        key: String,
        value: String,
        #[serde(default)]
        location: ApiKeyLocation,
    },
    Digest(DigestAuth),
    #[serde(rename = "oauth2")]
    OAuth2(OAuth2Auth),
    #[serde(rename = "aws_sigv4")]
    AwsSigV4(AwsSigV4Auth),
    Jwt(JwtAuth),
}

/// HTTP Digest (RFC 7616). Applied as a challenge-response on a 401.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigestAuth {
    pub username: String,
    #[serde(default)]
    pub password: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuth2Grant {
    #[default]
    ClientCredentials,
    Password,
}

/// How the client authenticates to the token endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuth2ClientAuth {
    /// `Authorization: Basic base64(client_id:client_secret)`
    #[default]
    BasicHeader,
    /// `client_id` / `client_secret` in the form body.
    Body,
}

/// OAuth 2.0 with tokens fetched (and cached) by Rigel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuth2Auth {
    #[serde(default)]
    pub grant: OAuth2Grant,
    pub token_url: String,
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    /// Resource-owner username (password grant only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Resource-owner password (password grant only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default)]
    pub client_auth: OAuth2ClientAuth,
}

/// AWS Signature Version 4.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsSigV4Auth {
    pub access_key: String,
    pub secret_key: String,
    pub region: String,
    pub service: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum JwtAlgorithm {
    #[default]
    HS256,
    HS384,
    HS512,
}

/// A JWT signed by Rigel for each request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwtAuth {
    #[serde(default)]
    pub algorithm: JwtAlgorithm,
    pub secret: String,
    /// Claims as a JSON object (after variable interpolation).
    #[serde(default)]
    pub payload: String,
    /// Header value prefix; default `Bearer`. Empty string sends the bare token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_prefix: Option<String>,
    #[serde(default)]
    pub location: ApiKeyLocation,
    /// Query parameter name when `location = "query"`; default `token`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_param: Option<String>,
}

impl Auth {
    pub fn is_inherit(&self) -> bool {
        matches!(self, Auth::Inherit)
    }
}

// ---------------------------------------------------------------------------
// Body
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultipartPart {
    pub key: String,
    #[serde(default)]
    pub value: String,
    /// When set, the part is a file upload read from this path
    /// (relative to the collection root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Body {
    #[default]
    None,
    /// Raw text with an optional explicit content type.
    Raw {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_type: Option<String>,
    },
    Json {
        text: String,
    },
    /// Fields hold **decoded** values; the engine percent-encodes them.
    FormUrlencoded {
        #[serde(default)]
        fields: Vec<KeyValue>,
    },
    Multipart {
        #[serde(default)]
        parts: Vec<MultipartPart>,
    },
    Graphql {
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variables: Option<String>,
    },
    /// File contents sent as the body (path relative to collection root).
    Binary {
        path: String,
    },
}

impl Body {
    pub fn is_none(&self) -> bool {
        matches!(self, Body::None)
    }
}

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub follow_redirects: bool,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub verify_tls: bool,
}

impl Default for RequestSettings {
    fn default() -> Self {
        Self {
            timeout_ms: None,
            follow_redirects: true,
            verify_tls: true,
        }
    }
}

impl RequestSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// One HTTP request, stored as one `*.req.toml` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub name: String,
    /// Sort order within its folder. Ties are broken by name.
    #[serde(default)]
    pub seq: u32,
    pub method: String,
    /// URL without the query string (and never with a `#fragment`).
    pub url: String,
    /// Query parameters in **wire form**: keys and values exactly as they
    /// appear in a URL (already percent-encoded). The engine appends them
    /// verbatim after `{{variable}}` interpolation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "Body::is_none")]
    pub body: Body,
    #[serde(default, skip_serializing_if = "Auth::is_inherit")]
    pub auth: Auth,
    #[serde(default, skip_serializing_if = "Scripts::is_empty")]
    pub scripts: Scripts,
    #[serde(default, skip_serializing_if = "RequestSettings::is_default")]
    pub settings: RequestSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs: Option<String>,
}

impl Request {
    pub fn new(name: impl Into<String>, method: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            seq: 0,
            method: method.into(),
            url: url.into(),
            params: vec![],
            headers: vec![],
            body: Body::None,
            auth: Auth::Inherit,
            scripts: Scripts::default(),
            settings: RequestSettings::default(),
            docs: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Tree: collection / folder / item
// ---------------------------------------------------------------------------

/// Folder metadata, stored as `folder.toml` inside the folder directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub seq: u32,
    #[serde(default, skip_serializing_if = "Auth::is_inherit")]
    pub auth: Auth,
    #[serde(default, skip_serializing_if = "Scripts::is_empty")]
    pub scripts: Scripts,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub name: String,
    pub seq: u32,
    /// Path relative to the collection root, `/`-separated. Empty for root.
    pub path: String,
    pub auth: Auth,
    pub scripts: Scripts,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestItem {
    /// Path of the `.req.toml` file relative to the collection root,
    /// `/`-separated. Stable identifier for the request.
    pub path: String,
    pub request: Request,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Folder(Folder),
    Request(RequestItem),
}

impl Item {
    fn sort_key(&self) -> (u32, &str) {
        match self {
            Item::Folder(f) => (f.seq, f.name.as_str()),
            Item::Request(r) => (r.request.seq, r.request.name.as_str()),
        }
    }
}

/// Collection metadata, stored as `rigel.toml` at the collection root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionMeta {
    pub name: String,
    #[serde(default = "default_format")]
    pub format: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<Variable>,
    #[serde(default, skip_serializing_if = "Auth::is_inherit")]
    pub auth: Auth,
    #[serde(default, skip_serializing_if = "Scripts::is_empty")]
    pub scripts: Scripts,
}

fn default_format() -> u32 {
    FORMAT_VERSION
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collection {
    pub meta: CollectionMeta,
    /// Root folder. Its `auth`/`scripts` mirror `meta`.
    pub root: Folder,
    pub environments: Vec<Environment>,
}

impl Collection {
    /// Depth-first list of every request with its ancestor folders,
    /// in run order.
    pub fn flatten(&self) -> Vec<(Vec<&Folder>, &RequestItem)> {
        fn walk<'a>(
            folder: &'a Folder,
            stack: &mut Vec<&'a Folder>,
            out: &mut Vec<(Vec<&'a Folder>, &'a RequestItem)>,
        ) {
            stack.push(folder);
            for item in &folder.items {
                match item {
                    Item::Folder(f) => walk(f, stack, out),
                    Item::Request(r) => out.push((stack.clone(), r)),
                }
            }
            stack.pop();
        }
        let mut out = Vec::new();
        walk(&self.root, &mut Vec::new(), &mut out);
        out
    }

    /// Resolve the effective auth for a request: the request's own auth,
    /// else the nearest ancestor's non-inherit auth, else `None`.
    pub fn effective_auth<'a>(ancestors: &[&'a Folder], req: &'a Request) -> &'a Auth {
        if !req.auth.is_inherit() {
            return &req.auth;
        }
        ancestors
            .iter()
            .rev()
            .map(|f| &f.auth)
            .find(|a| !a.is_inherit())
            .unwrap_or(&Auth::None)
    }

    pub fn environment(&self, name: &str) -> Option<&Environment> {
        self.environments
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
    }
}

// ---------------------------------------------------------------------------
// Environment
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<Variable>,
}
