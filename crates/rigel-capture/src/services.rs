//! "Test services": the outside services a full-stack app depends on (mail, SMS,
//! webhooks, an identity provider, mock APIs), started as one set per project.
//!
//! The set is saved in `services/services.toml` at the project root, next to
//! `services/oidc.toml` (test users). The desktop panel and `rigel services up`
//! read the same file, so CI starts exactly what a developer runs locally.
//!
//! A running set (`rigel services up`) writes `.rigel/services.json` (git-ignored)
//! with its addresses and a local control endpoint. `rigel services down` and
//! `status` use it, and `rigel run --capture` attaches to it so scripts see the
//! same inbox (`pm.mail`, `pm.oauth`, ...).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::oidc::{DEV_CLIENT_ID, DEV_CLIENT_SECRET, OidcConfig, OidcOptions, Preset};
use crate::{CaptureOptions, StoreConfig};

/// Folder (under the project root) with the services files.
pub const SERVICES_DIR: &str = "services";
/// The switches file, relative to the project root.
pub const SERVICES_FILE: &str = "services/services.toml";
/// Test users and clients of the identity provider, relative to the project root.
pub const OIDC_FILE: &str = "services/oidc.toml";
/// State of a running `rigel services up`, relative to the project root (git-ignored).
pub const STATE_FILE: &str = ".rigel/services.json";

/// Where a project's identity-provider signing key lives: under the per-user app
/// config folder, never in the project. `scope` is the project's stable id.
pub fn oidc_key_file(config_dir: &Path, scope: &str) -> PathBuf {
    let safe: String = scope
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let safe = if safe.is_empty() {
        "default".to_owned()
    } else {
        safe
    };
    config_dir.join("oidc-keys").join(format!("{safe}.der"))
}

/// One of the services.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Service {
    /// SMTP catcher.
    Mail,
    /// Fake Twilio / SNS / FCM.
    Sms,
    /// Webhook catcher.
    Webhooks,
    /// Fake OpenID Connect / OAuth 2 provider.
    Oidc,
    /// Mock server of a collection's saved examples.
    Mock,
}

impl Service {
    /// Every service, in panel order.
    pub const ALL: [Service; 5] = [
        Service::Mail,
        Service::Sms,
        Service::Webhooks,
        Service::Oidc,
        Service::Mock,
    ];

    /// Name used on the command line (`--only mail,oidc`).
    pub fn key(self) -> &'static str {
        match self {
            Service::Mail => "mail",
            Service::Sms => "sms",
            Service::Webhooks => "webhooks",
            Service::Oidc => "oidc",
            Service::Mock => "mock",
        }
    }

    /// Display name.
    pub fn title(self) -> &'static str {
        match self {
            Service::Mail => "Mail",
            Service::Sms => "SMS",
            Service::Webhooks => "Webhooks",
            Service::Oidc => "OAuth / OIDC",
            Service::Mock => "Mock servers",
        }
    }

    /// Parse a [`key`](Self::key) (`email`, `oauth`, `webhook`, `mocks` also accepted).
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "mail" | "email" | "smtp" => Service::Mail,
            "sms" | "push" => Service::Sms,
            "webhooks" | "webhook" | "hooks" => Service::Webhooks,
            "oidc" | "oauth" | "auth" | "idp" => Service::Oidc,
            "mock" | "mocks" => Service::Mock,
            _ => return None,
        })
    }
}

/// `[mail]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MailCfg {
    /// Start the SMTP catcher.
    pub enabled: bool,
    /// SMTP port.
    pub port: u16,
}

impl Default for MailCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            port: 1025,
        }
    }
}

/// `[sms]` / `[webhooks]`: both are served by the one HTTP catcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Switch {
    /// On or off.
    pub enabled: bool,
}

impl Default for Switch {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// `[http]`: the port shared by SMS and webhooks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpCfg {
    /// HTTP catcher port.
    pub port: u16,
}

impl Default for HttpCfg {
    fn default() -> Self {
        Self { port: 8025 }
    }
}

/// `[oidc]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcSvc {
    /// Start the fake identity provider.
    pub enabled: bool,
    /// Its port.
    pub port: u16,
    /// The preset the app uses (what the env block shows): `google`, `entra`, ...
    pub preset: String,
    /// The client the env block shows (default: the first in `services/oidc.toml`).
    pub client: Option<String>,
}

impl Default for OidcSvc {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 4030,
            preset: "google".into(),
            client: None,
        }
    }
}

/// `[mock]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MockSvc {
    /// Start the mock server.
    pub enabled: bool,
    /// Its port.
    pub port: u16,
    /// Collection (or OpenAPI file) to serve, relative to the project root.
    pub collection: Option<String>,
}

impl Default for MockSvc {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 4010,
            collection: None,
        }
    }
}

/// `services/services.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServicesConfig {
    /// SMTP catcher.
    pub mail: MailCfg,
    /// Fake SMS / push providers.
    pub sms: Switch,
    /// Webhook catcher.
    pub webhooks: Switch,
    /// Port of the HTTP catcher (SMS and webhooks).
    pub http: HttpCfg,
    /// Fake identity provider.
    pub oidc: OidcSvc,
    /// Mock server.
    pub mock: MockSvc,
}

/// Addresses of running services (`None` = off).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Addrs {
    /// SMTP catcher.
    pub smtp: Option<SocketAddr>,
    /// HTTP catcher (SMS and webhooks).
    pub http: Option<SocketAddr>,
    /// Identity provider.
    pub oidc: Option<SocketAddr>,
    /// Mock server.
    pub mock: Option<SocketAddr>,
}

/// One variable to set in the app under test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvVar {
    /// Which service it is for.
    pub service: Service,
    /// Variable name.
    pub key: String,
    /// Value.
    pub value: String,
    /// A note shown next to it (`dev secret`, ...).
    pub note: Option<&'static str>,
}

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

impl ServicesConfig {
    /// Read `<root>/services/services.toml`, or the defaults when it does not exist.
    pub fn load(root: &Path) -> Result<Self, String> {
        let path = root.join(SERVICES_FILE);
        match std::fs::read_to_string(&path) {
            Ok(t) => toml::from_str(&t).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Write `<root>/services/services.toml`.
    pub fn save(&self, root: &Path) -> Result<(), String> {
        let path = root.join(SERVICES_FILE);
        let body = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        let text = format!(
            "# Test services for this project (Rigel): the outside services the app under\n\
             # test talks to in development. The desktop \"Test services\" panel and\n\
             # `rigel services up` start the enabled ones. SMS and webhooks share [http].\n\n{body}"
        );
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Is `s` switched on?
    pub fn enabled(&self, s: Service) -> bool {
        match s {
            Service::Mail => self.mail.enabled,
            Service::Sms => self.sms.enabled,
            Service::Webhooks => self.webhooks.enabled,
            Service::Oidc => self.oidc.enabled,
            Service::Mock => self.mock.enabled,
        }
    }

    /// Switch `s` on or off.
    pub fn set_enabled(&mut self, s: Service, on: bool) {
        match s {
            Service::Mail => self.mail.enabled = on,
            Service::Sms => self.sms.enabled = on,
            Service::Webhooks => self.webhooks.enabled = on,
            Service::Oidc => self.oidc.enabled = on,
            Service::Mock => self.mock.enabled = on,
        }
    }

    /// Keep only `only` switched on (`rigel services up --only mail,oidc`).
    pub fn restrict(&mut self, only: &[Service]) {
        for s in Service::ALL {
            if !only.contains(&s) {
                self.set_enabled(s, false);
            }
        }
    }

    /// The configured port of `s`.
    pub fn port(&self, s: Service) -> u16 {
        match s {
            Service::Mail => self.mail.port,
            Service::Sms | Service::Webhooks => self.http.port,
            Service::Oidc => self.oidc.port,
            Service::Mock => self.mock.port,
        }
    }

    /// The addresses the enabled services will listen on (loopback).
    pub fn planned(&self) -> Addrs {
        Addrs {
            smtp: self.mail.enabled.then(|| loopback(self.mail.port)),
            http: (self.sms.enabled || self.webhooks.enabled).then(|| loopback(self.http.port)),
            oidc: self.oidc.enabled.then(|| loopback(self.oidc.port)),
            mock: self.mock.enabled.then(|| loopback(self.mock.port)),
        }
    }

    /// The preset of the env block (Google when the name is unknown).
    pub fn preset(&self) -> Preset {
        Preset::parse(&self.oidc.preset).unwrap_or(Preset::Google)
    }

    /// Capture options for the enabled mail, SMS, webhook and OIDC services
    /// (loopback only). `key_file` is where the project's signing key lives.
    pub fn capture_options(
        &self,
        root: &Path,
        key_file: Option<PathBuf>,
    ) -> Result<CaptureOptions, String> {
        let a = self.planned();
        let oidc = if self.oidc.enabled {
            Some(OidcOptions {
                addr: loopback(self.oidc.port),
                config: OidcConfig::load(&root.join(OIDC_FILE))?,
                key_file,
            })
        } else {
            None
        };
        Ok(CaptureOptions {
            smtp: a.smtp,
            http: a.http,
            allow_remote: false,
            store: StoreConfig::default(),
            oidc,
            ..CaptureOptions::default()
        })
    }

    /// The mock source, resolved against the project root.
    pub fn mock_source(&self, root: &Path) -> Option<PathBuf> {
        self.mock.collection.as_deref().map(|c| root.join(c))
    }

    /// What to set in the app under test, for the services on in `addrs`.
    /// `oidc` is the project's identity provider configuration (client id).
    pub fn env_vars(&self, addrs: &Addrs, oidc: Option<&OidcConfig>) -> Vec<EnvVar> {
        let mut v = Vec::new();
        let mut put = |service, key: &str, value: String, note| {
            v.push(EnvVar {
                service,
                key: key.to_owned(),
                value,
                note,
            });
        };
        if let Some(a) = addrs.smtp {
            put(Service::Mail, "SMTP_HOST", a.ip().to_string(), None);
            put(Service::Mail, "SMTP_PORT", a.port().to_string(), None);
            put(
                Service::Mail,
                "SMTP_URL",
                format!("smtp://{a}"),
                Some("no TLS, no auth"),
            );
        }
        if let Some(a) = addrs.http {
            if self.sms.enabled {
                put(Service::Sms, "TWILIO_API_BASE", format!("http://{a}"), None);
                put(
                    Service::Sms,
                    "AWS_ENDPOINT_URL_SNS",
                    format!("http://{a}"),
                    None,
                );
                put(Service::Sms, "FCM_API_BASE", format!("http://{a}"), None);
            }
            if self.webhooks.enabled {
                put(
                    Service::Webhooks,
                    "WEBHOOK_BASE_URL",
                    format!("http://{a}/hooks"),
                    None,
                );
            }
        }
        if let Some(a) = addrs.oidc {
            let preset = self.preset();
            let base = oidc
                .and_then(|c| c.settings.public_url.clone())
                .unwrap_or_else(|| format!("http://{a}"));
            let base = base.trim_end_matches('/');
            let client = oidc.and_then(|c| match &self.oidc.client {
                Some(id) => c.client(id),
                None => c.clients.first(),
            });
            let id = client.map_or(DEV_CLIENT_ID.to_owned(), |c| c.id.clone());
            let secret = client.map_or(Some(DEV_CLIENT_SECRET.to_owned()), |c| c.secret.clone());
            let ep = preset.endpoints();
            if preset == Preset::Github {
                put(
                    Service::Oidc,
                    "GITHUB_OAUTH_BASE_URL",
                    format!("{base}/github"),
                    None,
                );
                put(
                    Service::Oidc,
                    "GITHUB_API_URL",
                    format!("{base}/github"),
                    None,
                );
                put(Service::Oidc, "GITHUB_CLIENT_ID", id, None);
                if let Some(s) = secret {
                    put(
                        Service::Oidc,
                        "GITHUB_CLIENT_SECRET",
                        s,
                        Some("dev secret, not a real credential"),
                    );
                }
            } else {
                put(
                    Service::Oidc,
                    "OIDC_ISSUER",
                    format!("{base}{}", ep.issuer),
                    None,
                );
                put(Service::Oidc, "OIDC_CLIENT_ID", id, None);
                if let Some(s) = secret {
                    put(
                        Service::Oidc,
                        "OIDC_CLIENT_SECRET",
                        s,
                        Some("dev secret, not a real credential"),
                    );
                }
            }
        }
        if let Some(a) = addrs.mock {
            put(
                Service::Mock,
                "API_BASE_URL",
                format!("http://{a}"),
                Some("mock server"),
            );
        }
        v
    }

    /// A `.env` block for the services on in `addrs`.
    pub fn env_block(&self, addrs: &Addrs, oidc: Option<&OidcConfig>) -> String {
        let mut out = String::from("# Rigel test services (development only)\n");
        let mut last = None;
        for e in self.env_vars(addrs, oidc) {
            if last != Some(e.service) {
                out.push_str(&format!("# {}\n", e.service.title()));
                last = Some(e.service);
            }
            out.push_str(&format!("{}={}", e.key, e.value));
            if let Some(n) = e.note {
                out.push_str(&format!("  # {n}"));
            }
            out.push('\n');
        }
        out
    }
}

/// `.rigel/services.json`: a running set of services.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningState {
    /// Process id of `rigel services up`.
    pub pid: u32,
    /// Local control endpoint.
    pub control: SocketAddr,
    /// Bearer token of the control endpoint (the file is git-ignored and user-only).
    pub token: String,
    /// Where each service listens.
    pub addrs: Addrs,
    /// Start time, ms since the Unix epoch.
    pub started_ms: u64,
}

impl RunningState {
    /// Path of the state file under `root`.
    pub fn path(root: &Path) -> PathBuf {
        root.join(STATE_FILE)
    }

    /// Read the state file, if any.
    pub fn load(root: &Path) -> Option<Self> {
        let t = std::fs::read_to_string(Self::path(root)).ok()?;
        serde_json::from_str(&t).ok()
    }

    /// Write the state file (owner-only on Unix).
    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        let path = Self::path(root);
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        write_private(&path, text.as_bytes())
    }

    /// Remove the state file.
    pub fn remove(root: &Path) {
        let _ = std::fs::remove_file(Self::path(root));
    }

    /// A blocking control call (`GET status`, `POST shutdown`, `POST call`).
    pub fn request(
        &self,
        method: &str,
        path: &str,
        body: &Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        http_json(self.control, &self.token, method, path, body, timeout)
    }

    /// True when the control endpoint answers.
    pub fn alive(&self) -> bool {
        self.request("GET", "/status", &Value::Null, Duration::from_secs(2))
            .is_ok()
    }
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

/// A tiny blocking HTTP/1.1 JSON client for the control endpoint (loopback only).
fn http_json(
    addr: SocketAddr,
    token: &str,
    method: &str,
    path: &str,
    body: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    if !addr.ip().is_loopback() {
        return Err("the services control endpoint must be on loopback".into());
    }
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|e| format!("services are not reachable at {addr}: {e}"))?;
    s.set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let payload = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    s.take(64 * 1024 * 1024)
        .read_to_end(&mut buf)
        .map_err(|e| format!("services did not answer: {e}"))?;
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text.split_once("\r\n\r\n").ok_or("malformed answer")?;
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .ok_or("malformed status line")?;
    // The control server answers with a Content-Length body (no chunking).
    let v: Value = if body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).map_err(|e| format!("bad answer: {e}"))?
    };
    if status == 200 {
        Ok(v)
    } else {
        Err(v
            .get("error")
            .and_then(Value::as_str)
            .map_or_else(|| format!("services answered {status}"), str::to_owned))
    }
}

/// Script calls forwarded to a running `rigel services up` (`rigel run --capture`
/// attaches to it instead of starting its own servers).
#[derive(Debug)]
pub struct RemoteCapture {
    state: RunningState,
    run_id: Option<String>,
}

impl RemoteCapture {
    /// Forward to `state`; `runOnly` filters use `run_id`.
    pub fn new(state: RunningState, run_id: Option<String>) -> Self {
        Self { state, run_id }
    }
}

impl rigel_script::CaptureService for RemoteCapture {
    fn call(&self, arg: Value, timeout: Duration) -> Result<Value, String> {
        let body =
            json!({ "arg": arg, "timeout_ms": timeout.as_millis() as u64, "run_id": self.run_id });
        self.state
            .request("POST", "/call", &body, timeout + Duration::from_secs(2))
    }
}

/// The control endpoint of `rigel services up`: `GET /status`, `POST /shutdown`,
/// `POST /call` (a script call). Bound to `127.0.0.1:0`; every request needs the token.
pub struct Control {
    /// Bound address.
    pub addr: SocketAddr,
    /// Bearer token.
    pub token: String,
    _handle: crate::ServerHandle,
}

/// Builds a script backend for a run id (so `runOnly` works per attached run).
pub type HandlerFactory =
    Arc<dyn Fn(Option<String>) -> Arc<dyn rigel_script::CaptureService> + Send + Sync>;

impl Control {
    /// Start the control endpoint. `status` is what `GET /status` returns; `shutdown`
    /// is notified on `POST /shutdown`.
    pub async fn start(
        handlers: HandlerFactory,
        status: Value,
        shutdown: Arc<tokio::sync::Notify>,
    ) -> std::io::Result<Self> {
        use axum::Router;
        use axum::body::to_bytes;
        use axum::extract::Request;
        use axum::http::{StatusCode, header};
        use axum::response::{IntoResponse, Response};

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let token = {
            let mut b = [0u8; 24];
            let _ = aws_lc_rs::rand::fill(&mut b);
            crate::oidc::keys::b64url(&b)
        };
        let want = format!("Bearer {token}");
        let app = Router::new().fallback(move |req: Request| {
            let handlers = handlers.clone();
            let status = status.clone();
            let shutdown = shutdown.clone();
            let want = want.clone();
            async move {
                let reply = |code: StatusCode, v: Value| -> Response {
                    (
                        code,
                        [(header::CONTENT_TYPE, "application/json")],
                        v.to_string(),
                    )
                        .into_response()
                };
                let authorized = req
                    .headers()
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    == Some(want.as_str());
                if !authorized {
                    return reply(StatusCode::UNAUTHORIZED, json!({"error": "bad token"}));
                }
                let (parts, body) = req.into_parts();
                match (parts.method.as_str(), parts.uri.path()) {
                    ("GET", "/status") => reply(StatusCode::OK, status),
                    ("POST", "/shutdown") => {
                        shutdown.notify_one();
                        reply(StatusCode::OK, json!({"ok": true}))
                    }
                    ("POST", "/call") => {
                        let Ok(bytes) = to_bytes(body, 1024 * 1024).await else {
                            return reply(
                                StatusCode::PAYLOAD_TOO_LARGE,
                                json!({"error": "too large"}),
                            );
                        };
                        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                        let arg = v.get("arg").cloned().unwrap_or(Value::Null);
                        let run_id = v.get("run_id").and_then(Value::as_str).map(str::to_owned);
                        let timeout = Duration::from_millis(
                            v.get("timeout_ms")
                                .and_then(Value::as_u64)
                                .unwrap_or(10_000)
                                .min(300_000),
                        );
                        // Handlers block (waits); keep them off the async workers.
                        let res = tokio::task::spawn_blocking(move || {
                            handlers(run_id).call(arg, timeout)
                        })
                        .await;
                        match res {
                            Ok(Ok(v)) => reply(StatusCode::OK, v),
                            Ok(Err(e)) => reply(StatusCode::BAD_REQUEST, json!({"error": e})),
                            Err(e) => reply(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                json!({"error": e.to_string()}),
                            ),
                        }
                    }
                    _ => reply(StatusCode::NOT_FOUND, json!({"error": "not found"})),
                }
            }
        });
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            addr,
            token,
            _handle: crate::ServerHandle::new(addr, task),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_round_trip_and_restrict() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = ServicesConfig::load(dir.path()).unwrap();
        assert!(c.mail.enabled && c.sms.enabled && c.webhooks.enabled);
        assert!(!c.oidc.enabled && !c.mock.enabled);
        c.oidc.enabled = true;
        c.save(dir.path()).unwrap();
        assert_eq!(ServicesConfig::load(dir.path()).unwrap(), c);
        c.restrict(&[Service::Oidc]);
        assert!(!c.mail.enabled && c.oidc.enabled);
        let a = c.planned();
        assert_eq!(a.oidc, Some(loopback(4030)));
        assert!(a.smtp.is_none() && a.http.is_none());
    }

    #[test]
    fn env_block_lists_what_to_set() {
        let mut c = ServicesConfig::default();
        c.oidc.enabled = true;
        let block = c.env_block(&c.planned(), Some(&OidcConfig::dev_default()));
        for want in [
            "SMTP_HOST=127.0.0.1",
            "SMTP_PORT=1025",
            "TWILIO_API_BASE=http://127.0.0.1:8025",
            "WEBHOOK_BASE_URL=http://127.0.0.1:8025/hooks",
            "OIDC_ISSUER=http://127.0.0.1:4030/google",
            "OIDC_CLIENT_ID=rigel-dev-client",
            "OIDC_CLIENT_SECRET=rigel-dev-secret  # dev secret, not a real credential",
        ] {
            assert!(block.contains(want), "{want} missing in\n{block}");
        }
        c.oidc.preset = "github".into();
        c.mail.enabled = false;
        let block = c.env_block(&c.planned(), None);
        assert!(block.contains("GITHUB_OAUTH_BASE_URL=http://127.0.0.1:4030/github"));
        assert!(!block.contains("SMTP_HOST"));
    }

    #[test]
    fn unknown_keys_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(SERVICES_DIR)).unwrap();
        std::fs::write(dir.path().join(SERVICES_FILE), "[mail]\nenabld = true\n").unwrap();
        assert!(ServicesConfig::load(dir.path()).is_err());
    }
}
