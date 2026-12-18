//! `capture.oidc`: a fake identity provider for development and tests.
//!
//! One local server speaks OpenID Connect and OAuth 2 in the shape of several
//! real providers at once, each under its own issuer path
//! (`http://127.0.0.1:4030/google`, `/okta/oauth2/default`, ...). The app under
//! test is configured with that issuer and a test client; switching to the real
//! provider later is a configuration change only.
//!
//! * Authorization code flow with PKCE (`S256`, `plain`); implicit only when enabled.
//! * Token grants: `authorization_code`, `refresh_token`, `client_credentials`,
//!   the JWT bearer grant (RFC 7523), and `password` only when enabled.
//! * Client authentication: `client_secret_basic`, `client_secret_post`, and
//!   `private_key_jwt` for clients that register a certificate or public key.
//! * Discovery, JWKS (RS256, one key per project kept outside the project),
//!   UserInfo, revocation, introspection and RP-initiated logout.
//! * A local login page that lists the project's test users and a "deny consent" button.
//! * Faults on demand: expired or badly signed tokens, wrong audience or issuer,
//!   missing e-mail, revoked refresh tokens, denied consent, a slow token endpoint.
//!
//! Test users and clients come from `services/oidc.toml` in the project. That file
//! holds no secret of a real provider; the fixed dev client secret is labelled as such.

pub mod assertion;
pub mod keys;
mod page;
pub mod presets;
mod server;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub use keys::{SigningKey, decode_claims, verify_jwt};
pub use presets::{Endpoints, Preset};
pub use server::serve_oidc;

/// Default address of the fake identity provider.
pub const DEFAULT_OIDC: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 4030);
/// `client_assertion_type` of a signed client assertion (RFC 7523 §2.2).
pub const CLIENT_ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
/// `grant_type` of the JWT bearer grant (RFC 7523 §2.1).
pub const JWT_BEARER_GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
/// The fixed client secret of the default dev client. Not a real credential.
pub const DEV_CLIENT_SECRET: &str = "rigel-dev-secret";
/// The default dev client id.
pub const DEV_CLIENT_ID: &str = "rigel-dev-client";
/// Most outstanding codes, access tokens or refresh tokens kept (oldest are dropped).
const MAX_GRANTS: usize = 10_000;

/// The `services/oidc.toml` a new project gets (also the built-in default).
pub const DEFAULT_OIDC_TOML: &str = r#"# Rigel fake identity provider (dev and tests only).
# Users and clients for the local OpenID Connect / OAuth 2 server started by
# "Test services" in the desktop app or `rigel services up`.
# Never put a real provider's client secret here: this file is meant for git.

[settings]
# Allow the implicit flow (response_type=token / id_token). Off: use code + PKCE.
allow_implicit = false
# Allow the resource owner password grant.
allow_password_grant = false
access_token_ttl = 3600
id_token_ttl = 3600
# Google preset: the `hd` claim (hosted domain) for users without their own.
# hosted_domain = "example.test"
# Base URL apps reach the server at, when not http://127.0.0.1:<port>
# (for example http://host.docker.internal:4030).
# public_url = "http://host.docker.internal:4030"

[[clients]]
id = "rigel-dev-client"
# A fixed dev secret, labelled as such. It protects nothing.
secret = "rigel-dev-secret"
# Exact redirect URIs. Empty = any http://localhost / 127.0.0.1 / [::1] URI.
redirect_uris = []
post_logout_redirect_uris = []
# public = true for SPAs and mobile apps (no secret; PKCE required).
public = false
# private_key_jwt / JWT bearer grant (RFC 7523): the client's certificate or public
# key (PEM, never the private key). A client with a public_key needs no secret.
# public_key = """
# -----BEGIN CERTIFICATE-----
# ...
# -----END CERTIFICATE-----
# """

[[users]]
id = "alice"
email = "alice@example.test"
name = "Alice Admin"
given_name = "Alice"
family_name = "Admin"
locale = "en"
roles = ["admin"]
groups = ["staff"]

[[users]]
id = "bob"
email = "bob@example.test"
name = "Bob User"
given_name = "Bob"
family_name = "User"
locale = "en"
roles = ["user"]
groups = []
# Extra claims, merged into ID tokens and UserInfo:
# [users.claims]
# "https://example.test/plan" = "pro"
"#;

/// `[settings]` of `services/oidc.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Allow `response_type=token` / `id_token` (implicit flow).
    pub allow_implicit: bool,
    /// Allow `grant_type=password`.
    pub allow_password_grant: bool,
    /// Access token lifetime in seconds.
    pub access_token_ttl: u64,
    /// ID token lifetime in seconds.
    pub id_token_ttl: u64,
    /// Google preset: default `hd` claim.
    pub hosted_domain: Option<String>,
    /// Base URL the app reaches the server at (issuer prefix), when not the bind address.
    pub public_url: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            allow_implicit: false,
            allow_password_grant: false,
            access_token_ttl: 3600,
            id_token_ttl: 3600,
            hosted_domain: None,
            public_url: None,
        }
    }
}

/// A registered client (the app under test).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientCfg {
    /// `client_id`.
    pub id: String,
    /// Dev secret (confidential clients). Never a real provider's secret.
    #[serde(default)]
    pub secret: Option<String>,
    /// Exact redirect URIs; empty accepts any loopback URI.
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    /// Exact post-logout redirect URIs; empty accepts any loopback URI.
    #[serde(default)]
    pub post_logout_redirect_uris: Vec<String>,
    /// A public client (no secret; PKCE required).
    #[serde(default)]
    pub public: bool,
    /// PEM certificate or public key (never a private key) for `private_key_jwt` client
    /// authentication and the JWT bearer grant (ADR 0044).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
}

/// A test user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserCfg {
    /// Login name; also `sub` unless `sub` is set.
    pub id: String,
    /// Explicit subject.
    #[serde(default)]
    pub sub: Option<String>,
    /// E-mail address.
    #[serde(default)]
    pub email: Option<String>,
    /// `email_verified`.
    #[serde(default = "yes")]
    pub email_verified: bool,
    /// Full name.
    #[serde(default)]
    pub name: Option<String>,
    /// Given name.
    #[serde(default)]
    pub given_name: Option<String>,
    /// Family name.
    #[serde(default)]
    pub family_name: Option<String>,
    /// Picture URL.
    #[serde(default)]
    pub picture: Option<String>,
    /// Locale.
    #[serde(default)]
    pub locale: Option<String>,
    /// Google `hd` (hosted domain).
    #[serde(default)]
    pub hd: Option<String>,
    /// Entra object id (default: a stable GUID from `id`).
    #[serde(default)]
    pub oid: Option<String>,
    /// Roles (Entra `roles`, Keycloak `realm_access.roles`, ...).
    #[serde(default)]
    pub roles: Vec<String>,
    /// Groups (Okta/Keycloak `groups`, Cognito `cognito:groups`).
    #[serde(default)]
    pub groups: Vec<String>,
    /// Test password for the password grant (any password when unset).
    #[serde(default)]
    pub password: Option<String>,
    /// Extra claims merged into ID tokens and UserInfo.
    #[serde(default)]
    pub claims: Map<String, Value>,
}

fn yes() -> bool {
    true
}

impl UserCfg {
    /// The subject claim.
    pub fn sub(&self) -> String {
        self.sub.clone().unwrap_or_else(|| self.id.clone())
    }
}

/// `services/oidc.toml`: settings, clients and test users.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcConfig {
    /// Server behaviour.
    pub settings: Settings,
    /// Registered clients.
    pub clients: Vec<ClientCfg>,
    /// Test users.
    pub users: Vec<UserCfg>,
}

impl OidcConfig {
    /// The built-in configuration ([`DEFAULT_OIDC_TOML`]).
    pub fn dev_default() -> Self {
        Self::parse(DEFAULT_OIDC_TOML).unwrap_or_default()
    }

    /// Parse TOML text.
    pub fn parse(text: &str) -> Result<Self, String> {
        let cfg: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        cfg.check()?;
        Ok(cfg)
    }

    /// Read `path`, or the built-in default when it does not exist.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(t) => Self::parse(&t).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::dev_default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    fn check(&self) -> Result<(), String> {
        if self.clients.is_empty() {
            return Err("at least one [[clients]] entry is needed".into());
        }
        for c in &self.clients {
            if c.id.trim().is_empty() {
                return Err("a client has an empty id".into());
            }
            if let Some(pem) = &c.public_key {
                assertion::ClientKey::from_pem(pem)
                    .map_err(|e| format!("client {:?}: {e}", c.id))?;
            }
            if !c.public && c.secret.as_deref().is_none_or(str::is_empty) && c.public_key.is_none()
            {
                return Err(format!(
                    "client {:?} needs a dev secret, a public_key, or `public = true`",
                    c.id
                ));
            }
        }
        for u in &self.users {
            if u.id.trim().is_empty() {
                return Err("a user has an empty id".into());
            }
        }
        Ok(())
    }

    /// A user by id or e-mail (case-insensitive).
    pub fn user(&self, who: &str) -> Option<&UserCfg> {
        let w = who.trim();
        self.users.iter().find(|u| {
            u.id.eq_ignore_ascii_case(w)
                || u.email
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case(w))
        })
    }

    /// A client by id.
    pub fn client(&self, id: &str) -> Option<&ClientCfg> {
        self.clients.iter().find(|c| c.id == id)
    }
}

/// What a fault breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FaultKind {
    /// Issued tokens are already expired.
    ExpiredToken,
    /// Issued JWTs carry a signature that does not verify.
    BadSignature,
    /// `aud` is not the client.
    WrongAudience,
    /// `iss` is not the issuer.
    WrongIssuer,
    /// No `email` / `email_verified` in tokens and UserInfo.
    MissingEmail,
    /// The refresh grant answers `invalid_grant`.
    RevokedRefreshToken,
    /// The authorization endpoint answers `access_denied` without a login page.
    ConsentDenied,
    /// The token endpoint waits before answering.
    SlowToken,
    /// The token endpoint answers `503 temporarily_unavailable`.
    TokenError,
}

impl FaultKind {
    /// Every kind.
    pub const ALL: [FaultKind; 9] = [
        FaultKind::ExpiredToken,
        FaultKind::BadSignature,
        FaultKind::WrongAudience,
        FaultKind::WrongIssuer,
        FaultKind::MissingEmail,
        FaultKind::RevokedRefreshToken,
        FaultKind::ConsentDenied,
        FaultKind::SlowToken,
        FaultKind::TokenError,
    ];

    /// Parse `expired_token`, `expiredToken`, `expired-token`, ...
    pub fn parse(s: &str) -> Option<Self> {
        let k: String = s
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        Some(match k.as_str() {
            "expiredtoken" | "expired" => FaultKind::ExpiredToken,
            "badsignature" | "invalidsignature" => FaultKind::BadSignature,
            "wrongaudience" | "badaudience" => FaultKind::WrongAudience,
            "wrongissuer" | "badissuer" => FaultKind::WrongIssuer,
            "missingemail" | "noemail" => FaultKind::MissingEmail,
            "revokedrefreshtoken" | "revokedrefresh" => FaultKind::RevokedRefreshToken,
            "consentdenied" | "denyconsent" | "accessdenied" => FaultKind::ConsentDenied,
            "slowtoken" | "slow" => FaultKind::SlowToken,
            "tokenerror" | "servererror" => FaultKind::TokenError,
            _ => return None,
        })
    }

    /// The snake_case name.
    pub fn name(self) -> &'static str {
        match self {
            FaultKind::ExpiredToken => "expired_token",
            FaultKind::BadSignature => "bad_signature",
            FaultKind::WrongAudience => "wrong_audience",
            FaultKind::WrongIssuer => "wrong_issuer",
            FaultKind::MissingEmail => "missing_email",
            FaultKind::RevokedRefreshToken => "revoked_refresh_token",
            FaultKind::ConsentDenied => "consent_denied",
            FaultKind::SlowToken => "slow_token",
            FaultKind::TokenError => "token_error",
        }
    }

    fn stage(self) -> Stage {
        match self {
            FaultKind::ConsentDenied => Stage::Authorize,
            FaultKind::SlowToken => Stage::Slow,
            FaultKind::TokenError => Stage::TokenEndpoint,
            FaultKind::RevokedRefreshToken => Stage::Refresh,
            _ => Stage::Issue,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Authorize,
    Slow,
    TokenEndpoint,
    Refresh,
    Issue,
}

/// A fault rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fault {
    /// What breaks.
    pub kind: FaultKind,
    /// Only for this client (any when `None`).
    #[serde(default)]
    pub client: Option<String>,
    /// How many more times it applies; `0` = until cleared.
    #[serde(default = "one")]
    pub times: u32,
    /// Delay for `slow_token`, in milliseconds.
    #[serde(default = "slow_ms")]
    pub delay_ms: u64,
}

fn one() -> u32 {
    1
}

fn slow_ms() -> u64 {
    3000
}

impl Fault {
    /// Parse a script or API fault spec: a kind name, or
    /// `{kind, client?, times? (default 1, 0 = until cleared), delayMs?}`.
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let unknown = |k: &str| {
            format!(
                "unknown OAuth fault {k:?} (one of: {})",
                FaultKind::ALL.map(FaultKind::name).join(", ")
            )
        };
        if let Some(s) = v.as_str() {
            return Ok(Self {
                kind: FaultKind::parse(s).ok_or_else(|| unknown(s))?,
                client: None,
                times: 1,
                delay_ms: slow_ms(),
            });
        }
        let kind_s = v
            .get("kind")
            .and_then(Value::as_str)
            .ok_or("an OAuth fault needs a `kind`")?;
        let num = |a: &str, b: &str| v.get(a).or_else(|| v.get(b)).and_then(Value::as_u64);
        Ok(Self {
            kind: FaultKind::parse(kind_s).ok_or_else(|| unknown(kind_s))?,
            client: v.get("client").and_then(Value::as_str).map(str::to_owned),
            times: num("times", "times").map_or(1, |t| t.min(u64::from(u32::MAX)) as u32),
            delay_ms: num("delayMs", "delay_ms").map_or(slow_ms(), |d| d.min(120_000)),
        })
    }
}

/// An OAuth error answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthError {
    /// HTTP status.
    pub status: u16,
    /// `error` code (RFC 6749).
    pub error: &'static str,
    /// `error_description`.
    pub description: String,
}

impl OAuthError {
    fn new(status: u16, error: &'static str, description: impl Into<String>) -> Self {
        Self {
            status,
            error,
            description: description.into(),
        }
    }

    /// The JSON body.
    pub fn json(&self) -> Value {
        json!({ "error": self.error, "error_description": self.description })
    }
}

impl std::fmt::Display for OAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.error, self.description)
    }
}

/// Tokens issued by one grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TokenSet {
    /// Access token (a JWT, or opaque for Google and GitHub).
    pub access_token: String,
    /// `Bearer` (`bearer` for GitHub).
    pub token_type: String,
    /// Seconds until the access token expires.
    pub expires_in: u64,
    /// ID token (OIDC presets, `openid` scope).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    /// Refresh token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Granted scope.
    pub scope: String,
}

/// What an access or refresh token stands for.
#[derive(Debug, Clone)]
struct Grant {
    preset: Preset,
    client: String,
    user: Option<String>,
    scope: String,
    nonce: Option<String>,
    exp: u64,
    missing_email: bool,
}

#[derive(Debug, Clone)]
struct Code {
    grant: Grant,
    redirect_uri: String,
    challenge: Option<(String, String)>,
    exp: u64,
}

#[derive(Debug, Default)]
struct State {
    codes: HashMap<String, Code>,
    access: HashMap<String, Grant>,
    refresh: HashMap<String, Grant>,
    faults: Vec<Fault>,
    logins: u64,
    /// `jti` of accepted assertions (single use), with their `exp`.
    jtis: HashMap<String, u64>,
}

/// What to start: address, users and the signing key.
#[derive(Debug, Clone)]
pub struct OidcOptions {
    /// Bind address (loopback unless remote binds are allowed).
    pub addr: SocketAddr,
    /// Users, clients and settings.
    pub config: OidcConfig,
    /// Where the project's signing key lives (outside the project); `None` keeps
    /// a fresh key in memory.
    pub key_file: Option<PathBuf>,
}

impl Default for OidcOptions {
    fn default() -> Self {
        Self {
            addr: DEFAULT_OIDC,
            config: OidcConfig::dev_default(),
            key_file: None,
        }
    }
}

/// The identity provider: configuration, key, outstanding grants and faults.
#[derive(Debug)]
pub struct Idp {
    base: String,
    cfg: OidcConfig,
    key: SigningKey,
    state: Mutex<State>,
}

/// Seconds since the Unix epoch.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// 32 random bytes, base64url.
fn random_token() -> String {
    let mut b = [0u8; 32];
    // The OS RNG does not fail on supported platforms; zeros would still be unique per map.
    let _ = aws_lc_rs::rand::fill(&mut b);
    keys::b64url(&b)
}

fn bound<V>(map: &mut HashMap<String, V>, exp: impl Fn(&V) -> u64) {
    if map.len() < MAX_GRANTS {
        return;
    }
    let t = now();
    map.retain(|_, v| exp(v) > t);
    while map.len() >= MAX_GRANTS {
        let Some(oldest) = map
            .iter()
            .min_by_key(|(_, v)| exp(v))
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&oldest);
    }
}

/// True for `http(s)://localhost|127.0.0.1|[::1][:port]/...`.
pub fn is_loopback_uri(uri: &str) -> bool {
    let Ok(u) = url::Url::parse(uri) else {
        return false;
    };
    matches!(u.scheme(), "http" | "https")
        && match u.host() {
            Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
}

impl Idp {
    /// A provider reached at `base` (`http://127.0.0.1:4030`, no trailing slash).
    pub fn new(base: &str, cfg: OidcConfig, key: SigningKey) -> Self {
        let base = cfg
            .settings
            .public_url
            .clone()
            .unwrap_or_else(|| base.to_owned())
            .trim_end_matches('/')
            .to_owned();
        Self {
            base,
            cfg,
            key,
            state: Mutex::new(State::default()),
        }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The server base URL (issuers are this plus the preset path).
    pub fn base(&self) -> &str {
        &self.base
    }

    /// The configuration in use.
    pub fn config(&self) -> &OidcConfig {
        &self.cfg
    }

    /// The JWK Set.
    pub fn jwks(&self) -> Value {
        self.key.jwks()
    }

    /// The issuer of `preset` (GitHub: its base URL).
    pub fn issuer(&self, preset: Preset) -> String {
        format!("{}{}", self.base, preset.endpoints().issuer)
    }

    /// Absolute URL of a server path.
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// How many logins (code, password or script) succeeded so far.
    pub fn logins(&self) -> u64 {
        self.st().logins
    }

    /// Add a fault rule.
    pub fn add_fault(&self, f: Fault) {
        self.st().faults.push(f);
    }

    /// Remove every fault rule.
    pub fn clear_faults(&self) {
        self.st().faults.clear();
    }

    /// The active fault rules.
    pub fn faults(&self) -> Vec<Fault> {
        self.st().faults.clone()
    }

    /// Faults of `stage` that apply to `client`; counted ones are used up.
    fn take(&self, stage: Stage, client: &str) -> Vec<Fault> {
        let mut st = self.st();
        let mut hit = Vec::new();
        st.faults.retain_mut(|f| {
            if f.kind.stage() != stage || f.client.as_deref().is_some_and(|c| c != client) {
                return true;
            }
            hit.push(f.clone());
            match f.times {
                0 => true,
                1 => false,
                _ => {
                    f.times -= 1;
                    true
                }
            }
        });
        hit
    }

    /// The discovery document of `preset` (OIDC presets only).
    pub fn discovery(&self, preset: Preset) -> Option<Value> {
        if !preset.is_oidc() {
            return None;
        }
        let ep = preset.endpoints();
        let mut grants = vec![
            "authorization_code",
            "refresh_token",
            "client_credentials",
            JWT_BEARER_GRANT,
        ];
        if self.cfg.settings.allow_password_grant {
            grants.push("password");
        }
        let mut response_types = vec!["code"];
        if self.cfg.settings.allow_implicit {
            response_types.extend(["id_token", "token", "id_token token"]);
        }
        let mut d = json!({
            "issuer": self.issuer(preset),
            "authorization_endpoint": self.url(&ep.authorize),
            "token_endpoint": self.url(&ep.token),
            "userinfo_endpoint": self.url(&ep.userinfo),
            "jwks_uri": ep.jwks.as_deref().map(|p| self.url(p)),
            "response_types_supported": response_types,
            "response_modes_supported": ["query", "fragment", "form_post"],
            "grant_types_supported": grants,
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
            "scopes_supported": ["openid", "email", "profile", "offline_access"],
            "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "private_key_jwt", "none"],
            "token_endpoint_auth_signing_alg_values_supported": ["RS256", "PS256", "ES256"],
            "code_challenge_methods_supported": ["S256", "plain"],
            "claims_supported": ["sub", "iss", "aud", "exp", "iat", "nonce", "email", "email_verified", "name", "given_name", "family_name", "picture", "locale"],
        });
        if let Value::Object(o) = &mut d {
            for (k, p) in [
                ("revocation_endpoint", &ep.revoke),
                ("end_session_endpoint", &ep.end_session),
                ("introspection_endpoint", &ep.introspect),
            ] {
                if let Some(p) = p {
                    o.insert(k.into(), json!(self.url(p)));
                }
            }
        }
        Some(d)
    }

    /// Check a redirect URI against a client's list (loopback when the list is empty).
    fn redirect_allowed(list: &[String], uri: &str) -> bool {
        if list.is_empty() {
            is_loopback_uri(uri)
        } else {
            list.iter().any(|u| u == uri)
        }
    }

    /// Validate the client and redirect URI of an authorization request. Errors here
    /// are shown on a page, never redirected (the redirect target is not trusted).
    fn check_client_redirect(
        &self,
        client_id: &str,
        redirect_uri: Option<&str>,
    ) -> Result<(ClientCfg, String), String> {
        let client = self
            .cfg
            .client(client_id)
            .ok_or_else(|| format!("unknown client_id {client_id:?}"))?;
        let uri = match redirect_uri {
            Some(u) => u.to_owned(),
            None if client.redirect_uris.len() == 1 => client.redirect_uris[0].clone(),
            None => return Err("redirect_uri is required".into()),
        };
        if !Self::redirect_allowed(&client.redirect_uris, &uri) {
            return Err(format!(
                "redirect_uri {uri:?} is not registered for client {client_id:?} \
                 (add it to redirect_uris in services/oidc.toml)"
            ));
        }
        Ok((client.clone(), uri))
    }

    /// A post-logout redirect is allowed when registered for any client (or loopback
    /// when the client lists none).
    fn logout_redirect_allowed(&self, uri: &str) -> bool {
        self.cfg.clients.iter().any(|c| {
            Self::redirect_allowed(&c.post_logout_redirect_uris, uri)
                || c.redirect_uris.iter().any(|r| r == uri)
        })
    }

    /// Authenticate the client of a token, revocation or introspection request.
    fn authenticate(
        &self,
        id: Option<&str>,
        secret: Option<&str>,
    ) -> Result<ClientCfg, OAuthError> {
        let id =
            id.ok_or_else(|| OAuthError::new(401, "invalid_client", "client_id is missing"))?;
        let c = self.cfg.client(id).ok_or_else(|| {
            OAuthError::new(401, "invalid_client", format!("unknown client {id:?}"))
        })?;
        if c.public {
            return Ok(c.clone());
        }
        match (&c.secret, secret) {
            (Some(want), Some(got)) if want == got => Ok(c.clone()),
            _ => Err(OAuthError::new(
                401,
                "invalid_client",
                "client authentication failed (wrong or missing client_secret)",
            )),
        }
    }

    /// Verify a signed assertion (client authentication when `client_auth`, else the JWT
    /// bearer grant): its issuer is a registered client with a `public_key`, the signature,
    /// audience (token endpoint or issuer), lifetime and a single-use `jti`.
    fn check_assertion(
        &self,
        preset: Preset,
        jwt: &str,
        client_auth: bool,
    ) -> Result<(ClientCfg, Value), OAuthError> {
        let (status, code) = if client_auth {
            (401, "invalid_client")
        } else {
            (400, "invalid_grant")
        };
        let err = |d: String| OAuthError::new(status, code, d);
        let (_, claims) = assertion::peek(jwt).ok_or_else(|| err("unreadable assertion".into()))?;
        let iss = claims
            .get("iss")
            .and_then(Value::as_str)
            .ok_or_else(|| err("the assertion has no iss".into()))?;
        let client = self
            .cfg
            .client(iss)
            .ok_or_else(|| err(format!("unknown client {iss:?} (assertion iss)")))?;
        let pem = client.public_key.as_deref().ok_or_else(|| {
            err(format!(
                "client {iss:?} has no public_key in services/oidc.toml"
            ))
        })?;
        let key = assertion::ClientKey::from_pem(pem).map_err(err)?;
        let accepted = [self.url(&preset.endpoints().token), self.issuer(preset)];
        let claims = assertion::verify(jwt, &key, &accepted, now()).map_err(err)?;
        if client_auth && claims.get("sub").and_then(Value::as_str) != Some(iss) {
            return Err(err("a client assertion needs sub = iss = client_id".into()));
        }
        let jti = claims
            .get("jti")
            .and_then(Value::as_str)
            .ok_or_else(|| err("the assertion has no jti".into()))?
            .to_owned();
        let exp = claims.get("exp").and_then(Value::as_u64).unwrap_or(0);
        let mut st = self.st();
        bound(&mut st.jtis, |e| *e);
        if st.jtis.contains_key(&jti) {
            return Err(err("the assertion was already used (jti replay)".into()));
        }
        st.jtis.insert(jti, exp);
        Ok((client.clone(), claims))
    }

    /// Create an authorization code for `user`.
    #[allow(clippy::too_many_arguments)]
    fn new_code(
        &self,
        preset: Preset,
        client: &str,
        user: &str,
        scope: &str,
        nonce: Option<String>,
        redirect_uri: &str,
        challenge: Option<(String, String)>,
    ) -> String {
        let code = random_token();
        let t = now();
        let mut st = self.st();
        bound(&mut st.codes, |c| c.exp);
        st.codes.insert(
            code.clone(),
            Code {
                grant: Grant {
                    preset,
                    client: client.to_owned(),
                    user: Some(user.to_owned()),
                    scope: scope.to_owned(),
                    nonce,
                    exp: t + 60,
                    missing_email: false,
                },
                redirect_uri: redirect_uri.to_owned(),
                challenge,
                exp: t + 60,
            },
        );
        code
    }

    /// Issue tokens for `grant`, applying the issue-stage faults of its client.
    fn issue(
        &self,
        mut grant: Grant,
        audience: Option<&str>,
        refresh: Option<String>,
    ) -> Result<TokenSet, OAuthError> {
        let faults: Vec<FaultKind> = self
            .take(Stage::Issue, &grant.client)
            .into_iter()
            .map(|f| f.kind)
            .collect();
        let has = |k: FaultKind| faults.contains(&k);
        let preset = grant.preset;
        let t = now();
        let (iat, ttl_shift) = if has(FaultKind::ExpiredToken) {
            (t.saturating_sub(7200), true)
        } else {
            (t, false)
        };
        let s = &self.cfg.settings;
        let access_exp = iat + s.access_token_ttl;
        let id_exp = iat + s.id_token_ttl;
        let expired_at = t.saturating_sub(3600);
        let iss = if has(FaultKind::WrongIssuer) {
            "https://wrong-issuer.rigel.invalid".to_owned()
        } else {
            self.issuer(preset)
        };
        let aud_client = if has(FaultKind::WrongAudience) {
            "rigel-wrong-audience".to_owned()
        } else {
            grant.client.clone()
        };
        grant.missing_email = has(FaultKind::MissingEmail);
        let user = match &grant.user {
            Some(u) => Some(self.cfg.user(u).cloned().ok_or_else(|| {
                OAuthError::new(400, "invalid_grant", format!("unknown user {u:?}"))
            })?),
            None => None,
        };
        let sign = |typ: &str, claims: &Value| -> Result<String, OAuthError> {
            let jwt = self
                .key
                .sign_jwt(typ, claims)
                .map_err(|e| OAuthError::new(500, "server_error", e.to_string()))?;
            Ok(if has(FaultKind::BadSignature) {
                corrupt_signature(&jwt)
            } else {
                jwt
            })
        };
        let exp_of = |e: u64| if ttl_shift { expired_at } else { e };

        // The access token.
        let access_token = if preset.jwt_access_token() {
            let mut c = Map::new();
            c.insert("iss".into(), json!(iss));
            c.insert(
                "sub".into(),
                json!(match &user {
                    Some(u) => preset
                        .user_claims(u, &grant.client, None)
                        .get("sub")
                        .cloned()
                        .unwrap_or_else(|| json!(u.sub())),
                    None => json!(grant.client),
                }),
            );
            let aud = if has(FaultKind::WrongAudience) {
                json!(aud_client)
            } else {
                match (preset, audience) {
                    (_, Some(a)) => json!(a),
                    (Preset::Okta, None) => json!("api://default"),
                    (Preset::Keycloak, None) => json!("account"),
                    _ => json!(grant.client),
                }
            };
            if preset != Preset::Cognito {
                c.insert("aud".into(), aud);
            }
            c.insert("iat".into(), json!(iat));
            c.insert("exp".into(), json!(exp_of(access_exp)));
            c.insert("jti".into(), json!(random_token()));
            match preset {
                Preset::Okta => {
                    c.insert("cid".into(), json!(grant.client));
                    c.insert(
                        "scp".into(),
                        json!(grant.scope.split_whitespace().collect::<Vec<_>>()),
                    );
                    if let Some(u) = &user {
                        c.insert("uid".into(), json!(u.id));
                    }
                }
                Preset::Entra => {
                    c.insert("azp".into(), json!(grant.client));
                    c.insert("tid".into(), json!(presets::ENTRA_TENANT));
                    c.insert("scp".into(), json!(grant.scope));
                    c.insert("ver".into(), json!("2.0"));
                    if let Some(u) = &user
                        && !u.roles.is_empty()
                    {
                        c.insert("roles".into(), json!(u.roles));
                    }
                }
                Preset::Keycloak => {
                    c.insert("azp".into(), json!(grant.client));
                    c.insert("typ".into(), json!("Bearer"));
                    c.insert("scope".into(), json!(grant.scope));
                    if let Some(u) = &user {
                        c.insert("preferred_username".into(), json!(u.id));
                        c.insert("realm_access".into(), json!({ "roles": u.roles }));
                    }
                }
                Preset::Cognito => {
                    c.insert("client_id".into(), json!(grant.client));
                    c.insert("token_use".into(), json!("access"));
                    c.insert("scope".into(), json!(grant.scope));
                    if let Some(u) = &user {
                        c.insert("username".into(), json!(u.id));
                        let groups = if u.groups.is_empty() {
                            &u.roles
                        } else {
                            &u.groups
                        };
                        if !groups.is_empty() {
                            c.insert("cognito:groups".into(), json!(groups));
                        }
                    }
                }
                _ => {
                    c.insert("azp".into(), json!(grant.client));
                    c.insert("scope".into(), json!(grant.scope));
                    if let Some(u) = &user {
                        if !u.roles.is_empty() {
                            c.insert("roles".into(), json!(u.roles));
                        }
                        if !u.groups.is_empty() && preset == Preset::Generic {
                            c.insert("groups".into(), json!(u.groups));
                        }
                    }
                }
            }
            sign("at+jwt", &Value::Object(c))?
        } else if preset == Preset::Github {
            format!(
                "gho_{}",
                random_token()
                    .replace(['-', '_'], "")
                    .get(..36)
                    .unwrap_or("")
            )
        } else {
            format!("ya29.rigel-{}", random_token())
        };

        // The ID token.
        let id_token = match (&user, preset.is_oidc()) {
            (Some(u), true) if grant.scope.split_whitespace().any(|s| s == "openid") => {
                let mut c = preset.user_claims(u, &grant.client, s.hosted_domain.as_deref());
                if grant.missing_email {
                    c.remove("email");
                    c.remove("email_verified");
                }
                c.insert("iss".into(), json!(iss));
                c.insert("aud".into(), json!(aud_client));
                c.insert("iat".into(), json!(iat));
                c.insert("exp".into(), json!(exp_of(id_exp)));
                c.insert("auth_time".into(), json!(iat));
                if let Some(n) = &grant.nonce {
                    c.insert("nonce".into(), json!(n));
                }
                Some(sign("JWT", &Value::Object(c))?)
            }
            _ => None,
        };

        let mut stored = grant.clone();
        stored.exp = exp_of(access_exp);
        let refresh_token = if grant.user.is_some() {
            Some(refresh.unwrap_or_else(|| format!("rt_{}", random_token())))
        } else {
            None
        };
        {
            let mut st = self.st();
            bound(&mut st.access, |g| g.exp);
            st.access.insert(access_token.clone(), stored);
            if let Some(rt) = &refresh_token {
                bound(&mut st.refresh, |g| g.exp);
                let mut r = grant.clone();
                r.exp = t + 30 * 24 * 3600;
                st.refresh.insert(rt.clone(), r);
            }
            if grant.user.is_some() {
                st.logins += 1;
            }
        }
        Ok(TokenSet {
            access_token,
            token_type: if preset == Preset::Github {
                "bearer".into()
            } else {
                "Bearer".into()
            },
            expires_in: if ttl_shift { 0 } else { s.access_token_ttl },
            id_token,
            refresh_token,
            scope: grant.scope,
        })
    }

    /// The token endpoint: `form` holds the decoded body; `basic` the Basic credentials.
    pub fn token(
        &self,
        preset: Preset,
        form: &HashMap<String, String>,
        basic: Option<(String, String)>,
    ) -> Result<TokenSet, OAuthError> {
        let f = |k: &str| form.get(k).map(String::as_str).filter(|v| !v.is_empty());
        let (cid, secret) = match &basic {
            Some((i, s)) => (Some(i.as_str()), Some(s.as_str())),
            None => (f("client_id"), f("client_secret")),
        };
        // GitHub's token endpoint takes codes without a grant_type.
        let grant_type = f("grant_type")
            .or((preset == Preset::Github).then_some("authorization_code"))
            .ok_or_else(|| OAuthError::new(400, "invalid_request", "grant_type is missing"))?;
        // RFC 7523: a signed client assertion, or (JWT bearer grant without other client
        // credentials) the grant's own assertion, identifies the client.
        let mut grant_claims: Option<Value> = None;
        let client = if let Some(t) = f("client_assertion_type") {
            if t != CLIENT_ASSERTION_TYPE {
                return Err(OAuthError::new(
                    401,
                    "invalid_client",
                    format!("client_assertion_type {t:?} is not supported"),
                ));
            }
            let a = f("client_assertion").ok_or_else(|| {
                OAuthError::new(401, "invalid_client", "client_assertion is missing")
            })?;
            let (c, _) = self.check_assertion(preset, a, true)?;
            if cid.is_some_and(|id| id != c.id) {
                return Err(OAuthError::new(
                    401,
                    "invalid_client",
                    "client_id does not match the client assertion",
                ));
            }
            c
        } else if grant_type == JWT_BEARER_GRANT && cid.is_none() {
            let a = f("assertion")
                .ok_or_else(|| OAuthError::new(400, "invalid_request", "assertion is missing"))?;
            let (c, claims) = self.check_assertion(preset, a, false)?;
            grant_claims = Some(claims);
            c
        } else {
            self.authenticate(cid, secret)?
        };
        if !self.take(Stage::TokenEndpoint, &client.id).is_empty() {
            return Err(OAuthError::new(
                503,
                "temporarily_unavailable",
                "fault injected: the token endpoint is unavailable",
            ));
        }
        match grant_type {
            "authorization_code" => {
                let code = f("code")
                    .ok_or_else(|| OAuthError::new(400, "invalid_request", "code is missing"))?;
                let c = self.st().codes.remove(code).ok_or_else(|| {
                    OAuthError::new(400, "invalid_grant", "unknown, used or expired code")
                })?;
                if c.exp < now() {
                    return Err(OAuthError::new(400, "invalid_grant", "the code expired"));
                }
                if c.grant.client != client.id {
                    return Err(OAuthError::new(
                        400,
                        "invalid_grant",
                        "the code belongs to another client",
                    ));
                }
                if c.grant.preset != preset {
                    return Err(OAuthError::new(
                        400,
                        "invalid_grant",
                        "the code was issued by another preset",
                    ));
                }
                if f("redirect_uri").is_some_and(|r| r != c.redirect_uri) {
                    return Err(OAuthError::new(
                        400,
                        "invalid_grant",
                        "redirect_uri does not match",
                    ));
                }
                match (&c.challenge, f("code_verifier")) {
                    (Some((challenge, method)), Some(verifier)) => {
                        let computed = if method == "S256" {
                            keys::b64url(
                                aws_lc_rs::digest::digest(
                                    &aws_lc_rs::digest::SHA256,
                                    verifier.as_bytes(),
                                )
                                .as_ref(),
                            )
                        } else {
                            verifier.to_owned()
                        };
                        if &computed != challenge {
                            return Err(OAuthError::new(
                                400,
                                "invalid_grant",
                                "PKCE verification failed",
                            ));
                        }
                    }
                    (Some(_), None) => {
                        return Err(OAuthError::new(
                            400,
                            "invalid_grant",
                            "code_verifier is missing",
                        ));
                    }
                    (None, Some(_)) => {
                        return Err(OAuthError::new(
                            400,
                            "invalid_grant",
                            "no code_challenge was sent",
                        ));
                    }
                    (None, None) => {}
                }
                self.issue(c.grant, f("audience"), None)
            }
            "refresh_token" => {
                let rt = f("refresh_token").ok_or_else(|| {
                    OAuthError::new(400, "invalid_request", "refresh_token is missing")
                })?;
                if !self.take(Stage::Refresh, &client.id).is_empty() {
                    self.st().refresh.remove(rt);
                    return Err(OAuthError::new(
                        400,
                        "invalid_grant",
                        "the refresh token was revoked (fault injected)",
                    ));
                }
                let g = self.st().refresh.get(rt).cloned().ok_or_else(|| {
                    OAuthError::new(400, "invalid_grant", "unknown or revoked refresh token")
                })?;
                if g.client != client.id {
                    return Err(OAuthError::new(
                        400,
                        "invalid_grant",
                        "the refresh token belongs to another client",
                    ));
                }
                self.issue(g, f("audience"), Some(rt.to_owned()))
            }
            "client_credentials" => {
                if client.public {
                    return Err(OAuthError::new(
                        400,
                        "unauthorized_client",
                        "a public client cannot use client_credentials",
                    ));
                }
                self.issue(
                    Grant {
                        preset,
                        client: client.id,
                        user: None,
                        scope: f("scope").unwrap_or_default().to_owned(),
                        nonce: None,
                        exp: 0,
                        missing_email: false,
                    },
                    f("audience"),
                    None,
                )
            }
            "password" => {
                if !self.cfg.settings.allow_password_grant {
                    return Err(OAuthError::new(
                        400,
                        "unsupported_grant_type",
                        "the password grant is off (allow_password_grant in services/oidc.toml)",
                    ));
                }
                let who = f("username").unwrap_or_default();
                let u = self
                    .cfg
                    .user(who)
                    .ok_or_else(|| OAuthError::new(400, "invalid_grant", "unknown user"))?;
                if u.password
                    .as_deref()
                    .is_some_and(|p| Some(p) != f("password"))
                {
                    return Err(OAuthError::new(400, "invalid_grant", "wrong password"));
                }
                self.issue(
                    Grant {
                        preset,
                        client: client.id,
                        user: Some(u.id.clone()),
                        scope: f("scope").unwrap_or("openid").to_owned(),
                        nonce: None,
                        exp: 0,
                        missing_email: false,
                    },
                    f("audience"),
                    None,
                )
            }
            JWT_BEARER_GRANT => {
                let claims = match grant_claims {
                    Some(c) => c,
                    None => {
                        let a = f("assertion").ok_or_else(|| {
                            OAuthError::new(400, "invalid_request", "assertion is missing")
                        })?;
                        let (c, claims) = self.check_assertion(preset, a, false)?;
                        if c.id != client.id {
                            return Err(OAuthError::new(
                                400,
                                "invalid_grant",
                                "the assertion was issued by another client",
                            ));
                        }
                        claims
                    }
                };
                let sub = claims
                    .get("sub")
                    .and_then(Value::as_str)
                    .unwrap_or(&client.id);
                // `sub` is the client (a service account) or a test user to act as.
                let user = if sub == client.id {
                    None
                } else {
                    Some(
                        self.cfg
                            .user(sub)
                            .ok_or_else(|| {
                                OAuthError::new(400, "invalid_grant", "unknown assertion sub")
                            })?
                            .id
                            .clone(),
                    )
                };
                let scope = claims
                    .get("scope")
                    .and_then(Value::as_str)
                    .or(f("scope"))
                    .unwrap_or_default()
                    .to_owned();
                self.issue(
                    Grant {
                        preset,
                        client: client.id,
                        user,
                        scope,
                        nonce: None,
                        exp: 0,
                        missing_email: false,
                    },
                    f("audience"),
                    None,
                )
            }
            other => Err(OAuthError::new(
                400,
                "unsupported_grant_type",
                format!("grant_type {other:?} is not supported"),
            )),
        }
    }

    /// The slow-token delay that applies to this token request, if any.
    fn slow_delay(&self, client: Option<&str>) -> Option<Duration> {
        let ms = self
            .take(Stage::Slow, client?)
            .iter()
            .map(|f| f.delay_ms)
            .max()?;
        Some(Duration::from_millis(ms))
    }

    /// Claims for UserInfo (`None` when the token is unknown, revoked or expired).
    pub fn userinfo(&self, token: &str) -> Option<Value> {
        let g = self.st().access.get(token).cloned()?;
        if g.exp < now() {
            return None;
        }
        let Some(uid) = &g.user else {
            return Some(json!({ "sub": g.client }));
        };
        let u = self.cfg.user(uid)?;
        if g.preset == Preset::Github {
            return Some(Preset::github_user(u, &self.base));
        }
        let mut c = g
            .preset
            .user_claims(u, &g.client, self.cfg.settings.hosted_domain.as_deref());
        if g.missing_email {
            c.remove("email");
            c.remove("email_verified");
        }
        // UserInfo is not a token: drop the token-only claims.
        for k in ["azp", "typ", "token_use", "ver", "tid"] {
            c.remove(k);
        }
        Some(Value::Object(c))
    }

    /// GitHub `/user/emails` for a token.
    fn github_emails(&self, token: &str) -> Option<Value> {
        let g = self.st().access.get(token).cloned()?;
        let u = self.cfg.user(g.user.as_deref()?)?;
        Some(match (&u.email, g.missing_email) {
            (Some(e), false) => {
                json!([{ "email": e, "primary": true, "verified": u.email_verified, "visibility": "public" }])
            }
            _ => json!([]),
        })
    }

    /// Revoke an access or refresh token (unknown tokens are ignored, RFC 7009).
    pub fn revoke(&self, token: &str) {
        let mut st = self.st();
        st.access.remove(token);
        st.refresh.remove(token);
    }

    /// RFC 7662 introspection.
    pub fn introspect(&self, token: &str) -> Value {
        let st = self.st();
        let (g, kind) = match (st.access.get(token), st.refresh.get(token)) {
            (Some(g), _) => (g, "access_token"),
            (None, Some(g)) => (g, "refresh_token"),
            _ => return json!({ "active": false }),
        };
        if g.exp < now() {
            return json!({ "active": false });
        }
        json!({
            "active": true,
            "client_id": g.client,
            "sub": g.user.clone().unwrap_or_else(|| g.client.clone()),
            "username": g.user,
            "scope": g.scope,
            "exp": g.exp,
            "token_type": kind,
            "iss": self.issuer(g.preset),
        })
    }

    /// Log `who` in directly (scripts and the admin API): the same tokens the
    /// browser flow gives, issue-stage faults included.
    pub fn login(
        &self,
        who: &str,
        preset: Preset,
        client: Option<&str>,
        scope: Option<&str>,
        audience: Option<&str>,
    ) -> Result<Value, String> {
        let user = self
            .cfg
            .user(who)
            .ok_or_else(|| {
                format!(
                    "unknown test user {who:?} (known: {})",
                    self.cfg
                        .users
                        .iter()
                        .map(|u| u.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?
            .clone();
        let client = match client {
            Some(c) => self
                .cfg
                .client(c)
                .ok_or_else(|| format!("unknown client {c:?}"))?,
            None => self.cfg.clients.first().ok_or("no client configured")?,
        };
        let default_scope = if preset.is_oidc() {
            "openid email profile"
        } else {
            "read:user user:email"
        };
        let set = self
            .issue(
                Grant {
                    preset,
                    client: client.id.clone(),
                    user: Some(user.id.clone()),
                    scope: scope.unwrap_or(default_scope).to_owned(),
                    nonce: None,
                    exp: 0,
                    missing_email: false,
                },
                audience,
                None,
            )
            .map_err(|e| e.to_string())?;
        let claims = match &set.id_token {
            Some(t) => decode_claims(t).unwrap_or(Value::Null),
            None => self.userinfo(&set.access_token).unwrap_or(Value::Null),
        };
        let mut v = serde_json::to_value(&set).map_err(|e| e.to_string())?;
        if let Value::Object(o) = &mut v {
            o.insert("claims".into(), claims);
            o.insert("issuer".into(), json!(self.issuer(preset)));
            o.insert("client_id".into(), json!(client.id));
            o.insert("preset".into(), json!(preset.slug()));
            o.insert("user".into(), json!(user.id));
        }
        Ok(v)
    }

    /// Script and admin calls: `{op: "login"|"fault"|"clearFaults"|"faults"|"users"|"issuer", ...}`.
    pub fn call(&self, arg: &Value) -> Result<Value, String> {
        let s = |k: &str| arg.get(k).and_then(Value::as_str);
        let preset = || -> Result<Preset, String> {
            match s("preset") {
                Some(p) => Preset::parse(p).ok_or_else(|| {
                    format!(
                        "unknown preset {p:?} (one of: {})",
                        Preset::ALL.map(Preset::slug).join(", ")
                    )
                }),
                None => Ok(Preset::Generic),
            }
        };
        match s("op") {
            Some("login") => {
                let user = s("user").ok_or("pm.oauth.login needs a user")?;
                self.login(user, preset()?, s("client"), s("scope"), s("audience"))
            }
            Some("fault") => {
                let spec = arg.get("spec").ok_or("pm.oauth.fault needs a fault")?;
                let f = Fault::from_json(spec)?;
                let out = serde_json::to_value(&f).map_err(|e| e.to_string())?;
                self.add_fault(f);
                Ok(out)
            }
            Some("clearFaults") => {
                self.clear_faults();
                Ok(Value::Null)
            }
            Some("faults") => serde_json::to_value(self.faults()).map_err(|e| e.to_string()),
            Some("users") => Ok(json!(
                self.cfg
                    .users
                    .iter()
                    .map(
                        |u| json!({"id": u.id, "email": u.email, "name": u.name, "roles": u.roles})
                    )
                    .collect::<Vec<_>>()
            )),
            Some("issuer") => Ok(json!(self.issuer(preset()?))),
            other => Err(format!("unknown pm.oauth operation {other:?}")),
        }
    }
}

/// Change the last signature character so the JWS no longer verifies.
fn corrupt_signature(jwt: &str) -> String {
    let mut s = jwt.to_owned();
    if let Some(last) = s.pop() {
        s.push(if last == 'A' { 'B' } else { 'A' });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_parses_and_is_safe() {
        let c = OidcConfig::parse(DEFAULT_OIDC_TOML).unwrap();
        assert_eq!(c.clients[0].id, DEV_CLIENT_ID);
        assert_eq!(c.clients[0].secret.as_deref(), Some(DEV_CLIENT_SECRET));
        assert!(!c.settings.allow_implicit && !c.settings.allow_password_grant);
        assert_eq!(c.user("ALICE@example.test").unwrap().id, "alice");
        assert!(
            OidcConfig::parse("[[clients]]\nid = \"x\"\n").is_err(),
            "a confidential client needs a secret"
        );
        assert!(OidcConfig::parse("[[clients]]\nid = \"x\"\npublic = true\nbogus = 1\n").is_err());
    }

    #[test]
    fn loopback_redirects() {
        assert!(is_loopback_uri("http://localhost:3000/cb"));
        assert!(is_loopback_uri("http://127.0.0.1/cb"));
        assert!(is_loopback_uri("http://[::1]:8080/cb"));
        assert!(!is_loopback_uri("https://evil.test/cb"));
        assert!(!is_loopback_uri("http://localhost.evil.test/cb"));
        assert!(!is_loopback_uri("javascript:alert(1)"));
    }

    #[test]
    fn fault_specs() {
        let f = Fault::from_json(&json!("expiredToken")).unwrap();
        assert_eq!((f.kind, f.times), (FaultKind::ExpiredToken, 1));
        let f = Fault::from_json(
            &json!({"kind": "slow-token", "client": "web", "times": 0, "delayMs": 50}),
        )
        .unwrap();
        assert_eq!(f.kind, FaultKind::SlowToken);
        assert_eq!(
            (f.client.as_deref(), f.times, f.delay_ms),
            (Some("web"), 0, 50)
        );
        assert!(Fault::from_json(&json!("nope")).is_err());
    }
}
