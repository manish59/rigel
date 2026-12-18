//! Rigel's data model: collections, folders, requests, environments.
//!
//! This crate is the contract every other crate builds on. It has no I/O
//! beyond the [`fs`] module (reading/writing the on-disk format) and no
//! async or network dependencies, so UIs, the server and the CLI can all
//! depend on it cheaply.

pub mod connection;
pub mod diff_rules;
pub mod env;
pub mod fs;
pub mod hosts;
pub mod load;
pub mod portable;
pub mod project;
pub mod run_config;
pub mod validation;

pub use load::LoadProfile;
pub use run_config::RunConfig;
pub use validation::{Phase, Requirement, Risk, Validation};
pub mod kinds;

pub use kinds::{
    ConsumeSpec, DbSpec, GrpcSpec, KafkaSpec, MailSpec, MessageFormat, MessageMatch, MessageSpec,
    PublishSpec, RequestKind, SavedMessage, WaitSpec, WebsocketSpec,
};

/// URL schemes that mark a variable value as an external secret reference.
pub const SECRET_REF_SCHEMES: &[&str] =
    &["vault", "aws-sm", "azure-kv", "gcp-sm", "keychain", "env"];

/// True when `value` is exactly one external secret reference (`scheme://...`).
///
/// References are not secret values: they are kept when a secret variable is saved.
pub fn is_reference(value: &str) -> bool {
    let v = value.trim();
    v.split_once("://").is_some_and(|(scheme, rest)| {
        !rest.is_empty() && !v.contains(char::is_whitespace) && SECRET_REF_SCHEMES.contains(&scheme)
    })
}

#[cfg(test)]
mod reference_tests {
    use super::is_reference;

    #[test]
    fn recognises_references() {
        for ok in [
            "vault://secret/data/app#k",
            "aws-sm://prod/db?region=us-east-1#password",
            "azure-kv://v/n",
            "gcp-sm://projects/p/secrets/s/versions/latest",
            "keychain://svc/acct",
            "env://HOME",
        ] {
            assert!(is_reference(ok), "{ok}");
        }
        for no in [
            "https://example.com",
            "env://",
            "plain",
            "vault://a b",
            "",
            "xvault://a",
        ] {
            assert!(!is_reference(no), "{no}");
        }
    }
}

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
    /// Free-text note shown in the variables editor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl Default for Variable {
    fn default() -> Self {
        Self {
            key: String::new(),
            value: String::new(),
            secret: false,
            enabled: true,
            description: None,
        }
    }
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

/// Rigel's own modules a Python script may import: `json`, `rigel`, a `sys` stub and
/// `builtins`. The project's `scripts/lib/*.py` are importable too, as `lib.<name>`.
pub const PYTHON_RIGEL_MODULES: &[&str] = &["json", "rigel", "sys", "builtins"];

/// The standard modules a Python script may import (ADR 0046): audited, pure computation.
/// `io` offers only `StringIO` and `BytesIO`; `time` is a stand-in with `time()`,
/// `localtime()`, `gmtime()`, `strftime()` and `struct_time` (no `sleep`). The list grows only
/// through ADR 0046 or a successor.
pub const PYTHON_STD_MODULES: &[&str] = &[
    "re",
    "string",
    "textwrap",
    "difflib",
    "unicodedata",
    "hashlib",
    "hmac",
    "base64",
    "binascii",
    "datetime",
    "math",
    "statistics",
    "decimal",
    "fractions",
    "itertools",
    "functools",
    "collections",
    "collections.abc",
    "operator",
    "csv",
    "urllib",
    "urllib.parse",
    "io",
    "time",
];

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
    /// Hook run before the requests of this collection or folder. Setup
    /// failures skip the requests it guards; teardown still runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Script>,
    /// Hook run after the requests of this collection or folder, even after
    /// failures, `--bail` or cancellation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teardown: Option<Script>,
    /// Retry policy for failed requests (this request, or every request
    /// under this folder or collection that has no policy of its own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RetryPolicy>,
    /// Free-form tags. The tag [`QUARANTINE_TAG`] quarantines the request
    /// or everything under the folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Folder opt-in: its requests may run concurrently (`rigel run --parallel`).
    /// Set from `parallel = true` in `folder.toml`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parallel: bool,
}

/// Tag whose failures are reported but do not fail the run.
pub const QUARANTINE_TAG: &str = "quarantine";

/// Retry policy for flaky requests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPolicy {
    /// Extra attempts after the first failure.
    #[serde(default)]
    pub retries: u32,
    /// Pause between attempts in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u64>,
}

impl Scripts {
    pub fn is_empty(&self) -> bool {
        self.pre_request.is_none()
            && self.tests.is_none()
            && self.setup.is_none()
            && self.teardown.is_none()
            && self.retry.is_none()
            && self.tags.is_empty()
            && !self.parallel
    }

    /// Whether the quarantine tag is set.
    pub fn quarantined(&self) -> bool {
        self.tags.iter().any(|t| t == QUARANTINE_TAG)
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
// One per request or folder, never in bulk: boxing OAuth 2.0 would only add an indirection
// to every caller.
#[allow(clippy::large_enum_variant)]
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
    #[serde(rename = "oauth1")]
    OAuth1(OAuth1Auth),
    Ntlm(NtlmAuth),
    Hawk(HawkAuth),
    #[serde(rename = "akamai_edgegrid")]
    Akamai(AkamaiAuth),
    Asap(AsapAuth),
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
    /// Authorization code with PKCE unless `disable_pkce` (interactive: system browser + loopback redirect).
    AuthorizationCode,
    /// Implicit grant (interactive; legacy).
    Implicit,
    /// Device authorization grant, RFC 8628 (interactive: user enters a code).
    DeviceCode,
    /// JWT bearer grant, RFC 7523 §2.1: a signed assertion is the grant (Google service
    /// accounts, Salesforce). Signed with the key named by `client_key_var`.
    JwtBearer,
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
    /// A JWT signed with the client's private key (RFC 7523 §2.2), sent as
    /// `client_assertion`; the key comes from `client_key_var` (ADR 0044).
    PrivateKeyJwt,
}

/// Signature algorithm of a client assertion (`assertion_alg`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OAuth2AssertionAlg {
    /// RSASSA-PKCS1-v1_5 with SHA-256 (the default for RSA keys).
    RS256,
    /// RSASSA-PSS with SHA-256.
    PS256,
    /// ECDSA P-256 with SHA-256 (the default for EC keys).
    ES256,
}

/// Key material resolved from `client_key_var` at send time. Never serialized, never
/// printed: it exists only in memory between variable resolution and signing.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct OAuth2ClientKey {
    /// PEM private key (optionally followed by its certificate) or base64 PKCS#12.
    pub key: String,
    /// PKCS#12 password (`client_key_password_var`).
    pub password: Option<String>,
}

impl std::fmt::Debug for OAuth2ClientKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OAuth2ClientKey(<redacted>)")
    }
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
    /// Authorization endpoint (authorization_code, implicit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    /// Device authorization endpoint (device_code).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_auth_url: Option<String>,
    /// Redirect URI; default a loopback `http://127.0.0.1:<port>/callback`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    /// Turn off PKCE (S256) for the authorization code grant (on by default).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disable_pkce: bool,
    /// Refresh token; when present, used non-interactively before any browser flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Extra authorization-request parameters (e.g. `prompt`, `access_type`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_params: Vec<KeyValue>,
    /// Name of the secret holding the signing key (`private_key_jwt`, `jwt_bearer`): a PEM
    /// private key (PKCS#8, PKCS#1 or SEC1, optionally with its certificate) or a base64
    /// PKCS#12 bundle. A name, never the key itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key_var: Option<String>,
    /// Name of the secret holding the PKCS#12 password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key_password_var: Option<String>,
    /// `aud` of the assertion; default the token URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assertion_audience: Option<String>,
    /// Assertion algorithm; default RS256 for RSA keys and ES256 for EC keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assertion_alg: Option<OAuth2AssertionAlg>,
    /// `sub` of a `jwt_bearer` assertion (impersonation where the provider allows it);
    /// default the client id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// The key resolved from `client_key_var` by the engine at send time (runtime only).
    #[serde(skip)]
    pub resolved_key: Option<OAuth2ClientKey>,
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
    RS256,
    RS384,
    RS512,
    PS256,
    PS384,
    PS512,
    ES256,
    ES384,
}

/// A JWT signed by Rigel for each request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwtAuth {
    #[serde(default)]
    pub algorithm: JwtAlgorithm,
    /// HMAC secret (HS*) or PEM private key, PKCS#8 or PKCS#1 (RS*/PS*/ES*).
    pub secret: String,
    /// Extra JOSE header fields as a JSON object (e.g. `{"kid":"k1"}`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub header: String,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OAuth1SignatureMethod {
    #[default]
    #[serde(rename = "HMAC-SHA1")]
    HmacSha1,
    #[serde(rename = "HMAC-SHA256")]
    HmacSha256,
    #[serde(rename = "HMAC-SHA512")]
    HmacSha512,
    #[serde(rename = "RSA-SHA1")]
    RsaSha1,
    #[serde(rename = "RSA-SHA256")]
    RsaSha256,
    #[serde(rename = "RSA-SHA512")]
    RsaSha512,
    #[serde(rename = "PLAINTEXT")]
    Plaintext,
}

/// Where OAuth 1.0 parameters go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuth1Placement {
    #[default]
    Header,
    Query,
    Body,
}

/// OAuth 1.0a request signing (RFC 5849).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuth1Auth {
    #[serde(default)]
    pub signature_method: OAuth1SignatureMethod,
    pub consumer_key: String,
    /// Consumer secret (HMAC/PLAINTEXT) or PEM private key (RSA-*).
    #[serde(default)]
    pub consumer_secret: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub token_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<String>,
    /// Fixed timestamp/nonce (tests and reproducibility); generated when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    #[serde(default)]
    pub placement: OAuth1Placement,
    /// Add `oauth_body_hash` for non-form bodies.
    #[serde(default)]
    pub include_body_hash: bool,
}

/// NTLM (NTLMv2) challenge-response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NtlmAuth {
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub workstation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HawkAlgorithm {
    #[default]
    Sha256,
    Sha1,
}

/// Hawk HTTP authentication.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HawkAuth {
    pub id: String,
    pub key: String,
    #[serde(default)]
    pub algorithm: HawkAlgorithm,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ext: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dlg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// Include the payload hash.
    #[serde(default)]
    pub include_payload_hash: bool,
}

/// Akamai EdgeGrid (EG1-HMAC-SHA256).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AkamaiAuth {
    pub access_token: String,
    pub client_token: String,
    pub client_secret: String,
    /// Header names to include in the signature, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers_to_sign: Vec<String>,
    /// Max body bytes hashed (POST); default 131072.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_body: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// Atlassian ASAP (S2S JWT signed with an asymmetric key).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsapAuth {
    /// RS*/PS*/ES* only.
    #[serde(default = "default_asap_alg")]
    pub algorithm: JwtAlgorithm,
    pub issuer: String,
    pub audience: String,
    pub key_id: String,
    /// PEM private key.
    pub private_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Extra claims as a JSON object.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub claims: String,
    /// Token lifetime in seconds; default 3600.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_secs: Option<u64>,
}

fn default_asap_alg() -> JwtAlgorithm {
    JwtAlgorithm::RS256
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
    /// Per-part `Content-Type` (e.g. `application/json` for a text part);
    /// for files the default is sniffed from the extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Further files sent under the same key as `file` (one part each).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more_files: Vec<String>,
    /// Filename sent in `Content-Disposition` instead of the path's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    /// Extra headers for this part.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    /// Free-text note shown in the body editor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl MultipartPart {
    /// A text part with no extras.
    pub fn text(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            file: None,
            enabled: true,
            content_type: None,
            more_files: Vec::new(),
            file_name: None,
            headers: Vec::new(),
            description: None,
        }
    }

    /// A file part with no extras.
    pub fn file(key: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            file: Some(path.into()),
            ..Self::text(key, "")
        }
    }

    /// Every file path of this part, primary first.
    pub fn all_files(&self) -> impl Iterator<Item = &String> {
        self.file.iter().chain(self.more_files.iter())
    }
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
        /// Sent as `Content-Type` (default `application/octet-stream`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_type: Option<String>,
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
    /// Headers Rigel would add automatically (e.g. `Content-Type`,
    /// `Authorization` from auth) that must not be sent. Case-insensitive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_auto_headers: Vec<String>,
    /// Proxy, certificate and TLS/protocol overrides for this request;
    /// when set they replace the client's default network settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkSettings>,
}

impl Default for RequestSettings {
    fn default() -> Self {
        Self {
            timeout_ms: None,
            follow_redirects: true,
            verify_tls: true,
            disabled_auto_headers: Vec::new(),
            network: None,
        }
    }
}

impl RequestSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

// ---------------------------------------------------------------------------
// Network: proxies, certificates, TLS and protocol
// ---------------------------------------------------------------------------

/// How outgoing connections reach the network.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSettings {
    #[serde(default, skip_serializing_if = "ProxySettings::is_default")]
    pub proxy: ProxySettings,
    #[serde(default, skip_serializing_if = "TlsSettings::is_default")]
    pub tls: TlsSettings,
    #[serde(default, skip_serializing_if = "HttpVersion::is_auto")]
    pub http_version: HttpVersion,
}

impl NetworkSettings {
    /// True when nothing differs from the defaults.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Proxy selection.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxySettings {
    #[serde(default)]
    pub mode: ProxyMode,
    /// Proxy URL (`http://`, `https://`, `socks5://`, `socks5h://`); used by
    /// `ProxyMode::Custom`. Credentials may be embedded or given below.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Hosts that bypass the proxy, comma-separated like `NO_PROXY`
    /// (`localhost,.corp.example,10.0.0.0/8`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub no_proxy: String,
}

impl std::fmt::Debug for ProxySettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxySettings")
            .field("mode", &self.mode)
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("no_proxy", &self.no_proxy)
            .finish()
    }
}

impl ProxySettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Where the proxy comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY` from the environment.
    #[default]
    System,
    /// Never use a proxy.
    None,
    /// Use `ProxySettings::url`.
    Custom,
}

/// TLS trust, client identities and version floor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TlsSettings {
    /// PEM files with extra CA certificates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ca_bundles: Vec<String>,
    /// Trust only `ca_bundles`, ignoring the system roots.
    #[serde(default, skip_serializing_if = "is_false")]
    pub replace_system_roots: bool,
    /// Lowest accepted TLS version (default: 1.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<TlsVersion>,
    /// Client certificates (mTLS); the first whose `host` matches is used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_certs: Vec<ClientCert>,
}

impl TlsSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A TLS protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TlsVersion {
    #[serde(rename = "1.2")]
    V1_2,
    #[serde(rename = "1.3")]
    V1_3,
}

/// A client certificate for hosts matching a pattern.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientCert {
    /// Host pattern: exact (`api.example.com`), wildcard (`*.example.com`)
    /// or `*` for all hosts. An optional `:port` suffix restricts the port.
    pub host: String,
    /// PEM certificate chain (with `key_path`), or a PKCS#12 bundle when
    /// `key_path` is absent.
    pub cert_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_path: Option<String>,
    /// PKCS#12 password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
}

impl std::fmt::Debug for ClientCert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientCert")
            .field("host", &self.host)
            .field("cert_path", &self.cert_path)
            .field("key_path", &self.key_path)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// HTTP protocol version policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HttpVersion {
    /// Negotiate (ALPN: h2 then HTTP/1.1); moves to HTTP/3 once the server advertised it
    /// with `Alt-Svc: h3`.
    #[default]
    Auto,
    /// HTTP/1.1 only.
    Http1,
    /// HTTP/2 with prior knowledge (no upgrade, cleartext allowed).
    Http2PriorKnowledge,
    /// HTTP/3 over QUIC only: no fallback to TCP, and an error when the server does not
    /// speak h3 or UDP is blocked.
    Http3,
}

impl HttpVersion {
    fn is_auto(&self) -> bool {
        *self == Self::Auto
    }
}

/// One HTTP request, stored as one `*.req.toml` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub name: String,
    /// Sort order within its folder. Ties are broken by name.
    #[serde(default)]
    pub seq: u32,
    /// What the request does (default HTTP); selects the per-kind section below.
    #[serde(default, skip_serializing_if = "RequestKind::is_http")]
    pub kind: RequestKind,
    #[serde(default)]
    pub method: String,
    /// URL without the query string (and never with a `#fragment`).
    #[serde(default)]
    pub url: String,
    /// Query parameters in **wire form**: keys and values exactly as they
    /// appear in a URL (already percent-encoded). The engine appends them
    /// verbatim after `{{variable}}` interpolation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<KeyValue>,
    /// Values for `:name` path segments in `url` (e.g. `/users/:id`).
    /// Stored decoded; the engine percent-encodes them as path segments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_vars: Vec<KeyValue>,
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
    /// Saved example responses (`[[examples]]` tables in the request's own
    /// TOML file; large bodies can be kept beside it via `Example::body_file`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<Example>,
    /// `[websocket]` section (kinds websocket, socketio, sse, graphql-ws).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub websocket: Option<WebsocketSpec>,
    /// `[grpc]` section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grpc: Option<GrpcSpec>,
    /// `[kafka]` section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kafka: Option<KafkaSpec>,
    /// `[message]` section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<MessageSpec>,
    /// `[db]` section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db: Option<DbSpec>,
    /// `[mail]` section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail: Option<MailSpec>,
    /// No-code extraction rules (`[[extract]]`): values pulled from the
    /// response into variables after each send, before the tests script runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extract: Vec<Extract>,
    /// Steps for a person (`kind = "manual"`): what to do, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// `[validation]`: requirements this item verifies, risk, phase, expected result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation: Option<Validation>,
}

/// Where an [`Extract`] rule reads its value from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtractFrom {
    /// A JSON path in the response body (`data.token`, `items[0].id`).
    #[default]
    Json,
    /// A response header by name (case-insensitive).
    Header,
    /// First capture group (or whole match) of a regex over the body.
    Regex,
    /// The numeric status code.
    Status,
}

/// One declarative extraction rule: response value -> run value (ADR 0030).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extract {
    /// Variable name to set.
    pub name: String,
    #[serde(default)]
    pub from: ExtractFrom,
    /// JSON path, header name or regex (unused for `status`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
}

impl Default for Request {
    fn default() -> Self {
        Self::new("", "GET", "")
    }
}

/// A saved example response for a request; also what the mock server serves.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Example {
    pub name: String,
    /// HTTP status code (default 200).
    #[serde(default = "default_status")]
    pub status: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    /// Inline response body text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// When set, the body is read from this file (relative to the collection
    /// root) instead of `body`; use it for large payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// The request that produced this response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_snapshot: Option<RequestSnapshot>,
    /// Mock: only match when these query parameters are present (exact values).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_query: Vec<KeyValue>,
    /// Mock: only match when these request headers are present (name case-insensitive).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_headers: Vec<KeyValue>,
    /// Mock: delay before responding, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u64>,
}

fn default_status() -> u16 {
    200
}

/// The request an [`Example`] was captured from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestSnapshot {
    pub method: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

impl Request {
    pub fn new(name: impl Into<String>, method: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            seq: 0,
            method: method.into(),
            url: url.into(),
            params: vec![],
            path_vars: vec![],
            headers: vec![],
            body: Body::None,
            auth: Auth::Inherit,
            scripts: Scripts::default(),
            settings: RequestSettings::default(),
            docs: None,
            examples: vec![],
            kind: RequestKind::Http,
            websocket: None,
            grpc: None,
            kafka: None,
            message: None,
            db: None,
            mail: None,
            extract: vec![],
            instructions: None,
            validation: None,
        }
    }

    /// A request of `kind` with an empty section of the right type.
    pub fn of_kind(name: impl Into<String>, kind: RequestKind) -> Self {
        let mut r = Self::new(name, "GET", "");
        r.kind = kind;
        match kind {
            RequestKind::Http => {}
            RequestKind::Graphql => r.method = "POST".into(),
            RequestKind::Websocket
            | RequestKind::Socketio
            | RequestKind::Sse
            | RequestKind::GraphqlWs => r.websocket = Some(WebsocketSpec::default()),
            RequestKind::Grpc => r.grpc = Some(GrpcSpec::default()),
            RequestKind::Kafka => r.kafka = Some(KafkaSpec::default()),
            RequestKind::Message => r.message = Some(MessageSpec::default()),
            RequestKind::Db => r.db = Some(DbSpec::default()),
            RequestKind::Mail => r.mail = Some(MailSpec::default()),
            RequestKind::Manual => r.instructions = Some(String::new()),
        }
        r
    }

    /// The network address this request connects to (for policy checks):
    /// the realtime URL or the gRPC target; `None` for kinds that use a
    /// configured connection (database, Kafka, messages) and plain HTTP.
    pub fn network_url(&self) -> Option<String> {
        let u = match self.kind {
            k if k.is_realtime() => self.target(),
            RequestKind::Grpc => self.grpc.as_ref()?.target.clone(),
            _ => return None,
        };
        (!u.is_empty()).then_some(u)
    }

    /// Whether this item connects without checking TLS certificates: a realtime or gRPC
    /// item with `insecure = true` (for the policy's `forbid_insecure_tls`, RIGEL-AUDIT-099).
    pub fn skips_tls_verification(&self) -> bool {
        match self.kind {
            k if k.is_realtime() => self.websocket.as_ref().is_some_and(|w| w.insecure),
            RequestKind::Grpc => self.grpc.as_ref().is_some_and(|g| g.insecure),
            _ => false,
        }
    }

    /// The address to show for this request: the URL, or the kind's target.
    pub fn target(&self) -> String {
        match self.kind {
            RequestKind::Http | RequestKind::Graphql => self.url.clone(),
            k if k.is_realtime() => self.websocket.as_ref().map_or_else(
                || self.url.clone(),
                |w| {
                    if w.url.is_empty() {
                        self.url.clone()
                    } else {
                        w.url.clone()
                    }
                },
            ),
            RequestKind::Grpc => self.grpc.as_ref().map_or_else(String::new, |g| {
                format!("{}/{} @ {}", g.service, g.method, g.target)
            }),
            RequestKind::Kafka => self
                .kafka
                .as_ref()
                .map_or_else(String::new, |k| format!("kafka:{}", k.topic)),
            RequestKind::Message => self
                .message
                .as_ref()
                .map_or_else(String::new, |m| m.source.clone()),
            RequestKind::Mail => self.mail.as_ref().map_or_else(String::new, |m| {
                format!("mail:{}", m.to.first().map_or("", String::as_str))
            }),
            RequestKind::Manual => "manual".to_owned(),
            _ => self
                .db
                .as_ref()
                .map_or_else(String::new, |d| d.connection.clone()),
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
    /// Requests of this folder may run concurrently when the runner has workers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parallel: bool,
    /// Rigel's own test services started for a run of this folder and stopped after it
    /// (`[[fixtures]]`, ADR 0048).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixtures: Vec<FixtureSpec>,
}

/// Fixture kinds a folder may start (`kind` in `[[fixtures]]`).
pub const FIXTURE_KINDS: [&str; 2] = ["mock", "service"];

/// Keys a `[[fixtures]]` entry may hold.
pub const FIXTURE_KEYS: [&str; 5] = ["kind", "source", "port", "faults", "name"];

/// One of Rigel's own test services a folder starts for its run (`[[fixtures]]` in
/// `folder.toml`, ADR 0048): `rigel mock` serving saved examples or an OpenAPI spec
/// (`kind = "mock"`), or one service of the `rigel services` stack (`kind = "service"`).
/// Never an arbitrary program. The kind and values are checked by `rigel validate` and again
/// before a run starts the fixture.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixtureSpec {
    /// `mock` or `service`.
    pub kind: String,
    /// Mock: a collection folder or a spec file (OpenAPI, Postman, HAR), relative to the
    /// project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Mock: the loopback port it listens on (1024 to 65535).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Mock: misbehaviour rules as `rigel mock --fault` takes them
    /// (`[METHOD ]PATH=KIND[:ARG][@N]`, e.g. `GET /items=status:429@1`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub faults: Vec<String>,
    /// Service: `mail`, `sms`, `webhooks` or `oidc` (ports from `services/services.toml`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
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
// Boxing `Request` would break every consumer (desktop app in progress) to save
// ~200 bytes per tree node; revisit with the item arena in the GUI tree.
#[allow(clippy::large_enum_variant)]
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
    #[serde(default, skip_serializing_if = "Auth::is_inherit")]
    pub auth: Auth,
    #[serde(default, skip_serializing_if = "Scripts::is_empty")]
    pub scripts: Scripts,
    /// Git publish settings (`[git]` table).
    #[serde(default, skip_serializing_if = "GitSettings::is_default")]
    pub git: GitSettings,
    /// Collection-wide network settings (proxy, TLS, HTTP version).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkSettings>,
}

/// How "Publish" shares local changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PublishPolicy {
    /// Branch, push and open a pull request.
    Pr,
    /// Commit and push straight to the base branch.
    Direct,
    /// Prompt each time.
    #[default]
    Ask,
}

/// Per-collection git settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitSettings {
    /// Publish policy.
    #[serde(default)]
    pub publish: PublishPolicy,
    /// Base branch for publishing (default: the repository's default branch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

impl GitSettings {
    /// True when every field is at its default (so `[git]` is omitted).
    pub fn is_default(&self) -> bool {
        *self == GitSettings::default()
    }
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    pub name: String,
    /// Display colour tag (e.g. `#ff8800`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<Variable>,
    /// `[hosts]`: host name to IP address, for Rigel's own connections only (see
    /// [`hosts::HostAliases`]).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub hosts: std::collections::BTreeMap<String, std::net::IpAddr>,
}

impl Environment {
    /// This environment's host aliases, ready to look up.
    pub fn host_aliases(&self) -> hosts::HostAliases {
        hosts::HostAliases::new(&self.hosts)
    }
}

#[cfg(test)]
mod oauth2_key_tests {
    use super::*;

    #[derive(Serialize, Deserialize)]
    struct Holder {
        auth: Auth,
    }

    #[test]
    fn private_key_jwt_round_trips_without_key_material() {
        let text = r#"[auth]
type = "oauth2"
grant = "jwt_bearer"
token_url = "https://oauth2.googleapis.com/token"
client_id = "svc@p.iam.gserviceaccount.com"
client_auth = "private_key_jwt"
client_key_var = "GOOGLE_SA_KEY"
client_key_password_var = "GOOGLE_SA_KEY_PASSWORD"
assertion_audience = "https://oauth2.googleapis.com/token"
assertion_alg = "PS256"
subject = "alice@example.test"
"#;
        let h: Holder = toml::from_str(text).unwrap();
        let Auth::OAuth2(o) = &h.auth else {
            panic!("not oauth2")
        };
        assert_eq!(o.grant, OAuth2Grant::JwtBearer);
        assert_eq!(o.client_auth, OAuth2ClientAuth::PrivateKeyJwt);
        assert_eq!(o.client_key_var.as_deref(), Some("GOOGLE_SA_KEY"));
        assert_eq!(o.assertion_alg, Some(OAuth2AssertionAlg::PS256));
        assert_eq!(o.subject.as_deref(), Some("alice@example.test"));

        let mut with_key = h.auth.clone();
        if let Auth::OAuth2(o) = &mut with_key {
            o.resolved_key = Some(OAuth2ClientKey {
                key: "-----BEGIN PRIVATE KEY-----".into(),
                password: Some("pw".into()),
            });
            assert_eq!(format!("{o:?}").matches("redacted").count(), 1);
            assert!(!format!("{o:?}").contains("BEGIN"));
        }
        let back = toml::to_string(&Holder { auth: with_key }).unwrap();
        assert!(
            !back.contains("BEGIN") && !back.contains("resolved_key"),
            "{back}"
        );
        let again: Holder = toml::from_str(&back).unwrap();
        assert_eq!(again.auth, h.auth);
        // A key written into the file is not a field: it is dropped (and the validator
        // reports it as an unknown key).
        let typo: Holder = toml::from_str(&text.replace("subject", "resolved_key")).unwrap();
        let Auth::OAuth2(o) = typo.auth else { panic!() };
        assert!(o.resolved_key.is_none());
    }
}
