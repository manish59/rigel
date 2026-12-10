//! QA cases, suite D: authorization (see `docs/qa/cases/D.md`). Each scheme: success,
//! wrong credential and missing credential, against `testenv/api-server`.

use gpui::AsyncWindowContext;

use super::{Case, Qa};

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    let mut v = crate::qa_requests![
        (
            "D1.1",
            "Inherit from the project (01 Health)",
            "01-public/01-health.req.toml",
            200
        ),
        ("D2.1", "Basic: success", "03-auth/01-basic.req.toml", 200),
        (
            "D2.2",
            "Basic: wrong password",
            "04-errors/01-basic-wrong-password.req.toml",
            401
        ),
        ("D2.3", "Bearer: success", "03-auth/03-bearer.req.toml", 200),
        (
            "D2.4",
            "Bearer: missing token",
            "04-errors/02-bearer-missing.req.toml",
            401
        ),
        (
            "D2.5",
            "API key in a header: success",
            "03-auth/04-api-key-header.req.toml",
            200
        ),
        (
            "D2.6",
            "API key in the query: success",
            "03-auth/05-api-key-query.req.toml",
            200
        ),
        (
            "D3.1",
            "OAuth2 client credentials (Basic header)",
            "03-auth/11-oauth2-client-credentials.req.toml",
            200
        ),
        (
            "D3.2",
            "OAuth2 client credentials (body), write scope",
            "03-auth/12-oauth2-client-credentials-body.req.toml",
            200
        ),
        (
            "D3.3",
            "OAuth2 password grant",
            "03-auth/13-oauth2-password.req.toml",
            200
        ),
        (
            "D3.4",
            "OAuth2 auth code + PKCE by script",
            "03-auth/14-oauth2-pkce-by-script.req.toml",
            200
        ),
        (
            "D3.6",
            "OAuth2: token without the write scope (403)",
            "04-errors/05-oauth-insufficient-scope.req.toml",
            403
        ),
        (
            "D3.7",
            "OAuth2: wrong client secret (401)",
            "04-errors/06-oauth-wrong-client-secret.req.toml",
            401
        ),
        (
            "D5.1",
            "Digest (MD5, qop=auth)",
            "03-auth/02-digest.req.toml",
            200
        ),
        (
            "D5.2",
            "JWT signed by Rigel (JWT auth type)",
            "03-auth/10-jwt-signed-by-rigel.req.toml",
            200
        ),
        (
            "D5.3",
            "JWT signed with the wrong secret (401)",
            "04-errors/03-jwt-wrong-secret.req.toml",
            401
        ),
        (
            "D5.4",
            "Expired JWT (401)",
            "04-errors/04-jwt-expired.req.toml",
            401
        ),
        (
            "D5.5",
            "AWS Signature V4",
            "03-auth/21-aws-sigv4.req.toml",
            200
        ),
        (
            "D5.6",
            "HMAC signing by script",
            "03-auth/20-hmac.req.toml",
            200
        ),
        (
            "D5.7",
            "HMAC with a bad signature (401)",
            "04-errors/07-hmac-bad-signature.req.toml",
            401
        ),
    ];
    v.extend(crate::qa_cases![
        (
            "D2.7",
            "Basic typed in the Auth tab: right, wrong, missing",
            d2_7
        ),
        (
            "D2.8",
            "Bearer typed in the Auth tab: right, wrong, missing",
            d2_8
        ),
        (
            "D2.9",
            "API key typed in the Auth tab: right, wrong, missing",
            d2_9
        ),
        (
            "D3.8",
            "JWT login chain: login, use, refresh, use again",
            d3_8
        ),
        (
            "D3.9",
            "Session cookie chain: login, me, logout, refused",
            d3_9
        ),
        (
            "D3.5",
            "OAuth2 authorization code + PKCE (auth type, refresh token from 14)",
            d3_5
        ),
        ("D1.2", "Every auth type can be picked from the menu", d1_2),
    ]);
    v
}

/// A new tab on `path`, Auth tab open, scheme `kind` (index in the picker) picked.
async fn auth_tab(q: &mut Qa, cx: &mut AsyncWindowContext, path: &str, kind: usize) {
    q.open_collection(cx).await;
    super::c::new_tab(q, cx).await;
    q.set_url(cx, &format!("{{{{base_url}}}}{path}")).await;
    q.key(cx, "escape");
    q.panel(cx, "auth").await;
    q.click(cx, "auth-kind-menu").await;
    q.click(cx, &format!("auth-kind-{kind}")).await;
}

/// Type the auth fields (in order), send, expect `status`.
async fn try_auth(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    label: &str,
    fields: &[&str],
    status: u16,
) {
    for (i, f) in fields.iter().enumerate() {
        q.fill_nth(cx, "auth-panel", i, f).await;
    }
    q.key(cx, "escape");
    let o = q.send(cx).await;
    q.eq(&format!("{label}: status"), o.status(), status);
    q.shot(cx, label).await;
}

async fn d2_7(q: &mut Qa, cx: &mut AsyncWindowContext) {
    auth_tab(q, cx, "/auth/basic/me", 2).await;
    try_auth(q, cx, "basic-right", &["{{username}}", "{{password}}"], 200).await;
    try_auth(q, cx, "basic-wrong", &["alice", "not-the-password"], 401).await;
    try_auth(q, cx, "basic-missing", &["", ""], 401).await;
}

async fn d2_8(q: &mut Qa, cx: &mut AsyncWindowContext) {
    auth_tab(q, cx, "/auth/bearer/me", 3).await;
    try_auth(q, cx, "bearer-right", &["{{bearer_token}}"], 200).await;
    try_auth(q, cx, "bearer-wrong", &["wrong-token"], 401).await;
    try_auth(q, cx, "bearer-missing", &[""], 401).await;
}

async fn d2_9(q: &mut Qa, cx: &mut AsyncWindowContext) {
    auth_tab(q, cx, "/auth/apikey/me", 4).await;
    try_auth(q, cx, "apikey-right", &["X-API-Key", "{{api_key}}"], 200).await;
    try_auth(q, cx, "apikey-wrong", &["X-API-Key", "nope"], 401).await;
    try_auth(q, cx, "apikey-missing", &["X-API-Key", ""], 401).await;
}

/// The auth-code request refreshes with the token the PKCE script (14) saved.
async fn d3_5(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    for path in [
        "03-auth/14-oauth2-pkce-by-script.req.toml",
        "03-auth/15-oauth2-auth-code.req.toml",
    ] {
        q.open(cx, path).await;
        let o = q.send(cx).await;
        q.expect_status(&o, 200);
    }
    q.shot(cx, "auth-code").await;
}

/// Every file under `dir` with its bytes.
fn files(dir: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for p in rd.filter_map(|e| e.ok().map(|e| e.path())) {
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(b) = std::fs::read(&p) {
                out.insert(p, b);
            }
        }
    }
    out
}

async fn d3_8(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let root = q.collection();
    let before = files(&root);
    for (path, status) in [
        ("03-auth/06-jwt-login.req.toml", 200),
        ("03-auth/07-jwt-me.req.toml", 200),
        ("03-auth/08-jwt-refresh.req.toml", 200),
        ("03-auth/09-jwt-me-refreshed.req.toml", 200),
    ] {
        q.open(cx, path).await;
        let o = q.send(cx).await;
        q.expect_status(&o, status);
    }
    q.shot(cx, "refreshed").await;
    // The tokens the scripts set live in memory only: no file of the collection changed.
    let held = q
        .read(cx, |v, _| {
            // Script-set values are run values ("From earlier steps", ADR 0030): in memory,
            // never in the environment file.
            v.ws.as_ref().is_some_and(|w| {
                w.run
                    .iter()
                    .any(|x| x.key == "jwt_access_token" && !x.value.is_empty())
            })
        })
        .unwrap_or(false);
    q.check("the token the login script set is held in memory", held);
    let after = files(&root);
    let changed: Vec<String> = after
        .iter()
        .filter(|(p, b)| before.get(*p) != Some(*b))
        .map(|(p, _)| p.display().to_string())
        .chain(
            before
                .keys()
                .filter(|p| !after.contains_key(*p))
                .map(|p| p.display().to_string()),
        )
        .collect();
    q.check(
        format!("no request file changed (changed: {changed:?})"),
        changed.is_empty(),
    );
    q.panel(cx, "scripts").await;
    let note = q.shown(cx, "script-vars-note").await;
    q.check("the Scripts tab says script variables are not saved", note);
    q.shot(cx, "scripts-note").await;
}

async fn d3_9(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    for (path, status) in [
        ("03-auth/16-session-login.req.toml", 200),
        ("03-auth/17-session-me.req.toml", 200),
        ("03-auth/18-session-logout.req.toml", 200),
        ("03-auth/19-session-me-after-logout.req.toml", 401),
    ] {
        q.open(cx, path).await;
        let o = q.send(cx).await;
        q.expect_status(&o, status);
    }
    q.shot(cx, "after-logout").await;
}

async fn d1_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    use crate::panels::request::auth::form::KINDS;
    q.open_collection(cx).await;
    super::c::new_tab(q, cx).await;
    q.panel(cx, "auth").await;
    for (i, k) in KINDS.iter().enumerate() {
        q.click(cx, "auth-kind-menu").await;
        if i == 0 {
            q.shot(cx, "menu").await;
        }
        q.click(cx, &format!("auth-kind-{i}")).await;
        let got = q
            .request(cx)
            .map(|r| crate::panels::request::auth::form::Kind::of(&r.auth));
        q.eq(&format!("picked {}", k.label()), got, Some(*k));
        q.shot(cx, &format!("kind-{i}")).await;
    }
}
