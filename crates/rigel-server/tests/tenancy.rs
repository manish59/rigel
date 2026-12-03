//! Cross-tenant isolation: a principal of org B can never read, list, modify, delete
//! or enumerate anything of org A, on every org-scoped route. Docker-gated.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use serde_json::{Value, json};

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

struct World {
    t: TestApp,
    org_a: String,
    org_b: String,
    alice: Auth,
    bob: Auth,
    bob_admin_token: Auth,
    a_user: String,
    a_team: String,
    a_ws: String,
    a_invite: String,
    a_rule: String,
    b_user: String,
    b_team: String,
    b_ws: String,
    a_token_id: String,
}

async fn world() -> World {
    let t = spawn_app().await;
    let alice = t.user("alice@a.example").await;
    let bob = t.user("bob@b.example").await;
    let (devon, _) = (t.user("devon@a.example").await, ());
    let _ = t.user("invitee@a.example").await;
    let org_a = t.create_org(&alice, "org-a").await;
    let org_b = t.create_org(&bob, "org-b").await;
    t.add_member(&alice, &org_a, "devon@a.example", "member")
        .await;
    let a_user = t.user_id(&devon).await;
    let b_user = t.user_id(&bob).await;

    let r = t
        .post(
            &format!("/api/v1/orgs/{org_a}/teams"),
            &alice,
            json!({"name": "core"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let a_team = r.json()["id"].as_str().unwrap().to_string();
    let r = t
        .post(
            &format!("/api/v1/orgs/{org_b}/teams"),
            &bob,
            json!({"name": "core"}),
        )
        .await;
    let b_team = r.json()["id"].as_str().unwrap().to_string();
    let r = t
        .post(
            &format!("/api/v1/orgs/{org_a}/workspaces"),
            &alice,
            json!({"name": "secret-ws"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let a_ws = r.json()["id"].as_str().unwrap().to_string();
    let r = t
        .post(
            &format!("/api/v1/orgs/{org_b}/workspaces"),
            &bob,
            json!({"name": "b-ws"}),
        )
        .await;
    let b_ws = r.json()["id"].as_str().unwrap().to_string();
    t.put(
        &format!("/api/v1/orgs/{org_a}/teams/{a_team}/members/{a_user}"),
        &alice,
        json!({}),
    )
    .await;
    t.put(
        &format!("/api/v1/orgs/{org_a}/workspaces/{a_ws}/teams/{a_team}"),
        &alice,
        json!({"role": "editor"}),
    )
    .await;
    let _ = t
        .invite(&alice, &org_a, "invitee@a.example", "viewer")
        .await;
    let inv = t
        .get(&format!("/api/v1/orgs/{org_a}/invitations"), &alice)
        .await
        .json();
    let a_invite = inv[0]["id"].as_str().unwrap().to_string();
    // Creating a rule needs a GitHub sign-in; seed one directly.
    let a_rule = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO github_rules (id, org_id, github_org, role) VALUES ($1::uuid, $2::uuid, 'acme-a', 'viewer')",
    )
    .bind(&a_rule)
    .bind(&org_a)
    .execute(&t.st.db)
    .await
    .unwrap();
    t.verify_domain(&alice, &org_a, "a.example").await;
    let r = t
        .post(
            "/api/v1/tokens",
            &alice,
            json!({"name": "a", "scope": "admin"}),
        )
        .await;
    let a_token_id = r.json()["id"].as_str().unwrap().to_string();
    let bob_admin_token = t.token(&bob, "admin").await;
    World {
        t,
        org_a,
        org_b,
        alice,
        bob,
        bob_admin_token,
        a_user,
        a_team,
        a_ws,
        a_invite,
        a_rule,
        b_user,
        b_team,
        b_ws,
        a_token_id,
    }
}

type Case = (Method, &'static str, String, Option<Value>);

/// Every org-scoped route as `(method, route template, concrete path, body)`, aimed at
/// org A's resources. `foreign` puts org B's id in the path with org A's sub-resource
/// ids (a confused-deputy attempt) instead of org A's id.
fn cases(w: &World, foreign: bool) -> Vec<Case> {
    let a = if foreign { &w.org_b } else { &w.org_a };
    let (ws, team, user) = (&w.a_ws, &w.a_team, &w.a_user);
    let (inv, rule) = (&w.a_invite, &w.a_rule);
    let uid = "00000000-0000-4000-8000-000000000001";
    let o = |p: &str| format!("/api/v1/orgs/{a}{p}");
    use Method as M;
    vec![
        (M::GET, "/orgs/{org_id}", o(""), None),
        (
            M::PATCH,
            "/orgs/{org_id}",
            o(""),
            Some(json!({"name": "pwned"})),
        ),
        (M::GET, "/orgs/{org_id}/oidc", o("/oidc"), None),
        (M::DELETE, "/orgs/{org_id}/oidc", o("/oidc"), None),
        (
            M::GET,
            "/orgs/{org_id}/github-rules",
            o("/github-rules"),
            None,
        ),
        (
            M::POST,
            "/orgs/{org_id}/github-rules",
            o("/github-rules"),
            Some(json!({"github_org": "evil", "role": "admin"})),
        ),
        (
            M::POST,
            "/orgs/{org_id}/github-rules/sync",
            o("/github-rules/sync"),
            None,
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/github-rules/{id}",
            o(&format!("/github-rules/{rule}")),
            None,
        ),
        (M::GET, "/orgs/{org_id}/members", o("/members"), None),
        (
            M::POST,
            "/orgs/{org_id}/members",
            o("/members"),
            Some(json!({"email": "bob@b.example", "role": "owner"})),
        ),
        (
            M::PATCH,
            "/orgs/{org_id}/members/{user_id}",
            o(&format!("/members/{user}")),
            Some(json!({"role": "viewer"})),
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/members/{user_id}",
            o(&format!("/members/{user}")),
            None,
        ),
        (M::POST, "/orgs/{org_id}/leave", o("/leave"), None),
        (
            M::GET,
            "/orgs/{org_id}/invitations",
            o("/invitations"),
            None,
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/invitations/{id}",
            o(&format!("/invitations/{inv}")),
            None,
        ),
        (M::GET, "/orgs/{org_id}/domains", o("/domains"), None),
        (
            M::POST,
            "/orgs/{org_id}/domains",
            o("/domains"),
            Some(json!({"domain": "b.example"})),
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/domains/{domain}",
            o("/domains/a.example"),
            None,
        ),
        (
            M::POST,
            "/orgs/{org_id}/domains/{domain}/verify",
            o("/domains/a.example/verify"),
            None,
        ),
        (M::GET, "/orgs/{org_id}/teams", o("/teams"), None),
        (
            M::POST,
            "/orgs/{org_id}/teams",
            o("/teams"),
            Some(json!({"name": "x"})),
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/teams/{team_id}",
            o(&format!("/teams/{team}")),
            None,
        ),
        (
            M::PUT,
            "/orgs/{org_id}/teams/{team_id}/members/{user_id}",
            o(&format!("/teams/{team}/members/{}", w.b_user)),
            Some(json!({})),
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/teams/{team_id}/members/{user_id}",
            o(&format!("/teams/{team}/members/{user}")),
            None,
        ),
        (M::GET, "/orgs/{org_id}/workspaces", o("/workspaces"), None),
        (
            M::POST,
            "/orgs/{org_id}/workspaces",
            o("/workspaces"),
            Some(json!({"name": "x"})),
        ),
        (
            M::GET,
            "/orgs/{org_id}/workspaces/{ws_id}",
            o(&format!("/workspaces/{ws}")),
            None,
        ),
        (
            M::PATCH,
            "/orgs/{org_id}/workspaces/{ws_id}",
            o(&format!("/workspaces/{ws}")),
            Some(json!({"name": "pwned", "description": "pwned"})),
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/workspaces/{ws_id}",
            o(&format!("/workspaces/{ws}")),
            None,
        ),
        (
            M::PUT,
            "/orgs/{org_id}/workspaces/{ws_id}/members/{user_id}",
            o(&format!("/workspaces/{ws}/members/{}", w.b_user)),
            Some(json!({"role": "editor"})),
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/workspaces/{ws_id}/members/{user_id}",
            o(&format!("/workspaces/{ws}/members/{user}")),
            None,
        ),
        (
            M::PUT,
            "/orgs/{org_id}/workspaces/{ws_id}/teams/{team_id}",
            o(&format!("/workspaces/{ws}/teams/{}", w.b_team)),
            Some(json!({"role": "editor"})),
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/workspaces/{ws_id}/teams/{team_id}",
            o(&format!("/workspaces/{ws}/teams/{team}")),
            None,
        ),
        (
            M::GET,
            "/orgs/{org_id}/workspaces/{ws_id}/grants/{kind}/{resource_id}",
            o(&format!("/workspaces/{ws}/grants/collection/{uid}")),
            None,
        ),
        (
            M::PUT,
            "/orgs/{org_id}/workspaces/{ws_id}/grants/{kind}/{resource_id}/{grantee_kind}/{grantee_id}",
            o(&format!(
                "/workspaces/{ws}/grants/collection/{uid}/user/{}",
                w.b_user
            )),
            Some(json!({"role": "editor"})),
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/workspaces/{ws_id}/grants/{kind}/{resource_id}/{grantee_kind}/{grantee_id}",
            o(&format!(
                "/workspaces/{ws}/grants/collection/{uid}/user/{user}"
            )),
            None,
        ),
        (
            M::GET,
            "/orgs/{org_id}/runners/{runner_id}/grants",
            o(&format!("/runners/{uid}/grants")),
            None,
        ),
        (
            M::PUT,
            "/orgs/{org_id}/runners/{runner_id}/grants/{grantee_kind}/{grantee_id}",
            o(&format!("/runners/{uid}/grants/user/{}", w.b_user)),
            Some(json!({"role": "editor"})),
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/runners/{runner_id}/grants/{grantee_kind}/{grantee_id}",
            o(&format!("/runners/{uid}/grants/user/{user}")),
            None,
        ),
        (M::GET, "/orgs/{org_id}/audit", o("/audit"), None),
        (
            M::GET,
            "/orgs/{org_id}/audit/verify",
            o("/audit/verify"),
            None,
        ),
        (
            M::GET,
            "/orgs/{org_id}/audit/export",
            o("/audit/export"),
            None,
        ),
        (
            M::GET,
            "/orgs/{org_id}/audit/search",
            o("/audit/search"),
            None,
        ),
        (
            M::GET,
            "/orgs/{org_id}/audit/events",
            o("/audit/events"),
            None,
        ),
        (M::GET, "/orgs/{org_id}/siem/sinks", o("/siem/sinks"), None),
        (
            M::POST,
            "/orgs/{org_id}/siem/sinks",
            o("/siem/sinks"),
            Some(json!({"kind": "otlp", "name": "x", "config": {"url": "https://x.example"}})),
        ),
        (
            M::PATCH,
            "/orgs/{org_id}/siem/sinks/{sink_id}",
            o("/siem/sinks/00000000-0000-4000-8000-000000000001"),
            Some(json!({"enabled": false})),
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/siem/sinks/{sink_id}",
            o("/siem/sinks/00000000-0000-4000-8000-000000000001"),
            None,
        ),
        (
            M::POST,
            "/orgs/{org_id}/siem/sinks/{sink_id}/test",
            o("/siem/sinks/00000000-0000-4000-8000-000000000001/test"),
            None,
        ),
        (
            M::GET,
            "/orgs/{org_id}/siem/dead-letters",
            o("/siem/dead-letters"),
            None,
        ),
        (
            M::POST,
            "/orgs/{org_id}/siem/dead-letters/requeue",
            o("/siem/dead-letters/requeue"),
            Some(json!({})),
        ),
        (M::GET, "/orgs/{org_id}/retention", o("/retention"), None),
        (
            M::PUT,
            "/orgs/{org_id}/retention",
            o("/retention"),
            Some(json!({"audit_days": 30})),
        ),
        (
            M::PUT,
            "/orgs/{org_id}/retention/legal-hold",
            o("/retention/legal-hold"),
            Some(json!({"reason": "x"})),
        ),
        (
            M::DELETE,
            "/orgs/{org_id}/retention/legal-hold",
            o("/retention/legal-hold"),
            None,
        ),
        (
            M::POST,
            "/orgs/{org_id}/retention/purge",
            o("/retention/purge"),
            None,
        ),
        (
            M::GET,
            "/orgs/{org_id}/secret-scan/policy",
            o("/secret-scan/policy"),
            None,
        ),
        (
            M::PUT,
            "/orgs/{org_id}/secret-scan/policy",
            o("/secret-scan/policy"),
            Some(json!({"mode": "off"})),
        ),
        (
            M::POST,
            "/orgs/{org_id}/secret-scan",
            o("/secret-scan"),
            Some(json!({"files": []})),
        ),
    ]
}

/// Org-scoped route templates declared in the router, from the source.
fn declared_org_routes() -> Vec<String> {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/app.rs")).unwrap();
    let mut out = Vec::new();
    for part in src.split('"') {
        if part.starts_with("/orgs/{org_id}") {
            out.push(part.trim_start_matches('/').to_string());
        }
    }
    out
}

fn is_hidden(status: StatusCode) -> bool {
    // Existence hiding: outsiders get 404; a body-validation 400 may precede only for
    // grantee checks that run after authorization (never reached by an outsider).
    status == StatusCode::NOT_FOUND
}

docker_test!(every_org_route_is_unreachable_from_another_org, async {
    let w = world().await;
    // The table must cover every org-scoped route declared in the router.
    let table = cases(&w, false);
    for declared in declared_org_routes() {
        assert!(
            table
                .iter()
                .any(|(_, tpl, _, _)| tpl.trim_start_matches('/') == declared),
            "tenancy table is missing route /{declared}"
        );
    }
    for foreign in [false, true] {
        for who in [&w.bob, &w.bob_admin_token] {
            for (m, tpl, path, body) in cases(&w, foreign) {
                // Confused-deputy mode: org B's own id with org A's sub-resource ids.
                // Routes without a sub-resource (or on runners, which are just ids)
                // legitimately act on org B, so only the rest apply.
                if foreign && (tpl.matches('{').count() < 2 || tpl.contains("/runners/")) {
                    continue;
                }
                let r = w.t.req(m.clone(), &path, who, body).await;
                // Leaving needs an interactive session: tokens are refused up front,
                // before any org lookup, so nothing about org A is revealed.
                let token_leave = tpl.ends_with("/leave") && matches!(who, Auth::Bearer(_));
                assert!(
                    is_hidden(r.status) || (token_leave && r.status == StatusCode::FORBIDDEN),
                    "{m} {tpl} (foreign={foreign}) -> {} {}",
                    r.status,
                    r.text()
                );
                let text = r.text();
                for secret in [
                    w.a_ws.as_str(),
                    w.a_team.as_str(),
                    w.a_user.as_str(),
                    "alice@a.example",
                    "secret-ws",
                    "devon@",
                ] {
                    assert!(!text.contains(secret), "{m} {tpl} leaked {secret}: {text}");
                }
            }
        }
    }

    // Org A is exactly as it was.
    let a = &w.org_a;
    let members =
        w.t.get(&format!("/api/v1/orgs/{a}/members"), &w.alice)
            .await
            .json();
    assert_eq!(members.as_array().unwrap().len(), 2);
    assert!(!members.to_string().contains("bob@b.example"));
    let ws =
        w.t.get(&format!("/api/v1/orgs/{a}/workspaces/{}", w.a_ws), &w.alice)
            .await
            .json();
    assert_eq!(ws["name"], "secret-ws");
    assert_eq!(ws["description"], "");
    let teams =
        w.t.get(&format!("/api/v1/orgs/{a}/teams"), &w.alice)
            .await
            .json();
    assert_eq!(teams.as_array().unwrap().len(), 1);
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{a}/invitations"), &w.alice)
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{a}/github-rules"), &w.alice)
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{a}"), &w.alice).await.json()["name"],
        "org-a"
    );
    // Org B was not polluted by the foreign-id attempts either.
    let bm =
        w.t.get(&format!("/api/v1/orgs/{}/members", w.org_b), &w.bob)
            .await
            .json();
    assert_eq!(bm.as_array().unwrap().len(), 1);
    // None of Bob's probing landed in Org A's audit chain.
    let audit =
        w.t.get(&format!("/api/v1/orgs/{a}/audit/export"), &w.alice)
            .await
            .text();
    assert!(
        !audit.contains("bob@b.example"),
        "outsider activity leaked into the org audit chain"
    );
});

docker_test!(org_id_in_the_path_is_checked_against_the_principal, async {
    let w = world().await;
    // Bob is a member of B only; A's id with B-owned sub-resources and vice versa fail.
    let (a, b) = (&w.org_a, &w.org_b);
    for (path, m) in [
        (
            format!("/api/v1/orgs/{b}/workspaces/{}", w.a_ws),
            Method::GET,
        ),
        (
            format!("/api/v1/orgs/{b}/teams/{}", w.a_team),
            Method::DELETE,
        ),
        (
            format!("/api/v1/orgs/{a}/workspaces/{}", w.b_ws),
            Method::GET,
        ),
    ] {
        let r = w.t.req(m.clone(), &path, &w.bob, None).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{m} {path}");
    }
    // Alice (owner of A) cannot reach B's resources through A's id either.
    for path in [
        format!("/api/v1/orgs/{a}/workspaces/{}", w.b_ws),
        format!("/api/v1/orgs/{a}/workspaces/{}/teams/{}", w.a_ws, w.b_team),
    ] {
        let m = if path.contains("/teams/") {
            Method::PUT
        } else {
            Method::GET
        };
        let r =
            w.t.req(m, &path, &w.alice, Some(json!({"role": "viewer"})))
                .await;
        assert!(
            r.status == StatusCode::NOT_FOUND || r.status == StatusCode::BAD_REQUEST,
            "{path} {}",
            r.status
        );
    }
    // Grantees must belong to the org in the path.
    let r =
        w.t.put(
            &format!(
                "/api/v1/orgs/{a}/workspaces/{}/grants/collection/{}/user/{}",
                w.a_ws,
                uuid::Uuid::new_v4(),
                w.b_user
            ),
            &w.alice,
            json!({"role": "viewer"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // A's user cannot be added to B's team.
    let r =
        w.t.put(
            &format!("/api/v1/orgs/{b}/teams/{}/members/{}", w.b_team, w.a_user),
            &w.bob,
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
});

docker_test!(account_scoped_routes_do_not_cross_tenants, async {
    let w = world().await;
    // Another tenant's token id cannot be revoked or seen.
    let r =
        w.t.delete(&format!("/api/v1/tokens/{}", w.a_token_id), &w.bob)
            .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let list = w.t.get("/api/v1/tokens", &w.bob).await.text();
    assert!(!list.contains(&w.a_token_id));
    // Still usable by its owner.
    assert_eq!(
        w.t.get("/api/v1/tokens", &w.alice).await.status,
        StatusCode::OK
    );
    assert!(
        w.t.get("/api/v1/tokens", &w.alice)
            .await
            .text()
            .contains(&w.a_token_id)
    );
    // Invitations addressed to another tenant's user are invisible and untouchable.
    let mine = w.t.get("/api/v1/invitations", &w.bob).await;
    assert_eq!(mine.json().as_array().unwrap().len(), 0);
    let r =
        w.t.post(
            &format!("/api/v1/invitations/{}/decline", w.a_invite),
            &w.bob,
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r =
        w.t.post(
            "/api/v1/invitations/accept",
            &w.bob,
            json!({"token": "not-a-real-secret"}),
        )
        .await;
    assert!(r.status.is_client_error());
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{}/invitations", w.org_a), &w.alice)
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        1,
        "invitation must still be pending"
    );
    // Org listing and identity show only the caller's own orgs.
    let orgs = w.t.get("/api/v1/orgs", &w.bob).await.text();
    assert!(!orgs.contains(&w.org_a));
    let me = w.t.get("/api/v1/auth/me", &w.bob).await.text();
    assert!(!me.contains(&w.org_a));
    // Leaving an org you are not in changes nothing.
    let _ =
        w.t.post(
            &format!("/api/v1/orgs/{}/leave", w.org_a),
            &w.bob,
            json!({}),
        )
        .await;
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{}/members", w.org_a), &w.alice)
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        2
    );
});

docker_test!(unauthenticated_requests_never_reach_org_data, async {
    let w = world().await;
    for foreign in [false] {
        for (m, tpl, path, body) in cases(&w, foreign) {
            let r = w.t.req(m.clone(), &path, &Auth::None, body).await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{m} {tpl}");
        }
    }
});
