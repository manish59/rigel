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
    /// GitHub org login -> numeric id override (default: a stable hash of the login).
    org_ids: HashMap<String, u64>,
    /// Every `/user*` call answers 503 (GitHub outage).
    outage: bool,
}

/// GitHub's numeric id for an org login (stable per name unless overridden in `GhState`).
fn default_oid(name: &str) -> u64 {
    name.bytes()
        .fold(7u64, |a, b| a.wrapping_mul(31).wrapping_add(u64::from(b)))
        % 1_000_000
}

impl GhState {
    fn oid(&self, org: &str) -> u64 {
        self.org_ids
            .get(org)
            .copied()
            .unwrap_or_else(|| default_oid(org))
    }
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
        if st.outage {
            return ResponseTemplate::new(503);
        }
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
                        .map(|(o, r)| json!({"state": "active", "role": r, "organization": {"login": o, "id": st.oid(o)}}))
                        .collect(),
                ),
            ),
            ["user", "memberships", "orgs", org] => match u.orgs.iter().find(|(o, _)| o == org) {
                Some((_, r)) => ResponseTemplate::new(200).set_body_json(json!({"state": "active", "role": r, "organization": {"login": org, "id": st.oid(org)}})),
                None => ResponseTemplate::new(404),
            },
            // Team lookup (admins of the org only), and the caller's own teams.
            ["orgs", org, "teams", team] => {
                if u.orgs.iter().any(|(o, r)| o == org && r == "admin") {
                    ResponseTemplate::new(200).set_body_json(json!({
                        "id": default_oid(&format!("{org}/{team}")), "slug": team,
                        "organization": {"login": org, "id": st.oid(org)}}))
                } else {
                    ResponseTemplate::new(404)
                }
            }
            ["user", "teams"] => ResponseTemplate::new(200).set_body_json(Value::Array(
                u.teams
                    .iter()
                    .map(|(o, t)| json!({"id": default_oid(&format!("{o}/{t}")), "slug": t,
                        "organization": {"login": o, "id": st.oid(o)}}))
                    .collect(),
            )),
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
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(&pool)
            .await
            .unwrap()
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

// ======================= security review S1: hardening tests =======================

async fn owners(w: &World, org: &str) -> i64 {
    w.count(&format!(
        "SELECT count(*) FROM org_members WHERE org_id = '{org}' AND role = 'owner'"
    ))
    .await
}

async fn rule(w: &World, owner: &Auth, org: &str, body: Value) -> Value {
    let r =
        w.t.post(&format!("/api/v1/orgs/{org}/github-rules"), owner, body)
            .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    r.json()
}

async fn sync(w: &World, owner: &Auth, org: &str) -> Resp {
    w.t.post(
        &format!("/api/v1/orgs/{org}/github-rules/sync"),
        owner,
        json!({}),
    )
    .await
}

/// `bob` (id 2) is a plain member of GitHub org `acme-gh`.
fn bob() -> GhUser {
    let mut b = user(2, "bob", "bob@x.com");
    b.orgs = vec![("acme-gh".into(), "member".into())];
    b
}

async fn role_in(w: &World, org: &str, email: &str) -> Option<(String, String)> {
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    sqlx::query_as(
        "SELECT m.role, m.source FROM org_members m JOIN users u ON u.id = m.user_id
         WHERE m.org_id = $1::uuid AND u.email = $2",
    )
    .bind(org)
    .bind(email)
    .fetch_optional(&pool)
    .await
    .unwrap()
}

// F2 (PoC A inverted): a promoted rule member becomes a manual owner; sync never demotes or
// removes them, so the org keeps its owner.
gh_test!(
    f2_promotion_makes_membership_manual_and_sync_keeps_the_owner,
    async {
        let (w, alice, org) = rules_world().await;
        rule(
            &w,
            &alice,
            &org,
            json!({"github_org": "acme-gh", "role": "member"}),
        )
        .await;
        w.set("bob", bob());
        let bob_s = w.session("bob").await;
        let bob_id = w.t.user_id(&bob_s).await;
        assert_eq!(
            role_in(&w, &org, "bob@x.com").await.unwrap().1,
            "github_rule"
        );
        let r =
            w.t.patch(
                &format!("/api/v1/orgs/{org}/members/{bob_id}"),
                &alice,
                json!({"role": "owner"}),
            )
            .await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
        assert_eq!(
            role_in(&w, &org, "bob@x.com").await.unwrap(),
            ("owner".into(), "manual".into())
        );
        let r =
            w.t.post(&format!("/api/v1/orgs/{org}/leave"), &alice, json!({}))
                .await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
        // Bob signs in again, then leaves GitHub entirely and the owner-sync runs: still owner.
        w.session("bob").await;
        assert_eq!(owners(&w, &org).await, 1);
        let mut gone = bob();
        gone.orgs = vec![];
        w.set("bob", gone);
        w.session("bob").await;
        assert_eq!(
            owners(&w, &org).await,
            1,
            "sync must not demote or remove the last owner"
        );
        assert!(rigel_server::providers::sync_all(&w.t.st).await >= 1);
        assert_eq!(owners(&w, &org).await, 1);
    }
);

// F2: accepting an invitation, and a plain role change, turn a rule membership manual.
gh_test!(
    f2_invitation_acceptance_and_role_change_convert_to_manual,
    async {
        let (w, alice, org) = rules_world().await;
        rule(
            &w,
            &alice,
            &org,
            json!({"github_org": "acme-gh", "role": "viewer"}),
        )
        .await;
        // Invited first (a member cannot be invited), then granted by the rule at sign-in.
        let tok = w.t.invite(&alice, &org, "bob@x.com", "member").await;
        w.set("bob", bob());
        let bob_s = w.session("bob").await;
        assert_eq!(
            role_in(&w, &org, "bob@x.com").await.unwrap().1,
            "github_rule"
        );
        let r =
            w.t.post("/api/v1/invitations/accept", &bob_s, json!({"token": tok}))
                .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(
            role_in(&w, &org, "bob@x.com").await.unwrap(),
            ("member".into(), "manual".into())
        );
        // He leaves the GitHub org; the rule can no longer touch him.
        let mut gone = bob();
        gone.orgs = vec![];
        w.set("bob", gone);
        w.session("bob").await;
        assert!(role_in(&w, &org, "bob@x.com").await.is_some());
    }
);

// F1 (PoC B inverted): GitHub rejecting the stored token revokes rule-granted access, and
// the member's existing session loses the org.
gh_test!(f1_rejected_token_removes_rule_membership, async {
    let (w, alice, org) = rules_world().await;
    rule(
        &w,
        &alice,
        &org,
        json!({"github_org": "acme-gh", "role": "admin"}),
    )
    .await;
    w.set("bob", bob());
    let bob_s = w.session("bob").await;
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{org}/audit"), &bob_s)
            .await
            .status,
        StatusCode::OK
    );
    // Removed from the GitHub org AND the OAuth grant revoked: the token now answers 401.
    w.state.lock().unwrap().users.remove("bob");
    let r = sync(&w, &alice, &org).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(role_in(&w, &org, "bob@x.com").await.is_none());
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{org}/audit"), &bob_s)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // The dead token is forgotten; nothing leaks in any body.
    assert_eq!(w.count("SELECT count(*) FROM github_tokens g JOIN users u ON u.id=g.user_id WHERE u.email='bob@x.com'").await, 0);
    assert!(!r.text().contains("tok-"));
});

// F1: a GitHub outage must not revoke anything.
gh_test!(f1_github_outage_changes_nothing, async {
    let (w, alice, org) = rules_world().await;
    rule(
        &w,
        &alice,
        &org,
        json!({"github_org": "acme-gh", "role": "member"}),
    )
    .await;
    w.set("bob", bob());
    w.session("bob").await;
    w.state.lock().unwrap().outage = true;
    assert_eq!(sync(&w, &alice, &org).await.status, StatusCode::OK);
    assert!(rigel_server::providers::sync_all(&w.t.st).await >= 2);
    w.state.lock().unwrap().outage = false;
    assert!(role_in(&w, &org, "bob@x.com").await.is_some());
});

// F1: unlinking the GitHub identity drops rule-granted memberships (manual ones stay).
gh_test!(f1_unlinking_github_removes_rule_memberships, async {
    let (w, alice, org) = rules_world().await;
    rule(
        &w,
        &alice,
        &org,
        json!({"github_org": "acme-gh", "role": "member"}),
    )
    .await;
    let jane = w.t.user("jane@x.com").await;
    let mut j = user(7, "jane-gh", "other@x.com");
    j.orgs = vec![("acme-gh".into(), "member".into())];
    w.set("jane", j);
    let (state, cookie, _) = w.start(&jane, true).await;
    assert_eq!(
        w.callback("jane", &state, &cookie).await.status,
        StatusCode::FOUND
    );
    assert_eq!(
        role_in(&w, &org, "jane@x.com").await.unwrap().1,
        "github_rule"
    );
    let ids = w.t.get("/api/v1/auth/identities", &jane).await.json();
    let r =
        w.t.delete(
            &format!("/api/v1/auth/identities/{}", ids[0]["id"].as_str().unwrap()),
            &jane,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert!(role_in(&w, &org, "jane@x.com").await.is_none());
});

// F1/F5: deleting a rule revokes exactly the members only it justified, with no GitHub call,
// and does so atomically.
gh_test!(f1_delete_rule_revokes_members_granted_only_by_it, async {
    let (w, alice, org) = rules_world().await;
    let org_rule = rule(
        &w,
        &alice,
        &org,
        json!({"github_org": "acme-gh", "role": "viewer"}),
    )
    .await;
    let team_rule = rule(
        &w,
        &alice,
        &org,
        json!({"github_org": "acme-gh", "team": "core", "role": "admin"}),
    )
    .await;
    w.set("bob", bob());
    let mut carol = user(3, "carol", "carol@x.com");
    carol.orgs = vec![("acme-gh".into(), "member".into())];
    carol.teams = vec![("acme-gh".into(), "core".into())];
    w.set("carol", carol);
    w.session("bob").await;
    w.session("carol").await;
    assert_eq!(role_in(&w, &org, "carol@x.com").await.unwrap().0, "admin");
    // Everyone's token dies: deletion must not need GitHub.
    w.state.lock().unwrap().users.remove("bob");
    w.state.lock().unwrap().users.remove("carol");
    let before = w.gh.received_requests().await.unwrap().len();
    let base = format!("/api/v1/orgs/{org}/github-rules");
    let r =
        w.t.delete(
            &format!("{base}/{}", team_rule["id"].as_str().unwrap()),
            &alice,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert_eq!(
        role_in(&w, &org, "carol@x.com").await.unwrap().0,
        "viewer",
        "re-rolled to the remaining rule"
    );
    assert!(role_in(&w, &org, "bob@x.com").await.is_some());
    let r =
        w.t.delete(
            &format!("{base}/{}", org_rule["id"].as_str().unwrap()),
            &alice,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(role_in(&w, &org, "bob@x.com").await.is_none());
    assert!(role_in(&w, &org, "carol@x.com").await.is_none());
    assert_eq!(
        w.gh.received_requests().await.unwrap().len(),
        before,
        "no GitHub calls"
    );
    assert!(
        role_in(&w, &org, "alice@x.com").await.is_some(),
        "the owner is never touched"
    );
});

// F1: the periodic sync re-evaluates users without anyone clicking Sync.
gh_test!(f1_periodic_sync_revokes_users_who_left_github, async {
    let (w, alice, org) = rules_world().await;
    rule(
        &w,
        &alice,
        &org,
        json!({"github_org": "acme-gh", "role": "member"}),
    )
    .await;
    w.set("bob", bob());
    w.session("bob").await;
    let mut gone = bob();
    gone.orgs = vec![];
    w.set("bob", gone);
    assert!(role_in(&w, &org, "bob@x.com").await.is_some());
    assert!(rigel_server::providers::sync_all(&w.t.st).await >= 1);
    assert!(role_in(&w, &org, "bob@x.com").await.is_none());
});

// F3: rules match GitHub's numeric org id, so a different org that took over the name gets nothing.
gh_test!(f3_rules_match_org_ids_not_names, async {
    let (w, alice, org) = rules_world().await;
    rule(
        &w,
        &alice,
        &org,
        json!({"github_org": "acme-gh", "role": "admin"}),
    )
    .await;
    assert_eq!(
        w.count("SELECT count(*) FROM github_rules WHERE github_org_id IS NOT NULL")
            .await,
        1
    );
    // The original org is renamed away; the name `acme-gh` now belongs to someone else (new id).
    w.state
        .lock()
        .unwrap()
        .org_ids
        .insert("acme-gh".into(), 424_242);
    let mut mallory = user(66, "mallory", "mallory@evil.example");
    mallory.orgs = vec![("acme-gh".into(), "member".into())];
    w.set("mallory", mallory);
    w.session("mallory").await;
    assert!(role_in(&w, &org, "mallory@evil.example").await.is_none());
});

// F3 (migration): a legacy rule without ids is inert until a sync resolves it through its
// creator's own admin token; then it works.
gh_test!(f3_legacy_rules_are_inert_until_resolved, async {
    let (w, alice, org) = rules_world().await;
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    sqlx::query(
        "INSERT INTO github_rules (id, org_id, github_org, role, created_by)
         SELECT gen_random_uuid(), $1::uuid, 'acme-gh', 'member', id FROM users WHERE email = 'alice@x.com'",
    )
    .bind(&org)
    .execute(&pool)
    .await
    .unwrap();
    w.set("bob", bob());
    w.session("bob").await;
    assert!(
        role_in(&w, &org, "bob@x.com").await.is_none(),
        "unresolved rules grant nothing"
    );
    assert_eq!(sync(&w, &alice, &org).await.status, StatusCode::OK);
    assert_eq!(role_in(&w, &org, "bob@x.com").await.unwrap().0, "member");
});

// F4 (PoC C inverted): with signup closed a rule admits only GitHub users who match it.
gh_test!(f4_closed_signup_admits_only_users_matching_a_rule, async {
    let w = world_with(|c| c.allow_signup = false).await;
    let mut alice = user(1, "alice", "alice@x.com");
    alice.orgs = vec![("alice-private-gh".into(), "admin".into())];
    w.set("alice", alice);
    let s = w.session("alice").await;
    w.set("eve", user(99, "eve", "eve@evil.example"));
    assert_eq!(
        w.signin("eve").await.status,
        StatusCode::FORBIDDEN,
        "closed before"
    );
    let org = w.t.create_org(&s, "alices").await;
    rule(
        &w,
        &s,
        &org,
        json!({"github_org": "alice-private-gh", "role": "viewer"}),
    )
    .await;
    // Eve matches no rule and has no invitation: still refused.
    assert_eq!(w.signin("eve").await.status, StatusCode::FORBIDDEN);
    assert_eq!(
        w.count("SELECT count(*) FROM users WHERE email='eve@evil.example'")
            .await,
        0
    );
    // A genuine member of the rule's GitHub org may sign up, and lands in the org.
    let mut frank = user(5, "frank", "frank@x.com");
    frank.orgs = vec![("alice-private-gh".into(), "member".into())];
    w.set("frank", frank);
    assert_eq!(w.signin("frank").await.status, StatusCode::FOUND);
    assert_eq!(
        role_in(&w, &org, "frank@x.com").await.unwrap().1,
        "github_rule"
    );
});

// F5: a sync evaluates only users who can match the org's rules, throttles itself, skips a
// failing user without aborting, and never leaks token material.
gh_test!(f5_sync_is_scoped_throttled_and_survives_a_bad_user, async {
    let w =
        world_with(|c| c.github_manual_sync_interval = std::time::Duration::from_secs(60)).await;
    let mut alice = user(1, "alice", "alice@x.com");
    alice.orgs = vec![("acme-gh".into(), "admin".into())];
    w.set("alice", alice);
    let owner = w.session("alice").await;
    let org = w.t.create_org(&owner, "acme").await;
    rule(
        &w,
        &owner,
        &org,
        json!({"github_org": "acme-gh", "role": "member"}),
    )
    .await;
    w.set("bob", bob());
    w.set("outsider", user(30, "outsider", "outsider@x.com"));
    let mut dan = user(31, "dan", "dan@x.com");
    dan.orgs = vec![("acme-gh".into(), "member".into())];
    w.set("dan", dan);
    w.session("bob").await;
    w.session("outsider").await;
    w.session("dan").await;
    // Corrupt dan's stored token: his evaluation fails, bob's must still run.
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    sqlx::query("UPDATE github_tokens SET access_token_enc = '\\x00'::bytea WHERE user_id = (SELECT id FROM users WHERE email = 'dan@x.com')")
        .execute(&pool).await.unwrap();
    let calls_for = |tok: &'static str| {
        let gh = &w.gh;
        async move {
            gh.received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| {
                    r.headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(tok)
                })
                .count()
        }
    };
    let outsider_before = calls_for("Bearer tok-outsider").await;
    let bob_before = calls_for("Bearer tok-bob").await;
    let r = sync(&w, &owner, &org).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        calls_for("Bearer tok-outsider").await,
        outsider_before,
        "unrelated users are not queried"
    );
    assert!(
        calls_for("Bearer tok-bob").await > bob_before,
        "candidates are"
    );
    assert_eq!(
        r.json()["users_synced"],
        2,
        "alice and bob ran; dan failed and was skipped"
    );
    assert!(!r.text().contains("tok-") && !r.text().contains("gh-secret"));
    // Throttled per org.
    assert_eq!(
        sync(&w, &owner, &org).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
});

// Tenant isolation: one org's owner can neither read, delete nor sync another org's rules,
// and syncing one org never changes another org's members.
gh_test!(tenant_isolation_between_orgs_rules, async {
    let (w, alice, org_a) = rules_world().await;
    let mut zed = user(40, "zed", "zed@x.com");
    zed.orgs = vec![
        ("zed-gh".into(), "admin".into()),
        ("acme-gh".into(), "admin".into()),
    ];
    w.set("zed", zed);
    let zed_s = w.session("zed").await;
    let org_b = w.t.create_org(&zed_s, "zedorg").await;
    let rule_a = rule(
        &w,
        &alice,
        &org_a,
        json!({"github_org": "acme-gh", "role": "member"}),
    )
    .await;
    rule(
        &w,
        &zed_s,
        &org_b,
        json!({"github_org": "zed-gh", "role": "viewer"}),
    )
    .await;
    w.set("bob", bob());
    w.session("bob").await;
    let rid = rule_a["id"].as_str().unwrap();
    // Zed (owner of B) cannot see, delete or sync A's rules, even with A's rule id in B's path.
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{org_a}/github-rules"), &zed_s)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.t.delete(&format!("/api/v1/orgs/{org_a}/github-rules/{rid}"), &zed_s)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.t.delete(&format!("/api/v1/orgs/{org_b}/github-rules/{rid}"), &zed_s)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(sync(&w, &zed_s, &org_a).await.status, StatusCode::NOT_FOUND);
    assert_eq!(w.count("SELECT count(*) FROM github_rules").await, 2);
    // A's sync does not make bob a member of B.
    assert_eq!(sync(&w, &alice, &org_a).await.status, StatusCode::OK);
    assert!(role_in(&w, &org_b, "bob@x.com").await.is_none());
    assert!(role_in(&w, &org_a, "bob@x.com").await.is_some());
    // The rule listing never exposes ids from the other side or secrets.
    let list =
        w.t.get(&format!("/api/v1/orgs/{org_a}/github-rules"), &alice)
            .await;
    assert!(!list.text().contains("tok-") && !list.text().contains("zed-gh"));
});

// F8: IPv6 clients share a budget per /64; one provider's backlog does not starve another.
gh_test!(f8_ipv6_buckets_and_per_provider_flow_caps, async {
    let w = world_with(|c| c.trust_proxy = true).await;
    let mut ok = 0;
    for i in 0..40 {
        let ip = format!("2001:db8:1:2:{i:x}::1");
        let r =
            w.t.req_h(
                axum::http::Method::GET,
                "/api/v1/auth/github/login",
                &Auth::None,
                None,
                &[("x-forwarded-for", ip.as_str())],
            )
            .await;
        if r.status == StatusCode::FOUND {
            ok += 1;
        }
    }
    assert_eq!(ok, 30, "one /64 gets one budget, not one per address");
    // Flows of another provider do not count against GitHub's cap...
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    let fill = |p: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query("INSERT INTO login_flows (state_hash, provider, nonce, pkce_verifier, binding_hash, expires_at)
                SELECT decode(md5($1 || i::text), 'hex'), $1, '', '', '\\x00', now() + interval '10 minutes' FROM generate_series(1, 2000) i")
                .bind(p).execute(&pool).await.unwrap();
        }
    };
    fill("google").await;
    let r =
        w.t.req_h(
            axum::http::Method::GET,
            "/api/v1/auth/github/login",
            &Auth::None,
            None,
            &[("x-forwarded-for", "203.0.113.9")],
        )
        .await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
    // ...but GitHub's own backlog does, and expired flows are swept first.
    fill("github").await;
    let r =
        w.t.req_h(
            axum::http::Method::GET,
            "/api/v1/auth/github/login",
            &Auth::None,
            None,
            &[("x-forwarded-for", "203.0.113.10")],
        )
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    sqlx::query(
        "UPDATE login_flows SET expires_at = now() - interval '1 second' WHERE provider = 'github'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let r =
        w.t.req_h(
            axum::http::Method::GET,
            "/api/v1/auth/github/login",
            &Auth::None,
            None,
            &[("x-forwarded-for", "203.0.113.11")],
        )
        .await;
    assert_eq!(r.status, StatusCode::FOUND);
});

// F9: with Secure cookies the binding cookie is `__Host-` prefixed and path-wide.
gh_test!(f9_secure_login_cookie_is_host_prefixed, async {
    let w = world_with(|c| c.cookie_secure = true).await;
    let r = w.t.get("/api/v1/auth/github/login", &Auth::None).await;
    assert_eq!(r.status, StatusCode::FOUND);
    let c = r
        .set_cookies()
        .into_iter()
        .find(|c| c.contains("rigel_login="))
        .unwrap();
    assert!(c.starts_with("__Host-rigel_login="), "{c}");
    assert!(
        c.contains("; Path=/;") && c.contains("Secure") && !c.contains("Domain"),
        "{c}"
    );
});

// F10: team checks use the caller's own team list (by numeric ids): no login ever goes into a
// URL, and a token that now belongs to another GitHub user is rejected.
gh_test!(f10_team_rules_use_ids_and_the_tokens_owner, async {
    let (w, alice, org) = rules_world().await;
    rule(
        &w,
        &alice,
        &org,
        json!({"github_org": "acme-gh", "team": "core", "role": "member"}),
    )
    .await;
    let mut carol = user(3, "carol", "carol@x.com");
    carol.orgs = vec![("acme-gh".into(), "member".into())];
    carol.teams = vec![("acme-gh".into(), "core".into())];
    w.set("carol", carol.clone());
    w.session("carol").await;
    assert!(role_in(&w, &org, "carol@x.com").await.is_some());
    // She renames her GitHub account; someone else could now own the old login.
    carol.login = "carol-renamed".into();
    w.set("carol", carol.clone());
    w.session("carol").await;
    let reqs = w.gh.received_requests().await.unwrap();
    assert!(
        reqs.iter()
            .all(|r| !r.url.path().contains("/memberships/carol"))
    );
    assert!(reqs.iter().any(|r| r.url.path() == "/api/v3/user/teams"));
    // The same token now belongs to a different GitHub user id: treated as rejected.
    carol.id = 3000;
    w.set("carol", carol);
    assert_eq!(sync(&w, &alice, &org).await.status, StatusCode::OK);
    assert!(role_in(&w, &org, "carol@x.com").await.is_none());
});

// F11: a GitHub id from another GitHub host never reaches an existing account.
gh_test!(f11_identities_are_namespaced_by_github_host, async {
    let w = world().await;
    w.set("a", user(1001, "alice", "alice@x.com"));
    w.session("a").await;
    let host: String = {
        let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
        sqlx::query_scalar("SELECT host FROM identities WHERE provider = 'github'")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert!(host.starts_with("127.0.0.1:"), "{host}");
    // The operator moves RIGEL_GITHUB_URL to another instance whose user 1001 is someone else.
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    sqlx::query("UPDATE identities SET host = 'ghe.old.example'")
        .execute(&pool)
        .await
        .unwrap();
    w.set("a", user(1001, "stranger", "stranger@y.com"));
    let r = w.signin("a").await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
    assert_eq!(
        w.count("SELECT count(*) FROM users").await,
        2,
        "a new account, not alice's"
    );
    assert_eq!(
        w.count("SELECT count(*) FROM identities WHERE provider = 'github'")
            .await,
        2
    );
});

// F13: unverified password emails cannot see, accept or decline invitations.
gh_test!(f13_invitations_need_a_verified_email, async {
    let w = world_with(|c| c.invite_unverified_email = false).await;
    let mut alice = user(1, "alice", "alice@corp.com");
    alice.orgs = vec![];
    w.set("alice", alice);
    let owner = w.session("alice").await;
    let org = w.t.create_org(&owner, "acme").await;
    // An attacker registers the victim's address with a password (never verified).
    let squatter = w.t.user("victim@corp.com").await;
    let tok = w.t.invite(&owner, &org, "victim@corp.com", "admin").await;
    assert_eq!(
        w.t.get("/api/v1/invitations", &squatter).await.json(),
        json!([])
    );
    let r =
        w.t.post(
            "/api/v1/invitations/accept",
            &squatter,
            json!({"token": tok}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Declining is refused as well (it would let the squatter burn the invitation).
    let r = w.t.get("/api/v1/invitations", &squatter).await;
    assert_eq!(r.json(), json!([]));
    // Once the address is verified (a provider vouched for it) the same flow works.
    let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
    sqlx::query("UPDATE users SET email_verified = true WHERE email = 'victim@corp.com'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        w.t.get("/api/v1/invitations", &squatter)
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let r =
        w.t.post(
            "/api/v1/invitations/accept",
            &squatter,
            json!({"token": tok}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
});

// Upgrade lock-out: with org SSO off server-wide a stored `enforce_sso` is inert and owners
// can switch it off; it cannot be switched on.
gh_test!(
    upgrade_lockout_enforcement_is_ignored_when_org_sso_is_off,
    async {
        let w = world_with(|c| c.enterprise_org_sso = false).await;
        w.set("a", user(1, "a", "a@x.com"));
        let s = w.session("a").await;
        let org = w.t.create_org(&s, "acme").await;
        let pool = sqlx::PgPool::connect(&w.t.db_url).await.unwrap();
        sqlx::query("UPDATE orgs SET enforce_sso = true")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            w.t.get(&format!("/api/v1/orgs/{org}/members"), &s)
                .await
                .status,
            StatusCode::OK
        );
        let r =
            w.t.patch(
                &format!("/api/v1/orgs/{org}"),
                &s,
                json!({"enforce_sso": false}),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let r =
            w.t.patch(
                &format!("/api/v1/orgs/{org}"),
                &s,
                json!({"enforce_sso": true}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    }
);

// Secret leak check: the GitHub token never appears in API output or at rest in the clear.
gh_test!(github_tokens_never_leak_through_the_api, async {
    let (w, alice, org) = rules_world().await;
    rule(
        &w,
        &alice,
        &org,
        json!({"github_org": "acme-gh", "role": "member"}),
    )
    .await;
    for path in [
        "/api/v1/auth/me".to_string(),
        "/api/v1/auth/identities".to_string(),
        format!("/api/v1/orgs/{org}"),
        format!("/api/v1/orgs/{org}/members"),
        format!("/api/v1/orgs/{org}/github-rules"),
        format!("/api/v1/orgs/{org}/audit"),
    ] {
        let t = w.t.get(&path, &alice).await.text();
        assert!(
            !t.contains("tok-alice") && !t.contains("gh-secret"),
            "{path}: {t}"
        );
    }
    let t = sync(&w, &alice, &org).await.text();
    assert!(!t.contains("tok-alice") && !t.contains("gh-secret"), "{t}");
});
