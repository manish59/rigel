//! GitHub sign-in: OAuth device flow and a pluggable token store (contract C5).
//!
//! The flow: [`request_device_code`] returns a user code and verification URL to
//! show; then call [`poll_once`] every `interval` seconds (or let [`wait_for_token`]
//! drive it with a caller-supplied sleep). The token is kept by a [`TokenStore`];
//! [`resolve_token_with_store`] prefers it and falls back to
//! [`github::resolve_token`] (env, then `gh auth token`).

use std::sync::Mutex;

use serde::Deserialize;
use url::Url;

use crate::github::{self, Token};
use crate::{Result, VcsError};

/// Default web base URL for the device flow.
pub const DEFAULT_WEB_URL: &str = "https://github.com";
/// Placeholder OAuth app client id; override with `RIGEL_GITHUB_CLIENT_ID`.
pub const DEFAULT_CLIENT_ID: &str = "Iv1.rigel-placeholder-client-id";
/// Scopes requested at sign-in (private repos, org listing).
pub const SCOPES: &str = "repo read:org";

/// The OAuth client id: `RIGEL_GITHUB_CLIENT_ID`, else the documented placeholder.
pub fn client_id() -> String {
    std::env::var("RIGEL_GITHUB_CLIENT_ID")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_owned())
}

/// Where a signed-in token is kept (keychain-backed in the app, memory in tests).
pub trait TokenStore: Send + Sync {
    /// The stored token, if any.
    fn load(&self) -> Result<Option<Token>>;
    /// Store (replace) the token.
    fn save(&self, token: &Token) -> Result<()>;
    /// Remove the stored token (sign out).
    fn clear(&self) -> Result<()>;
}

/// In-memory [`TokenStore`] for tests and as a no-keychain fallback.
#[derive(Default)]
pub struct MemoryTokenStore(Mutex<Option<String>>);

impl MemoryTokenStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }
}

impl TokenStore for MemoryTokenStore {
    fn load(&self) -> Result<Option<Token>> {
        Ok(self.0.lock().ok().and_then(|g| g.clone()).map(Token::new))
    }
    fn save(&self, token: &Token) -> Result<()> {
        if let Ok(mut g) = self.0.lock() {
            *g = Some(token.expose().to_owned());
        }
        Ok(())
    }
    fn clear(&self) -> Result<()> {
        if let Ok(mut g) = self.0.lock() {
            *g = None;
        }
        Ok(())
    }
}

/// The stored token if present, else env / `gh auth token`.
pub fn resolve_token_with_store(store: &dyn TokenStore) -> Option<Token> {
    store.load().ok().flatten().or_else(github::resolve_token)
}

/// Response of the device-code request: show `user_code` and `verification_uri`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct DeviceCode {
    /// Opaque code used for polling.
    pub device_code: String,
    /// Code the user types on GitHub.
    pub user_code: String,
    /// Where the user enters it.
    pub verification_uri: String,
    /// Seconds until the codes expire.
    pub expires_in: u64,
    /// Minimum seconds between polls.
    #[serde(default = "default_interval")]
    pub interval: u64,
}

fn default_interval() -> u64 {
    5
}

/// Result of one poll.
#[derive(Debug)]
pub enum PollOutcome {
    /// The user has not approved yet; poll again after the current interval.
    Pending,
    /// GitHub asked us to slow down; the new interval (seconds) is given.
    SlowDown(u64),
    /// Signed in.
    Token(Token),
    /// The device code expired.
    Expired,
    /// The user denied access.
    Denied,
}

fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent("rigel")
        .build()
        .map_err(|e| VcsError::GitHub(e.without_url().to_string()))
}

fn endpoint(web_url: &str, path: &str) -> Result<Url> {
    Url::parse(&format!("{}{path}", web_url.trim_end_matches('/')))
        .map_err(|e| VcsError::GitHub(format!("bad base URL: {e}")))
}

async fn post_form(url: Url, fields: &[(&str, &str)]) -> Result<serde_json::Value> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish();
    let resp = client()?
        .post(url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|e| VcsError::GitHub(e.without_url().to_string()))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| VcsError::GitHub(e.without_url().to_string()))?;
    if !status.is_success() {
        let snippet: String = text.chars().take(200).collect();
        return Err(VcsError::GitHub(format!("HTTP {status}: {snippet}")));
    }
    serde_json::from_str(&text).map_err(|e| VcsError::GitHub(format!("unexpected response: {e}")))
}

/// Start the device flow. `web_url` is `https://github.com` or a GHE host.
pub async fn request_device_code(web_url: &str, client_id: &str) -> Result<DeviceCode> {
    let v = post_form(
        endpoint(web_url, "/login/device/code")?,
        &[("client_id", client_id), ("scope", SCOPES)],
    )
    .await?;
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        return Err(VcsError::GitHub(format!("device flow: {err}")));
    }
    serde_json::from_value(v).map_err(|e| VcsError::GitHub(format!("unexpected response: {e}")))
}

/// Poll once for the access token.
pub async fn poll_once(
    web_url: &str,
    client_id: &str,
    device: &DeviceCode,
    interval: u64,
) -> Result<PollOutcome> {
    let v = post_form(
        endpoint(web_url, "/login/oauth/access_token")?,
        &[
            ("client_id", client_id),
            ("device_code", &device.device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ],
    )
    .await?;
    if let Some(t) = v.get("access_token").and_then(|t| t.as_str()) {
        return Ok(PollOutcome::Token(Token::new(t)));
    }
    match v.get("error").and_then(|e| e.as_str()) {
        Some("authorization_pending") => Ok(PollOutcome::Pending),
        Some("slow_down") => Ok(PollOutcome::SlowDown(
            v.get("interval")
                .and_then(|i| i.as_u64())
                .unwrap_or(interval + 5),
        )),
        Some("expired_token") => Ok(PollOutcome::Expired),
        Some("access_denied") => Ok(PollOutcome::Denied),
        Some(other) => Err(VcsError::GitHub(format!("device flow: {other}"))),
        None => Err(VcsError::GitHub("device flow: empty response".into())),
    }
}

/// Poll until signed in, saving the token to `store`. `sleep(seconds)` is supplied by the
/// caller (so this crate needs no timer); elapsed time is tracked from those sleeps.
pub async fn wait_for_token<S, F>(
    web_url: &str,
    client_id: &str,
    device: &DeviceCode,
    store: &dyn TokenStore,
    mut sleep: S,
) -> Result<Token>
where
    S: FnMut(u64) -> F,
    F: std::future::Future<Output = ()>,
{
    let mut interval = device.interval.max(1);
    let mut elapsed = 0u64;
    loop {
        sleep(interval).await;
        elapsed += interval;
        if elapsed > device.expires_in {
            return Err(VcsError::GitHub("sign-in code expired".into()));
        }
        match poll_once(web_url, client_id, device, interval).await? {
            PollOutcome::Pending => {}
            PollOutcome::SlowDown(n) => interval = n.max(interval),
            PollOutcome::Token(t) => {
                store.save(&t)?;
                return Ok(t);
            }
            PollOutcome::Expired => return Err(VcsError::GitHub("sign-in code expired".into())),
            PollOutcome::Denied => return Err(VcsError::GitHub("sign-in was denied".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn dev() -> DeviceCode {
        DeviceCode {
            device_code: "DC".into(),
            user_code: "ABCD-1234".into(),
            verification_uri: "https://github.com/login/device".into(),
            expires_in: 900,
            interval: 5,
        }
    }

    async fn token_mock(s: &MockServer, body: serde_json::Value) {
        Mock::given(method("POST"))
            .and(path("/login/oauth/access_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(s)
            .await;
    }

    #[tokio::test]
    async fn requests_device_code() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/login/device/code"))
            .and(body_string_contains("client_id=cid"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "device_code":"DC","user_code":"ABCD-1234",
                "verification_uri":"https://github.com/login/device",
                "expires_in":900,"interval":5})))
            .mount(&s)
            .await;
        let d = request_device_code(&s.uri(), "cid").await.unwrap();
        assert_eq!(d, dev());
    }

    #[tokio::test]
    async fn poll_outcomes() {
        for (body, check) in [
            (
                serde_json::json!({"error":"authorization_pending"}),
                "pending",
            ),
            (
                serde_json::json!({"error":"slow_down","interval":10}),
                "slow",
            ),
            (serde_json::json!({"error":"expired_token"}), "expired"),
            (serde_json::json!({"error":"access_denied"}), "denied"),
            (serde_json::json!({"access_token":"gho_x"}), "token"),
        ] {
            let s = MockServer::start().await;
            token_mock(&s, body).await;
            let o = poll_once(&s.uri(), "cid", &dev(), 5).await.unwrap();
            match (check, o) {
                ("pending", PollOutcome::Pending) => {}
                ("slow", PollOutcome::SlowDown(10)) => {}
                ("expired", PollOutcome::Expired) => {}
                ("denied", PollOutcome::Denied) => {}
                ("token", PollOutcome::Token(t)) => assert_eq!(t.expose(), "gho_x"),
                (c, o) => panic!("{c}: got {o:?}"),
            }
        }
    }

    #[tokio::test]
    async fn wait_backs_off_then_saves() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/login/oauth/access_token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"error":"authorization_pending"})),
            )
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/login/oauth/access_token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"error":"slow_down","interval":10})),
            )
            .up_to_n_times(1)
            .with_priority(2)
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/login/oauth/access_token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"access_token":"gho_ok"})),
            )
            .with_priority(3)
            .mount(&s)
            .await;
        let store = MemoryTokenStore::new();
        let sleeps = std::sync::Arc::new(Mutex::new(Vec::new()));
        let sl = sleeps.clone();
        let t = wait_for_token(&s.uri(), "cid", &dev(), &store, move |n| {
            sl.lock().unwrap().push(n);
            std::future::ready(())
        })
        .await
        .unwrap();
        assert_eq!(t.expose(), "gho_ok");
        assert_eq!(*sleeps.lock().unwrap(), vec![5, 5, 10]);
        assert_eq!(store.load().unwrap().unwrap().expose(), "gho_ok");
    }

    #[tokio::test]
    async fn wait_fails_on_expiry_and_denial() {
        let s = MockServer::start().await;
        token_mock(&s, serde_json::json!({"error":"authorization_pending"})).await;
        let store = MemoryTokenStore::new();
        let mut d = dev();
        d.expires_in = 12;
        let e = wait_for_token(&s.uri(), "c", &d, &store, |_| std::future::ready(()))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("expired"));
        assert!(store.load().unwrap().is_none());

        let s2 = MockServer::start().await;
        token_mock(&s2, serde_json::json!({"error":"access_denied"})).await;
        let e = wait_for_token(&s2.uri(), "c", &dev(), &store, |_| std::future::ready(()))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("denied"));
    }

    #[test]
    fn store_roundtrip_and_resolve_prefers_store() {
        let store = MemoryTokenStore::new();
        assert!(store.load().unwrap().is_none());
        store.save(&Token::new("abc")).unwrap();
        assert_eq!(resolve_token_with_store(&store).unwrap().expose(), "abc");
        store.clear().unwrap();
        assert!(store.load().unwrap().is_none());
    }

    #[test]
    fn client_id_has_default() {
        assert!(!client_id().is_empty());
    }
}
