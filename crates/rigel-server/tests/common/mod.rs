//! Shared integration-test harness: a throwaway Postgres container and a request helper.
#![allow(dead_code)]

use std::process::Command;
use std::sync::{Arc, Mutex, Weak};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use rigel_server::dns::{DnsFuture, DnsResolver};
use rigel_server::{Config, Shared, build_state_with, router};
use serde_json::Value;
use tower::ServiceExt;

/// Whether docker-gated tests are enabled.
pub fn docker_enabled() -> bool {
    if std::env::var("RIGEL_DOCKER_TESTS").as_deref() == Ok("1") {
        true
    } else {
        eprintln!("skipping: set RIGEL_DOCKER_TESTS=1 to run Postgres integration tests");
        false
    }
}

/// A running Postgres container, removed when the last test using it finishes.
pub struct Pg {
    name: String,
    port: u16,
}

impl Drop for Pg {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.name])
            .output();
    }
}

static SHARED: Mutex<Weak<Pg>> = Mutex::new(Weak::new());

fn start_pg() -> Arc<Pg> {
    let mut guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pg) = guard.upgrade() {
        return pg;
    }
    let name = format!("rigel-test-pg-{}", uuid::Uuid::new_v4().simple());
    let out = Command::new("docker")
        .args([
            "run",
            "-d",
            "--rm",
            "--name",
            &name,
            "-p",
            "127.0.0.1::5432",
            "-e",
            "POSTGRES_PASSWORD=pw",
            "postgres:16-alpine",
        ])
        .output()
        .expect("docker is required");
    assert!(
        out.status.success(),
        "docker run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let port_out = Command::new("docker")
        .args(["port", &name, "5432/tcp"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&port_out.stdout).to_string();
    let port: u16 = text
        .lines()
        .next()
        .unwrap()
        .rsplit(':')
        .next()
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let pg = Arc::new(Pg {
        name: name.clone(),
        port,
    });
    for _ in 0..60 {
        let ok = Command::new("docker")
            .args([
                "exec",
                &name,
                "pg_isready",
                "-h",
                "127.0.0.1",
                "-U",
                "postgres",
            ])
            .output()
            .is_ok_and(|o| o.status.success());
        if ok {
            // The image's init runs a temporary server on the Unix socket only, then
            // restarts it: check over TCP (as the tests connect) so that phase never
            // counts as ready, and require a real query too.
            let q = Command::new("docker")
                .args([
                    "exec",
                    &name,
                    "psql",
                    "-h",
                    "127.0.0.1",
                    "-U",
                    "postgres",
                    "-tAc",
                    "select 1",
                ])
                .output()
                .is_ok_and(|o| o.status.success());
            if q {
                *guard = Arc::downgrade(&pg);
                return pg;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    panic!("postgres did not become ready");
}

/// In-memory DNS: name -> TXT records.
#[derive(Default)]
pub struct MockDns(pub Mutex<std::collections::HashMap<String, Vec<String>>>);

impl MockDns {
    pub fn set(&self, name: &str, records: Vec<String>) {
        self.0.lock().unwrap().insert(name.to_string(), records);
    }
}

impl DnsResolver for MockDns {
    fn txt_records<'a>(&'a self, name: &'a str) -> DnsFuture<'a> {
        let r = self.0.lock().unwrap().get(name).cloned();
        Box::pin(async move { r.ok_or_else(|| "NXDOMAIN".to_string()) })
    }
}

/// One isolated database plus a router bound to it.
pub struct TestApp {
    pub dns: Arc<MockDns>,
    pub st: Shared,
    pub app: Router,
    pub db_url: String,
    _pg: Arc<Pg>,
}

pub async fn spawn_app() -> TestApp {
    spawn_app_with(|_| {}).await
}

pub async fn spawn_app_with(tweak: impl FnOnce(&mut Config)) -> TestApp {
    let pg = tokio::task::spawn_blocking(start_pg).await.unwrap();
    let db = format!("t_{}", uuid::Uuid::new_v4().simple());
    let admin_url = format!("postgres://postgres:pw@127.0.0.1:{}/postgres", pg.port);
    let admin = sqlx::PgPool::connect(&admin_url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    let db_url = format!("postgres://postgres:pw@127.0.0.1:{}/{db}", pg.port);
    let mut cfg = Config::for_tests(&db_url);
    tweak(&mut cfg);
    let dns = Arc::new(MockDns::default());
    let st = build_state_with(cfg, dns.clone()).await.unwrap();
    let app = router(st.clone());
    TestApp {
        dns,
        st,
        app,
        db_url,
        _pg: pg,
    }
}

/// Credentials attached to a request.
#[derive(Clone, Default)]
pub enum Auth {
    #[default]
    None,
    Bearer(String),
    /// Session cookie only (no CSRF header).
    Cookie(String),
    /// Session cookie plus CSRF header.
    Session {
        cookie: String,
        csrf: String,
    },
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
    pub fn set_cookies(&self) -> Vec<String> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect()
    }
}

impl TestApp {
    pub async fn req(&self, method: Method, path: &str, auth: &Auth, body: Option<Value>) -> Resp {
        self.req_h(method, path, auth, body, &[]).await
    }

    pub async fn req_h(
        &self,
        method: Method,
        path: &str,
        auth: &Auth,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> Resp {
        let mut b = Request::builder().method(method).uri(path);
        match auth {
            Auth::None => {}
            Auth::Bearer(t) => b = b.header(header::AUTHORIZATION, format!("Bearer {t}")),
            Auth::Cookie(c) => b = b.header(header::COOKIE, c),
            Auth::Session { cookie, csrf } => {
                b = b
                    .header(header::COOKIE, cookie)
                    .header("x-csrf-token", csrf)
            }
        }
        for (k, v) in extra {
            b = b.header(*k, *v);
        }
        let req = match body {
            Some(v) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => b.body(Body::empty()).unwrap(),
        };
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let (parts, body) = resp.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes().to_vec();
        Resp {
            status: parts.status,
            headers: parts.headers,
            body: bytes,
        }
    }

    pub async fn get(&self, path: &str, auth: &Auth) -> Resp {
        self.req(Method::GET, path, auth, None).await
    }
    pub async fn post(&self, path: &str, auth: &Auth, body: Value) -> Resp {
        self.req(Method::POST, path, auth, Some(body)).await
    }
    pub async fn put(&self, path: &str, auth: &Auth, body: Value) -> Resp {
        self.req(Method::PUT, path, auth, Some(body)).await
    }
    pub async fn patch(&self, path: &str, auth: &Auth, body: Value) -> Resp {
        self.req(Method::PATCH, path, auth, Some(body)).await
    }
    pub async fn delete(&self, path: &str, auth: &Auth) -> Resp {
        self.req(Method::DELETE, path, auth, None).await
    }

    /// Sign up (if needed) and log in; returns a session `Auth`.
    pub async fn user(&self, email: &str) -> Auth {
        let r = self
            .post("/api/v1/auth/signup", &Auth::None, serde_json::json!({"email": email, "password": "correct-horse-battery", "name": email}))
            .await;
        assert!(
            r.status == StatusCode::CREATED || r.status == StatusCode::CONFLICT,
            "signup: {}",
            r.text()
        );
        self.login(email, "correct-horse-battery")
            .await
            .expect("login")
    }

    pub async fn login(&self, email: &str, pw: &str) -> Option<Auth> {
        let r = self
            .post(
                "/api/v1/auth/login",
                &Auth::None,
                serde_json::json!({"email": email, "password": pw}),
            )
            .await;
        if r.status != StatusCode::OK {
            return None;
        }
        let cookie = r.set_cookies()[0].split(';').next().unwrap().to_string();
        let csrf = r.json()["csrf_token"].as_str().unwrap().to_string();
        Some(Auth::Session { cookie, csrf })
    }

    /// Create an API token with the given scope for a session user.
    pub async fn token(&self, who: &Auth, scope: &str) -> Auth {
        let r = self
            .post(
                "/api/v1/tokens",
                who,
                serde_json::json!({"name": "t", "scope": scope}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        Auth::Bearer(r.json()["token"].as_str().unwrap().to_string())
    }

    pub async fn user_id(&self, who: &Auth) -> String {
        self.get("/api/v1/auth/me", who).await.json()["user"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    pub async fn create_org(&self, who: &Auth, slug: &str) -> String {
        let r = self
            .post(
                "/api/v1/orgs",
                who,
                serde_json::json!({"slug": slug, "name": slug}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        r.json()["id"].as_str().unwrap().to_string()
    }

    /// Invite `email` (the invitee must already exist with the standard test password)
    /// and have them accept; returns once they are a member.
    pub async fn add_member(&self, who: &Auth, org: &str, email: &str, role: &str) {
        let token = self.invite(who, org, email, role).await;
        let invitee = self
            .login(email, "correct-horse-battery")
            .await
            .expect("invitee login");
        let r = self
            .post(
                "/api/v1/invitations/accept",
                &invitee,
                serde_json::json!({"token": token}),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }

    /// Create an invitation and return its secret.
    pub async fn invite(&self, who: &Auth, org: &str, email: &str, role: &str) -> String {
        let r = self
            .post(
                &format!("/api/v1/orgs/{org}/members"),
                who,
                serde_json::json!({"email": email, "role": role}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        r.json()["token"].as_str().unwrap().to_string()
    }

    /// Claim `domain` for the org and prove ownership through the mock DNS.
    pub async fn verify_domain(&self, who: &Auth, org: &str, domain: &str) {
        let r = self
            .post(
                &format!("/api/v1/orgs/{org}/domains"),
                who,
                serde_json::json!({"domain": domain}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        let j = r.json();
        self.dns.set(
            j["txt_name"].as_str().unwrap(),
            vec![j["txt_value"].as_str().unwrap().to_string()],
        );
        let r = self
            .post(
                &format!("/api/v1/orgs/{org}/domains/{domain}/verify"),
                who,
                serde_json::json!({}),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
}
