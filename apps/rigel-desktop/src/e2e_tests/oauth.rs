//! OAuth 2.0 "Get new token" in the app window: the token is fetched with the
//! active environment's variables, stored in the app's token cache (scoped to
//! the collection) and used by the next Send; a browser grant with no token
//! asks for a sign-in instead of failing obscurely.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_engine::auth::oauth2::oauth2_flow;
use rigel_testkit::fixture::Fixture;

use super::{Collection, Shown, open_app, send, wait_until};
use crate::app::AppView;
use crate::panels::request::PANELS;
use crate::panels::request::auth::{AuthPanel, TokenState};

/// A tiny identity provider + API: `POST /token` (authorization code and
/// refresh grants) and `GET /me` (needs the issued bearer token).
struct Idp {
    base: String,
    token_posts: Arc<Mutex<Vec<String>>>,
}

/// One received request: method, target, `Authorization` value, body.
struct Received {
    method: String,
    target: String,
    auth: String,
    body: String,
}

fn read_request(s: &mut TcpStream) -> Option<Received> {
    let mut r = BufReader::new(s.try_clone().ok()?);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next()?.to_owned(), parts.next()?.to_owned());
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        r.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
        }
    }
    let len = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0usize);
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    let auth = headers
        .iter()
        .find(|(k, _)| k == "authorization")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    Some(Received {
        method,
        target,
        auth,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn respond(s: &mut TcpStream, status: &str, body: &str) {
    let _ = write!(
        s,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

impl Idp {
    fn start() -> Self {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let token_posts: Arc<Mutex<Vec<String>>> = Arc::default();
        let posts = token_posts.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { continue };
                let Some(Received {
                    method,
                    target,
                    auth,
                    body,
                }) = read_request(&mut s)
                else {
                    continue;
                };
                match (method.as_str(), target.as_str()) {
                    ("POST", "/token") => {
                        posts.lock().unwrap().push(body.clone());
                        if body.contains("grant_type=authorization_code")
                            && body.contains("code=the-code")
                            && body.contains("code_verifier=")
                            && body.contains("client_id=web-app")
                        {
                            respond(
                                &mut s,
                                "200 OK",
                                r#"{"access_token":"code-tok","token_type":"Bearer","expires_in":3600,"refresh_token":"rt-9"}"#,
                            );
                        } else {
                            respond(&mut s, "400 Bad Request", r#"{"error":"invalid_grant"}"#);
                        }
                    }
                    ("GET", "/me") if auth == "Bearer code-tok" => {
                        respond(&mut s, "200 OK", r#"{"me":"ada"}"#)
                    }
                    _ => respond(&mut s, "401 Unauthorized", r#"{"error":"no token"}"#),
                }
            }
        });
        Self { base, token_posts }
    }
}

/// A "browser" that approves at once: it sends the code to the app's
/// loopback redirect listener, as the identity provider's redirect would.
fn install_browser(opened: Arc<AtomicUsize>) {
    oauth2_flow::set_browser_opener(Some(Arc::new(move |u: &str| {
        opened.fetch_add(1, Ordering::SeqCst);
        let url = url::Url::parse(u).map_err(|e| e.to_string())?;
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        let redirect = url::Url::parse(&q["redirect_uri"]).map_err(|e| e.to_string())?;
        let state = q["state"].clone();
        std::thread::spawn(move || {
            let addr = format!(
                "{}:{}",
                redirect.host_str().unwrap_or("127.0.0.1"),
                redirect.port().unwrap_or(80)
            );
            if let Ok(mut s) = TcpStream::connect(addr) {
                let _ = write!(
                    s,
                    "GET {}?code=the-code&state={state} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
                    redirect.path()
                );
                let _ = s.read_to_end(&mut Vec::new());
            }
        });
        Ok(())
    })));
}

fn auth_ix() -> usize {
    PANELS.iter().position(|d| d.id == "auth").unwrap()
}

/// Open the request tab, run "Get new token" and wait for its result.
fn get_token(view: &Entity<AppView>, cx: &mut VisualTestContext, path: &str) -> TokenState {
    let p = path.to_owned();
    cx.update(|window, app| view.update(app, |v, cx| v.open_request(&p, window, cx)));
    wait_until(cx, "the request tab", |c| {
        view.read_with(c, |v, _| v.active_live().is_some())
    });
    cx.update(|window, app| view.update(app, |v, cx| v.get_oauth_token(window, cx)));
    let mut out = TokenState::Idle;
    wait_until(cx, "the token", |c| {
        let panel = view.read_with(c, |v, _| {
            v.active_live()
                .and_then(|l| l.panels[auth_ix()].clone())
                .and_then(|p| p.downcast::<AuthPanel>().ok())
        });
        let Some(panel) = panel else { return false };
        out = panel.read_with(c, |p, _| p.token_state().clone());
        matches!(out, TokenState::Done(_) | TokenState::Failed(_))
    });
    out
}

#[gpui::test]
async fn oauth_authorization_code_get_token_then_send_passes(cx: &mut TestAppContext) {
    let idp = Idp::start();
    let opened = Arc::new(AtomicUsize::new(0));
    install_browser(opened.clone());
    let mut c = Collection::new();
    c.env("dev", &[("base", &idp.base), ("client", "web-app")]);
    // Every URL and the client id come from the environment.
    let path = c.request(
        "me",
        "GET",
        "/me",
        "[auth]\ntype = \"oauth2\"\ngrant = \"authorization_code\"\nauth_url = \"{{base}}/authorize\"\ntoken_url = \"{{base}}/token\"\nclient_id = \"{{client}}\"\nscope = \"read\"\n",
        "",
    );
    let (view, vcx) = open_app(cx, &c.dir);
    view.update(vcx, |v, cx| v.set_env(Some(0), cx));

    // Before any token, Send asks for a sign-in (no browser opens).
    let first = send(&view, vcx, &path);
    let err = first.error().to_owned();
    assert_eq!(
        crate::panels::response::error::classify(&err).category,
        crate::panels::response::error::Category::SignIn,
        "{err}"
    );
    assert_eq!(opened.load(Ordering::SeqCst), 0);

    let state = get_token(&view, vcx, &path);
    let TokenState::Done(done) = state else {
        panic!("token fetch failed: {state:?}");
    };
    assert_eq!(done.token, "code-tok");
    assert!(done.refresh);
    assert!(!format!("{done:?}").contains("code-tok"), "masked in Debug");
    assert_eq!(opened.load(Ordering::SeqCst), 1);

    // Send uses the stored token: no second login, no second token request.
    let s = send(&view, vcx, &path);
    let Shown::Response(r) = &s else {
        panic!("expected a response: {}", s.error());
    };
    assert_eq!(r.status, 200);
    assert_eq!(idp.token_posts.lock().unwrap().len(), 1);
    assert_eq!(opened.load(Ordering::SeqCst), 1);

    // The token manager lists it for this collection, masked.
    let tokens = view.read_with(vcx, |v, _| v.tokens_handle());
    let rows = tokens.entries();
    assert!(
        rows.iter()
            .all(|t| !t.masked.contains("code-tok") && !t.scope.is_empty()),
        "{rows:?}"
    );
}

#[gpui::test]
async fn oauth_password_get_token_then_send_passes(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let mut c = Collection::new();
    c.env(
        "dev",
        &[("base", &app.url()), ("user", "ada"), ("pw", "lovelace")],
    );
    let path = c.request(
        "oauth",
        "GET",
        "/auth/oauth2",
        "[auth]\ntype = \"oauth2\"\ngrant = \"password\"\ntoken_url = \"{{base}}/oauth/token\"\nclient_id = \"cid\"\nclient_secret = \"csecret\"\nusername = \"{{user}}\"\npassword = \"{{pw}}\"\n",
        "",
    );
    let (view, vcx) = open_app(cx, &c.dir);
    view.update(vcx, |v, cx| v.set_env(Some(0), cx));
    let state = get_token(&view, vcx, &path);
    assert!(matches!(state, TokenState::Done(_)), "{state:?}");
    let s = send(&view, vcx, &path);
    assert_eq!(s.response().status, 200);
    // Get new token fetched once; Send reused it.
    assert_eq!(app.requests_to("/oauth/token").len(), 1);
}

#[gpui::test]
async fn oauth_get_token_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let mut c = Collection::new();
    c.env("dev", &[("base", &app.url())]);
    let path = c.request(
        "oauth",
        "GET",
        "/auth/oauth2",
        "[auth]\ntype = \"oauth2\"\ngrant = \"client_credentials\"\ntoken_url = \"{{base}}/oauth/token\"\nclient_id = \"cid\"\nclient_secret = \"WRONG\"\n",
        "",
    );
    let (view, vcx) = open_app(cx, &c.dir);
    view.update(vcx, |v, cx| v.set_env(Some(0), cx));
    let state = get_token(&view, vcx, &path);
    let TokenState::Failed(e) = state else {
        panic!("expected a failure: {state:?}");
    };
    // The real error, readable ("token endpoint" is not masked as a secret).
    assert!(e.contains("token endpoint returned HTTP 401"), "{e}");
    assert!(e.contains("invalid_client"), "{e}");
    let tokens = view.read_with(vcx, |v, _| v.tokens_handle());
    assert!(tokens.entries().is_empty());
}
