//! GitHub sign-in, identities, GitHub-mapped access rules and invite controls, against a
//! wiremock GitHub (no network). Needs Docker for Postgres (`RIGEL_DOCKER_TESTS=1`).

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use base64::Engine;
use common::*;
use rigel_server::config::{ProviderCreds, Secret};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

macro_rules! gh_test {
    ($name:ident, $body:expr) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            if !docker_enabled() {
                return;
            }
            $body.await;
        }
    };
}

#[derive(Clone)]
struct GhUser {
    id: u64,
    login: String,
    email: Option<String>,
    verified: bool,
    /// (github org, role)
    orgs: Vec<(String, String)>,
    /// (github org, team slug)
    teams: Vec<(String, String)>,
}

fn user(id: u64, login: &str, email: &str) -> GhUser {
    GhUser {
        id,
        login: login.into(),
        email: Some(email.into()),
        verified: true,
        orgs: vec![],
        teams: vec![],
    }
}

#[derive(Default)]
struct GhState {
    /// authorization `code` -> user; the access token is `tok-<code>`.
    users: HashMap<String, GhUser>,
    challenge: String,
    /// Codes whose token belongs to a different OAuth app or was revoked (check-token: 404).
    foreign: std::collections::HashSet<String>,
}

struct Gh(Arc<Mutex<GhState>>);

impl Respond for Gh {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let st = self.0.lock().unwrap();
        let path = req.url.path().to_string();
        if path == "/login/oauth/access_token" {
            let form: HashMap<String, String> = url::form_urlencoded::parse(&req.body)
                .into_owned()
                .collect();
            let code = form.get("code").cloned().unwrap_or_default();
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            let ok_pkce = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(Sha256::digest(verifier.as_bytes()))
                == st.challenge;
            if form.get("client_id").map(String::as_str) != Some("gh-client")
                || form.get("client_secret").map(String::as_str) != Some("gh-secret")
                || !ok_pkce
                || !st.users.contains_key(&code)
            {
                return ResponseTemplate::new(200)
                    .set_body_json(json!({"error": "bad_verification_code"}));
            }
            return ResponseTemplate::new(200).set_body_json(
                json!({"access_token": format!("tok-{code}"), "token_type": "bearer"}),
            );
        }
        let Some(rest) = path.strip_prefix("/api/v3") else {
            return ResponseTemplate::new(404);
        };
        // POST /applications/{client_id}/token: GitHub's check-token (basic auth, own app only).
        if let Some(cid) = rest
            .strip_prefix("/applications/")
            .and_then(|r| r.strip_suffix("/token"))
        {
            let basic = base64::engine::general_purpose::STANDARD.encode("gh-client:gh-secret");
            let authed = req
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                == Some(format!("Basic {basic}").as_str());
            if !authed || cid != "gh-client" {
                return ResponseTemplate::new(401);
            }
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let code = body["access_token"]
                .as_str()
                .and_then(|t| t.strip_prefix("tok-"))
                .unwrap_or("");
            return match st.users.get(code) {
                Some(u) if !st.foreign.contains(code) => ResponseTemplate::new(200).set_body_json(
                    json!({"id": 1, "app": {"client_id": "gh-client"}, "user": {"id": u.id, "login": u.login}}),
                ),
                _ => ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})),
            };
        }
        let token = req
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer tok-"))
            .map(str::to_string);
        let Some(u) = token.and_then(|t| st.users.get(&t).cloned()) else {
            return ResponseTemplate::new(401).set_body_json(json!({"message": "Bad credentials"}));
        };
        let parts: Vec<&str> = rest.trim_matches('/').split('/').collect();
        match parts.as_slice() {
            ["user"] => ResponseTemplate::new(200)
                .set_body_json(json!({"id": u.id, "login": u.login, "name": "Gh User"})),
            ["user", "emails"] => ResponseTemplate::new(200).set_body_json(match &u.email {
                Some(e) => json!([{"email": e, "primary": true, "verified": u.verified}]),
                None => json!([]),
            }),
            ["user", "memberships", "orgs"] => ResponseTemplate::new(200).set_body_json(
                Value::Array(
                    u.orgs
                        .iter()
                        .map(|(o, r)| json!({"state": "active", "role": r, "organization": {"login": o}}))
                        .collect(),
                ),
            ),
            ["user", "memberships", "orgs", org] => match u.orgs.iter().find(|(o, _)| o == org) {
                Some((_, r)) => ResponseTemplate::new(200).set_body_json(json!({"state": "active", "role": r})),
                None => ResponseTemplate::new(404),
            },
            ["orgs", org, "teams", team, "memberships", _login] => {
                if u.teams.iter().any(|(o, t)| o == org && t == team) {
                    ResponseTemplate::new(200).set_body_json(json!({"state": "active"}))
                } else {
                    ResponseTemplate::new(404)
                }
            }
            _ => ResponseTemplate::new(404),
        }
    }
}

struct World {
    t: TestApp,
    gh: MockServer,
    state: Arc<Mutex<GhState>>,
}

async fn world_with(tweak: impl FnOnce(&mut rigel_server::Config)) -> World {
    let gh = MockServer::start().await;
    let state = Arc::new(Mutex::new(GhState::default()));
    Mock::given(any())
        .respond_with(Gh(state.clone()))
        .mount(&gh)
        .await;
    let url = gh.uri();
    let t = spawn_app_with(move |c| {
        c.github = Some(ProviderCreds {
            client_id: "gh-client".into(),
            client_secret: Secret("gh-secret".into()),
        });
        c.github_url = url;
        tweak(c);
    })
    .await;
    World { t, gh, state }
}

async fn world() -> World {
    world_with(|_| {}).await
}

impl World {
    fn set(&self, code: &str, u: GhUser) {
        self.state.lock().unwrap().users.insert(code.into(), u);
    }

    /// Start a flow; returns (state, binding cookie, authorize URL).
    async fn start(&self, auth: &Auth, connect: bool) -> (String, String, url::Url) {
        let r = if connect {
            let r = self
                .t
                .post("/api/v1/auth/github/connect", auth, json!({}))
                .await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            let u = url::Url::parse(r.json()["authorization_url"].as_str().unwrap()).unwrap();
            (r, u)
        } else {
            let r = self.t.get("/api/v1/auth/github/login", auth).await;
            assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
            let u = url::Url::parse(r.headers["location"].to_str().unwrap()).unwrap();
            (r, u)
        };
        let (r, u) = r;
        let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
        assert_eq!(q["client_id"], "gh-client");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["scope"], "read:user user:email read:org");
        self.state.lock().unwrap().challenge = q["code_challenge"].clone();
        let cookie = r
            .set_cookies()
            .into_iter()
            .find(|c| c.starts_with("rigel_login="))
            .unwrap();
        (
            q["state"].clone(),
            cookie.split(';').next().unwrap().into(),
            u,
        )
    }

    async fn callback(&self, code: &str, state: &str, cookie: &str) -> Resp {
        self.t
            .get(
                &format!("/api/v1/auth/github/callback?code={code}&state={state}"),
                &Auth::Cookie(cookie.into()),
            )
            .await
    }

    /// Full GitHub sign-in as the GitHub user registered under `code`.
    async fn signin(&self, code: &str) -> Resp {
        let (state, cookie, _) = self.start(&Auth::None, false).await;
        self.callback(code, &state, &cookie).await
    }

    async fn session(&self, code: &str) -> Auth {
        let r = self.signin(code).await;
        assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
        self.session_of(&r).await
    }

    async fn session_of(&self, r: &Resp) -> Auth {
        let c = r
            .set_cookies()
            .into_iter()
            .find(|c| c.starts_with("rigel_session="))
            .expect("session cookie");
        let cookie = c.split(';').next().unwrap().to_string();
        let me = self
            .t
            .get("/api/v1/auth/me", &Auth::Cookie(cookie.clone()))
            .await
            .json();
        Auth::Session {
            cookie,
            csrf: me["csrf_token"].as_str().unwrap().into(),
        }
    }

    async fn count(&self, sql: &str) -> i64 {
        let pool = sqlx::PgPool::connect(&self.t.db_url).await.unwrap();
        sqlx::query_scalar(sql).fetch_one(&pool).await.unwrap()
    }
}

gh_test!(web_flow_creates_user_and_identity_then_reuses_it, async {
    let w = world().await;
    w.set("alice", user(1001, "alice", "alice@x.com"));
    let (_, _, u) = w.start(&Auth::None, false).await;
    // GitHub Enterprise Server style base URL is honoured for the authorize step.
    assert!(
        u.as_str()
            .starts_with(&format!("{}/login/oauth/authorize", w.gh.uri()))
    );
    let s = w.session("alice").await;
    let me = w.t.get("/api/v1/auth/me", &s).await.json();
    assert_eq!(me["user"]["email"], "alice@x.com");
    assert_eq!(w.count("SELECT count(*) FROM users").await, 1);
    assert_eq!(
        w.count("SELECT count(*) FROM identities WHERE provider='github' AND subject='1001'")
            .await,
        1
    );
    // Second login reuses the account; sessions record how they authenticated.
    w.session("alice").await;
    assert_eq!(w.count("SELECT count(*) FROM users").await, 1);
    assert!(
        w.count("SELECT count(*) FROM sessions WHERE auth_method = 'github'")
            .await
            >= 2
    );
    // API calls hit `<url>/api/v3` (GHE layout) with the user's own token.
    let reqs = w.gh.received_requests().await.unwrap();
    assert!(reqs.iter().any(|r| r.url.path() == "/api/v3/user"));
    // The token is stored encrypted.
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    let enc: Vec<u8> = sqlx::query_scalar("SELECT access_token_enc FROM github_tokens")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&enc).contains("tok-alice"));
});

gh_test!(takeover_by_verified_email_is_refused, async {
    let w = world().await;
    let victim = w.t.user("victim@corp.com").await;
    // The GitHub identity carries the victim's (verified) email but is a different subject.
    w.set("mallory", user(666, "mallory", "victim@corp.com"));
    let r = w.signin("mallory").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert!(
        r.text().contains("account_exists_connect_first"),
        "{}",
        r.text()
    );
    assert!(r.set_cookies().iter().all(|c| !c.contains("rigel_session")));
    assert_eq!(w.count("SELECT count(*) FROM identities").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM users").await, 1);
    // The victim's account still works and is untouched.
    assert_eq!(
        w.t.get("/api/v1/auth/me", &victim).await.status,
        StatusCode::OK
    );
});

gh_test!(
    connect_needs_a_session_and_last_identity_cannot_be_unlinked,
    async {
        let w = world().await;
        let me = w.t.user("jane@x.com").await;
        // Connect requires a session.
        let r =
            w.t.post("/api/v1/auth/github/connect", &Auth::None, json!({}))
                .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        w.set("jane", user(7, "jane-gh", "other@x.com"));
        let (state, cookie, _) = w.start(&me, true).await;
        let r = w.callback("jane", &state, &cookie).await;
        assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
        let ids = w.t.get("/api/v1/auth/identities", &me).await.json();
        assert_eq!(ids.as_array().unwrap().len(), 1);
        assert_eq!(ids[0]["provider"], "github");
        // Now GitHub sign-in reaches the same (password) account.
        let s = w.session("jane").await;
        assert_eq!(
            w.t.get("/api/v1/auth/me", &s).await.json()["user"]["email"],
            "jane@x.com"
        );
        // A second account cannot claim the same GitHub identity.
        let other = w.t.user("other@y.com").await;
        let (state, cookie, _) = w.start(&other, true).await;
        assert_eq!(
            w.callback("jane", &state, &cookie).await.status,
            StatusCode::FORBIDDEN
        );
        // Unlinking is fine while a password exists...
        let id = ids[0]["id"].as_str().unwrap();
        let r =
            w.t.delete(&format!("/api/v1/auth/identities/{id}"), &me)
                .await;
        assert_eq!(r.status, StatusCode::NO_CONTENT);
        // ...but a GitHub-only account cannot unlink its only identity.
        w.set("solo", user(8, "solo", "solo@x.com"));
        let s = w.session("solo").await;
        let ids = w.t.get("/api/v1/auth/identities", &s).await.json();
        let r =
            w.t.delete(
                &format!("/api/v1/auth/identities/{}", ids[0]["id"].as_str().unwrap()),
                &s,
            )
            .await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    }
);

gh_test!(login_rename_keeps_the_same_account, async {
    let w = world().await;
    w.set("a", user(42, "old-name", "dev@x.com"));
    let first = w.session("a").await;
    let id1 = w.t.user_id(&first).await;
    w.set("a", user(42, "new-name", "dev@x.com"));
    let second = w.session("a").await;
    assert_eq!(w.t.user_id(&second).await, id1);
    assert_eq!(w.count("SELECT count(*) FROM users").await, 1);
    assert_eq!(
        w.count("SELECT count(*) FROM identities WHERE login = 'new-name'")
            .await,
        1
    );
});

gh_test!(state_is_single_use_bound_and_expiring, async {
    let w = world().await;
    w.set("a", user(1, "a", "a@x.com"));
    let (state, cookie, _) = w.start(&Auth::None, false).await;
    assert_eq!(
        w.callback("a", &state, &cookie).await.status,
        StatusCode::FOUND
    );
    assert_eq!(
        w.callback("a", &state, &cookie).await.status,
        StatusCode::UNAUTHORIZED,
        "reuse"
    );
    let (_, cookie, _) = w.start(&Auth::None, false).await;
    assert_eq!(
        w.callback("a", "forged", &cookie).await.status,
        StatusCode::UNAUTHORIZED
    );
    // Missing binding cookie (login CSRF).
    let (state, _, _) = w.start(&Auth::None, false).await;
    let r =
        w.t.get(
            &format!("/api/v1/auth/github/callback?code=a&state={state}"),
            &Auth::None,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Expired.
    let (state, cookie, _) = w.start(&Auth::None, false).await;
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    sqlx::query("UPDATE login_flows SET expires_at = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        w.callback("a", &state, &cookie).await.status,
        StatusCode::UNAUTHORIZED
    );
    // A wrong PKCE verifier at GitHub (code not issued for this flow) yields no session.
    let (state, cookie, _) = w.start(&Auth::None, false).await;
    assert_eq!(
        w.callback("unknown-code", &state, &cookie).await.status,
        StatusCode::UNAUTHORIZED
    );
});

/// Owner `alice` (admin of GitHub org `acme-gh`) with an org `acme`.
async fn rules_world() -> (World, Auth, String) {
    let w = world().await;
    let mut alice = user(1, "alice", "alice@x.com");
    alice.orgs = vec![("acme-gh".into(), "admin".into())];
    w.set("alice", alice);
    let s = w.session("alice").await;
    let org = w.t.create_org(&s, "acme").await;
    (w, s, org)
}

gh_test!(rules_sync_grant_revoke_and_leave_manual_alone, async {
    let (w, owner, org) = rules_world().await;
    let base = format!("/api/v1/orgs/{org}/github-rules");
    // Rules never grant owner.
    let r =
        w.t.post(
            &base,
            &owner,
            json!({"github_org": "acme-gh", "role": "owner"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r =
        w.t.post(
            &base,
            &owner,
            json!({"github_org": "acme-gh", "role": "member"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r =
        w.t.post(
            &base,
            &owner,
            json!({"github_org": "acme-gh", "team": "core", "role": "admin"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let team_rule = r.json()["id"].as_str().unwrap().to_string();

    // bob is in the GitHub org (-> member), carol also in team core (-> admin wins).
    let mut bob = user(2, "bob", "bob@x.com");
    bob.orgs = vec![("acme-gh".into(), "member".into())];
    w.set("bob", bob.clone());
    let mut carol = user(3, "carol", "carol@x.com");
    carol.orgs = vec![("acme-gh".into(), "member".into())];
    carol.teams = vec![("acme-gh".into(), "core".into())];
    w.set("carol", carol);
    w.session("bob").await;
    w.session("carol").await;
    let members =
        w.t.get(&format!("/api/v1/orgs/{org}/members"), &owner)
            .await
            .json();
    let role_of = |e: &str| {
        members
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["email"] == e)
            .map(|m| m["role"].clone())
    };
    assert_eq!(role_of("bob@x.com"), Some(json!("member")));
    assert_eq!(role_of("carol@x.com"), Some(json!("admin")));
    assert_eq!(
        w.count("SELECT count(*) FROM org_members WHERE source = 'github_rule'")
            .await,
        2
    );

    // dave is a manual member who is not in the GitHub org: sync must not touch him.
    w.set("dave", user(4, "dave", "dave@x.com"));
    let dave = w.session("dave").await;
    let tok = w.t.invite(&owner, &org, "dave@x.com", "viewer").await;
    let r =
        w.t.post("/api/v1/invitations/accept", &dave, json!({"token": tok}))
            .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    w.session("dave").await;
    assert_eq!(role_of_manual(&w).await, 1);

    // bob leaves the GitHub org: membership disappears at next login; owner Sync agrees.
    let mut bob2 = bob.clone();
    bob2.orgs = vec![];
    w.set("bob", bob2);
    w.session("bob").await;
    assert_eq!(w.count("SELECT count(*) FROM org_members m JOIN users u ON u.id=m.user_id WHERE u.email='bob@x.com'").await, 0);
    // carol loses team membership: downgraded to member on owner-triggered sync.
    let mut carol2 = user(3, "carol", "carol@x.com");
    carol2.orgs = vec![("acme-gh".into(), "member".into())];
    w.set("carol", carol2);
    let r = w.t.post(&format!("{base}/sync"), &owner, json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let members =
        w.t.get(&format!("/api/v1/orgs/{org}/members"), &owner)
            .await
            .json();
    let carol_role = members
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["email"] == "carol@x.com")
        .unwrap()["role"]
        .clone();
    assert_eq!(carol_role, json!("member"));
    // Deleting the team rule keeps the org-wide one.
    let r = w.t.delete(&format!("{base}/{team_rule}"), &owner).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(role_of_manual(&w).await, 1, "manual membership survives");
});

async fn role_of_manual(w: &World) -> i64 {
    w.count("SELECT count(*) FROM org_members m JOIN users u ON u.id=m.user_id WHERE u.email='dave@x.com' AND m.source='manual'").await
}

gh_test!(rule_creation_needs_github_org_admin, async {
    let (w, owner, org) = rules_world().await;
    let base = format!("/api/v1/orgs/{org}/github-rules");
    // Not an admin of that GitHub org.
    let r =
        w.t.post(
            &base,
            &owner,
            json!({"github_org": "someone-elses", "role": "member"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    // A member (not admin) of a GitHub org cannot either.
    let mut u = user(9, "ned", "ned@x.com");
    u.orgs = vec![("acme-gh".into(), "member".into())];
    w.set("ned", u);
    let ned = w.session("ned").await;
    let nedorg = w.t.create_org(&ned, "nedorg").await;
    let r =
        w.t.post(
            &format!("/api/v1/orgs/{nedorg}/github-rules"),
            &ned,
            json!({"github_org": "acme-gh", "role": "member"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // An owner without any GitHub identity cannot.
    let pw = w.t.user("pw@x.com").await;
    let pworg = w.t.create_org(&pw, "pworg").await;
    let r =
        w.t.post(
            &format!("/api/v1/orgs/{pworg}/github-rules"),
            &pw,
            json!({"github_org": "acme-gh", "role": "member"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Org A's rule list is invisible to other orgs' owners.
    assert_eq!(w.t.get(&base, &pw).await.status, StatusCode::NOT_FOUND);
});

gh_test!(token_exchange_gives_a_session, async {
    let w = world().await;
    w.set("dev", user(5, "dev", "dev@x.com"));
    let r =
        w.t.post(
            "/api/v1/auth/github/token",
            &Auth::None,
            json!({"access_token": "tok-dev"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["user"]["email"], "dev@x.com");
    assert!(
        r.set_cookies()
            .iter()
            .any(|c| c.starts_with("rigel_session="))
    );
    let r =
        w.t.post(
            "/api/v1/auth/github/token",
            &Auth::None,
            json!({"access_token": "tok-nope"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Same takeover rule applies to the exchange.
    let _v = w.t.user("v@x.com").await;
    w.set("evil", user(6, "evil", "v@x.com"));
    let r =
        w.t.post(
            "/api/v1/auth/github/token",
            &Auth::None,
            json!({"access_token": "tok-evil"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
});

gh_test!(token_from_another_app_or_revoked_is_refused, async {
    let w = world().await;
    w.set("stranger", user(50, "stranger", "stranger@x.com"));
    w.set("gone", user(51, "gone", "gone@x.com"));
    // Valid GitHub tokens, but minted for some other OAuth app / revoked: check-token says 404.
    w.state.lock().unwrap().foreign.insert("stranger".into());
    w.state.lock().unwrap().foreign.insert("gone".into());
    for tok in ["tok-stranger", "tok-gone"] {
        let r =
            w.t.post(
                "/api/v1/auth/github/token",
                &Auth::None,
                json!({"access_token": tok}),
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text());
        assert!(r.set_cookies().iter().all(|c| !c.contains("rigel_session")));
    }
    assert_eq!(w.count("SELECT count(*) FROM users").await, 0);
});

gh_test!(providers_lists_the_github_client_id, async {
    let w = world().await;
    let p = w.t.get("/api/v1/auth/providers", &Auth::None).await.json();
    assert_eq!(p["github_client_id"], "gh-client");
});

gh_test!(org_oidc_is_off_by_default_and_providers_are_listed, async {
    let w = world_with(|c| c.enterprise_org_sso = false).await;
    w.set("a", user(1, "a", "a@x.com"));
    let s = w.session("a").await;
    let org = w.t.create_org(&s, "acme").await;
    assert_eq!(
        w.t.get("/api/v1/auth/oidc/acme/login", &Auth::None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.t.get("/api/v1/auth/oidc/callback?code=a&state=b", &Auth::None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let r =
        w.t.put(
            &format!("/api/v1/orgs/{org}/oidc"),
            &s,
            json!({"issuer": "https://x.example", "client_id": "c", "client_secret": "s"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r =
        w.t.post(
            &format!("/api/v1/orgs/{org}/domains"),
            &s,
            json!({"domain": "x.com"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let p = w.t.get("/api/v1/auth/providers", &Auth::None).await.json();
    assert_eq!(p["github"], true);
    assert_eq!(p["google"], false);
    assert_eq!(p["org_sso"], false);
});

gh_test!(password_login_can_be_disabled, async {
    let w = world_with(|c| c.password_login = false).await;
    let r =
        w.t.post(
            "/api/v1/auth/signup",
            &Auth::None,
            json!({"email": "a@x.com", "password": "correct-horse-battery", "name": "a"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r =
        w.t.post(
            "/api/v1/auth/login",
            &Auth::None,
            json!({"email": "a@x.com", "password": "correct-horse-battery"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        w.t.get("/api/v1/auth/providers", &Auth::None).await.json()["password"],
        false
    );
});

gh_test!(signup_policy_limits_new_github_accounts, async {
    let w = world_with(|c| c.allow_signup = false).await;
    w.set("first", user(1, "first", "first@x.com"));
    w.set("rando", user(2, "rando", "rando@x.com"));
    // The first account is always allowed; later strangers are not, unless invited.
    let first = w.session("first").await;
    assert_eq!(w.signin("rando").await.status, StatusCode::FORBIDDEN);
    let org = w.t.create_org(&first, "acme").await;
    let _ = w.t.invite(&first, &org, "rando@x.com", "viewer").await;
    assert_eq!(w.signin("rando").await.status, StatusCode::FOUND);
});

gh_test!(invite_controls_and_domain_capture, async {
    let w = world().await;
    w.set("o", user(1, "o", "owner@acme.com"));
    let owner = w.session("o").await;
    let org = w.t.create_org(&owner, "acme").await;
    let base = format!("/api/v1/orgs/{org}");
    // Invite restriction to owners only.
    let r =
        w.t.patch(&base, &owner, json!({"invite_by": "owner"}))
            .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let _admin_user = w.t.user("adm@acme.com").await;
    w.t.add_member(&owner, &org, "adm@acme.com", "admin").await;
    let adm =
        w.t.login("adm@acme.com", "correct-horse-battery")
            .await
            .unwrap();
    let r =
        w.t.post(
            &format!("{base}/members"),
            &adm,
            json!({"email": "x@acme.com", "role": "viewer"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        w.t.patch(&base, &owner, json!({"invite_by": "everyone"}))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    // Capture needs a verified domain.
    let r =
        w.t.patch(&base, &owner, json!({"domain_capture": true}))
            .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    w.t.verify_domain(&owner, &org, "acme.com").await;
    let r =
        w.t.patch(
            &base,
            &owner,
            json!({"domain_capture": true, "allowed_domains": ["acme.com"]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // A GitHub-verified acme.com email joins as viewer; other domains do not.
    w.set("n", user(2, "newbie", "newbie@acme.com"));
    w.set("x", user(3, "ext", "ext@other.com"));
    w.session("n").await;
    w.session("x").await;
    assert_eq!(w.count("SELECT count(*) FROM org_members m JOIN users u ON u.id=m.user_id WHERE u.email='newbie@acme.com' AND m.role='viewer'").await, 1);
    assert_eq!(w.count("SELECT count(*) FROM org_members m JOIN users u ON u.id=m.user_id WHERE u.email='ext@other.com'").await, 0);
    // Invitations outside the allow-list are refused.
    let r =
        w.t.post(
            &format!("{base}/members"),
            &owner,
            json!({"email": "z@other.com", "role": "viewer"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
});

gh_test!(
    allow_list_without_enterprise_is_an_invite_restriction_only,
    async {
        let w = world_with(|c| c.enterprise_org_sso = false).await;
        w.set("o", user(1, "o", "owner@acme.com"));
        let owner = w.session("o").await;
        let org = w.t.create_org(&owner, "acme").await;
        let base = format!("/api/v1/orgs/{org}");
        assert_eq!(
            w.t.patch(&base, &owner, json!({"allowed_domains": ["acme.com"]}))
                .await
                .status,
            StatusCode::OK
        );
        assert_eq!(
            w.t.patch(&base, &owner, json!({"domain_capture": true}))
                .await
                .status,
            StatusCode::CONFLICT
        );
        let r =
            w.t.post(
                &format!("{base}/members"),
                &owner,
                json!({"email": "z@other.com", "role": "viewer"}),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        let r =
            w.t.post(
                &format!("{base}/members"),
                &owner,
                json!({"email": "z@acme.com", "role": "viewer"}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED);
    }
);
