//! HTTP side of the fake identity provider.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use base64::Engine;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::page;
use super::{Idp, OAuthError, OidcOptions, Preset, SigningKey, Stage, TokenSet};
use crate::smtp::ServerHandle;

/// Largest accepted request body (forms and JSON are small).
const MAX_BODY: usize = 64 * 1024;

/// Bind `opts.addr` and serve the identity provider. Returns the handle (drop to
/// stop) and the provider, for scripts and the UI.
pub async fn serve_oidc(opts: OidcOptions) -> anyhow::Result<(ServerHandle, Arc<Idp>)> {
    let key = match &opts.key_file {
        Some(p) => SigningKey::load_or_create(p)?,
        None => SigningKey::generate()?,
    };
    let listener = TcpListener::bind(opts.addr)
        .await
        .map_err(|e| anyhow::anyhow!("binding OIDC {}: {e}", opts.addr))?;
    let local = listener.local_addr()?;
    let host = if local.ip().is_unspecified() {
        format!("127.0.0.1:{}", local.port())
    } else {
        local.to_string()
    };
    let idp = Arc::new(Idp::new(&format!("http://{host}"), opts.config, key));
    let app = Router::new().fallback(handle).with_state(idp.clone());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((ServerHandle::new(local, task), idp))
}

fn respond(status: u16, content_type: &str, body: impl Into<Body>) -> Response {
    let mut r = Response::new(body.into());
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(content_type) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn json_resp(status: u16, v: &Value) -> Response {
    respond(status, "application/json", v.to_string())
}

fn html(status: u16, body: String, script_hash: Option<&str>) -> Response {
    let mut r = respond(status, "text/html; charset=utf-8", body);
    let script = script_hash.map_or_else(|| "'none'".to_owned(), |h| format!("'sha256-{h}'"));
    let csp = format!(
        "default-src 'none'; style-src 'unsafe-inline'; img-src data:; script-src {script}; \
         frame-ancestors 'none'; base-uri 'none'"
    );
    if let Ok(v) = HeaderValue::from_str(&csp) {
        r.headers_mut().insert(header::CONTENT_SECURITY_POLICY, v);
    }
    r.headers_mut()
        .insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    r
}

fn redirect(to: &str) -> Response {
    let mut r = respond(302, "text/plain", "");
    if let Ok(v) = HeaderValue::from_str(to) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
}

fn oauth_error(e: &OAuthError) -> Response {
    let mut r = json_resp(e.status, &e.json());
    if e.status == 401 {
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"rigel\""),
        );
    }
    r
}

fn parse_form(bytes: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(bytes).into_owned().collect()
}

fn pairs(bytes: &[u8]) -> Vec<(String, String)> {
    url::form_urlencoded::parse(bytes).into_owned().collect()
}

/// Basic credentials (`client_id:client_secret`, each form-urlencoded per RFC 6749 2.3.1).
fn basic(headers: &HeaderMap) -> Option<(String, String)> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let b64 = v
        .strip_prefix("Basic ")
        .or_else(|| v.strip_prefix("basic "))?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    let text = String::from_utf8(raw).ok()?;
    let (id, secret) = text.split_once(':')?;
    let dec = |s: &str| {
        url::form_urlencoded::parse(format!("x={s}").as_bytes())
            .next()
            .map_or_else(|| s.to_owned(), |(_, v)| v.into_owned())
    };
    Some((dec(id), dec(secret)))
}

/// The bearer token (`Bearer x`, GitHub's `token x`, or an `access_token` field).
fn bearer(headers: &HeaderMap, form: &HashMap<String, String>) -> Option<String> {
    if let Some(v) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let (scheme, tok) = v.split_once(' ')?;
        if scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("token") {
            return Some(tok.trim().to_owned());
        }
    }
    form.get("access_token").cloned()
}

fn with_query(uri: &str, fields: &[(&str, String)], fragment: bool) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in fields {
        ser.append_pair(k, v);
    }
    let q = ser.finish();
    if fragment {
        format!("{uri}#{q}")
    } else if uri.contains('?') {
        format!("{uri}&{q}")
    } else {
        format!("{uri}?{q}")
    }
}

async fn handle(State(idp): State<Arc<Idp>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let method = parts.method.clone();
    let path = parts.uri.path().to_owned();
    let query = parts.uri.query().unwrap_or("").to_owned();
    let headers = parts.headers;
    let body = match to_bytes(body, MAX_BODY).await {
        Ok(b) => b,
        Err(_) => return json_resp(413, &json!({"error": "request body too large"})),
    };

    if path.starts_with("/_rigel/") {
        return admin(&idp, &method, &path, &body);
    }
    if path == "/" {
        return html(200, page::index(idp.base()), None);
    }

    for preset in Preset::ALL {
        let ep = preset.endpoints();
        if preset.discovery_path().as_deref() == Some(path.as_str()) {
            return match idp.discovery(preset) {
                Some(d) => json_resp(200, &d),
                None => json_resp(404, &json!({"error": "not_found"})),
            };
        }
        if ep.jwks.as_deref() == Some(path.as_str()) {
            return json_resp(200, &idp.jwks());
        }
        if path == ep.authorize {
            let mut params = pairs(query.as_bytes());
            if method == Method::POST {
                params.extend(pairs(&body));
            }
            return authorize(&idp, preset, &ep.authorize, &params, method == Method::POST);
        }
        if path == ep.token && method == Method::POST {
            return token(&idp, preset, &headers, &body).await;
        }
        let form = parse_form(if method == Method::POST {
            &body
        } else {
            query.as_bytes()
        });
        if path == ep.userinfo || (preset == Preset::Github && path == "/github/api/v3/user") {
            return match bearer(&headers, &form).and_then(|t| idp.userinfo(&t)) {
                Some(v) => json_resp(200, &v),
                None => {
                    let mut r = json_resp(
                        401,
                        &json!({"error": "invalid_token", "message": "Bad credentials"}),
                    );
                    r.headers_mut().insert(
                        header::WWW_AUTHENTICATE,
                        HeaderValue::from_static("Bearer error=\"invalid_token\""),
                    );
                    r
                }
            };
        }
        if preset == Preset::Github
            && (path == "/github/user/emails" || path == "/github/api/v3/user/emails")
        {
            return match bearer(&headers, &form).and_then(|t| idp.github_emails(&t)) {
                Some(v) => json_resp(200, &v),
                None => json_resp(401, &json!({"message": "Bad credentials"})),
            };
        }
        if preset == Preset::Github
            && method == Method::DELETE
            && path.starts_with("/github/applications/")
            && path.ends_with("/token")
        {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            if let Some(t) = v.get("access_token").and_then(Value::as_str) {
                idp.revoke(t);
            }
            return respond(204, "text/plain", "");
        }
        if ep.revoke.as_deref() == Some(path.as_str()) && method == Method::POST {
            if let Some(t) = form.get("token") {
                idp.revoke(t);
            }
            return respond(200, "text/plain", "");
        }
        if ep.introspect.as_deref() == Some(path.as_str()) && method == Method::POST {
            return match form.get("token") {
                Some(t) => json_resp(200, &idp.introspect(t)),
                None => oauth_error(&OAuthError::new(400, "invalid_request", "token is missing")),
            };
        }
        if ep.end_session.as_deref() == Some(path.as_str()) {
            let to = ["post_logout_redirect_uri", "returnTo", "logout_uri"]
                .iter()
                .find_map(|k| form.get(*k));
            return match to {
                Some(uri) if idp.logout_redirect_allowed(uri) => {
                    let fields: Vec<(&str, String)> = form
                        .get("state")
                        .map(|s| vec![("state", s.clone())])
                        .unwrap_or_default();
                    redirect(&if fields.is_empty() {
                        uri.clone()
                    } else {
                        with_query(uri, &fields, false)
                    })
                }
                Some(uri) => html(
                    400,
                    page::error(&format!(
                        "post-logout redirect {uri:?} is not registered (post_logout_redirect_uris)"
                    )),
                    None,
                ),
                None => html(200, page::signed_out(), None),
            };
        }
    }
    json_resp(404, &json!({"error": "not_found", "path": path}))
}

fn authorize(
    idp: &Idp,
    preset: Preset,
    action: &str,
    params: &[(String, String)],
    submitted: bool,
) -> Response {
    let get = |k: &str| {
        params
            .iter()
            .rev()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    };
    let Some(client_id) = get("client_id") else {
        return html(400, page::error("client_id is missing"), None);
    };
    let (client, redirect_uri) = match idp.check_client_redirect(client_id, get("redirect_uri")) {
        Ok(v) => v,
        Err(e) => return html(400, page::error(&e), None),
    };
    // From here on, errors go back to the client.
    let response_type = get("response_type").unwrap_or("code");
    let implicit = response_type != "code";
    let mode = get("response_mode").unwrap_or(if implicit { "fragment" } else { "query" });
    let state = get("state").map(str::to_owned);
    let back = |fields: Vec<(&str, String)>| -> Response {
        let mut fields = fields;
        if let Some(s) = &state {
            fields.push(("state", s.clone()));
        }
        if preset.is_oidc() {
            fields.push(("iss", idp.issuer(preset)));
        }
        match mode {
            "form_post" => {
                let hash = base64::engine::general_purpose::STANDARD.encode(
                    aws_lc_rs::digest::digest(
                        &aws_lc_rs::digest::SHA256,
                        page::FORM_POST_SCRIPT.as_bytes(),
                    )
                    .as_ref(),
                );
                html(200, page::form_post(&redirect_uri, &fields), Some(&hash))
            }
            "fragment" => redirect(&with_query(&redirect_uri, &fields, true)),
            _ => redirect(&with_query(&redirect_uri, &fields, false)),
        }
    };
    let err = |code: &str, desc: &str| {
        back(vec![
            ("error", code.to_owned()),
            ("error_description", desc.to_owned()),
        ])
    };
    let implicit_types = ["token", "id_token", "id_token token", "token id_token"];
    if implicit {
        if !implicit_types.contains(&response_type) {
            return err(
                "unsupported_response_type",
                "only response_type=code is supported",
            );
        }
        if !idp.cfg.settings.allow_implicit {
            return err(
                "unsupported_response_type",
                "the implicit flow is off; use code + PKCE (allow_implicit in services/oidc.toml)",
            );
        }
    }
    if !matches!(mode, "query" | "fragment" | "form_post") {
        return err("invalid_request", "unsupported response_mode");
    }
    let challenge = match (get("code_challenge"), get("code_challenge_method")) {
        (Some(c), m) => {
            let m = m.unwrap_or("plain");
            if m != "S256" && m != "plain" {
                return err(
                    "invalid_request",
                    "code_challenge_method must be S256 or plain",
                );
            }
            Some((c.to_owned(), m.to_owned()))
        }
        (None, _) => None,
    };
    if client.public && challenge.is_none() && !implicit {
        return err(
            "invalid_request",
            "PKCE (code_challenge) is required for public clients",
        );
    }
    if !idp.take(Stage::Authorize, &client.id).is_empty() {
        return err("access_denied", "the user denied consent (fault injected)");
    }
    let default_scope = if preset.is_oidc() { "openid" } else { "" };
    let scope = get("scope").unwrap_or(default_scope).to_owned();

    if !submitted || (get("rigel_user").is_none() && get("rigel_action").is_none()) {
        return html(
            200,
            page::login(preset, action, &client.id, params, &idp.cfg.users),
            None,
        );
    }
    if get("rigel_action") == Some("deny") {
        return err("access_denied", "the user denied consent");
    }
    let Some(user) = get("rigel_user").and_then(|u| idp.cfg.user(u)).cloned() else {
        return html(400, page::error("unknown test user"), None);
    };
    let nonce = get("nonce").map(str::to_owned);
    if implicit {
        let grant = super::Grant {
            preset,
            client: client.id.clone(),
            user: Some(user.id.clone()),
            scope: scope.clone(),
            nonce,
            exp: 0,
            missing_email: false,
        };
        return match idp.issue(grant, get("audience"), None) {
            Ok(t) => {
                let mut f = vec![];
                if response_type.contains("token") && response_type != "id_token" {
                    f.push(("access_token", t.access_token));
                    f.push(("token_type", t.token_type));
                    f.push(("expires_in", t.expires_in.to_string()));
                }
                if response_type.contains("id_token")
                    && let Some(id) = t.id_token
                {
                    f.push(("id_token", id));
                }
                back(f)
            }
            Err(e) => err(e.error, &e.description),
        };
    }
    let code = idp.new_code(
        preset,
        &client.id,
        &user.id,
        &scope,
        nonce,
        &redirect_uri,
        challenge,
    );
    back(vec![("code", code)])
}

fn token_json(preset: Preset, t: &TokenSet) -> Value {
    if preset == Preset::Github {
        json!({ "access_token": t.access_token, "token_type": t.token_type, "scope": t.scope.replace(' ', ",") })
    } else {
        serde_json::to_value(t).unwrap_or(Value::Null)
    }
}

async fn token(idp: &Idp, preset: Preset, headers: &HeaderMap, body: &[u8]) -> Response {
    let mut form = parse_form(body);
    // Some clients send JSON (GitHub accepts it, Auth0 too).
    if form.is_empty()
        && let Ok(Value::Object(o)) = serde_json::from_slice::<Value>(body)
    {
        for (k, v) in o {
            if let Some(s) = v.as_str() {
                form.insert(k, s.to_owned());
            }
        }
    }
    let basic = basic(headers);
    let client = basic
        .as_ref()
        .map(|(i, _)| i.clone())
        .or_else(|| form.get("client_id").cloned());
    if let Some(d) = idp.slow_delay(client.as_deref()) {
        tokio::time::sleep(d).await;
    }
    let result = idp.token(preset, &form, basic);
    if preset == Preset::Github {
        // GitHub answers 200 with an error body, as JSON only when asked.
        let wants_json = headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|a| a.contains("json"));
        let v = match &result {
            Ok(t) => token_json(preset, t),
            Err(e) => json!({ "error": github_error(e), "error_description": e.description }),
        };
        return if wants_json {
            json_resp(200, &v)
        } else {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            if let Value::Object(o) = &v {
                for (k, x) in o {
                    ser.append_pair(k, x.as_str().unwrap_or_default());
                }
            }
            respond(200, "application/x-www-form-urlencoded", ser.finish())
        };
    }
    match result {
        Ok(t) => json_resp(200, &token_json(preset, &t)),
        Err(e) => oauth_error(&e),
    }
}

fn github_error(e: &OAuthError) -> &'static str {
    match e.error {
        "invalid_grant" => "bad_verification_code",
        "invalid_client" => "incorrect_client_credentials",
        other => other,
    }
}

/// `/_rigel/*`: the script/automation API (loopback only by default, like the rest).
fn admin(idp: &Idp, method: &Method, path: &str, body: &[u8]) -> Response {
    let arg: Value = serde_json::from_slice(body).unwrap_or(json!({}));
    let call = |op: &str, mut a: Value| {
        if let Value::Object(o) = &mut a {
            o.insert("op".into(), json!(op));
        }
        match idp.call(&a) {
            Ok(v) => json_resp(200, &v),
            Err(e) => json_resp(400, &json!({"error": e})),
        }
    };
    match (method, path) {
        (&Method::GET, "/_rigel/health") => {
            json_resp(200, &json!({"ok": true, "logins": idp.logins()}))
        }
        (&Method::GET, "/_rigel/users") => call("users", json!({})),
        (&Method::GET, "/_rigel/faults") => call("faults", json!({})),
        (&Method::POST, "/_rigel/login") => call("login", arg),
        (&Method::POST, "/_rigel/faults") => call("fault", json!({ "spec": arg })),
        (&Method::DELETE, "/_rigel/faults") => call("clearFaults", json!({})),
        _ => json_resp(404, &json!({"error": "not_found"})),
    }
}
