//! Control plane for private runners: queue, leases, retries, cancellation, deadlines,
//! runner identity and revocation, tenant isolation, secret hygiene, policy and artifacts.
//! Docker-gated like the other Postgres suites; runs a real in-process `rigel-runner` agent
//! against the router served on a local socket, with wiremock as the API under test.

mod common;

use std::net::SocketAddr;

use axum::http::StatusCode;
use common::*;
use rigel_model::fs::{save_collection_meta, save_environment, save_request};
use rigel_model::{CollectionMeta, Environment, Request, Script, ScriptLang, Variable};
use rigel_runner::{Agent, AgentConfig, ExecConfig, Poll};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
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

const SECRET: &str = "s3cr3t-value-Zx81Qp";

struct W {
    t: TestApp,
    owner: Auth,
    org: String,
    ws: String,
}

struct Rn {
    id: String,
    token: String,
    auth: Auth,
}

async fn world() -> W {
    let t = spawn_app().await;
    let owner = t.user("owner@a.example").await;
    let org = t.create_org(&owner, "org-a").await;
    let ws = make_ws(&t, &owner, &org).await;
    W { t, owner, org, ws }
}

async fn make_ws(t: &TestApp, who: &Auth, org: &str) -> String {
    let r = t
        .post(
            &format!("/api/v1/orgs/{org}/workspaces"),
            who,
            json!({"name": "main"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    r.json()["id"].as_str().unwrap().to_string()
}

/// A collection bundle: a `staging` environment pointing at `base`, one request per entry
/// `(name, path_and_query, test_js)`, and a blank secret variable `api_key`.
fn bundle(base: &str, reqs: &[(&str, &str, Option<&str>)]) -> Value {
    let d = tempfile::tempdir().unwrap();
    save_collection_meta(
        d.path(),
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "e2e".into(),
            format: rigel_model::FORMAT_VERSION,
            description: None,
            auth: rigel_model::Auth::None,
            scripts: Default::default(),
        },
    )
    .unwrap();
    // The bundle is its own project (ADR 0030).
    rigel_model::project::save_project(
        d.path(),
        &rigel_model::project::ProjectMeta {
            name: "e2e".into(),
            id: "e2e-bundle".into(),
            ..Default::default()
        },
    )
    .unwrap();
    save_environment(
        d.path(),
        &Environment {
            name: "staging".into(),
            color: None,
            variables: vec![
                Variable {
                    description: Default::default(),
                    key: "base_url".into(),
                    value: base.into(),
                    secret: false,
                    enabled: true,
                    ..Default::default()
                },
                Variable {
                    description: Default::default(),
                    key: "api_key".into(),
                    value: String::new(),
                    secret: true,
                    enabled: true,
                    ..Default::default()
                },
            ],
            hosts: Default::default(),
        },
    )
    .unwrap();
    for (i, (name, p, js)) in reqs.iter().enumerate() {
        let mut r = Request::new(*name, "GET", format!("{{{{base_url}}}}{p}"));
        r.seq = i as u32 + 1;
        if let Some(code) = js {
            r.scripts.tests = Some(Script {
                lang: ScriptLang::Js,
                code: (*code).into(),
            });
        }
        save_request(&d.path().join(format!("r{i}.req.toml")), &r).unwrap();
    }
    let (bytes, _) = rigel_runner::remote::bundle_dir(d.path()).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

impl W {
    fn base(&self) -> String {
        format!("/api/v1/orgs/{}/workspaces/{}", self.org, self.ws)
    }

    async fn snapshot(&self, b: &Value) -> String {
        let r = self
            .t
            .post(
                &format!("{}/job-snapshots", self.base()),
                &self.owner,
                b.clone(),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        r.json()["hash"].as_str().unwrap().to_string()
    }

    async fn submit(&self, snap: &str, extra: Value) -> String {
        let mut body = json!({"snapshot": snap, "environment": "staging"});
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        let r = self
            .t
            .post(&format!("{}/jobs", self.base()), &self.owner, body)
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        r.json()["id"].as_str().unwrap().to_string()
    }

    async fn job(&self, id: &str) -> Value {
        let r = self
            .t
            .get(&format!("{}/jobs/{id}", self.base()), &self.owner)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        r.json()
    }

    async fn state(&self, id: &str) -> String {
        self.job(id).await["state"].as_str().unwrap().to_string()
    }

    async fn runner_in(&self, org: &str, who: &Auth, labels: &[&str]) -> Rn {
        let r = self
            .t
            .post(
                &format!("/api/v1/orgs/{org}/runner-tokens"),
                who,
                json!({"labels": labels}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        let tok = r.json()["token"].as_str().unwrap().to_string();
        let r = self
            .t
            .post(
                "/api/v1/runner/register",
                &Auth::None,
                json!({"token": tok, "name": "r1", "labels": labels}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        let j = r.json();
        let token = j["runner_token"].as_str().unwrap().to_string();
        Rn {
            id: j["runner_id"].as_str().unwrap().to_string(),
            auth: Auth::Bearer(token.clone()),
            token,
        }
    }

    async fn runner(&self, labels: &[&str]) -> Rn {
        self.runner_in(&self.org, &self.owner, labels).await
    }

    async fn claim(&self, rn: &Rn) -> Value {
        let r = self
            .t
            .post("/api/v1/runner/claim", &rn.auth, json!({"wait_secs": 0}))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        r.json()
    }

    async fn complete(
        &self,
        rn: &Rn,
        job: &str,
        attempt: i64,
        outcome: &str,
    ) -> (StatusCode, Value) {
        let r = self
            .t
            .post(
                &format!("/api/v1/runner/jobs/{job}/complete"),
                &rn.auth,
                json!({"attempt": attempt, "outcome": outcome, "error": "boom"}),
            )
            .await;
        (r.status, r.json())
    }

    async fn sql(&self, q: &str, id: &str) {
        sqlx::query(sqlx::AssertSqlSafe(q.to_owned()))
            .bind(uuid::Uuid::parse_str(id).unwrap())
            .execute(&self.t.st.db)
            .await
            .unwrap();
    }

    async fn serve(&self) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = self
            .t
            .app
            .clone()
            .into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        format!("http://{addr}")
    }

    async fn agent(&self, rn: &Rn) -> Agent {
        Agent::new(AgentConfig {
            url: self.serve().await,
            token: rn.token.clone(),
            exec: ExecConfig::default(),
            wait_secs: 0,
        })
        .unwrap()
    }
}

async fn ok_server() -> MockServer {
    let m = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ok"))
        .respond_with(ResponseTemplate::new(200).set_body_string("fine"))
        .mount(&m)
        .await;
    m
}

docker_test!(enqueue_claim_run_artifacts, async {
    let w = world().await;
    let m = ok_server().await;
    let snap = w.snapshot(&bundle(&m.uri(), &[("ok", "/ok", None)])).await;
    let rn = w.runner(&[]).await;
    let id = w.submit(&snap, json!({})).await;
    assert_eq!(w.state(&id).await, "queued");

    let agent = w.agent(&rn).await;
    let polled = agent.poll_once().await.unwrap();
    assert_eq!(
        polled,
        Poll::Ran {
            job: id.parse().unwrap(),
            state: "succeeded".into()
        }
    );
    let job = w.job(&id).await;
    assert_eq!(job["state"], "succeeded");
    assert_eq!(job["attempt"], 1);
    assert_eq!(job["summary"]["requests"], 1);
    assert_eq!(job["summary"]["success"], true);
    assert_eq!(m.received_requests().await.unwrap().len(), 1);

    let logs =
        w.t.get(&format!("{}/jobs/{id}/logs", w.base()), &w.owner)
            .await
            .json();
    assert!(
        logs.as_array()
            .unwrap()
            .iter()
            .any(|l| l["line"].as_str().unwrap().contains("/ok"))
    );

    let arts =
        w.t.get(&format!("{}/jobs/{id}/artifacts", w.base()), &w.owner)
            .await
            .json();
    let names: Vec<&str> = arts
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, ["junit.xml", "report.html", "report.json"]);
    let junit = arts
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "junit.xml")
        .unwrap();
    let dl =
        w.t.get(
            &format!(
                "{}/jobs/{id}/artifacts/{}",
                w.base(),
                junit["id"].as_str().unwrap()
            ),
            &w.owner,
        )
        .await;
    assert_eq!(dl.status, StatusCode::OK);
    assert!(dl.text().contains("<testsuite"));
    assert!(
        dl.headers
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );

    // The runner shows up healthy; a second poll is idle.
    let runners =
        w.t.get(&format!("/api/v1/orgs/{}/runners", w.org), &w.owner)
            .await
            .json();
    assert_eq!(runners[0]["online"], true);
    assert_eq!(agent.poll_once().await.unwrap(), Poll::Idle);
    // Registration and claim are in the org audit chain.
    let audit =
        w.t.get(
            &format!("/api/v1/orgs/{}/audit/export?format=json", w.org),
            &w.owner,
        )
        .await
        .text();
    assert!(audit.contains("runner.register") && audit.contains("job.claim"));
});

docker_test!(trust_gates_scripts_on_runners, async {
    let w = world().await;
    let m = ok_server().await;
    let js = r#"pm.test("ok", () => pm.response.to.have.status(200));"#;
    let snap = w
        .snapshot(&bundle(&m.uri(), &[("ok", "/ok", Some(js))]))
        .await;
    let rn = w.runner(&[]).await;
    let agent = w.agent(&rn).await;

    let a = w.submit(&snap, json!({})).await;
    agent.poll_once().await.unwrap();
    let ja = w.job(&a).await;
    assert_eq!(
        ja["summary"]["tests_passed"], 0,
        "untrusted: scripts skipped"
    );
    let logs =
        w.t.get(&format!("{}/jobs/{a}/logs", w.base()), &w.owner)
            .await
            .text();
    assert!(logs.contains("not trusted"));

    // Only someone who manages the workspace can trust it for runners.
    let r =
        w.t.put(
            &format!("{}/runner-trust", w.base()),
            &w.owner,
            json!({"trusted": true}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let b = w.submit(&snap, json!({})).await;
    agent.poll_once().await.unwrap();
    assert_eq!(w.job(&b).await["summary"]["tests_passed"], 1);
});

docker_test!(failed_run_reports_failed, async {
    let w = world().await;
    // Nothing listens on port 1: the request errors, the job fails (and is not retried).
    let snap = w
        .snapshot(&bundle("http://127.0.0.1:1", &[("down", "/x", None)]))
        .await;
    let rn = w.runner(&[]).await;
    let id = w.submit(&snap, json!({"max_attempts": 3})).await;
    let agent = w.agent(&rn).await;
    assert!(
        matches!(agent.poll_once().await.unwrap(), Poll::Ran { state, .. } if state == "failed")
    );
    let j = w.job(&id).await;
    assert_eq!(j["state"], "failed");
    assert_eq!(j["attempt"], 1);
    assert_eq!(j["summary"]["requests_failed"], 1);
});

docker_test!(lease_expiry_requeues_and_fences_stale_runner, async {
    let w = world().await;
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    let r1 = w.runner(&[]).await;
    let id = w
        .submit(&snap, json!({"max_attempts": 2, "backoff_secs": 0}))
        .await;
    let c = w.claim(&r1).await;
    assert_eq!(c["job"]["id"], id.as_str());
    assert_eq!(c["job"]["attempt"], 1);
    assert_eq!(w.state(&id).await, "claimed");

    // The runner dies: its lease lapses and the maintenance pass requeues the job.
    w.sql(
        "UPDATE jobs SET lease_expires_at = now() - interval '1 second' WHERE id = $1",
        &id,
    )
    .await;
    let rep = rigel_server::jobs::maintenance::tick(&w.t.st)
        .await
        .unwrap();
    assert_eq!(rep.lease_expired, 1);
    let j = w.job(&id).await;
    assert_eq!(j["state"], "queued");
    assert_eq!(j["error_kind"], "lost");

    // The stale runner cannot report on, or fetch, a job it no longer owns.
    let (st, _) = w.complete(&r1, &id, 1, "succeeded").await;
    assert_eq!(st, StatusCode::CONFLICT);
    let snapr =
        w.t.get(&format!("/api/v1/runner/jobs/{id}/snapshot"), &r1.auth)
            .await;
    assert_eq!(snapr.status, StatusCode::NOT_FOUND);

    // Another runner picks it up as attempt 2; lease expiry on the last attempt fails it.
    let r2 = w.runner(&[]).await;
    let c = w.claim(&r2).await;
    assert_eq!(c["job"]["attempt"], 2);
    w.sql(
        "UPDATE jobs SET lease_expires_at = now() - interval '1 second' WHERE id = $1",
        &id,
    )
    .await;
    rigel_server::jobs::maintenance::tick(&w.t.st)
        .await
        .unwrap();
    assert_eq!(w.state(&id).await, "failed");
});

docker_test!(heartbeat_extends_lease_and_reports_stop, async {
    let w = world().await;
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    let rn = w.runner(&[]).await;
    let id = w.submit(&snap, json!({})).await;
    w.claim(&rn).await;
    w.sql(
        "UPDATE jobs SET lease_expires_at = now() + interval '1 second' WHERE id = $1",
        &id,
    )
    .await;
    let hb =
        w.t.post(
            "/api/v1/runner/heartbeat",
            &rn.auth,
            json!({"jobs": [id, uuid::Uuid::new_v4()]}),
        )
        .await
        .json();
    assert_eq!(hb["status"], "active");
    // The unknown job id must stop; ours is kept alive for another minute.
    assert_eq!(hb["stop"].as_array().unwrap().len(), 1);
    let lease: bool = sqlx::query_scalar(
        "SELECT lease_expires_at > now() + interval '30 seconds' FROM jobs WHERE id = $1",
    )
    .bind(uuid::Uuid::parse_str(&id).unwrap())
    .fetch_one(&w.t.st.db)
    .await
    .unwrap();
    assert!(lease);
});

docker_test!(cancel_queued_and_running, async {
    let w = world().await;
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    let rn = w.runner(&[]).await;

    let q = w.submit(&snap, json!({})).await;
    let r =
        w.t.post(
            &format!("{}/jobs/{q}/cancel", w.base()),
            &w.owner,
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["state"], "cancelled");
    assert_eq!(w.claim(&rn).await["job"], Value::Null);

    let id = w.submit(&snap, json!({"max_attempts": 3})).await;
    w.claim(&rn).await;
    w.t.post(
        &format!("{}/jobs/{id}/cancel", w.base()),
        &w.owner,
        json!({}),
    )
    .await;
    // Still claimed until the runner notices on its next check-in.
    assert_eq!(w.state(&id).await, "claimed");
    let p =
        w.t.post(
            &format!("/api/v1/runner/jobs/{id}/progress"),
            &rn.auth,
            json!({"attempt": 1, "lines": ["working"]}),
        )
        .await;
    assert_eq!(p.json()["stop"], true);
    let hb =
        w.t.post("/api/v1/runner/heartbeat", &rn.auth, json!({"jobs": [id]}))
            .await
            .json();
    assert_eq!(hb["stop"][0], id.as_str());
    // Whatever the runner says, a cancelled job ends cancelled and is never retried.
    let (st, body) = w.complete(&rn, &id, 1, "error").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["state"], "cancelled");
    assert_eq!(w.state(&id).await, "cancelled");
});

docker_test!(deadline_times_out_running_job, async {
    let w = world().await;
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    let rn = w.runner(&[]).await;
    let id = w
        .submit(&snap, json!({"deadline_secs": 1, "max_attempts": 3}))
        .await;
    let c = w.claim(&rn).await;
    assert_eq!(c["job"]["deadline_secs"], 1);
    w.sql(
        "UPDATE jobs SET deadline_at = now() - interval '1 second' WHERE id = $1",
        &id,
    )
    .await;
    let rep = rigel_server::jobs::maintenance::tick(&w.t.st)
        .await
        .unwrap();
    assert_eq!(rep.timed_out, 1);
    let j = w.job(&id).await;
    assert_eq!(j["state"], "timed_out");
    assert_eq!(j["error_kind"], "timeout");
    let hb =
        w.t.post("/api/v1/runner/heartbeat", &rn.auth, json!({"jobs": [id]}))
            .await
            .json();
    assert_eq!(hb["stop"].as_array().unwrap().len(), 1);
    let (st, _) = w.complete(&rn, &id, 1, "succeeded").await;
    assert_eq!(st, StatusCode::CONFLICT);

    // A runner that reports after the deadline but before the sweep still cannot win.
    let id2 = w.submit(&snap, json!({"deadline_secs": 1})).await;
    w.claim(&rn).await;
    w.sql(
        "UPDATE jobs SET deadline_at = now() - interval '1 second' WHERE id = $1",
        &id2,
    )
    .await;
    let (_, body) = w.complete(&rn, &id2, 1, "succeeded").await;
    assert_eq!(body["state"], "timed_out");
});

docker_test!(retries_back_off_and_stop_at_max_attempts, async {
    let w = world().await;
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    let rn = w.runner(&[]).await;
    let id = w
        .submit(&snap, json!({"max_attempts": 3, "backoff_secs": 3600}))
        .await;

    w.claim(&rn).await;
    let (_, b) = w.complete(&rn, &id, 1, "error").await;
    assert_eq!(b["state"], "queued");
    // Backed off: nothing to claim until run_after.
    assert_eq!(w.claim(&rn).await["job"], Value::Null);
    let delay: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM run_after - now())::float8 FROM jobs WHERE id = $1",
    )
    .bind(uuid::Uuid::parse_str(&id).unwrap())
    .fetch_one(&w.t.st.db)
    .await
    .unwrap();
    assert!(delay > 3500.0 && delay <= 3600.0, "{delay}");

    w.sql("UPDATE jobs SET run_after = now() WHERE id = $1", &id)
        .await;
    assert_eq!(w.claim(&rn).await["job"]["attempt"], 2);
    let (_, b) = w.complete(&rn, &id, 2, "error").await;
    assert_eq!(b["state"], "queued");
    // Exponential: the second backoff is twice the first.
    let delay: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM run_after - now())::float8 FROM jobs WHERE id = $1",
    )
    .bind(uuid::Uuid::parse_str(&id).unwrap())
    .fetch_one(&w.t.st.db)
    .await
    .unwrap();
    assert!(delay > 7100.0 && delay <= 7200.0, "{delay}");

    w.sql("UPDATE jobs SET run_after = now() WHERE id = $1", &id)
        .await;
    assert_eq!(w.claim(&rn).await["job"]["attempt"], 3);
    let (_, b) = w.complete(&rn, &id, 3, "error").await;
    assert_eq!(b["state"], "failed");
    let j = w.job(&id).await;
    assert_eq!(j["error"], "boom");

    // Failed tests are not retried unless the submitter opts in.
    let plain = w.submit(&snap, json!({"max_attempts": 3})).await;
    w.claim(&rn).await;
    assert_eq!(
        w.complete(&rn, &plain, 1, "failed").await.1["state"],
        "failed"
    );
    let opt = w
        .submit(
            &snap,
            json!({"max_attempts": 2, "backoff_secs": 0, "options": {"retry_failed": true}}),
        )
        .await;
    w.claim(&rn).await;
    assert_eq!(
        w.complete(&rn, &opt, 1, "failed").await.1["state"],
        "queued"
    );
});

docker_test!(idempotency_and_org_concurrency_limit, async {
    let w = world().await;
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    let rn = w.runner(&[]).await;

    let body = json!({"snapshot": snap, "idempotency_key": "nightly-1"});
    let first =
        w.t.post(&format!("{}/jobs", w.base()), &w.owner, body.clone())
            .await;
    let again =
        w.t.post(&format!("{}/jobs", w.base()), &w.owner, body)
            .await;
    assert_eq!(first.status, StatusCode::CREATED);
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(first.json()["id"], again.json()["id"]);

    let r =
        w.t.put(
            &format!("/api/v1/orgs/{}/job-settings", w.org),
            &w.owner,
            json!({"max_concurrent": 1, "artifact_retention_days": 30}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let second = w.submit(&snap, json!({})).await;
    let c = w.claim(&rn).await;
    assert!(c["job"]["id"].is_string());
    // One job is active: the limit holds the other back, for any runner.
    let other = w.runner(&[]).await;
    assert_eq!(w.claim(&other).await["job"], Value::Null);
    let running = c["job"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        w.complete(&rn, &running, 1, "succeeded").await.0,
        StatusCode::OK
    );
    let c2 = w.claim(&other).await;
    assert!(c2["job"]["id"].is_string());
    assert_ne!(c2["job"]["id"], c["job"]["id"]);
    let _ = second;
});

docker_test!(labels_route_jobs_to_matching_runners, async {
    let w = world().await;
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    let plain = w.runner(&["linux"]).await;
    let gpu = w.runner(&["linux", "gpu"]).await;
    let id = w.submit(&snap, json!({"labels": ["gpu"]})).await;
    assert_eq!(w.claim(&plain).await["job"], Value::Null);
    assert_eq!(w.claim(&gpu).await["job"]["id"], id.as_str());
    // A runner cannot ask for labels beyond what its registration token carries.
    let t =
        w.t.post(
            &format!("/api/v1/orgs/{}/runner-tokens", w.org),
            &w.owner,
            json!({"labels": ["linux"]}),
        )
        .await
        .json()["token"]
            .as_str()
            .unwrap()
            .to_string();
    let r =
        w.t.post(
            "/api/v1/runner/register",
            &Auth::None,
            json!({"token": t, "name": "greedy", "labels": ["linux", "prod"]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
});

docker_test!(registration_tokens_are_single_use_and_expire, async {
    let w = world().await;
    let t =
        w.t.post(
            &format!("/api/v1/orgs/{}/runner-tokens", w.org),
            &w.owner,
            json!({}),
        )
        .await
        .json()["token"]
            .as_str()
            .unwrap()
            .to_string();
    let reg = |tok: &str| json!({"token": tok, "name": "n"});
    assert_eq!(
        w.t.post("/api/v1/runner/register", &Auth::None, reg(&t))
            .await
            .status,
        StatusCode::CREATED
    );
    assert_eq!(
        w.t.post("/api/v1/runner/register", &Auth::None, reg(&t))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    let t2 =
        w.t.post(
            &format!("/api/v1/orgs/{}/runner-tokens", w.org),
            &w.owner,
            json!({}),
        )
        .await
        .json()["token"]
            .as_str()
            .unwrap()
            .to_string();
    sqlx::query("UPDATE runner_registration_tokens SET expires_at = now() - interval '1 second'")
        .execute(&w.t.st.db)
        .await
        .unwrap();
    assert_eq!(
        w.t.post("/api/v1/runner/register", &Auth::None, reg(&t2))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        w.t.post("/api/v1/runner/register", &Auth::None, reg("rgt_nope"))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    // The token is stored hashed.
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM runner_registration_tokens WHERE encode(token_hash, 'escape') = $1",
    )
    .bind(&t)
    .fetch_one(&w.t.st.db)
    .await
    .unwrap();
    assert_eq!(leaked, 0);
});

docker_test!(
    revoked_runner_is_rejected_at_once_and_its_jobs_requeue,
    async {
        let w = world().await;
        let snap = w.snapshot(&bundle("http://x", &[])).await;
        let rn = w.runner(&[]).await;
        let id = w.submit(&snap, json!({"max_attempts": 2})).await;
        w.claim(&rn).await;

        let r =
            w.t.delete(
                &format!("/api/v1/orgs/{}/runners/{}", w.org, rn.id),
                &w.owner,
            )
            .await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
        for (p, body) in [
            ("/api/v1/runner/claim", json!({})),
            ("/api/v1/runner/heartbeat", json!({"jobs": []})),
            (
                &format!("/api/v1/runner/jobs/{id}/progress"),
                json!({"attempt": 1}),
            ),
            (
                &format!("/api/v1/runner/jobs/{id}/complete"),
                json!({"attempt": 1, "outcome": "succeeded"}),
            ),
        ] {
            let r = w.t.post(p, &rn.auth, body).await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{p}");
        }
        assert_eq!(
            w.t.get(&format!("/api/v1/runner/jobs/{id}/snapshot"), &rn.auth)
                .await
                .status,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(w.state(&id).await, "queued");
        // A healthy runner takes over.
        let other = w.runner(&[]).await;
        assert_eq!(w.claim(&other).await["job"]["id"], id.as_str());
        // Revoked runners disappear from the listing.
        let list =
            w.t.get(&format!("/api/v1/orgs/{}/runners", w.org), &w.owner)
                .await;
        assert_eq!(list.status, StatusCode::OK, "{}", list.text());
        assert!(
            list.json()
                .as_array()
                .unwrap()
                .iter()
                .all(|x| x["id"] != rn.id.as_str())
        );
    }
);

docker_test!(draining_and_disabled_runners_get_no_work, async {
    let w = world().await;
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    let rn = w.runner(&[]).await;
    let id = w.submit(&snap, json!({})).await;
    for status in ["draining", "disabled"] {
        let r =
            w.t.patch(
                &format!("/api/v1/orgs/{}/runners/{}", w.org, rn.id),
                &w.owner,
                json!({"status": status}),
            )
            .await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
        let c = w.claim(&rn).await;
        assert_eq!(c["job"], Value::Null);
        assert_eq!(c["status"], status);
    }
    w.t.patch(
        &format!("/api/v1/orgs/{}/runners/{}", w.org, rn.id),
        &w.owner,
        json!({"status": "active"}),
    )
    .await;
    assert_eq!(w.claim(&rn).await["job"]["id"], id.as_str());
});

docker_test!(cross_org_isolation, async {
    let w = world().await;
    let bob = w.t.user("bob@b.example").await;
    let org_b = w.t.create_org(&bob, "org-b").await;
    let ws_b = make_ws(&w.t, &bob, &org_b).await;
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    let id = w.submit(&snap, json!({})).await;

    // Org B's runner, with matching (empty) labels, never sees org A's job.
    let rb = w.runner_in(&org_b, &bob, &[]).await;
    assert_eq!(w.claim(&rb).await["job"], Value::Null);
    let ra = w.runner(&[]).await;
    let c = w.claim(&ra).await;
    assert_eq!(c["job"]["id"], id.as_str());

    // ... nor fetch, report on or complete it, even knowing the id.
    assert_eq!(
        w.t.get(&format!("/api/v1/runner/jobs/{id}/snapshot"), &rb.auth)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.complete(&rb, &id, 1, "succeeded").await.0,
        StatusCode::CONFLICT
    );
    let p =
        w.t.post(
            &format!("/api/v1/runner/jobs/{id}/progress"),
            &rb.auth,
            json!({"attempt": 1, "lines": ["x"]}),
        )
        .await;
    assert_eq!(p.status, StatusCode::CONFLICT);
    let hb =
        w.t.post("/api/v1/runner/heartbeat", &rb.auth, json!({"jobs": [id]}))
            .await
            .json();
    assert_eq!(hb["stop"][0], id.as_str());
    // Even after revealing the rest, A's runner still owns it.
    assert_eq!(w.state(&id).await, "claimed");

    // Finish it with an artifact, then org B tries to read everything.
    let up = w
        .t
        .post(
            &format!("/api/v1/runner/jobs/{id}/complete"),
            &ra.auth,
            json!({"attempt": 1, "outcome": "succeeded", "artifacts": [{"name": "r.json", "kind": "json", "data_b64": "e30="}]}),
        )
        .await;
    assert_eq!(up.status, StatusCode::OK, "{}", up.text());
    let arts =
        w.t.get(&format!("{}/jobs/{id}/artifacts", w.base()), &w.owner)
            .await
            .json();
    let aid = arts[0]["id"].as_str().unwrap().to_string();
    let base_a = w.base();
    for (m, p) in [
        ("GET", format!("{base_a}/jobs")),
        ("GET", format!("{base_a}/jobs/{id}")),
        ("GET", format!("{base_a}/jobs/{id}/logs")),
        ("GET", format!("{base_a}/jobs/{id}/artifacts")),
        ("GET", format!("{base_a}/jobs/{id}/artifacts/{aid}")),
        ("POST", format!("{base_a}/jobs/{id}/cancel")),
        ("GET", format!("{base_a}/job-schedules")),
        ("GET", format!("{base_a}/runner-secrets")),
        ("GET", format!("/api/v1/orgs/{}/runners", w.org)),
        ("GET", format!("/api/v1/orgs/{}/job-settings", w.org)),
        ("POST", format!("/api/v1/orgs/{}/runner-tokens", w.org)),
        (
            "DELETE",
            format!("/api/v1/orgs/{}/runners/{}", w.org, ra.id),
        ),
    ] {
        let r =
            w.t.req(
                m.parse().unwrap(),
                &p,
                &bob,
                (m != "GET" && m != "DELETE").then(|| json!({})),
            )
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{m} {p}: {}", r.text());
    }
    // Using org B's own path with org A's ids finds nothing either.
    let base_b = format!("/api/v1/orgs/{org_b}/workspaces/{ws_b}");
    for p in [
        format!("{base_b}/jobs/{id}"),
        format!("{base_b}/jobs/{id}/artifacts/{aid}"),
        format!("{base_b}/jobs/{id}/logs"),
    ] {
        let r = w.t.get(&p, &bob).await;
        assert!(
            r.status == StatusCode::NOT_FOUND || r.json() == json!([]),
            "{p}: {} {}",
            r.status,
            r.text()
        );
    }
    let r =
        w.t.post(&format!("{base_b}/jobs/{id}/cancel"), &bob, json!({}))
            .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // A's snapshot hash is unknown in org B.
    let r =
        w.t.post(&format!("{base_b}/jobs"), &bob, json!({"snapshot": snap}))
            .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Credentials do not cross realms: user tokens are not runner tokens, and vice versa.
    let tok = w.t.token(&w.owner, "admin").await;
    assert_eq!(
        w.t.post("/api/v1/runner/claim", &tok, json!({}))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        w.t.get(&format!("/api/v1/orgs/{}/runners", w.org), &ra.auth)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(w.state(&id).await, "succeeded");
    // Org A's job is untouched by all of it.
    assert_eq!(w.job(&id).await["attempt"], 1);
});

docker_test!(roles_gate_runner_and_job_operations, async {
    let w = world().await;
    let _ = w.t.user("dev@a.example").await;
    let _ = w.t.user("view@a.example").await;
    w.t.add_member(&w.owner, &w.org, "dev@a.example", "member")
        .await;
    w.t.add_member(&w.owner, &w.org, "view@a.example", "viewer")
        .await;
    let dev =
        w.t.login("dev@a.example", "correct-horse-battery")
            .await
            .unwrap();
    let view =
        w.t.login("view@a.example", "correct-horse-battery")
            .await
            .unwrap();
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    let id = w.submit(&snap, json!({})).await;

    // Only admins manage runners and settings.
    for who in [&dev, &view] {
        let r =
            w.t.post(
                &format!("/api/v1/orgs/{}/runner-tokens", w.org),
                who,
                json!({}),
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        let r =
            w.t.put(
                &format!("/api/v1/orgs/{}/job-settings", w.org),
                who,
                json!({"max_concurrent": 1, "artifact_retention_days": 1}),
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    // A developer without a workspace grant cannot see or submit; viewers read only.
    assert_eq!(
        w.t.get(&format!("{}/jobs/{id}", w.base()), &dev)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.t.get(&format!("{}/jobs/{id}", w.base()), &view)
            .await
            .status,
        StatusCode::OK
    );
    let r =
        w.t.post(
            &format!("{}/jobs", w.base()),
            &view,
            json!({"snapshot": snap}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        w.t.post(&format!("{}/jobs/{id}/cancel", w.base()), &view, json!({}))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    // Viewers cannot even list secret names' writers; listing names is allowed, values never.
    let r =
        w.t.put(
            &format!("{}/runner-secrets/K", w.base()),
            &view,
            json!({"value": "x"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // A token scoped read cannot submit.
    let ro = w.t.token(&w.owner, "read").await;
    let r =
        w.t.post(
            &format!("{}/jobs", w.base()),
            &ro,
            json!({"snapshot": snap}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
});

docker_test!(runner_grants_restrict_who_may_dispatch, async {
    let w = world().await;
    let _ = w.t.user("dev@a.example").await;
    w.t.add_member(&w.owner, &w.org, "dev@a.example", "member")
        .await;
    let dev =
        w.t.login("dev@a.example", "correct-horse-battery")
            .await
            .unwrap();
    let dev_id = w.t.user_id(&dev).await;
    // Give the developer workspace access.
    let r =
        w.t.put(
            &format!("{}/members/{dev_id}", w.base()),
            &w.owner,
            json!({"role": "editor"}),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.text());
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    // No runner yet: the job simply waits.
    let r =
        w.t.post(
            &format!("{}/jobs", w.base()),
            &dev,
            json!({"snapshot": snap}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    // A runner restricted to the owner: the developer may no longer dispatch to it.
    let rn = w.runner(&[]).await;
    let owner_id = w.t.user_id(&w.owner).await;
    let r =
        w.t.put(
            &format!(
                "/api/v1/orgs/{}/runners/{}/grants/user/{owner_id}",
                w.org, rn.id
            ),
            &w.owner,
            json!({"role": "editor"}),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.text());
    let r =
        w.t.post(
            &format!("{}/jobs", w.base()),
            &dev,
            json!({"snapshot": snap}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r =
        w.t.post(
            &format!("{}/jobs", w.base()),
            &w.owner,
            json!({"snapshot": snap}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
});

docker_test!(
    secrets_are_delivered_at_claim_and_never_stored_or_shown,
    async {
        let w = world().await;
        let m = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/echo"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&m)
            .await;
        // The secret travels in the URL, so it is on the wire and in every report that lists URLs.
        let snap = w
            .snapshot(&bundle(&m.uri(), &[("echo", "/echo?k={{api_key}}", None)]))
            .await;
        let put = |v: &str| json!({"value": v});
        let r =
            w.t.put(
                &format!("{}/runner-secrets/api_key", w.base()),
                &w.owner,
                put(SECRET),
            )
            .await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
        // Names are listed, values never.
        let names =
            w.t.get(&format!("{}/runner-secrets", w.base()), &w.owner)
                .await;
        assert_eq!(names.json(), json!(["api_key"]));
        assert!(!names.text().contains(SECRET));
        // Encrypted at rest.
        let stored: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM runner_secrets")
            .fetch_one(&w.t.st.db)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&stored).contains(SECRET));

        // Unknown secret refs fail the job at claim, without reaching a runner.
        let bad = w.submit(&snap, json!({"secret_refs": ["nope"]})).await;
        let rn = w.runner(&[]).await;
        assert_eq!(w.claim(&rn).await["job"], Value::Null);
        let jb = w.job(&bad).await;
        assert_eq!(jb["state"], "failed");
        assert_eq!(jb["error_kind"], "secret");

        // 1. A real agent run: the secret is used on the wire but appears nowhere afterwards.
        let id = w.submit(&snap, json!({"secret_refs": ["api_key"]})).await;
        let agent = w.agent(&rn).await;
        assert!(
            matches!(agent.poll_once().await.unwrap(), Poll::Ran { state, .. } if state == "succeeded")
        );
        let reqs = m.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(
            reqs[0].url.query().unwrap().contains(SECRET),
            "runner did use the secret"
        );
        assert_clean(&w, &id).await;

        // 2. A hostile or careless runner that echoes the secret in everything it uploads.
        let id2 = w.submit(&snap, json!({"secret_refs": ["api_key"]})).await;
        let c = w.claim(&rn).await;
        assert_eq!(
            c["job"]["secrets"]["api_key"], SECRET,
            "delivered in the claim response"
        );
        let leak = format!("token={SECRET}");
        let escaped = serde_json::to_string(&leak).unwrap();
        w.t.post(
            &format!("/api/v1/runner/jobs/{id2}/progress"),
            &rn.auth,
            json!({"attempt": 1, "lines": [leak, "plain"]}),
        )
        .await;
        use base64::Engine as _;
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let r = w
        .t
        .post(
            &format!("/api/v1/runner/jobs/{id2}/complete"),
            &rn.auth,
            json!({
                "attempt": 1, "outcome": "failed", "error": leak,
                "summary": {"note": leak, leak.clone(): 1},
                "artifacts": [
                    {"name": "report.json", "kind": "json", "data_b64": b64(&format!("{{\"x\":{escaped}}}"))},
                    {"name": "run.log", "kind": "log", "data_b64": b64(&leak)},
                ]
            }),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_clean(&w, &id2).await;
        let logs =
            w.t.get(&format!("{}/jobs/{id2}/logs", w.base()), &w.owner)
                .await
                .text();
        assert!(logs.contains("token=***") && logs.contains("plain"));

        // The job row itself never holds the value.
        let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE options::text LIKE '%' || $1 || '%' OR coalesce(error,'') LIKE '%' || $1 || '%'",
    )
    .bind(SECRET)
    .fetch_one(&w.t.st.db)
    .await
    .unwrap();
        assert_eq!(n, 0);
        // Workspace members without SecretUse cannot reference secrets at all.
        let _ = w.t.user("view@a.example").await;
        w.t.add_member(&w.owner, &w.org, "view@a.example", "viewer")
            .await;
        let view =
            w.t.login("view@a.example", "correct-horse-battery")
                .await
                .unwrap();
        let r =
            w.t.post(
                &format!("{}/jobs", w.base()),
                &view,
                json!({"snapshot": snap, "secret_refs": ["api_key"]}),
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
);

/// Nothing a user, auditor or log reader can fetch for the job may contain the secret.
async fn assert_clean(w: &W, id: &str) {
    let mut seen = vec![
        w.t.get(&format!("{}/jobs/{id}", w.base()), &w.owner)
            .await
            .text(),
        w.t.get(&format!("{}/jobs", w.base()), &w.owner)
            .await
            .text(),
        w.t.get(&format!("{}/jobs/{id}/logs", w.base()), &w.owner)
            .await
            .text(),
        w.t.get(
            &format!("/api/v1/orgs/{}/audit/export?format=json", w.org),
            &w.owner,
        )
        .await
        .text(),
        w.t.get(
            &format!("/api/v1/orgs/{}/audit/export?format=csv", w.org),
            &w.owner,
        )
        .await
        .text(),
    ];
    let arts =
        w.t.get(&format!("{}/jobs/{id}/artifacts", w.base()), &w.owner)
            .await
            .json();
    for a in arts.as_array().unwrap() {
        let r =
            w.t.get(
                &format!(
                    "{}/jobs/{id}/artifacts/{}",
                    w.base(),
                    a["id"].as_str().unwrap()
                ),
                &w.owner,
            )
            .await;
        assert_eq!(r.status, StatusCode::OK);
        seen.push(r.text());
    }
    assert!(seen.len() >= 5);
    let escaped = serde_json::to_string(SECRET).unwrap();
    for s in &seen {
        assert!(!s.contains(SECRET), "secret leaked: {s}");
        assert!(!s.contains(&escaped[1..escaped.len() - 1]));
    }
    // Raw database check across every job-related table.
    for q in [
        "SELECT count(*) FROM job_logs WHERE line LIKE '%' || $1 || '%'",
        "SELECT count(*) FROM job_artifacts WHERE position(convert_to($1,'UTF8') in data) > 0",
        "SELECT count(*) FROM jobs WHERE summary::text LIKE '%' || $1 || '%'",
        "SELECT count(*) FROM audit_log WHERE detail LIKE '%' || $1 || '%'",
    ] {
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(q.to_owned()))
            .bind(SECRET)
            .fetch_one(&w.t.st.db)
            .await
            .unwrap();
        assert_eq!(n, 0, "{q}");
    }
}

docker_test!(org_policy_can_forbid_runner_locations, async {
    let w = world().await;
    let m = ok_server().await;
    let snap = w.snapshot(&bundle(&m.uri(), &[("ok", "/ok", None)])).await;
    let rn = w.runner(&["ci"]).await;
    let agent = w.agent(&rn).await;
    let policy = |allow: &str| {
        json!({
            "max_concurrent": 10, "artifact_retention_days": 30,
            "policy_toml": format!("version = 1\n[execution]\nallow = [{allow}]\n"),
        })
    };
    let url = format!("/api/v1/orgs/{}/job-settings", w.org);

    // Runs may only happen locally: the runner refuses before sending anything.
    let r = w.t.put(&url, &w.owner, policy("\"local\"")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let id = w.submit(&snap, json!({"labels": ["ci"]})).await;
    assert!(
        matches!(agent.poll_once().await.unwrap(), Poll::Ran { state, .. } if state == "failed")
    );
    let j = w.job(&id).await;
    assert_eq!(j["error_kind"], "policy");
    assert!(
        j["error"].as_str().unwrap().contains("runner:ci"),
        "{}",
        j["error"]
    );
    assert_eq!(
        m.received_requests().await.unwrap().len(),
        0,
        "nothing was sent"
    );
    // Retried policy failures are not a thing: it failed on attempt 1.
    assert_eq!(j["attempt"], 1);

    // Allowing that runner label lets the same job through.
    w.t.put(&url, &w.owner, policy("\"runner:ci\"")).await;
    let id = w.submit(&snap, json!({"labels": ["ci"]})).await;
    assert!(
        matches!(agent.poll_once().await.unwrap(), Poll::Ran { state, .. } if state == "succeeded")
    );
    assert_eq!(w.job(&id).await["state"], "succeeded");
    assert_eq!(m.received_requests().await.unwrap().len(), 1);

    // A runner's own policy file can restrict further than the org does.
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("p.toml");
    std::fs::write(&f, "version = 1\n[execution]\nallow = [\"runner:other\"]\n").unwrap();
    let strict = Agent::new(AgentConfig {
        url: w.serve().await,
        token: rn.token.clone(),
        exec: ExecConfig {
            policy_files: vec![f],
            work_dir: None,
        },
        wait_secs: 0,
    })
    .unwrap();
    w.submit(&snap, json!({"labels": ["ci"]})).await;
    assert!(
        matches!(strict.poll_once().await.unwrap(), Poll::Ran { state, .. } if state == "failed")
    );
    assert_eq!(m.received_requests().await.unwrap().len(), 1);
});

docker_test!(
    schedules_fire_once_and_stop_when_creator_loses_access,
    async {
        let w = world().await;
        let snap = w.snapshot(&bundle("http://x", &[])).await;
        let bad =
            w.t.post(
                &format!("{}/job-schedules", w.base()),
                &w.owner,
                json!({"name": "n", "cron": "nonsense", "job": {"snapshot": snap}}),
            )
            .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
        let r = w
        .t
        .post(
            &format!("{}/job-schedules", w.base()),
            &w.owner,
            json!({"name": "every minute", "cron": "* * * * *", "job": {"snapshot": snap, "labels": ["x"]}}),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        let sid = r.json()["id"].as_str().unwrap().to_string();
        // Not due yet.
        assert_eq!(
            rigel_server::jobs::maintenance::tick(&w.t.st)
                .await
                .unwrap()
                .scheduled,
            0
        );
        w.sql(
            "UPDATE job_schedules SET next_run_at = now() - interval '1 minute' WHERE id = $1",
            &sid,
        )
        .await;
        assert_eq!(
            rigel_server::jobs::maintenance::tick(&w.t.st)
                .await
                .unwrap()
                .scheduled,
            1
        );
        // Fired once; the next firing moved ahead.
        assert_eq!(
            rigel_server::jobs::maintenance::tick(&w.t.st)
                .await
                .unwrap()
                .scheduled,
            0
        );
        let jobs =
            w.t.get(&format!("{}/jobs", w.base()), &w.owner)
                .await
                .json();
        assert_eq!(jobs.as_array().unwrap().len(), 1);
        assert_eq!(jobs[0]["schedule_id"], sid.as_str());
        assert_eq!(jobs[0]["labels"], json!(["x"]));

        // Removing the creator's access disables the schedule rather than running it.
        w.sql(
            "UPDATE job_schedules SET next_run_at = now() - interval '1 minute' WHERE id = $1",
            &sid,
        )
        .await;
        sqlx::query("DELETE FROM org_members WHERE user_id = (SELECT created_by FROM job_schedules WHERE id = $1)")
        .bind(uuid::Uuid::parse_str(&sid).unwrap())
        .execute(&w.t.st.db)
        .await
        .unwrap();
        assert_eq!(
            rigel_server::jobs::maintenance::tick(&w.t.st)
                .await
                .unwrap()
                .scheduled,
            0
        );
        let enabled: bool = sqlx::query_scalar("SELECT enabled FROM job_schedules WHERE id = $1")
            .bind(uuid::Uuid::parse_str(&sid).unwrap())
            .fetch_one(&w.t.st.db)
            .await
            .unwrap();
        assert!(!enabled);
    }
);

docker_test!(uploads_are_size_and_shape_capped, async {
    let w = world().await;
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    // Hostile bundles.
    for files in [
        json!({"rigel.toml": "x", "../escape": "y"}),
        json!({"rigel.toml": "x", "/etc/passwd": "y"}),
        json!({"nope.toml": "x"}),
    ] {
        let r =
            w.t.post(
                &format!("{}/job-snapshots", w.base()),
                &w.owner,
                json!({"files": files}),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{files}");
    }
    let rn = w.runner(&[]).await;
    let id = w.submit(&snap, json!({})).await;
    w.claim(&rn).await;
    use base64::Engine as _;
    let big = base64::engine::general_purpose::STANDARD.encode(vec![b'a'; 8 * 1024 * 1024 + 1]);
    let body = |arts: Value| json!({"attempt": 1, "outcome": "succeeded", "artifacts": arts});
    let url = format!("/api/v1/runner/jobs/{id}/complete");
    let post = |b: Value| w.t.post(&url, &rn.auth, b);
    for arts in [
        json!([{"name": "big.json", "kind": "json", "data_b64": big}]),
        json!([{"name": "../x", "kind": "json", "data_b64": "e30="}]),
        json!([{"name": "a.json", "kind": "exe", "data_b64": "e30="}]),
        json!([{"name": "a.json", "kind": "json", "data_b64": "!!!"}]),
        json!(
            (0..11)
                .map(|i| json!({"name": format!("a{i}.json"), "kind": "json", "data_b64": "e30="}))
                .collect::<Vec<_>>()
        ),
    ] {
        let r = post(body(arts.clone())).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    }
    // Nothing was stored and the job is still the runner's to finish.
    assert_eq!(w.state(&id).await, "claimed");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM job_artifacts")
        .fetch_one(&w.t.st.db)
        .await
        .unwrap();
    assert_eq!(n, 0);
    let r = post(body(
        json!([{"name": "ok.json", "kind": "json", "data_b64": "e30="}]),
    ))
    .await;
    assert_eq!(r.status, StatusCode::OK);
});

docker_test!(artifacts_expire_with_retention, async {
    let w = world().await;
    let snap = w.snapshot(&bundle("http://x", &[])).await;
    let rn = w.runner(&[]).await;
    let id = w.submit(&snap, json!({})).await;
    w.claim(&rn).await;
    let r = w
        .t
        .post(
            &format!("/api/v1/runner/jobs/{id}/complete"),
            &rn.auth,
            json!({"attempt": 1, "outcome": "succeeded", "artifacts": [{"name": "a.json", "kind": "json", "data_b64": "e30="}]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let days: i64 = sqlx::query_scalar(
        "SELECT round(extract(epoch FROM expires_at - created_at) / 86400)::bigint FROM job_artifacts",
    )
    .fetch_one(&w.t.st.db)
    .await
    .unwrap();
    assert_eq!(days, 30, "default retention");
    sqlx::query("UPDATE job_artifacts SET expires_at = now() - interval '1 second'")
        .execute(&w.t.st.db)
        .await
        .unwrap();
    // Expired artifacts are already invisible, and the sweep removes them.
    let list =
        w.t.get(&format!("{}/jobs/{id}/artifacts", w.base()), &w.owner)
            .await
            .json();
    assert_eq!(list, json!([]));
    assert_eq!(
        rigel_server::jobs::maintenance::tick(&w.t.st)
            .await
            .unwrap()
            .artifacts_expired,
        1
    );
});
