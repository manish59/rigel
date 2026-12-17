//! Interactive OAuth 2.0 grants: authorization code + PKCE (RFC 7636),
//! implicit, and device code (RFC 8628). Redirects are received on a
//! loopback listener (RFC 8252).

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use rigel_model::{OAuth2Auth, OAuth2Grant};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use url::Url;

use super::{TokenSet, error_field, parse_token_response, post_form, token_set_from_json};
use crate::auth::{AuthContext, AuthError};

/// How long to wait for the person to finish a browser login.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
/// Upper bound for one HTTP request received on the loopback listener.
const MAX_REQUEST: usize = 64 * 1024;

/// Function that opens a URL in the user's browser.
pub type BrowserOpener = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

fn opener_slot() -> &'static Mutex<Option<BrowserOpener>> {
    static SLOT: OnceLock<Mutex<Option<BrowserOpener>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Replace how URLs are opened (tests use a fake browser); `None` restores the system browser.
pub fn set_browser_opener(opener: Option<BrowserOpener>) {
    *opener_slot().lock().unwrap_or_else(|e| e.into_inner()) = opener;
}

fn open_browser(url: &str) -> Result<(), String> {
    let lower = url.trim_start().to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("refusing to open a URL that is not http or https".into());
    }
    let custom = opener_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match custom {
        Some(f) => f(url),
        None => open::that_detached(url).map_err(|e| e.to_string()),
    }
}

#[derive(Clone, Copy)]
struct Timings {
    min_interval: Duration,
    slow_down_step: Duration,
}

fn timings_slot() -> &'static Mutex<Timings> {
    static SLOT: OnceLock<Mutex<Timings>> = OnceLock::new();
    SLOT.get_or_init(|| {
        Mutex::new(Timings {
            min_interval: Duration::from_secs(1),
            slow_down_step: Duration::from_secs(5),
        })
    })
}

/// Tune device-flow polling: the floor for the poll interval and the increase on `slow_down` (defaults 1s / 5s).
pub fn set_device_poll_timings(min_interval: Duration, slow_down_step: Duration) {
    *timings_slot().lock().unwrap_or_else(|e| e.into_inner()) = Timings {
        min_interval,
        slow_down_step,
    };
}

fn timings() -> Timings {
    *timings_slot().lock().unwrap_or_else(|e| e.into_inner())
}

/// Drop control characters (terminal escape injection) from untrusted text.
pub(super) fn sanitize(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// Parse a server-provided number of seconds, clamped to `[0, max]`; non-finite values are ignored.
fn clamped_secs(v: Option<f64>, max: u64) -> Option<Duration> {
    let v = v.filter(|x| x.is_finite())?;
    Some(Duration::from_secs_f64(v.clamp(0.0, max as f64)))
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn random_bytes() -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    out[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    out
}

/// A fresh PKCE `code_verifier`: 32 random bytes, base64url (43 chars).
pub fn new_pkce_verifier() -> String {
    b64url(&random_bytes())
}

/// The S256 `code_challenge` for a verifier: `base64url(sha256(verifier))`.
pub fn pkce_challenge(verifier: &str) -> String {
    b64url(&Sha256::digest(verifier.as_bytes()))
}

/// Run the configured interactive grant and return the resulting tokens.
pub(super) async fn run(cfg: &OAuth2Auth, ctx: &AuthContext<'_>) -> Result<TokenSet, AuthError> {
    match cfg.grant {
        OAuth2Grant::AuthorizationCode => authorization_code(cfg, ctx).await,
        OAuth2Grant::Implicit => implicit(cfg).await,
        OAuth2Grant::DeviceCode => device_code(cfg, ctx).await,
        OAuth2Grant::ClientCredentials | OAuth2Grant::Password | OAuth2Grant::JwtBearer => {
            Err(AuthError::Config("oauth2: not an interactive grant".into()))
        }
    }
}

// ---------------------------------------------------------------------
// Loopback listener
// ---------------------------------------------------------------------

struct Loopback {
    listener: TcpListener,
    redirect_uri: String,
    path: String,
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

async fn bind_loopback(cfg: &OAuth2Auth) -> Result<Loopback, AuthError> {
    let io_err =
        |e: std::io::Error| AuthError::Config(format!("oauth2: cannot listen on loopback: {e}"));
    match cfg.redirect_uri.as_deref().filter(|u| !u.trim().is_empty()) {
        None => {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(io_err)?;
            let port = listener.local_addr().map_err(io_err)?.port();
            Ok(Loopback {
                listener,
                redirect_uri: format!("http://127.0.0.1:{port}/callback"),
                path: "/callback".into(),
            })
        }
        Some(uri) => {
            let url = Url::parse(uri)
                .map_err(|e| AuthError::Config(format!("oauth2: bad redirect_uri: {e}")))?;
            let host = url.host_str().unwrap_or("");
            if url.scheme() != "http" || !is_loopback_host(host) {
                return Err(AuthError::Config(format!(
                    "oauth2: redirect_uri must be an http loopback address (127.0.0.1 or localhost) to receive the login, got {uri}"
                )));
            }
            let port = url.port().unwrap_or(80);
            let addr = if host == "[::1]" { "::1" } else { "127.0.0.1" };
            let listener = TcpListener::bind((addr, port)).await.map_err(io_err)?;
            Ok(Loopback {
                listener,
                redirect_uri: uri.to_owned(),
                path: url.path().to_owned(),
            })
        }
    }
}

/// What the browser delivered to the loopback listener.
enum Callback {
    /// Query parameters of a GET on the redirect path.
    Query(Vec<(String, String)>),
    /// Form body POSTed by the implicit-flow page (the URL fragment).
    Fragment(Vec<(String, String)>),
}

const FRAGMENT_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Rigel</title>\
<p id=m>Completing sign-in...</p>\
<script>fetch(location.pathname,{method:'POST',headers:{'Content-Type':'application/x-www-form-urlencoded'},\
body:location.hash.slice(1)}).then(function(){document.getElementById('m').textContent=\
'Signed in. You can close this tab and return to Rigel.'})</script>";

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Rigel</title>\
<p>Signed in. You can close this tab and return to Rigel.</p>";

async fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let msg = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(msg.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Read one HTTP request: (method, target, body).
async fn read_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_REQUEST {
            return None;
        }
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_owned();
    let target = first.next()?.to_owned();
    let len = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if len > MAX_REQUEST {
        return None;
    }
    let mut body = buf[head_end..].to_vec();
    while body.len() < len {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    Some((method, target, body))
}

async fn handle_conn(
    mut stream: TcpStream,
    path: String,
    implicit: bool,
    state: Arc<str>,
    tx: mpsc::Sender<Callback>,
) {
    let read = tokio::time::timeout(Duration::from_secs(10), read_request(&mut stream)).await;
    let Ok(Some((method, target, body))) = read else {
        return;
    };
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        respond(&mut stream, "400 Bad Request", "bad request").await;
        return;
    };
    if url.path() != path {
        respond(&mut stream, "404 Not Found", "not found").await;
        return;
    }
    let parse = |b: &[u8]| {
        url::form_urlencoded::parse(b)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect::<Vec<_>>()
    };
    if implicit {
        if method == "POST" {
            let params = parse(&body);
            if get(&params, "state") != Some(&*state) {
                // Not our login (stray or hostile page): ignore and keep listening.
                respond(&mut stream, "400 Bad Request", "state mismatch").await;
                return;
            }
            respond(&mut stream, "200 OK", DONE_PAGE).await;
            let _ = tx.send(Callback::Fragment(params)).await;
        } else {
            respond(&mut stream, "200 OK", FRAGMENT_PAGE).await;
        }
        return;
    }
    let params = parse(url.query().unwrap_or("").as_bytes());
    if !params.iter().any(|(k, _)| k == "code" || k == "error") {
        respond(&mut stream, "400 Bad Request", "missing code").await;
        return;
    }
    if get(&params, "state") != Some(&*state) {
        respond(&mut stream, "400 Bad Request", "state mismatch").await;
        return;
    }
    respond(&mut stream, "200 OK", DONE_PAGE).await;
    let _ = tx.send(Callback::Query(params)).await;
}

/// Accept connections until a callback arrives or the timeout elapses.
async fn wait_callback(
    lb: Loopback,
    implicit: bool,
    state: Arc<str>,
) -> Result<Callback, AuthError> {
    let (tx, mut rx) = mpsc::channel(4);
    let Loopback { listener, path, .. } = lb;
    let accept = async move {
        loop {
            if let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(handle_conn(
                    stream,
                    path.clone(),
                    implicit,
                    state.clone(),
                    tx.clone(),
                ));
            }
        }
    };
    let wait = async { rx.recv().await };
    tokio::select! {
        cb = wait => cb.ok_or_else(|| AuthError::Token("login listener closed".into())),
        _ = accept => unreachable!("accept loop never ends"),
        _ = tokio::time::sleep(LOGIN_TIMEOUT) => Err(AuthError::Token(
            "timed out after 5 minutes waiting for the browser login".into(),
        )),
    }
}

fn get<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn oauth_error(params: &[(String, String)]) -> Option<AuthError> {
    let err = get(params, "error")?;
    let mut msg = format!("authorization failed: {}", sanitize(err));
    if let Some(d) = get(params, "error_description") {
        msg.push_str(&format!(" ({})", sanitize(d)));
    }
    Some(AuthError::Token(msg))
}

fn build_auth_url(
    cfg: &OAuth2Auth,
    response_type: &str,
    redirect_uri: &str,
    state: &str,
    challenge: Option<&str>,
) -> Result<String, AuthError> {
    let base = cfg
        .auth_url
        .as_deref()
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| AuthError::Config("oauth2: auth_url is required for this grant".into()))?;
    let mut url =
        Url::parse(base).map_err(|e| AuthError::Config(format!("oauth2: bad auth_url: {e}")))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", response_type);
        q.append_pair("client_id", &cfg.client_id);
        q.append_pair("redirect_uri", redirect_uri);
        if let Some(s) = cfg.scope.as_deref().filter(|s| !s.is_empty()) {
            q.append_pair("scope", s);
        }
        q.append_pair("state", state);
        if let Some(c) = challenge {
            q.append_pair("code_challenge", c);
            q.append_pair("code_challenge_method", "S256");
        }
        if let Some(a) = cfg.audience.as_deref().filter(|s| !s.is_empty()) {
            q.append_pair("audience", a);
        }
        for kv in &cfg.extra_params {
            q.append_pair(&kv.key, &kv.value);
        }
    }
    Ok(url.into())
}

fn launch(url: &str) {
    if let Err(e) = open_browser(url) {
        eprintln!("rigel: could not open a browser ({e}).");
    }
    eprintln!(
        "rigel: complete the login in your browser. If it did not open, visit:\n  {}",
        sanitize(url)
    );
}

// ---------------------------------------------------------------------
// Authorization code + PKCE
// ---------------------------------------------------------------------

async fn authorization_code(
    cfg: &OAuth2Auth,
    ctx: &AuthContext<'_>,
) -> Result<TokenSet, AuthError> {
    let lb = bind_loopback(cfg).await?;
    let redirect_uri = lb.redirect_uri.clone();
    let state = b64url(&random_bytes()[..16]);
    let verifier = (!cfg.disable_pkce).then(new_pkce_verifier);
    let challenge = verifier.as_deref().map(pkce_challenge);
    let url = build_auth_url(cfg, "code", &redirect_uri, &state, challenge.as_deref())?;

    // Listener is already bound, so the redirect cannot arrive too early.
    let cb = {
        let fut = wait_callback(lb, false, Arc::from(state.as_str()));
        tokio::pin!(fut);
        launch(&url);
        fut.await?
    };
    let Callback::Query(params) = cb else {
        return Err(AuthError::Token("unexpected callback".into()));
    };
    if let Some(e) = oauth_error(&params) {
        return Err(e);
    }
    if get(&params, "state") != Some(state.as_str()) {
        return Err(AuthError::Token(
            "authorization response state does not match (possible CSRF); login rejected".into(),
        ));
    }
    let code = get(&params, "code")
        .filter(|c| !c.is_empty())
        .ok_or_else(|| AuthError::Token("authorization response has no code".into()))?;
    let mut pairs = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri.as_str()),
    ];
    if let Some(v) = verifier.as_deref() {
        pairs.push(("code_verifier", v));
    }
    let resp = post_form(cfg, &cfg.token_url, &pairs, ctx).await?;
    parse_token_response(&resp)
}

// ---------------------------------------------------------------------
// Implicit
// ---------------------------------------------------------------------

async fn implicit(cfg: &OAuth2Auth) -> Result<TokenSet, AuthError> {
    let lb = bind_loopback(cfg).await?;
    let redirect_uri = lb.redirect_uri.clone();
    let state = b64url(&random_bytes()[..16]);
    let url = build_auth_url(cfg, "token", &redirect_uri, &state, None)?;
    let cb = {
        let fut = wait_callback(lb, true, Arc::from(state.as_str()));
        tokio::pin!(fut);
        launch(&url);
        fut.await?
    };
    let Callback::Fragment(params) = cb else {
        return Err(AuthError::Token("unexpected callback".into()));
    };
    if let Some(e) = oauth_error(&params) {
        return Err(e);
    }
    if get(&params, "state") != Some(state.as_str()) {
        return Err(AuthError::Token(
            "authorization response state does not match (possible CSRF); login rejected".into(),
        ));
    }
    let obj: serde_json::Map<String, serde_json::Value> = params
        .into_iter()
        .map(|(k, v)| (k, serde_json::Value::String(v)))
        .collect();
    token_set_from_json(&serde_json::Value::Object(obj), b"<redirect fragment>")
}

// ---------------------------------------------------------------------
// Device code (RFC 8628)
// ---------------------------------------------------------------------

async fn device_code(cfg: &OAuth2Auth, ctx: &AuthContext<'_>) -> Result<TokenSet, AuthError> {
    let dev_url = cfg
        .device_auth_url
        .as_deref()
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| AuthError::Config("oauth2: device_auth_url is required".into()))?;
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    if let Some(s) = cfg.scope.as_deref().filter(|s| !s.is_empty()) {
        pairs.push(("scope", s));
    }
    if let Some(a) = cfg.audience.as_deref().filter(|s| !s.is_empty()) {
        pairs.push(("audience", a));
    }
    let resp = post_form(cfg, dev_url, &pairs, ctx).await?;
    let json: Option<serde_json::Value> = serde_json::from_slice(&resp.body).ok();
    if !(200..300).contains(&resp.status) {
        let mut msg = format!(
            "device authorization endpoint returned HTTP {}",
            resp.status
        );
        if let Some(e) = error_field(json.as_ref(), "error") {
            msg.push_str(&format!(": {e}"));
        }
        return Err(AuthError::Token(msg));
    }
    let json =
        json.ok_or_else(|| AuthError::Token("device authorization response is not JSON".into()))?;
    let field = |n: &str| {
        json.get(n)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    };
    let (Some(device_code), Some(user_code)) = (field("device_code"), field("user_code")) else {
        return Err(AuthError::Token(
            "device authorization response lacks device_code or user_code".into(),
        ));
    };
    let verification = field("verification_uri").or_else(|| field("verification_url"));
    let complete = field("verification_uri_complete");
    eprintln!(
        "rigel: to sign in, visit {} and enter the code {}",
        sanitize(
            verification
                .or(complete)
                .unwrap_or("(no verification_uri given)")
        ),
        sanitize(user_code)
    );
    if let Some(c) = complete
        && let Err(e) = open_browser(c)
    {
        eprintln!("rigel: not opening the browser automatically ({e}).");
    }

    let t = timings();
    let num = |n: &str| json.get(n).and_then(|v| v.as_f64());
    let mut interval = clamped_secs(num("interval"), 60)
        .unwrap_or(Duration::from_secs(5))
        .max(t.min_interval);
    let deadline = tokio::time::Instant::now()
        + clamped_secs(num("expires_in"), 1800).unwrap_or(Duration::from_secs(300));
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        tokio::time::sleep(interval.min(left)).await;
        if tokio::time::Instant::now() >= deadline {
            return Err(AuthError::Token("device code expired before login".into()));
        }
        let resp = post_form(
            cfg,
            &cfg.token_url,
            &[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", device_code),
            ],
            ctx,
        )
        .await?;
        if (200..300).contains(&resp.status) {
            return parse_token_response(&resp);
        }
        let body: Option<serde_json::Value> = serde_json::from_slice(&resp.body).ok();
        match error_field(body.as_ref(), "error").as_deref() {
            Some("authorization_pending") => {}
            Some("slow_down") => {
                interval = (interval + t.slow_down_step).min(Duration::from_secs(60))
            }
            Some("expired_token") => {
                return Err(AuthError::Token("device code expired before login".into()));
            }
            Some("access_denied") => {
                return Err(AuthError::Token("login was denied by the user".into()));
            }
            _ => return parse_token_response(&resp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc7636_appendix_b() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn clamps_hostile_numbers() {
        assert_eq!(clamped_secs(Some(1e20), 60), Some(Duration::from_secs(60)));
        assert_eq!(clamped_secs(Some(-5.0), 60), Some(Duration::ZERO));
        assert_eq!(clamped_secs(Some(f64::NAN), 60), None);
        assert_eq!(clamped_secs(Some(f64::INFINITY), 60), None);
    }

    #[test]
    fn only_http_urls_are_opened() {
        for u in [
            "file:///etc/passwd",
            "vscode://x",
            "ms-msdt:/id",
            "javascript:1",
        ] {
            assert!(open_browser(u).is_err(), "{u}");
        }
    }

    #[test]
    fn sanitize_strips_escapes() {
        assert_eq!(sanitize("a\x1b[31mb\r\nc"), "a[31mbc");
    }

    #[test]
    fn verifier_is_43_url_safe_chars() {
        let v = new_pkce_verifier();
        assert_eq!(v.len(), 43);
        assert!(
            v.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
        assert_ne!(v, new_pkce_verifier());
    }
}
