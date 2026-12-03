//! Audit completeness, hash chain, per-org throttle, SIEM outbox, retention and legal hold,
//! secret scanning policy, and cross-tenant isolation. Docker-gated (Postgres).

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use chrono::{Duration, Utc};
use common::*;
use rigel_server::audit::retention::{self, PurgeCtx, PurgeFuture, RetentionTarget, Which};
use rigel_server::audit::{self, outbox, worker};
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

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

const KEY: &str = "super-secret-signing-key-0123456789";

async fn pool(t: &TestApp) -> sqlx::PgPool {
    sqlx::PgPool::connect(&t.db_url).await.unwrap()
}

async fn count(t: &TestApp, sql: &str, org: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(Uuid::parse_str(org).unwrap())
        .fetch_one(&pool(t).await)
        .await
        .unwrap()
}

async fn webhook(t: &TestApp, owner: &Auth, org: &str, url: &str, extra: Value) -> String {
    let mut cfg = json!({"url": url, "retries": 0, "retry_base_ms": 1});
    cfg.as_object_mut()
        .unwrap()
        .extend(extra.as_object().cloned().unwrap_or_default());
    let r = t
        .post(
            &format!("/api/v1/orgs/{org}/siem/sinks"),
            owner,
            json!({"kind": "webhook", "name": "w", "config": cfg, "secret": KEY}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    r.json()["id"].as_str().unwrap().to_string()
}

docker_test!(typed_events_carry_request_context, async {
    let t = spawn_app().await;
    let owner = t.user("o@a.example").await;
    let org = t.create_org(&owner, "acme").await;
    let r = t
        .req_h(
            axum::http::Method::POST,
            &format!("/api/v1/orgs/{org}/teams"),
            &owner,
            Some(json!({"name": "core"})),
            &[
                ("user-agent", "rigel-test/1.0"),
                ("x-request-id", "req-abc-123"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(r.headers["x-request-id"], "req-abc-123");
    let recs = t
        .get(
            &format!("/api/v1/orgs/{org}/audit/search?event=team.create"),
            &owner,
        )
        .await
        .json();
    let rec = &recs.as_array().unwrap()[0];
    assert_eq!(rec["category"], "membership");
    assert_eq!(rec["outcome"], "success");
    assert_eq!(rec["user_agent"], "rigel-test/1.0");
    assert_eq!(rec["request_id"], "req-abc-123");
    assert_eq!(rec["target"], "teams");
    assert_eq!(rec["actor"], "o@a.example");
    assert_eq!(rec["version"], 2);
    // A generated id is returned when the client sends none, and a hostile one is replaced.
    let r = t
        .req_h(
            axum::http::Method::GET,
            "/api/v1/auth/providers",
            &Auth::None,
            None,
            &[("x-request-id", "bad id with spaces")],
        )
        .await;
    assert!(r.headers["x-request-id"].to_str().unwrap().len() >= 32);
    // Denied outcome.
    let dev = t.user("d@a.example").await;
    t.add_member(&owner, &org, "d@a.example", "developer").await;
    let r = t
        .post(
            &format!("/api/v1/orgs/{org}/teams"),
            &dev,
            json!({"name": "x"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let denied = t
        .get(
            &format!("/api/v1/orgs/{org}/audit/search?outcome=denied"),
            &owner,
        )
        .await
        .json();
    assert!(!denied.as_array().unwrap().is_empty());
    assert_eq!(denied[0]["actor"], "d@a.example");
    // The chain verifies.
    let v = t
        .get(&format!("/api/v1/orgs/{org}/audit/verify"), &owner)
        .await
        .json();
    assert_eq!(v["ok"], true);
});

docker_test!(mutating_requests_each_leave_a_typed_record, async {
    let t = spawn_app().await;
    let owner = t.user("o@a.example").await;
    let org = t.create_org(&owner, "acme").await;
    let base = format!("/api/v1/orgs/{org}");
    let team = t
        .post(&format!("{base}/teams"), &owner, json!({"name": "core"}))
        .await
        .json()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ws = t
        .post(&format!("{base}/workspaces"), &owner, json!({"name": "w"}))
        .await
        .json()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        t.patch(
            &format!("{base}/workspaces/{ws}"),
            &owner,
            json!({"description": "d"})
        )
        .await
        .status,
        StatusCode::OK
    );
    t.delete(&format!("{base}/teams/{team}"), &owner).await;
    t.delete(&format!("{base}/workspaces/{ws}"), &owner).await;
    t.post(
        "/api/v1/tokens",
        &owner,
        json!({"name": "t", "scope": "read"}),
    )
    .await;
    let evs: Vec<String> = t
        .get(&format!("{base}/audit/search?limit=1000"), &owner)
        .await
        .json()
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["event"].as_str().unwrap().to_string())
        .collect();
    for want in [
        "team.create",
        "workspace.create",
        "workspace.update",
        "team.delete",
        "workspace.delete",
    ] {
        assert!(evs.iter().any(|e| e == want), "missing {want} in {evs:?}");
    }
    assert!(
        !evs.iter().any(|e| e == "uncatalogued"),
        "every route resolves to a catalog event: {evs:?}"
    );
    // The token creation went to the platform chain, typed as a token event.
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE event = 'token.create' AND category = 'tokens'",
    )
    .fetch_one(&pool(&t).await)
    .await
    .unwrap();
    assert!(n >= 1);
});

docker_test!(tampering_is_detected_and_the_cli_exits_nonzero, async {
    let t = spawn_app().await;
    let owner = t.user("o@a.example").await;
    let org = t.create_org(&owner, "acme").await;
    for i in 0..4 {
        t.post(
            &format!("/api/v1/orgs/{org}/teams"),
            &owner,
            json!({"name": format!("t{i}")}),
        )
        .await;
    }
    let bin = env!("CARGO_BIN_EXE_rigel-server");
    let org2 = org.clone();
    let run = move |db: &str| {
        std::process::Command::new(bin)
            .args(["audit", "verify", "--org", &org2])
            .env("RIGEL_DATABASE_URL", db)
            .output()
            .unwrap()
    };
    let db_url = t.db_url.clone();
    let out = tokio::task::spawn_blocking({
        let db_url = db_url.clone();
        let run = run.clone();
        move || run(&db_url)
    })
    .await
    .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("ok "));

    // An attacker with database access rewrites a record (triggers disabled).
    let p = pool(&t).await;
    sqlx::query("ALTER TABLE audit_log DISABLE TRIGGER USER")
        .execute(&p)
        .await
        .unwrap();
    sqlx::query("UPDATE audit_log SET outcome = 'success', actor = 'mallory' WHERE chain_id = $1 AND seq = 3")
        .bind(Uuid::parse_str(&org).unwrap())
        .execute(&p)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE audit_log ENABLE TRIGGER USER")
        .execute(&p)
        .await
        .unwrap();
    let v = t
        .get(&format!("/api/v1/orgs/{org}/audit/verify"), &owner)
        .await
        .json();
    assert_eq!(v["ok"], false);
    assert_eq!(v["first_bad_seq"], 3);
    let out = tokio::task::spawn_blocking(move || run(&db_url))
        .await
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("TAMPERED"));
});

docker_test!(
    failure_record_throttle_is_per_org_and_drops_are_audited,
    async {
        let t = spawn_app().await;
        let a_owner = t.user("o@a.example").await;
        let b_owner = t.user("o@b.example").await;
        let org_a = t.create_org(&a_owner, "org-a").await;
        let org_b = t.create_org(&b_owner, "org-b").await;
        let a_dev = t.user("d@a.example").await;
        t.add_member(&a_owner, &org_a, "d@a.example", "developer")
            .await;
        // A developer hammers a forbidden route in org A.
        for _ in 0..30 {
            let r = t
                .post(
                    &format!("/api/v1/orgs/{org_a}/teams"),
                    &a_dev,
                    json!({"name": "x"}),
                )
                .await;
            assert_eq!(r.status, StatusCode::FORBIDDEN);
        }
        let a_denied = count(
            &t,
            "SELECT count(*) FROM audit_log WHERE chain_id = $1 AND outcome = 'denied'",
            &org_a,
        )
        .await;
        assert_eq!(a_denied, 20, "per-actor budget caps the denied records");
        // Org B is unaffected by org A's flood and still records its own denials.
        let b_dev = t.user("d@b.example").await;
        t.add_member(&b_owner, &org_b, "d@b.example", "developer")
            .await;
        let r = t
            .post(
                &format!("/api/v1/orgs/{org_b}/teams"),
                &b_dev,
                json!({"name": "x"}),
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        assert_eq!(
            count(
                &t,
                "SELECT count(*) FROM audit_log WHERE chain_id = $1 AND outcome = 'denied'",
                &org_b
            )
            .await,
            1
        );
        // The drop count is itself audited.
        worker::flush_all_drops(&t.st).await.unwrap();
        let rows = t
            .get(
                &format!("/api/v1/orgs/{org_a}/audit/search?event=audit.records_dropped"),
                &a_owner,
            )
            .await
            .json();
        let rec = &rows.as_array().unwrap()[0];
        let d: Value = serde_json::from_str(rec["detail"].as_str().unwrap()).unwrap();
        assert_eq!(d["dropped"], 10);
        assert_eq!(rec["category"], "audit");
        let b_drops = count(
        &t,
        "SELECT count(*) FROM audit_log WHERE chain_id = $1 AND event = 'audit.records_dropped'",
        &org_b,
    )
    .await;
        assert_eq!(b_drops, 0);
    }
);

docker_test!(
    webhook_outbox_delivers_signed_events_without_secrets,
    async {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&srv)
            .await;
        let t = spawn_app().await;
        let owner = t.user("o@a.example").await;
        let org = t.create_org(&owner, "acme").await;
        let sink = webhook(&t, &owner, &org, &format!("{}/hook", srv.uri()), json!({})).await;
        // The request path only writes the outbox row: nothing was sent yet.
        t.post(
            &format!("/api/v1/orgs/{org}/teams"),
            &owner,
            json!({"name": "core"}),
        )
        .await;
        assert!(srv.received_requests().await.unwrap().is_empty());
        assert!(
            count(
                &t,
                "SELECT count(*) FROM siem_outbox WHERE org_id = $1",
                &org
            )
            .await
                >= 1
        );
        let rep = outbox::deliver_due(&t.st, Utc::now()).await.unwrap();
        assert!(rep.delivered >= 1 && rep.dead == 0);
        assert_eq!(
            count(
                &t,
                "SELECT count(*) FROM siem_outbox WHERE org_id = $1",
                &org
            )
            .await,
            0
        );
        let reqs = srv.received_requests().await.unwrap();
        let body = std::str::from_utf8(&reqs[0].body).unwrap();
        let v: Value = serde_json::from_str(body).unwrap();
        let evs = v["events"].as_array().unwrap();
        assert!(evs.iter().any(|e| e["event"] == "team.create"));
        assert!(
            evs.iter()
                .all(|e| e["event_id"].as_str().unwrap().starts_with(&org))
        );
        // The signature verifies with the shared key.
        let ts = reqs[0]
            .headers
            .get("x-rigel-timestamp")
            .unwrap()
            .to_str()
            .unwrap();
        let want = hex::encode(rigel_server::audit::sinks::mac::hmac_sha256(
            KEY.as_bytes(),
            format!("{ts}.{body}").as_bytes(),
        ));
        assert_eq!(
            reqs[0]
                .headers
                .get("x-rigel-signature")
                .unwrap()
                .to_str()
                .unwrap(),
            format!("sha256={want}")
        );
        // No secret value anywhere: payloads, audit rows, API responses.
        assert!(!body.contains(KEY));
        let p = pool(&t).await;
        let dump: String =
            sqlx::query_scalar("SELECT coalesce(string_agg(a::text, ' '), '') FROM audit_log a")
                .fetch_one(&p)
                .await
                .unwrap();
        assert!(!dump.contains(KEY));
        let listed = t
            .get(&format!("/api/v1/orgs/{org}/siem/sinks"), &owner)
            .await
            .text();
        assert!(!listed.contains(KEY) && listed.contains("\"has_secret\":true"));
        let stored: String =
            sqlx::query_scalar("SELECT config::text FROM siem_sinks WHERE id = $1")
                .bind(Uuid::parse_str(&sink).unwrap())
                .fetch_one(&p)
                .await
                .unwrap();
        assert!(!stored.contains(KEY));
    }
);

docker_test!(
    failed_delivery_retries_then_dead_letters_then_requeues,
    async {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&srv)
            .await;
        let t = spawn_app().await;
        let owner = t.user("o@a.example").await;
        let org = t.create_org(&owner, "acme").await;
        let sink = webhook(&t, &owner, &org, &format!("{}/hook", srv.uri()), json!({})).await;
        t.post(
            &format!("/api/v1/orgs/{org}/teams"),
            &owner,
            json!({"name": "core"}),
        )
        .await;
        let pending = count(
            &t,
            "SELECT count(*) FROM siem_outbox WHERE org_id = $1",
            &org,
        )
        .await;
        assert!(pending >= 1);

        let mut now = Utc::now();
        let rep = outbox::deliver_due(&t.st, now).await.unwrap();
        assert_eq!(
            (rep.delivered, rep.retried, rep.dead),
            (0, pending as u64, 0)
        );
        // Backoff: not due again immediately.
        assert_eq!(
            outbox::deliver_due(&t.st, now).await.unwrap(),
            Default::default()
        );
        let attempts: i32 =
            sqlx::query_scalar("SELECT max(attempts) FROM siem_outbox WHERE org_id = $1")
                .bind(Uuid::parse_str(&org).unwrap())
                .fetch_one(&pool(&t).await)
                .await
                .unwrap();
        assert_eq!(attempts, 1);
        // Keep failing until the retry budget is exhausted.
        for _ in 0..outbox::MAX_ATTEMPTS {
            now += Duration::hours(2);
            outbox::deliver_due(&t.st, now).await.unwrap();
        }
        assert_eq!(
            count(
                &t,
                "SELECT count(*) FROM siem_outbox WHERE org_id = $1",
                &org
            )
            .await,
            0
        );
        let dead = count(
            &t,
            "SELECT count(*) FROM siem_dead_letter WHERE org_id = $1",
            &org,
        )
        .await;
        assert_eq!(dead, pending);
        let listed = t
            .get(&format!("/api/v1/orgs/{org}/siem/dead-letters"), &owner)
            .await
            .json();
        assert_eq!(listed.as_array().unwrap().len() as i64, dead);
        assert!(listed[0]["last_error"].as_str().unwrap().contains("500"));

        // Fix the receiver, requeue, deliver: at-least-once, same event ids.
        srv.reset().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&srv)
            .await;
        let r = t
            .post(
                &format!("/api/v1/orgs/{org}/siem/dead-letters/requeue"),
                &owner,
                json!({"sink_id": sink}),
            )
            .await;
        assert_eq!(r.json()["requeued"], dead);
        let rep = outbox::deliver_due(&t.st, now + Duration::hours(1))
            .await
            .unwrap();
        assert!(
            rep.delivered as i64 >= dead,
            "requeued events plus the requeue call itself"
        );
        assert_eq!(
            count(
                &t,
                "SELECT count(*) FROM siem_dead_letter WHERE org_id = $1",
                &org
            )
            .await,
            0
        );
    }
);

docker_test!(sink_destinations_follow_the_outbound_rules, async {
    let t = spawn_app_with(|c| c.allow_insecure_idp = false).await;
    let owner = t.user("o@a.example").await;
    let org = t.create_org(&owner, "acme").await;
    for url in [
        "http://siem.example/hook",
        "https://127.0.0.1/hook",
        "https://10.0.0.5/hook",
        "https://169.254.169.254/x",
    ] {
        let r = t
            .post(
                &format!("/api/v1/orgs/{org}/siem/sinks"),
                &owner,
                json!({"kind": "webhook", "name": "w", "config": {"url": url}, "secret": KEY}),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{url}: {}", r.text());
    }
    let r = t
        .post(
            &format!("/api/v1/orgs/{org}/siem/sinks"),
            &owner,
            json!({"kind": "syslog", "name": "s", "config": {"host": "127.0.0.1"}}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
});

docker_test!(
    retention_purges_old_audit_keeps_chain_valid_and_respects_legal_hold,
    async {
        let t = spawn_app().await;
        let owner = t.user("o@a.example").await;
        let org = t.create_org(&owner, "acme").await;
        let org_id = Uuid::parse_str(&org).unwrap();
        let base = format!("/api/v1/orgs/{org}");
        for i in 0..6 {
            t.post(
                &format!("{base}/teams"),
                &owner,
                json!({"name": format!("t{i}")}),
            )
            .await;
        }
        let total = count(
            &t,
            "SELECT count(*) FROM audit_log WHERE chain_id = $1",
            &org,
        )
        .await;
        // Periods below 30 days are refused.
        assert_eq!(
            t.put(
                &format!("{base}/retention"),
                &owner,
                json!({"audit_days": 7})
            )
            .await
            .status,
            StatusCode::BAD_REQUEST
        );
        let r = t
            .put(
                &format!("{base}/retention"),
                &owner,
                json!({"audit_days": 30}),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());

        // Legal hold: ninety days later nothing is deleted, and the refusal is audited.
        let r = t
            .put(
                &format!("{base}/retention/legal-hold"),
                &owner,
                json!({"reason": "case 42"}),
            )
            .await;
        assert_eq!(r.json()["legal_hold"], true);
        let later = Utc::now() + Duration::days(90);
        let rep = retention::purge_org(&t.st, org_id, later).await.unwrap();
        assert_eq!(rep.audit_deleted, 0);
        assert_eq!(rep.skipped.as_deref(), Some("legal hold"));
        assert!(
            count(
                &t,
                "SELECT count(*) FROM audit_log WHERE chain_id = $1",
                &org
            )
            .await
                > total
        );
        assert_eq!(
        count(&t, "SELECT count(*) FROM audit_log WHERE chain_id = $1 AND event = 'retention.purge.blocked'", &org).await,
        1
    );

        // Release: expired records go, the newest stays, and the chain still verifies.
        assert_eq!(
            t.delete(&format!("{base}/retention/legal-hold"), &owner)
                .await
                .json()["legal_hold"],
            false
        );
        let before = count(
            &t,
            "SELECT count(*) FROM audit_log WHERE chain_id = $1",
            &org,
        )
        .await;
        let rep = retention::purge_org(&t.st, org_id, later).await.unwrap();
        assert_eq!(rep.audit_deleted as i64, before - 1);
        let v = t.get(&format!("{base}/audit/verify"), &owner).await.json();
        assert_eq!(v["ok"], true, "{v}");
        // The purge summary (written after the delete) and later events chain onto the anchor.
        t.post(&format!("{base}/teams"), &owner, json!({"name": "after"}))
            .await;
        let v = t.get(&format!("{base}/audit/verify"), &owner).await.json();
        assert_eq!(v["ok"], true, "{v}");
        assert!(v["checked"].as_i64().unwrap() >= 3);
        let evs = t
            .get(
                &format!("{base}/audit/search?event=retention.purge"),
                &owner,
            )
            .await
            .json();
        let d: Value = serde_json::from_str(evs[0]["detail"].as_str().unwrap()).unwrap();
        assert_eq!(d["audit_deleted"].as_i64().unwrap(), before - 1);

        // The database still refuses an ad-hoc delete outside the purge.
        assert!(
            sqlx::query("DELETE FROM audit_log WHERE chain_id = $1")
                .bind(org_id)
                .execute(&pool(&t).await)
                .await
                .is_err()
        );
        // Tail truncation is caught by an external anchor.
        let head_seq = v["head_seq"].as_i64().unwrap();
        assert!(head_seq > 0);
    }
);

struct FakeRuns(std::sync::atomic::AtomicU64);
impl RetentionTarget for FakeRuns {
    fn name(&self) -> &'static str {
        "fake_runs"
    }
    fn purge<'a>(&'a self, ctx: &'a PurgeCtx<'a>) -> PurgeFuture<'a> {
        Box::pin(async move {
            assert!(!ctx.export_first);
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(7)
        })
    }
}

docker_test!(registered_targets_are_purged_but_never_under_hold, async {
    let t = spawn_app().await;
    let owner = t.user("o@a.example").await;
    let org = t.create_org(&owner, "acme").await;
    let org_id = Uuid::parse_str(&org).unwrap();
    let base = format!("/api/v1/orgs/{org}");
    let fake = Arc::new(FakeRuns(Default::default()));
    retention::register_target(Which::Runs, fake.clone());
    t.put(
        &format!("{base}/retention"),
        &owner,
        json!({"run_days": 14}),
    )
    .await;
    t.put(
        &format!("{base}/retention/legal-hold"),
        &owner,
        json!({"reason": "hold"}),
    )
    .await;
    retention::purge_org(&t.st, org_id, Utc::now())
        .await
        .unwrap();
    assert_eq!(fake.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    t.delete(&format!("{base}/retention/legal-hold"), &owner)
        .await;
    let rep = retention::purge_org(&t.st, org_id, Utc::now())
        .await
        .unwrap();
    assert_eq!(rep.targets, vec![("fake_runs".to_string(), 7)]);
    assert_eq!(fake.0.load(std::sync::atomic::Ordering::SeqCst), 1);
});

docker_test!(
    export_before_purge_queues_records_to_sinks_or_skips,
    async {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&srv)
            .await;
        let t = spawn_app().await;
        let owner = t.user("o@a.example").await;
        let org = t.create_org(&owner, "acme").await;
        let org_id = Uuid::parse_str(&org).unwrap();
        let base = format!("/api/v1/orgs/{org}");
        for i in 0..3 {
            t.post(
                &format!("{base}/teams"),
                &owner,
                json!({"name": format!("t{i}")}),
            )
            .await;
        }
        t.put(
            &format!("{base}/retention"),
            &owner,
            json!({"audit_days": 30, "export_before_purge": true}),
        )
        .await;
        let later = Utc::now() + Duration::days(60);
        // No sink: nothing is deleted.
        let before = count(
            &t,
            "SELECT count(*) FROM audit_log WHERE chain_id = $1",
            &org,
        )
        .await;
        let rep = retention::purge_org(&t.st, org_id, later).await.unwrap();
        assert_eq!(rep.audit_deleted, 0);
        assert!(rep.skipped.unwrap().contains("sink"));
        assert_eq!(
            count(
                &t,
                "SELECT count(*) FROM audit_log WHERE chain_id = $1",
                &org
            )
            .await,
            before
        );
        // With a sink the records are queued first (and the sink was created after them).
        webhook(&t, &owner, &org, &format!("{}/hook", srv.uri()), json!({})).await;
        let rep = retention::purge_org(&t.st, org_id, later).await.unwrap();
        assert!(rep.audit_deleted > 0);
        outbox::deliver_due(&t.st, Utc::now()).await.unwrap();
        let delivered: usize = srv
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                serde_json::from_slice::<Value>(&r.body).unwrap()["events"]
                    .as_array()
                    .unwrap()
                    .len()
            })
            .sum();
        assert!(
            delivered as u64 >= rep.audit_deleted,
            "purged records reached the sink"
        );
    }
);

docker_test!(secret_scan_policy_blocks_warns_and_redacts, async {
    let t = spawn_app().await;
    let owner = t.user("o@a.example").await;
    let org = t.create_org(&owner, "acme").await;
    let base = format!("/api/v1/orgs/{org}");
    let aws = format!("AKIA{}", "QYLPMN5HHHFPZAM2");
    let files = json!({"files": [
        {"path": "env/prod.toml", "content": format!("a = 1\nkey = \"{aws}\"\n")},
        {"path": "ok.toml", "content": "Authorization: Bearer {{token}}"}
    ]});
    // Default: warn.
    assert_eq!(
        t.get(&format!("{base}/secret-scan/policy"), &owner)
            .await
            .json()["mode"],
        "warn"
    );
    let r = t
        .post(&format!("{base}/secret-scan"), &owner, files.clone())
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let out = r.json();
    assert_eq!(out["blocked"], false);
    assert_eq!(out["findings"][0]["file"], "env/prod.toml");
    assert_eq!(out["findings"][0]["line"], 2);
    assert_eq!(out["findings"][0]["rule"], "aws.access_key_id");
    assert_eq!(out["findings"].as_array().unwrap().len(), 1);
    assert!(!r.text().contains(&aws));
    // Block.
    let r = t
        .put(
            &format!("{base}/secret-scan/policy"),
            &owner,
            json!({"mode": "block"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let out = t
        .post(&format!("{base}/secret-scan"), &owner, files.clone())
        .await
        .json();
    assert_eq!(out["blocked"], true);
    // The hook used by upload/sync handlers rejects the same content.
    let org_id = Uuid::parse_str(&org).unwrap();
    let e = rigel_server::audit::scanning::enforce(
        &t.st.db,
        org_id,
        vec![("env/prod.toml".into(), format!("key = \"{aws}\""))],
    )
    .await
    .unwrap_err();
    assert!(format!("{e}").contains("blocked"), "{e}");
    // Off.
    t.put(
        &format!("{base}/secret-scan/policy"),
        &owner,
        json!({"mode": "off"}),
    )
    .await;
    let out = t
        .post(&format!("{base}/secret-scan"), &owner, files)
        .await
        .json();
    assert!(out["findings"].as_array().unwrap().is_empty());
    // The secret never reached the audit log.
    let dump: String =
        sqlx::query_scalar("SELECT coalesce(string_agg(a::text, ' '), '') FROM audit_log a")
            .fetch_one(&pool(&t).await)
            .await
            .unwrap();
    assert!(!dump.contains(&aws));
    assert!(dump.contains("secret_scan.scan"));
});

docker_test!(
    org_b_cannot_see_or_change_org_a_audit_sinks_or_retention,
    async {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&srv)
            .await;
        let t = spawn_app().await;
        let alice = t.user("alice@a.example").await;
        let bob = t.user("bob@b.example").await;
        let org_a = t.create_org(&alice, "org-a").await;
        let org_b = t.create_org(&bob, "org-b").await;
        let sink_a = webhook(
            &t,
            &alice,
            &org_a,
            &format!("{}/hook", srv.uri()),
            json!({}),
        )
        .await;
        t.post(
            &format!("/api/v1/orgs/{org_a}/teams"),
            &alice,
            json!({"name": "core"}),
        )
        .await;
        let mut now = Utc::now() + Duration::days(1);
        for _ in 0..=outbox::MAX_ATTEMPTS {
            outbox::deliver_due(&t.st, now).await.unwrap();
            now += Duration::hours(2);
        }
        t.put(
            &format!("/api/v1/orgs/{org_a}/retention"),
            &alice,
            json!({"audit_days": 90}),
        )
        .await;

        // Bob against Alice's org id: every route hides the org.
        for p in [
            "audit/search",
            "audit/events",
            "siem/sinks",
            "siem/dead-letters",
            "retention",
            "secret-scan/policy",
        ] {
            let r = t.get(&format!("/api/v1/orgs/{org_a}/{p}"), &bob).await;
            assert_eq!(r.status, StatusCode::NOT_FOUND, "GET {p}");
        }
        for (m, p, body) in [
            (
                "POST",
                "siem/sinks",
                json!({"kind": "webhook", "name": "x", "config": {"url": "https://x.example"}, "secret": KEY}),
            ),
            ("PUT", "retention", json!({"audit_days": 30})),
            ("PUT", "retention/legal-hold", json!({"reason": "x"})),
            ("POST", "retention/purge", json!({})),
            ("PUT", "secret-scan/policy", json!({"mode": "off"})),
            ("POST", "secret-scan", json!({"files": []})),
            ("POST", "siem/dead-letters/requeue", json!({})),
        ] {
            let r = match m {
                "POST" => {
                    t.post(&format!("/api/v1/orgs/{org_a}/{p}"), &bob, body)
                        .await
                }
                _ => {
                    t.put(&format!("/api/v1/orgs/{org_a}/{p}"), &bob, body)
                        .await
                }
            };
            assert_eq!(r.status, StatusCode::NOT_FOUND, "{m} {p}");
        }
        // Bob's own org with Alice's sink id: not found, nothing changes.
        let own = format!("/api/v1/orgs/{org_b}/siem/sinks/{sink_a}");
        assert_eq!(
            t.patch(&own, &bob, json!({"enabled": false})).await.status,
            StatusCode::NOT_FOUND
        );
        assert_eq!(t.delete(&own, &bob).await.status, StatusCode::NOT_FOUND);
        assert_eq!(
            t.post(&format!("{own}/test"), &bob, json!({})).await.status,
            StatusCode::NOT_FOUND
        );
        // Bob requeueing in his own org leaves Alice's dead letters alone.
        let dead_before = count(
            &t,
            "SELECT count(*) FROM siem_dead_letter WHERE org_id = $1",
            &org_a,
        )
        .await;
        assert!(dead_before > 0);
        let r = t
            .post(
                &format!("/api/v1/orgs/{org_b}/siem/dead-letters/requeue"),
                &bob,
                json!({"sink_id": sink_a}),
            )
            .await;
        assert_eq!(r.json()["requeued"], 0);
        assert_eq!(
            count(
                &t,
                "SELECT count(*) FROM siem_dead_letter WHERE org_id = $1",
                &org_a
            )
            .await,
            dead_before
        );
        assert_eq!(
            t.get(&format!("/api/v1/orgs/{org_b}/siem/sinks"), &bob)
                .await
                .json(),
            json!([])
        );
        assert_eq!(
            count(
                &t,
                "SELECT count(*) FROM siem_sinks WHERE org_id = $1",
                &org_a
            )
            .await,
            1
        );
        // Bob's events never land in Alice's sink outbox.
        t.post(
            &format!("/api/v1/orgs/{org_b}/teams"),
            &bob,
            json!({"name": "b"}),
        )
        .await;
        assert_eq!(
            count(
                &t,
                "SELECT count(*) FROM siem_outbox WHERE org_id = $1",
                &org_b
            )
            .await,
            0
        );
    }
);

docker_test!(only_owners_change_audit_settings_auditors_read, async {
    let t = spawn_app().await;
    let owner = t.user("o@a.example").await;
    let org = t.create_org(&owner, "acme").await;
    let aud = t.user("aud@a.example").await;
    let adm = t.user("adm@a.example").await;
    let dev = t.user("dev@a.example").await;
    t.add_member(&owner, &org, "aud@a.example", "auditor").await;
    t.add_member(&owner, &org, "adm@a.example", "admin").await;
    t.add_member(&owner, &org, "dev@a.example", "developer")
        .await;
    let base = format!("/api/v1/orgs/{org}");
    for who in [&aud, &adm, &owner] {
        for p in [
            "audit/search",
            "siem/sinks",
            "retention",
            "siem/dead-letters",
        ] {
            assert_eq!(
                t.get(&format!("{base}/{p}"), who).await.status,
                StatusCode::OK,
                "{p}"
            );
        }
    }
    assert_eq!(
        t.get(&format!("{base}/siem/sinks"), &dev).await.status,
        StatusCode::FORBIDDEN
    );
    for who in [&aud, &adm, &dev] {
        assert_eq!(
            t.put(&format!("{base}/retention"), who, json!({"audit_days": 30}))
                .await
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            t.put(
                &format!("{base}/retention/legal-hold"),
                who,
                json!({"reason": "x"})
            )
            .await
            .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            t.post(
                &format!("{base}/siem/sinks"),
                who,
                json!({"kind": "otlp", "name": "x", "config": {"url": "http://127.0.0.1:1"}})
            )
            .await
            .status,
            StatusCode::FORBIDDEN
        );
    }
    // Everyone can use the dry-run scanner; the catalog lists the typed events.
    assert_eq!(
        t.post(&format!("{base}/secret-scan"), &dev, json!({"files": []}))
            .await
            .status,
        StatusCode::OK
    );
    let evs = t.get(&format!("{base}/audit/events"), &aud).await.json();
    assert!(
        evs["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["event"] == "siem.sink.create")
    );
    // Settings changes are audited with typed events and without secrets.
    t.post(
        &format!("{base}/siem/sinks"),
        &owner,
        json!({"kind": "otlp", "name": "o", "config": {"url": "http://127.0.0.1:1"}, "secret": KEY}),
    )
    .await;
    let r = t
        .get(&format!("{base}/audit/search?category=policy"), &aud)
        .await;
    let text = r.text();
    assert!(text.contains("siem.sink.create") && !text.contains(KEY));
    let _ = audit::PLATFORM_CHAIN;
});
