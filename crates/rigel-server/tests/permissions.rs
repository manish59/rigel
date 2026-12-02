//! Roles, the permission matrix over HTTP, team-admin elevation and per-resource
//! grants. Docker-gated.

mod common;

use axum::http::StatusCode;
use common::*;
use rigel_server::app::AuditSlot;
use rigel_server::auth::{AuthCtx, Via};
use rigel_server::rbac::{self, Action, Forbidden, GrantKind, ResourceRef, Scope};
use serde_json::json;
use uuid::Uuid;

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

struct Team {
    t: TestApp,
    org: String,
    owner: Auth,
    admin: Auth,
    tadm: Auth,
    dev: Auth,
    viewer: Auth,
    auditor: Auth,
    svc: Auth,
}

async fn team() -> Team {
    let t = spawn_app().await;
    let owner = t.user("owner@x.example").await;
    let org = t.create_org(&owner, "acme").await;
    let mut out = Vec::new();
    for (email, role) in [
        ("admin@x.example", "admin"),
        ("tadm@x.example", "team_admin"),
        // The legacy `member` name and the `developer` alias are the same role.
        ("dev@x.example", "developer"),
        ("viewer@x.example", "viewer"),
        ("auditor@x.example", "auditor"),
        ("svc@x.example", "service_account"),
    ] {
        out.push(t.user(email).await);
        t.add_member(&owner, &org, email, role).await;
    }
    let mut it = out.into_iter();
    Team {
        t,
        org,
        owner,
        admin: it.next().unwrap(),
        tadm: it.next().unwrap(),
        dev: it.next().unwrap(),
        viewer: it.next().unwrap(),
        auditor: it.next().unwrap(),
        svc: it.next().unwrap(),
    }
}

fn st(r: &Resp) -> StatusCode {
    r.status
}

docker_test!(role_names_normalise_and_new_roles_are_assignable, async {
    let w = team().await;
    let members =
        w.t.get(&format!("/api/v1/orgs/{}/members", w.org), &w.owner)
            .await
            .json();
    let roles: Vec<&str> = members
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    for r in [
        "owner",
        "admin",
        "team_admin",
        "member",
        "viewer",
        "auditor",
        "service_account",
    ] {
        assert!(roles.contains(&r), "{r} missing from {roles:?}");
    }
    // `developer` is accepted as an alias and stored as the legacy name.
    assert_eq!(roles.iter().filter(|r| **r == "member").count(), 1);
    // Unknown roles are rejected.
    w.t.user("x@x.example").await;
    let r =
        w.t.post(
            &format!("/api/v1/orgs/{}/members", w.org),
            &w.owner,
            json!({"email": "x@x.example", "role": "root"}),
        )
        .await;
    assert!(r.status.is_client_error());
});

docker_test!(matrix_over_http_for_auditor_viewer_developer, async {
    let w = team().await;
    let o = &w.org;
    // Auditor: audit and metadata only.
    assert_eq!(
        st(&w
            .t
            .get(&format!("/api/v1/orgs/{o}/audit"), &w.auditor)
            .await),
        StatusCode::OK
    );
    assert_eq!(
        st(&w
            .t
            .get(&format!("/api/v1/orgs/{o}/members"), &w.auditor)
            .await),
        StatusCode::OK
    );
    assert_eq!(
        st(&w
            .t
            .get(&format!("/api/v1/orgs/{o}/workspaces"), &w.auditor)
            .await),
        StatusCode::OK
    );
    for who in [&w.auditor, &w.viewer] {
        assert_eq!(
            st(&w
                .t
                .post(
                    &format!("/api/v1/orgs/{o}/workspaces"),
                    who,
                    json!({"name": "no"})
                )
                .await),
            StatusCode::FORBIDDEN
        );
    }
    // Viewer and developer cannot read the audit log; developer and viewer differ on create.
    for who in [&w.viewer, &w.dev, &w.tadm, &w.svc] {
        assert_eq!(
            st(&w.t.get(&format!("/api/v1/orgs/{o}/audit"), who).await),
            StatusCode::FORBIDDEN
        );
    }
    let r =
        w.t.post(
            &format!("/api/v1/orgs/{o}/workspaces"),
            &w.dev,
            json!({"name": "dev-ws"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let dev_ws = r.json()["id"].as_str().unwrap().to_string();
    let r =
        w.t.post(
            &format!("/api/v1/orgs/{o}/workspaces"),
            &w.owner,
            json!({"name": "ops"}),
        )
        .await;
    let ops = r.json()["id"].as_str().unwrap().to_string();

    // Viewers and auditors see every workspace but cannot edit it.
    for who in [&w.viewer, &w.auditor] {
        assert_eq!(
            st(&w
                .t
                .get(&format!("/api/v1/orgs/{o}/workspaces/{ops}"), who)
                .await),
            StatusCode::OK
        );
        assert_eq!(
            st(&w
                .t
                .patch(
                    &format!("/api/v1/orgs/{o}/workspaces/{ops}"),
                    who,
                    json!({"description": "x"})
                )
                .await),
            StatusCode::FORBIDDEN
        );
    }
    // A developer needs a grant to even see a workspace they were not given.
    assert_eq!(
        st(&w
            .t
            .get(&format!("/api/v1/orgs/{o}/workspaces/{ops}"), &w.dev)
            .await),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        st(&w
            .t
            .get(&format!("/api/v1/orgs/{o}/workspaces/{dev_ws}"), &w.dev)
            .await),
        StatusCode::OK
    );

    // A grant can only narrow: an editor grant does not let a viewer or auditor write.
    let viewer_id = w.t.user_id(&w.viewer).await;
    let r =
        w.t.put(
            &format!("/api/v1/orgs/{o}/workspaces/{ops}/members/{viewer_id}"),
            &w.owner,
            json!({"role": "editor"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert_eq!(
        st(&w
            .t
            .patch(
                &format!("/api/v1/orgs/{o}/workspaces/{ops}"),
                &w.viewer,
                json!({"description": "x"})
            )
            .await),
        StatusCode::FORBIDDEN,
        "viewer + editor grant must stay read-only"
    );
    // ...and a viewer grant caps a developer.
    let dev_id = w.t.user_id(&w.dev).await;
    w.t.put(
        &format!("/api/v1/orgs/{o}/workspaces/{ops}/members/{dev_id}"),
        &w.owner,
        json!({"role": "viewer"}),
    )
    .await;
    assert_eq!(
        st(&w
            .t
            .get(&format!("/api/v1/orgs/{o}/workspaces/{ops}"), &w.dev)
            .await),
        StatusCode::OK
    );
    assert_eq!(
        st(&w
            .t
            .patch(
                &format!("/api/v1/orgs/{o}/workspaces/{ops}"),
                &w.dev,
                json!({"description": "x"})
            )
            .await),
        StatusCode::FORBIDDEN
    );
    // Workspace admin cannot be granted to a single user.
    let r =
        w.t.put(
            &format!("/api/v1/orgs/{o}/workspaces/{ops}/members/{dev_id}"),
            &w.owner,
            json!({"role": "admin"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // Deleting a workspace is owner/admin only.
    assert_eq!(
        st(&w
            .t
            .delete(&format!("/api/v1/orgs/{o}/workspaces/{dev_ws}"), &w.dev)
            .await),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        st(&w
            .t
            .delete(&format!("/api/v1/orgs/{o}/workspaces/{dev_ws}"), &w.admin)
            .await),
        StatusCode::NO_CONTENT
    );
});

docker_test!(service_account_is_token_only_and_scope_limited, async {
    let w = team().await;
    let o = &w.org;
    // An interactive session is never a service account's.
    assert_eq!(
        st(&w.t.get(&format!("/api/v1/orgs/{o}"), &w.svc).await),
        StatusCode::FORBIDDEN
    );
    let read = w.t.token(&w.svc, "read").await;
    assert_eq!(
        st(&w.t.get(&format!("/api/v1/orgs/{o}"), &read).await),
        StatusCode::OK
    );
    assert_eq!(
        st(&w.t.get(&format!("/api/v1/orgs/{o}/members"), &read).await),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        st(&w.t.get(&format!("/api/v1/orgs/{o}/audit"), &read).await),
        StatusCode::FORBIDDEN
    );
    let admin_tok = w.t.token(&w.svc, "admin").await;
    // Even an admin-scoped token cannot exceed the role.
    assert_eq!(
        st(&w
            .t
            .get(&format!("/api/v1/orgs/{o}/audit"), &admin_tok)
            .await),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        st(&w
            .t
            .post(
                &format!("/api/v1/orgs/{o}/workspaces"),
                &admin_tok,
                json!({"name": "x"})
            )
            .await),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        st(&w
            .t
            .patch(
                &format!("/api/v1/orgs/{o}"),
                &admin_tok,
                json!({"name": "x"})
            )
            .await),
        StatusCode::FORBIDDEN
    );
});

docker_test!(
    team_admin_manages_own_team_and_is_elevated_per_workspace,
    async {
        let w = team().await;
        let o = &w.org;
        let mk = |name: &'static str| {
            let (t, o, owner) = (&w.t, &w.org, &w.owner);
            async move {
                let r = t
                    .post(
                        &format!("/api/v1/orgs/{o}/teams"),
                        owner,
                        json!({"name": name}),
                    )
                    .await;
                r.json()["id"].as_str().unwrap().to_string()
            }
        };
        let (t1, t2) = (mk("one").await, mk("two").await);
        let (tadm_id, dev_id, viewer_id) = (
            w.t.user_id(&w.tadm).await,
            w.t.user_id(&w.dev).await,
            w.t.user_id(&w.viewer).await,
        );
        for (team, user) in [(&t1, &tadm_id), (&t1, &dev_id)] {
            w.t.put(
                &format!("/api/v1/orgs/{o}/teams/{team}/members/{user}"),
                &w.owner,
                json!({}),
            )
            .await;
        }
        // Own team: yes. Other team and org-level team management: no.
        assert_eq!(
            st(&w
                .t
                .put(
                    &format!("/api/v1/orgs/{o}/teams/{t1}/members/{viewer_id}"),
                    &w.tadm,
                    json!({})
                )
                .await),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            st(&w
                .t
                .delete(
                    &format!("/api/v1/orgs/{o}/teams/{t1}/members/{viewer_id}"),
                    &w.tadm
                )
                .await),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            st(&w
                .t
                .put(
                    &format!("/api/v1/orgs/{o}/teams/{t2}/members/{viewer_id}"),
                    &w.tadm,
                    json!({})
                )
                .await),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            st(&w
                .t
                .post(
                    &format!("/api/v1/orgs/{o}/teams"),
                    &w.tadm,
                    json!({"name": "x"})
                )
                .await),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            st(&w
                .t
                .delete(&format!("/api/v1/orgs/{o}/teams/{t1}"), &w.tadm)
                .await),
            StatusCode::FORBIDDEN
        );
        // A developer cannot manage even their own team.
        assert_eq!(
            st(&w
                .t
                .put(
                    &format!("/api/v1/orgs/{o}/teams/{t1}/members/{viewer_id}"),
                    &w.dev,
                    json!({})
                )
                .await),
            StatusCode::FORBIDDEN
        );

        // Two workspaces; only org admins elevate a team to workspace admin.
        let ws = |name: &'static str| {
            let (t, o, owner) = (&w.t, &w.org, &w.owner);
            async move {
                let r = t
                    .post(
                        &format!("/api/v1/orgs/{o}/workspaces"),
                        owner,
                        json!({"name": name}),
                    )
                    .await;
                r.json()["id"].as_str().unwrap().to_string()
            }
        };
        let (wa, wb) = (ws("alpha").await, ws("beta").await);
        for wsid in [&wa, &wb] {
            let role = if wsid == &wa { "admin" } else { "editor" };
            let r =
                w.t.put(
                    &format!("/api/v1/orgs/{o}/workspaces/{wsid}/teams/{t1}"),
                    &w.owner,
                    json!({"role": role}),
                )
                .await;
            assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
        }
        // team_admin cannot hand out admin themselves.
        assert_eq!(
            st(&w
                .t
                .put(
                    &format!("/api/v1/orgs/{o}/workspaces/{wa}/teams/{t2}"),
                    &w.tadm,
                    json!({"role": "admin"})
                )
                .await),
            StatusCode::FORBIDDEN
        );
        // Elevated on alpha: may rename and manage grants, but not delete.
        assert_eq!(
            st(&w
                .t
                .patch(
                    &format!("/api/v1/orgs/{o}/workspaces/{wa}"),
                    &w.tadm,
                    json!({"name": "alpha2"})
                )
                .await),
            StatusCode::OK
        );
        assert_eq!(
            st(&w
                .t
                .put(
                    &format!("/api/v1/orgs/{o}/workspaces/{wa}/members/{viewer_id}"),
                    &w.tadm,
                    json!({"role": "viewer"})
                )
                .await),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            st(&w
                .t
                .delete(&format!("/api/v1/orgs/{o}/workspaces/{wa}"), &w.tadm)
                .await),
            StatusCode::FORBIDDEN
        );
        // Not elevated on beta (editor only): no rename, no grants.
        assert_eq!(
            st(&w
                .t
                .patch(
                    &format!("/api/v1/orgs/{o}/workspaces/{wb}"),
                    &w.tadm,
                    json!({"name": "beta2"})
                )
                .await),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            st(&w
                .t
                .put(
                    &format!("/api/v1/orgs/{o}/workspaces/{wb}/members/{viewer_id}"),
                    &w.tadm,
                    json!({"role": "viewer"})
                )
                .await),
            StatusCode::FORBIDDEN
        );
        // The same team grant does not elevate a plain developer in that team.
        assert_eq!(
            st(&w
                .t
                .patch(
                    &format!("/api/v1/orgs/{o}/workspaces/{wa}"),
                    &w.dev,
                    json!({"name": "hax"})
                )
                .await),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            st(&w
                .t
                .patch(
                    &format!("/api/v1/orgs/{o}/workspaces/{wa}"),
                    &w.dev,
                    json!({"description": "ok"})
                )
                .await),
            StatusCode::OK
        );
    }
);

fn principal(id: &str, email: &str, via: Via) -> AuthCtx {
    AuthCtx {
        user_id: id.parse().unwrap(),
        email: email.into(),
        name: email.into(),
        via,
        slot: AuditSlot::default(),
    }
}

fn session() -> Via {
    Via::Session {
        auth_method: "password".into(),
        oidc_issuer: None,
        oidc_org: None,
        csrf: String::new(),
    }
}

fn token(scope: Scope) -> Via {
    Via::Token {
        id: Uuid::new_v4(),
        scope,
        prefix: "rgl_test".into(),
        auth_method: "password".into(),
        oidc_issuer: None,
        oidc_org: None,
    }
}

docker_test!(resource_grants_narrow_collections_and_runners, async {
    let w = team().await;
    let o = &w.org;
    let org: Uuid = o.parse().unwrap();
    let r =
        w.t.post(
            &format!("/api/v1/orgs/{o}/workspaces"),
            &w.owner,
            json!({"name": "w"}),
        )
        .await;
    let wsid = r.json()["id"].as_str().unwrap().to_string();
    let ws: Uuid = wsid.parse().unwrap();
    let ids = |who: &Auth| {
        let t = &w.t;
        let who = who.clone();
        async move { t.user_id(&who).await }
    };
    let (dev_id, viewer_id, tadm_id, svc_id, aud_id, admin_id) = (
        ids(&w.dev).await,
        ids(&w.viewer).await,
        ids(&w.tadm).await,
        ids(&w.svc).await,
        ids(&w.auditor).await,
        ids(&w.admin).await,
    );
    // dev and team_admin hold editor on the workspace; the viewer is org-wide read-only.
    for u in [&dev_id, &tadm_id] {
        w.t.put(
            &format!("/api/v1/orgs/{o}/workspaces/{wsid}/members/{u}"),
            &w.owner,
            json!({"role": "editor"}),
        )
        .await;
    }
    let sys = |id: &str, email: &str, via| principal(id, email, via);
    let dev = sys(&dev_id, "dev@x.example", session());
    let viewer = sys(&viewer_id, "viewer@x.example", session());
    let tadm = sys(&tadm_id, "tadm@x.example", session());
    let auditor = sys(&aud_id, "auditor@x.example", session());
    let admin = sys(&admin_id, "admin@x.example", session());
    let svc_session = sys(&svc_id, "svc@x.example", session());
    let svc_read = sys(&svc_id, "svc@x.example", token(Scope::Read));
    let svc_write = sys(&svc_id, "svc@x.example", token(Scope::Write));

    let coll = Uuid::new_v4();
    let res = ResourceRef::Collection { org, ws, id: coll };
    let ok = |a: Action, who: &AuthCtx| {
        let (st, res) = (w.t.st.clone(), res);
        let who = who.clone();
        async move { rbac::authorize(&st, &who, a, &res).await }
    };

    // Unrestricted resource: workspace level decides.
    assert!(ok(Action::CollectionWrite, &dev).await.is_ok());
    assert!(ok(Action::CollectionRun, &dev).await.is_ok());
    assert!(ok(Action::CollectionRead, &viewer).await.is_ok());
    assert!(matches!(
        ok(Action::CollectionWrite, &viewer).await,
        Err(Forbidden::Denied(_))
    ));
    assert!(matches!(
        ok(Action::CollectionRun, &viewer).await,
        Err(Forbidden::Denied(_))
    ));
    // Auditors never read content, but see secret metadata.
    assert!(matches!(
        ok(Action::CollectionRead, &auditor).await,
        Err(Forbidden::Denied(_))
    ));
    assert!(ok(Action::SecretRead, &auditor).await.is_ok());
    // Service accounts: session refused; token scope narrows further.
    assert!(matches!(
        ok(Action::CollectionRead, &svc_session).await,
        Err(Forbidden::Denied(_))
    ));
    assert!(matches!(
        ok(Action::CollectionRun, &svc_read).await,
        Err(Forbidden::Denied(_))
    ));
    // (no workspace grant yet: invisible)
    assert!(matches!(
        ok(Action::CollectionRun, &svc_write).await,
        Err(Forbidden::NotFound)
    ));
    w.t.put(
        &format!("/api/v1/orgs/{o}/workspaces/{wsid}/members/{svc_id}"),
        &w.owner,
        json!({"role": "editor"}),
    )
    .await;
    assert!(ok(Action::CollectionRun, &svc_write).await.is_ok());
    assert!(ok(Action::CollectionRead, &svc_read).await.is_ok());
    // A foreign org in the reference is a 404, whatever the ids.
    let other = ResourceRef::Collection {
        org: Uuid::new_v4(),
        ws,
        id: coll,
    };
    assert!(matches!(
        rbac::authorize(&w.t.st, &dev, Action::CollectionRead, &other).await,
        Err(Forbidden::NotFound)
    ));
    let wrong_ws = ResourceRef::Collection {
        org,
        ws: Uuid::new_v4(),
        id: coll,
    };
    assert!(matches!(
        rbac::authorize(&w.t.st, &admin, Action::CollectionRead, &wrong_ws).await,
        Err(Forbidden::NotFound)
    ));

    // Grant the collection to the viewer only: it becomes restricted.
    let base = format!("/api/v1/orgs/{o}/workspaces/{wsid}/grants/collection/{coll}");
    let r =
        w.t.put(
            &format!("{base}/user/{viewer_id}"),
            &w.owner,
            json!({"role": "editor"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    // Hidden from the developer without a grant (404), still open to owner/admin.
    assert!(matches!(
        ok(Action::CollectionRead, &dev).await,
        Err(Forbidden::NotFound)
    ));
    assert!(matches!(
        ok(Action::CollectionWrite, &dev).await,
        Err(Forbidden::NotFound)
    ));
    assert!(ok(Action::CollectionWrite, &admin).await.is_ok());
    // The viewer's editor grant cannot exceed their org role.
    assert!(ok(Action::CollectionRead, &viewer).await.is_ok());
    assert!(matches!(
        ok(Action::CollectionWrite, &viewer).await,
        Err(Forbidden::Denied(_))
    ));
    // A viewer grant for a developer narrows an editor workspace role to read.
    w.t.put(
        &format!("{base}/user/{dev_id}"),
        &w.owner,
        json!({"role": "viewer"}),
    )
    .await;
    assert!(ok(Action::CollectionRead, &dev).await.is_ok());
    assert!(matches!(
        ok(Action::CollectionWrite, &dev).await,
        Err(Forbidden::Denied(_))
    ));
    // A team grant works through membership; the team_admin is not in it.
    assert!(matches!(
        ok(Action::CollectionRead, &tadm).await,
        Err(Forbidden::NotFound)
    ));
    // Who manages grants: admins yes, developers no.
    assert_eq!(st(&w.t.get(&base, &w.dev).await), StatusCode::FORBIDDEN);
    assert_eq!(st(&w.t.get(&base, &w.admin).await), StatusCode::OK);
    assert_eq!(
        w.t.get(&base, &w.owner)
            .await
            .json()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // Grantee must be an org member; `admin` is not a resource role; unknown kind is 404.
    let outsider = w.t.user("out@y.example").await;
    let out_id = w.t.user_id(&outsider).await;
    assert_eq!(
        st(&w
            .t
            .put(
                &format!("{base}/user/{out_id}"),
                &w.owner,
                json!({"role": "viewer"})
            )
            .await),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        st(&w
            .t
            .put(
                &format!("{base}/user/{dev_id}"),
                &w.owner,
                json!({"role": "admin"})
            )
            .await),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        st(&w
            .t
            .put(
                &format!("/api/v1/orgs/{o}/workspaces/{wsid}/grants/runner/{coll}/user/{dev_id}"),
                &w.owner,
                json!({"role": "viewer"})
            )
            .await),
        StatusCode::NOT_FOUND
    );
    // Revoking the last grants lifts the restriction.
    for u in [&viewer_id, &dev_id] {
        assert_eq!(
            st(&w.t.delete(&format!("{base}/user/{u}"), &w.owner).await),
            StatusCode::NO_CONTENT
        );
    }
    assert!(ok(Action::CollectionWrite, &dev).await.is_ok());

    // Purge removes everything (used when a resource is deleted).
    w.t.put(
        &format!("{base}/user/{dev_id}"),
        &w.owner,
        json!({"role": "viewer"}),
    )
    .await;
    assert_eq!(
        rbac::grants::purge(&w.t.st.db, org, GrantKind::Collection, coll)
            .await
            .unwrap(),
        1
    );
    assert!(ok(Action::CollectionWrite, &dev).await.is_ok());

    // Runners: org-level, restricted to the grantee once any grant exists.
    let runner = Uuid::new_v4();
    let rres = ResourceRef::Runner { org, id: runner };
    let run = |a: Action, who: &AuthCtx| {
        let (st, who) = (w.t.st.clone(), who.clone());
        async move { rbac::authorize(&st, &who, a, &rres).await }
    };
    assert!(run(Action::RunnerUse, &dev).await.is_ok());
    assert!(matches!(
        run(Action::RunnerUse, &viewer).await,
        Err(Forbidden::Denied(_))
    ));
    assert!(matches!(
        run(Action::RunnerManage, &dev).await,
        Err(Forbidden::Denied(_))
    ));
    let rb = format!("/api/v1/orgs/{o}/runners/{runner}/grants");
    assert_eq!(
        st(&w
            .t
            .put(
                &format!("{rb}/user/{tadm_id}"),
                &w.owner,
                json!({"role": "editor"})
            )
            .await),
        StatusCode::NO_CONTENT
    );
    assert!(matches!(
        run(Action::RunnerUse, &dev).await,
        Err(Forbidden::NotFound)
    ));
    assert!(run(Action::RunnerUse, &tadm).await.is_ok());
    // team_admin cannot reconfigure runner grants (org admins only); developers neither.
    assert_eq!(st(&w.t.get(&rb, &w.tadm).await), StatusCode::FORBIDDEN);
    assert_eq!(st(&w.t.get(&rb, &w.dev).await), StatusCode::FORBIDDEN);
    assert_eq!(st(&w.t.get(&rb, &w.admin).await), StatusCode::OK);
    // Removing a member removes their grants (no resurfacing on re-add).
    let r =
        w.t.delete(&format!("/api/v1/orgs/{o}/members/{tadm_id}"), &w.owner)
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM resource_grants WHERE grantee_id = $1::uuid")
            .bind(&tadm_id)
            .fetch_one(&w.t.st.db)
            .await
            .unwrap();
    assert_eq!(left, 0);
});
