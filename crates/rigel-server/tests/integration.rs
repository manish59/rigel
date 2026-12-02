//! Docker-gated integration tests (`RIGEL_DOCKER_TESTS=1`) against real Postgres.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use serde_json::json;

macro_rules! docker_test {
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

docker_test!(health_openapi_and_security_headers, async {
    let t = spawn_app().await;
    assert_eq!(t.get("/healthz", &Auth::None).await.status, StatusCode::OK);
    let r = t.get("/readyz", &Auth::None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers["x-content-type-options"], "nosniff");
    assert_eq!(r.headers["x-frame-options"], "DENY");
    assert!(
        r.headers.get("access-control-allow-origin").is_none(),
        "CORS must be off by default"
    );
    let doc = t.get("/api/v1/openapi.json", &Auth::None).await;
    assert_eq!(doc.status, StatusCode::OK);
    assert!(doc.json()["paths"]["/api/v1/auth/login"].is_object());
});

docker_test!(signup_login_session_cookie_and_logout, async {
    let t = spawn_app().await;
    let body =
        json!({"email": "Alice@Example.com", "password": "correct-horse-battery", "name": "Alice"});
    let r = t.post("/api/v1/auth/signup", &Auth::None, body).await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(r.json()["email"], "alice@example.com");
    assert!(!r.text().contains("password"));
    // Duplicate email.
    let dup = t
        .post(
            "/api/v1/auth/signup",
            &Auth::None,
            json!({"email": "alice@example.com", "password": "correct-horse-battery", "name": "x"}),
        )
        .await;
    assert_eq!(dup.status, StatusCode::CONFLICT);
    // Weak password and bad email.
    let weak = t
        .post(
            "/api/v1/auth/signup",
            &Auth::None,
            json!({"email": "b@example.com", "password": "short", "name": "x"}),
        )
        .await;
    assert_eq!(weak.status, StatusCode::BAD_REQUEST);
    let bad = t
        .post(
            "/api/v1/auth/signup",
            &Auth::None,
            json!({"email": "nope", "password": "correct-horse-battery", "name": "x"}),
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);

    // Wrong password and unknown user are indistinguishable.
    let wrong = t
        .post(
            "/api/v1/auth/login",
            &Auth::None,
            json!({"email": "alice@example.com", "password": "wrong-wrong-wrong"}),
        )
        .await;
    let unknown = t
        .post(
            "/api/v1/auth/login",
            &Auth::None,
            json!({"email": "ghost@example.com", "password": "wrong-wrong-wrong"}),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert_eq!(wrong.body, unknown.body);

    let login = t
        .post(
            "/api/v1/auth/login",
            &Auth::None,
            json!({"email": "alice@example.com", "password": "correct-horse-battery"}),
        )
        .await;
    assert_eq!(login.status, StatusCode::OK);
    let cookie_hdr = login.set_cookies()[0].clone();
    assert!(cookie_hdr.contains("HttpOnly"), "{cookie_hdr}");
    assert!(cookie_hdr.contains("SameSite=Strict"), "{cookie_hdr}");
    assert!(cookie_hdr.contains("Path=/"));
    assert!(cookie_hdr.contains("Max-Age="));
    // Only a hash of the session id is stored.
    let sid = cookie_hdr
        .split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_string();
    let pool = sqlx::PgPool::connect(&t.db_url).await.unwrap();
    let stored: Vec<u8> = sqlx::query_scalar("SELECT id_hash FROM sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_ne!(stored, sid.as_bytes());
    let pw_hash: String = sqlx::query_scalar("SELECT password_hash FROM users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(pw_hash.starts_with("$argon2id$"));

    let a = t
        .login("alice@example.com", "correct-horse-battery")
        .await
        .unwrap();
    let me = t.get("/api/v1/auth/me", &a).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.json()["auth"], "session");

    // Logout invalidates the session server-side.
    let out = t.post("/api/v1/auth/logout", &a, json!({})).await;
    assert_eq!(out.status, StatusCode::NO_CONTENT);
    assert_eq!(
        t.get("/api/v1/auth/me", &a).await.status,
        StatusCode::UNAUTHORIZED
    );
});

docker_test!(signup_is_closed_after_first_user_by_default, async {
    let t = spawn_app_with(|c| c.allow_signup = false).await;
    let ok = t
        .post(
            "/api/v1/auth/signup",
            &Auth::None,
            json!({"email": "first@example.com", "password": "correct-horse-battery", "name": "F"}),
        )
        .await;
    assert_eq!(ok.status, StatusCode::CREATED);
    let no = t.post("/api/v1/auth/signup", &Auth::None, json!({"email": "second@example.com", "password": "correct-horse-battery", "name": "S"})).await;
    assert_eq!(no.status, StatusCode::FORBIDDEN);
});

docker_test!(session_expiry_and_idle_timeout, async {
    let t = spawn_app().await;
    let a = t.user("a@example.com").await;
    let pool = sqlx::PgPool::connect(&t.db_url).await.unwrap();
    sqlx::query("UPDATE sessions SET last_seen_at = now() - interval '3 hours'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        t.get("/api/v1/auth/me", &a).await.status,
        StatusCode::UNAUTHORIZED,
        "idle timeout"
    );
    let b = t
        .login("a@example.com", "correct-horse-battery")
        .await
        .unwrap();
    assert_eq!(t.get("/api/v1/auth/me", &b).await.status, StatusCode::OK);
    sqlx::query("UPDATE sessions SET expires_at = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        t.get("/api/v1/auth/me", &b).await.status,
        StatusCode::UNAUTHORIZED,
        "absolute expiry"
    );
});

docker_test!(csrf_protection_for_cookie_auth, async {
    let t = spawn_app().await;
    let Auth::Session { cookie, csrf } = t.user("a@example.com").await else {
        unreachable!()
    };
    let path = "/api/v1/orgs";
    let body = json!({"slug": "acme", "name": "Acme"});
    // No CSRF header.
    let r = t
        .post(path, &Auth::Cookie(cookie.clone()), body.clone())
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Wrong CSRF header.
    let r = t
        .post(
            path,
            &Auth::Session {
                cookie: cookie.clone(),
                csrf: "x".repeat(csrf.len()),
            },
            body.clone(),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Foreign Origin even with a valid token.
    let r = t
        .req_h(
            Method::POST,
            path,
            &Auth::Session {
                cookie: cookie.clone(),
                csrf: csrf.clone(),
            },
            Some(body.clone()),
            &[("origin", "http://evil.example")],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Nothing was created by the rejected attempts.
    assert_eq!(
        t.get(path, &Auth::Cookie(cookie.clone()))
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        0
    );
    // Valid token, own origin.
    let r = t
        .req_h(
            Method::POST,
            path,
            &Auth::Session {
                cookie: cookie.clone(),
                csrf: csrf.clone(),
            },
            Some(body),
            &[("origin", "http://rigel.test")],
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    // Safe methods do not need the token.
    assert_eq!(
        t.get(path, &Auth::Cookie(cookie)).await.status,
        StatusCode::OK
    );
});

docker_test!(login_is_rate_limited, async {
    let t = spawn_app().await;
    let _ = t.user("a@example.com").await;
    for _ in 0..5 {
        let r = t
            .post(
                "/api/v1/auth/login",
                &Auth::None,
                json!({"email": "a@example.com", "password": "wrong-wrong-wrong"}),
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    // Locked out, even with the right password.
    let r = t
        .post(
            "/api/v1/auth/login",
            &Auth::None,
            json!({"email": "a@example.com", "password": "correct-horse-battery"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.get("retry-after").is_some());
});

docker_test!(api_tokens_hashed_scoped_expiring_revocable, async {
    let t = spawn_app().await;
    let a = t.user("a@example.com").await;
    let org = t.create_org(&a, "acme").await;

    let created = t
        .post(
            "/api/v1/tokens",
            &a,
            json!({"name": "ci", "scope": "write", "expires_in_days": 30}),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let secret = created.json()["token"].as_str().unwrap().to_string();
    let id = created.json()["id"].as_str().unwrap().to_string();
    assert!(secret.starts_with("rgl_"));

    // Hashed at rest; never listed.
    let pool = sqlx::PgPool::connect(&t.db_url).await.unwrap();
    let row: (Vec<u8>, String) = sqlx::query_as("SELECT token_hash, prefix FROM api_tokens")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.0.len(), 32);
    assert!(!secret.contains(&hex::encode(&row.0)));
    assert!(secret.starts_with(&row.1));
    let list = t.get("/api/v1/tokens", &a).await;
    assert!(!list.text().contains(&secret));
    assert_eq!(list.json().as_array().unwrap().len(), 1);

    let w = Auth::Bearer(secret.clone());
    // Bearer auth needs no CSRF; write scope can create workspaces and read.
    let ws = t
        .post(
            &format!("/api/v1/orgs/{org}/workspaces"),
            &w,
            json!({"name": "api"}),
        )
        .await;
    assert_eq!(ws.status, StatusCode::CREATED, "{}", ws.text());
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}"), &w).await.status,
        StatusCode::OK
    );
    // But not admin-scope operations, even though the user is the org owner.
    assert_eq!(
        t.post(
            &format!("/api/v1/orgs/{org}/teams"),
            &w,
            json!({"name": "x"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}/audit"), &w).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.post("/api/v1/tokens", &w, json!({"name": "n", "scope": "read"}))
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // Read scope cannot write.
    let r = t.token(&a, "read").await;
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}/workspaces"), &r)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        t.post(
            &format!("/api/v1/orgs/{org}/workspaces"),
            &r,
            json!({"name": "x"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );

    // Garbage and malformed credentials.
    assert_eq!(
        t.get("/api/v1/orgs", &Auth::Bearer("rgl_nope".into()))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        t.get("/api/v1/orgs", &Auth::Bearer("notrgl".into()))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    // A bad bearer does not fall back to a valid session cookie.
    let Auth::Session { cookie, .. } = &a else {
        unreachable!()
    };
    let r = t
        .req_h(
            Method::GET,
            "/api/v1/orgs",
            &Auth::Bearer("rgl_nope".into()),
            None,
            &[("cookie", cookie.as_str())],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Expiry.
    sqlx::query(
        "UPDATE api_tokens SET expires_at = now() - interval '1 minute' WHERE id = $1::uuid",
    )
    .bind(&id)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        t.get("/api/v1/orgs", &w).await.status,
        StatusCode::UNAUTHORIZED
    );

    // Revocation.
    let r2 = t.token(&a, "read").await;
    let Auth::Bearer(s2) = &r2 else {
        unreachable!()
    };
    let id2: String = sqlx::query_scalar("SELECT id::text FROM api_tokens WHERE token_hash = $1")
        .bind(rigel_server::crypto::sha256(s2))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        t.delete(&format!("/api/v1/tokens/{id2}"), &a).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        t.get("/api/v1/orgs", &r2).await.status,
        StatusCode::UNAUTHORIZED
    );
    // Validation.
    assert_eq!(
        t.post(
            "/api/v1/tokens",
            &a,
            json!({"name": "n", "scope": "admin", "expires_in_days": 4000})
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    assert!(
        t.post("/api/v1/tokens", &a, json!({"name": "n", "scope": "root"}))
            .await
            .status
            .is_client_error()
    );
});

docker_test!(rbac_matrix_over_http, async {
    let t = spawn_app().await;
    let owner = t.user("owner@example.com").await;
    let admin = t.user("admin@example.com").await;
    let member = t.user("member@example.com").await;
    let viewer = t.user("viewer@example.com").await;
    let outsider = t.user("outsider@example.com").await;
    let org = t.create_org(&owner, "acme").await;
    t.add_member(&owner, &org, "admin@example.com", "admin")
        .await;
    t.add_member(&owner, &org, "member@example.com", "member")
        .await;
    t.add_member(&owner, &org, "viewer@example.com", "viewer")
        .await;
    let (admin_id, member_id, viewer_id, owner_id) = (
        t.user_id(&admin).await,
        t.user_id(&member).await,
        t.user_id(&viewer).await,
        t.user_id(&owner).await,
    );

    // Outsiders cannot even learn the org exists.
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}"), &outsider)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}/workspaces"), &outsider)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        t.post(
            &format!("/api/v1/orgs/{org}/workspaces"),
            &outsider,
            json!({"name": "x"})
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    // Org settings and SSO: owner only.
    for who in [&admin, &member, &viewer] {
        assert_eq!(
            t.patch(&format!("/api/v1/orgs/{org}"), who, json!({"name": "Hax"}))
                .await
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            t.get(&format!("/api/v1/orgs/{org}/oidc"), who).await.status,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        t.patch(
            &format!("/api/v1/orgs/{org}"),
            &owner,
            json!({"name": "Acme Inc"})
        )
        .await
        .status,
        StatusCode::OK
    );

    // Member management.
    t.user("new@example.com").await;
    for who in [&member, &viewer] {
        assert_eq!(
            t.post(
                &format!("/api/v1/orgs/{org}/members"),
                who,
                json!({"email": "new@example.com", "role": "viewer"})
            )
            .await
            .status,
            StatusCode::FORBIDDEN
        );
    }
    // Admin cannot mint owners, or touch owners.
    assert_eq!(
        t.post(
            &format!("/api/v1/orgs/{org}/members"),
            &admin,
            json!({"email": "new@example.com", "role": "owner"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.patch(
            &format!("/api/v1/orgs/{org}/members/{admin_id}"),
            &admin,
            json!({"role": "owner"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.patch(
            &format!("/api/v1/orgs/{org}/members/{owner_id}"),
            &admin,
            json!({"role": "viewer"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.delete(&format!("/api/v1/orgs/{org}/members/{owner_id}"), &admin)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    // The last owner cannot be demoted or removed, even by themselves.
    assert_eq!(
        t.patch(
            &format!("/api/v1/orgs/{org}/members/{owner_id}"),
            &owner,
            json!({"role": "admin"})
        )
        .await
        .status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        t.delete(&format!("/api/v1/orgs/{org}/members/{owner_id}"), &owner)
            .await
            .status,
        StatusCode::CONFLICT
    );
    // Admin can manage non-owners.
    assert_eq!(
        t.post(
            &format!("/api/v1/orgs/{org}/members"),
            &admin,
            json!({"email": "new@example.com", "role": "viewer"})
        )
        .await
        .status,
        StatusCode::CREATED
    );

    // Teams: admin yes, member no; everyone can read.
    assert_eq!(
        t.post(
            &format!("/api/v1/orgs/{org}/teams"),
            &member,
            json!({"name": "qa"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    let team = t
        .post(
            &format!("/api/v1/orgs/{org}/teams"),
            &admin,
            json!({"name": "qa"}),
        )
        .await;
    assert_eq!(team.status, StatusCode::CREATED);
    let team_id = team.json()["id"].as_str().unwrap().to_string();
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}/teams"), &viewer)
            .await
            .status,
        StatusCode::OK
    );

    // Workspaces.
    assert_eq!(
        t.post(
            &format!("/api/v1/orgs/{org}/workspaces"),
            &viewer,
            json!({"name": "v"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    let w1 = t
        .post(
            &format!("/api/v1/orgs/{org}/workspaces"),
            &member,
            json!({"name": "mine", "git_remote": "https://github.com/acme/mine.git"}),
        )
        .await;
    assert_eq!(w1.status, StatusCode::CREATED, "{}", w1.text());
    let w1 = w1.json()["id"].as_str().unwrap().to_string();
    let w2 = t
        .post(
            &format!("/api/v1/orgs/{org}/workspaces"),
            &admin,
            json!({"name": "admins"}),
        )
        .await
        .json()["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Hostile git remotes are rejected.
    for bad in [
        "file:///etc/passwd",
        "--upload-pack=x",
        "ext::sh -c id",
        "http://insecure.example/x.git",
    ] {
        let r = t
            .post(
                &format!("/api/v1/orgs/{org}/workspaces"),
                &admin,
                json!({"name": "bad", "git_remote": bad}),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    // Member sees only workspaces granted to them; viewer and admin see all.
    let names = |r: Resp| -> Vec<String> {
        r.json()
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        names(
            t.get(&format!("/api/v1/orgs/{org}/workspaces"), &member)
                .await
        ),
        vec!["mine"]
    );
    assert_eq!(
        names(
            t.get(&format!("/api/v1/orgs/{org}/workspaces"), &viewer)
                .await
        )
        .len(),
        2
    );
    assert_eq!(
        names(
            t.get(&format!("/api/v1/orgs/{org}/workspaces"), &admin)
                .await
        )
        .len(),
        2
    );
    // Ungranted workspace is hidden (404), not merely forbidden.
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}/workspaces/{w2}"), &member)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        t.patch(
            &format!("/api/v1/orgs/{org}/workspaces/{w2}"),
            &member,
            json!({"description": "x"})
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    // Viewer reads but cannot write or manage.
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}/workspaces/{w1}"), &viewer)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        t.patch(
            &format!("/api/v1/orgs/{org}/workspaces/{w1}"),
            &viewer,
            json!({"description": "x"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.delete(&format!("/api/v1/orgs/{org}/workspaces/{w1}"), &viewer)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    // Creator is editor: may edit description but not rename/relink/delete/grant.
    assert_eq!(
        t.patch(
            &format!("/api/v1/orgs/{org}/workspaces/{w1}"),
            &member,
            json!({"description": "docs"})
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        t.patch(
            &format!("/api/v1/orgs/{org}/workspaces/{w1}"),
            &member,
            json!({"name": "renamed"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.delete(&format!("/api/v1/orgs/{org}/workspaces/{w1}"), &member)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.put(
            &format!("/api/v1/orgs/{org}/workspaces/{w1}/members/{viewer_id}"),
            &member,
            json!({"role": "editor"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );

    // Grants via user and via team.
    assert_eq!(
        t.put(
            &format!("/api/v1/orgs/{org}/workspaces/{w2}/members/{member_id}"),
            &admin,
            json!({"role": "viewer"})
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}/workspaces/{w2}"), &member)
            .await
            .json()["your_role"],
        "viewer"
    );
    assert_eq!(
        t.patch(
            &format!("/api/v1/orgs/{org}/workspaces/{w2}"),
            &member,
            json!({"description": "x"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.put(
            &format!("/api/v1/orgs/{org}/teams/{team_id}/members/{member_id}"),
            &admin,
            json!({})
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        t.put(
            &format!("/api/v1/orgs/{org}/workspaces/{w2}/teams/{team_id}"),
            &admin,
            json!({"role": "editor"})
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    // Highest grant wins (team editor over direct viewer).
    assert_eq!(
        t.patch(
            &format!("/api/v1/orgs/{org}/workspaces/{w2}"),
            &member,
            json!({"description": "team edit"})
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        t.delete(
            &format!("/api/v1/orgs/{org}/workspaces/{w2}/teams/{team_id}"),
            &admin
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        t.patch(
            &format!("/api/v1/orgs/{org}/workspaces/{w2}"),
            &member,
            json!({"description": "again"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    // Grants only to org members.
    let out_id = t.user_id(&outsider).await;
    assert_eq!(
        t.put(
            &format!("/api/v1/orgs/{org}/workspaces/{w2}/members/{out_id}"),
            &admin,
            json!({"role": "editor"})
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );

    // Audit is admin-only.
    for who in [&member, &viewer] {
        assert_eq!(
            t.get(&format!("/api/v1/orgs/{org}/audit"), who)
                .await
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            t.get(&format!("/api/v1/orgs/{org}/audit/verify"), who)
                .await
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            t.get(&format!("/api/v1/orgs/{org}/audit/export"), who)
                .await
                .status,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}/audit"), &admin)
            .await
            .status,
        StatusCode::OK
    );

    // Removing a member also removes their grants.
    assert_eq!(
        t.delete(&format!("/api/v1/orgs/{org}/members/{member_id}"), &admin)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}/workspaces/{w1}"), &member)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
});

docker_test!(cross_org_isolation, async {
    let t = spawn_app().await;
    let a = t.user("a@example.com").await;
    let b = t.user("b@example.com").await;
    let org_a = t.create_org(&a, "alpha").await;
    let org_b = t.create_org(&b, "bravo").await;
    let wa = t
        .post(
            &format!("/api/v1/orgs/{org_a}/workspaces"),
            &a,
            json!({"name": "secret"}),
        )
        .await
        .json()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let team_b = t
        .post(
            &format!("/api/v1/orgs/{org_b}/teams"),
            &b,
            json!({"name": "t"}),
        )
        .await
        .json()["id"]
        .as_str()
        .unwrap()
        .to_string();
    // B cannot reach A's workspace through A's path or through B's own org path.
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org_a}/workspaces/{wa}"), &b)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org_b}/workspaces/{wa}"), &b)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        t.delete(&format!("/api/v1/orgs/{org_b}/workspaces/{wa}"), &b)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // An owner of both orgs still cannot mix them: org A workspace + org B team.
    t.add_member(&a, &org_a, "b@example.com", "admin").await;
    let r = t
        .put(
            &format!("/api/v1/orgs/{org_a}/workspaces/{wa}/teams/{team_b}"),
            &b,
            json!({"role": "editor"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org_a}/audit"), &b)
            .await
            .status,
        StatusCode::OK
    );
    // Audit chains are per org: B's admin view of A contains no B-only events.
    let recs = t
        .get(&format!("/api/v1/orgs/{org_a}/audit?limit=1000"), &b)
        .await
        .json();
    assert!(
        recs.as_array()
            .unwrap()
            .iter()
            .all(|r| r["chain_id"] == org_a.as_str())
    );
});

docker_test!(audit_log_chain_verify_export_and_tamper_detection, async {
    let t = spawn_app().await;
    let a = t.user("a@example.com").await;
    let org = t.create_org(&a, "acme").await;
    t.post(
        &format!("/api/v1/orgs/{org}/teams"),
        &a,
        json!({"name": "qa"}),
    )
    .await;
    t.post(
        &format!("/api/v1/orgs/{org}/workspaces"),
        &a,
        json!({"name": "api"}),
    )
    .await;
    // A forbidden attempt is recorded too.
    let m = t.user("m@example.com").await;
    t.add_member(&a, &org, "m@example.com", "viewer").await;
    assert_eq!(
        t.post(
            &format!("/api/v1/orgs/{org}/teams"),
            &m,
            json!({"name": "nope"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    // A login of an org member lands in the org chain.
    t.login("m@example.com", "correct-horse-battery")
        .await
        .unwrap();

    let list = t
        .get(&format!("/api/v1/orgs/{org}/audit?limit=1000"), &a)
        .await
        .json();
    let recs = list.as_array().unwrap();
    let actions: Vec<&str> = recs.iter().map(|r| r["action"].as_str().unwrap()).collect();
    assert!(
        actions
            .iter()
            .any(|a| a.contains("POST /api/v1/orgs/{org_id}/teams")),
        "{actions:?}"
    );
    assert!(
        actions
            .iter()
            .any(|a| a.contains("POST /api/v1/orgs/{org_id}/workspaces"))
    );
    assert!(actions.contains(&"auth.login"), "{actions:?}");
    let denied = recs
        .iter()
        .find(|r| r["status"] == 403)
        .expect("403 attempt is audited");
    assert_eq!(denied["actor"], "m@example.com");
    // Newest first; seq strictly descending; chain links.
    let seqs: Vec<i64> = recs.iter().map(|r| r["seq"].as_i64().unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[0] > w[1]));
    for pair in recs.windows(2) {
        assert_eq!(pair[0]["prev_hash"], pair[1]["hash"]);
    }
    // Secrets never land in the log.
    assert!(!list.to_string().contains("correct-horse-battery"));

    let v = t
        .get(&format!("/api/v1/orgs/{org}/audit/verify"), &a)
        .await
        .json();
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["checked"].as_u64().unwrap() as usize, recs.len());

    let csv = t
        .get(&format!("/api/v1/orgs/{org}/audit/export?format=csv"), &a)
        .await;
    assert_eq!(csv.status, StatusCode::OK);
    assert!(
        csv.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    assert!(csv.text().starts_with("chain_id,seq,time"));
    let js = t.get(&format!("/api/v1/orgs/{org}/audit/export"), &a).await;
    assert_eq!(js.status, StatusCode::OK);
    assert!(js.json().as_array().unwrap().len() >= recs.len());
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}/audit/export?format=xml"), &a)
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    // Exports are themselves audited.
    let after = t
        .get(&format!("/api/v1/orgs/{org}/audit?limit=1000"), &a)
        .await
        .json();
    assert!(
        after
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["action"] == "audit.export")
    );

    // The database refuses UPDATE / DELETE / TRUNCATE.
    let pool = sqlx::PgPool::connect(&t.db_url).await.unwrap();
    assert!(
        sqlx::query("UPDATE audit_log SET status = 200")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM audit_log")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("TRUNCATE audit_log")
            .execute(&pool)
            .await
            .is_err()
    );

    // A privileged attacker who disables the triggers is still caught by the chain.
    sqlx::query("ALTER TABLE audit_log DISABLE TRIGGER USER")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE audit_log SET status = 200 WHERE status = 403")
        .execute(&pool)
        .await
        .unwrap();
    let v = t
        .get(&format!("/api/v1/orgs/{org}/audit/verify"), &a)
        .await
        .json();
    assert_eq!(v["ok"], false);
    let bad_seq = denied["seq"].as_i64().unwrap();
    assert_eq!(v["first_bad_seq"], bad_seq);
    sqlx::query("UPDATE audit_log SET status = 403 WHERE seq = $1 AND chain_id = $2::uuid")
        .bind(bad_seq)
        .bind(&org)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        t.get(&format!("/api/v1/orgs/{org}/audit/verify"), &a)
            .await
            .json()["ok"],
        true
    );
    // Deleting a middle record breaks the chain.
    sqlx::query("DELETE FROM audit_log WHERE seq = 2 AND chain_id = $1::uuid")
        .bind(&org)
        .execute(&pool)
        .await
        .unwrap();
    let v = t
        .get(&format!("/api/v1/orgs/{org}/audit/verify"), &a)
        .await
        .json();
    assert_eq!(v["ok"], false);
    assert_eq!(v["first_bad_seq"], 3);
});

docker_test!(failed_logins_are_audited_on_platform_chain, async {
    let t = spawn_app().await;
    let _ = t.user("a@example.com").await;
    let r = t
        .post(
            "/api/v1/auth/login",
            &Auth::None,
            json!({"email": "a@example.com", "password": "wrong-wrong-wrong"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let pool = sqlx::PgPool::connect(&t.db_url).await.unwrap();
    let (n, status): (i64, i32) = sqlx::query_as(
        "SELECT count(*), max(status) FROM audit_log WHERE chain_id = '00000000-0000-0000-0000-000000000000' AND action = 'auth.login.failed'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(n, 1);
    assert_eq!(status, 401);
    let v = rigel_server::audit::verify(&pool, uuid::Uuid::nil())
        .await
        .unwrap();
    assert!(v.ok);
});

docker_test!(concurrent_appends_keep_the_chain_valid, async {
    let t = spawn_app().await;
    let a = t.user("a@example.com").await;
    let org = t.create_org(&a, "acme").await;
    let mut hs = Vec::new();
    for i in 0..12 {
        let app = t.app.clone();
        let a = a.clone();
        let org = org.clone();
        hs.push(tokio::spawn(async move {
            use tower::ServiceExt;
            let Auth::Session { cookie, csrf } = a else {
                unreachable!()
            };
            let req = axum::http::Request::builder()
                .method("POST")
                .uri(format!("/api/v1/orgs/{org}/teams"))
                .header("cookie", cookie)
                .header("x-csrf-token", csrf)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"name": format!("t{i}")}).to_string(),
                ))
                .unwrap();
            app.oneshot(req).await.unwrap().status()
        }));
    }
    for h in hs {
        assert_eq!(h.await.unwrap(), StatusCode::CREATED);
    }
    let v = t
        .get(&format!("/api/v1/orgs/{org}/audit/verify"), &a)
        .await
        .json();
    assert_eq!(v["ok"], true, "{v}");
    assert!(v["checked"].as_u64().unwrap() >= 13);
});

docker_test!(
    enforce_sso_requires_oidc_config_and_blocks_password_login,
    async {
        let t = spawn_app().await;
        let a = t.user("a@example.com").await;
        let org = t.create_org(&a, "acme").await;
        // Cannot lock yourself out of a nonexistent IdP.
        assert_eq!(
            t.patch(
                &format!("/api/v1/orgs/{org}"),
                &a,
                json!({"enforce_sso": true})
            )
            .await
            .status,
            StatusCode::CONFLICT
        );
        // Configure (secret stored encrypted, never returned).
        let put = t
        .put(&format!("/api/v1/orgs/{org}/oidc"), &a, json!({"issuer": "https://idp.example.com", "client_id": "cid", "client_secret": "super-secret-value"}))
        .await;
        assert_eq!(put.status, StatusCode::OK, "{}", put.text());
        assert!(!put.text().contains("super-secret-value"));
        assert!(
            !t.get(&format!("/api/v1/orgs/{org}/oidc"), &a)
                .await
                .text()
                .contains("super-secret-value")
        );
        let pool = sqlx::PgPool::connect(&t.db_url).await.unwrap();
        let enc: Vec<u8> = sqlx::query_scalar("SELECT client_secret_enc FROM org_oidc")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&enc).contains("super-secret-value"));
        // Insecure issuers are refused.
        assert_eq!(
            t.put(
                &format!("/api/v1/orgs/{org}/oidc"),
                &a,
                json!({"issuer": "http://idp.example.com", "client_id": "c", "client_secret": "s"})
            )
            .await
            .status,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            t.patch(
                &format!("/api/v1/orgs/{org}"),
                &a,
                json!({"enforce_sso": true})
            )
            .await
            .status,
            StatusCode::OK
        );
        // Password sessions are cut off for that org only; password login itself still
        // works (it is refused only for emails on a domain the org has verified).
        assert_eq!(
            t.get(&format!("/api/v1/orgs/{org}"), &a).await.status,
            StatusCode::FORBIDDEN
        );
        let again = t
            .login("a@example.com", "correct-horse-battery")
            .await
            .expect("password login still works");
        assert_eq!(
            t.get(&format!("/api/v1/orgs/{org}"), &again).await.status,
            StatusCode::FORBIDDEN
        );
    }
);
