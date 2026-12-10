//! `pm.oauth` and the `pm.mail` link/OTP helpers through the collection runner,
//! in JavaScript and Python.

use std::time::Duration;

use rigel_capture::oidc::{OidcConfig, OidcOptions};
use rigel_capture::{Capture, CaptureOptions};
use rigel_engine::{RunOptions, Runner};
use rigel_model::{
    Auth, Collection, CollectionMeta, Folder, Item, Request, RequestItem, Script, ScriptLang,
    Scripts,
};
use rigel_script::{Limits, TestStatus};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use wiremock::matchers::{header_regex, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection(lang: ScriptLang, pre: &str, tests: &str, url: String) -> Collection {
    let mut r = Request::new("A", "GET", url);
    r.headers.push(rigel_model::KeyValue::new(
        "Authorization",
        "Bearer {{oauth_access_token}}",
    ));
    r.scripts.pre_request = Some(Script {
        lang,
        code: pre.into(),
    });
    r.scripts.tests = Some(Script {
        lang,
        code: tests.into(),
    });
    Collection {
        meta: CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "C".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
        root: Folder {
            name: "C".into(),
            seq: 0,
            path: String::new(),
            auth: Auth::Inherit,
            scripts: Scripts::default(),
            items: vec![Item::Request(RequestItem {
                path: "A.req.toml".into(),
                request: r,
            })],
        },
        environments: vec![],
    }
}

async fn capture() -> Capture {
    Capture::start(CaptureOptions {
        smtp: Some("127.0.0.1:0".parse().unwrap()),
        http: None,
        oidc: Some(OidcOptions {
            addr: "127.0.0.1:0".parse().unwrap(),
            config: OidcConfig::dev_default(),
            key_file: None,
        }),
        ..CaptureOptions::default()
    })
    .await
    .unwrap()
}

/// The API under test accepts only a bearer token (any non-empty one here).
async fn api() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(header_regex(
            "authorization",
            "^Bearer [A-Za-z0-9._-]{20,}$",
        ))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    server
}

async fn run(cap: &Capture, c: &Collection) {
    let opts = RunOptions {
        capture: Some(cap.handler(Some("r1".into()))),
        script_limits: Limits {
            timeout: Duration::from_secs(8),
            ..Limits::default()
        },
        ..RunOptions::default()
    };
    let summary = Runner::default().run(c, &opts, |_| {}).await;
    let r = &summary.results[0];
    assert!(r.error.is_none(), "{:?}", r.error);
    let failed: Vec<_> = r
        .tests
        .iter()
        .filter(|t| t.status != TestStatus::Passed)
        .collect();
    assert!(failed.is_empty(), "{failed:?}");
    assert!(!r.tests.is_empty());
}

#[tokio::test]
async fn js_login_sets_run_values_and_faults_apply() {
    let cap = capture().await;
    let server = api().await;
    let c = collection(
        ScriptLang::Js,
        r#"
        const t = await pm.oauth.login("alice", { preset: "google" });
        pm.variables.set("sub", t.claims.sub);
        await pm.oauth.fault("missing_email");
        const t2 = await pm.oauth.login("bob", "keycloak");
        pm.variables.set("bob_email", String(t2.claims.email));
        pm.variables.set("bob_roles", JSON.stringify(t2.claims.realm_access.roles));
        "#,
        r#"
        pm.test("token reached the API", () => pm.response.to.have.status(200));
        pm.test("claims", () => {
          pm.expect(pm.variables.get("sub")).to.eql("alice");
          pm.expect(pm.variables.get("bob_email")).to.eql("undefined");
          pm.expect(pm.variables.get("bob_roles")).to.eql('["user"]');
          pm.expect(pm.globals.get("oauth_id_token").split(".").length).to.eql(3);
        });
        pm.test("issuer", async () => {
          pm.expect(await pm.oauth.issuer("okta")).to.match(/\/okta\/oauth2\/default$/);
        });
        "#,
        format!("{}/", server.uri()),
    );
    run(&cap, &c).await;
}

#[tokio::test]
async fn python_login_sets_run_values() {
    let cap = capture().await;
    let server = api().await;
    let c = collection(
        ScriptLang::Python,
        "t = pm.oauth.login(\"alice\", preset=\"entra\")\n\
         pm.variables.set(\"tid\", t[\"claims\"][\"tid\"])\n\
         pm.oauth.fault(\"expired_token\", times=1)\n\
         pm.variables.set(\"faults\", str(len(pm.oauth.faults())))\n",
        "pm.test(\"authorized\", lambda: pm.response.to.have.status(200))\n\
         pm.test(\"tenant\", lambda: pm.expect(pm.variables.get(\"tid\")).to.equal(\"00000000-0000-4000-8000-00000000a11c\"))\n\
         pm.test(\"fault queued\", lambda: pm.expect(pm.variables.get(\"faults\")).to.equal(\"1\"))\n\
         pm.test(\"run value\", lambda: pm.expect(len(pm.globals.get(\"oauth_access_token\")) > 20).to.equal(True))\n",
        format!("{}/", server.uri()),
    );
    run(&cap, &c).await;
    let idp = cap.oidc.as_ref().unwrap();
    assert_eq!(idp.faults().len(), 1, "the queued fault is still waiting");
}

/// One message over SMTP.
async fn send_mail(addr: std::net::SocketAddr, rcpt: &str, data: &str) {
    let s = TcpStream::connect(addr).await.unwrap();
    let (rd, mut wr) = s.into_split();
    let mut rd = BufReader::new(rd);
    let mut line = String::new();
    rd.read_line(&mut line).await.unwrap();
    for cmd in [
        "EHLO t".to_owned(),
        "MAIL FROM:<app@example.test>".to_owned(),
        format!("RCPT TO:<{rcpt}>"),
        "DATA".to_owned(),
    ] {
        wr.write_all(format!("{cmd}\r\n").as_bytes()).await.unwrap();
        loop {
            line.clear();
            rd.read_line(&mut line).await.unwrap();
            if line.as_bytes().get(3) != Some(&b'-') {
                break;
            }
        }
    }
    wr.write_all(format!("{data}\r\n.\r\n").as_bytes())
        .await
        .unwrap();
    line.clear();
    rd.read_line(&mut line).await.unwrap();
    wr.write_all(b"QUIT\r\n").await.unwrap();
}

#[tokio::test]
async fn mail_link_and_otp_helpers() {
    let cap = capture().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    send_mail(
        cap.smtp_addr.unwrap(),
        "run-r1+a@example.test",
        "Subject: Verify\r\n\r\nOrder 12 ok. Your code: 4829.\r\n\
         Help: https://app.test/help\r\nVerify: https://app.test/verify?t=abc",
    )
    .await;
    let js = collection(
        ScriptLang::Js,
        "",
        r#"
        pm.test("helpers", async () => {
          const m = await pm.mail.waitFor({ subject: "Verify", runOnly: true });
          pm.expect(m.link("/verify")).to.eql("https://app.test/verify?t=abc");
          pm.expect(m.link()).to.eql("https://app.test/help");
          pm.expect(m.link(/nope/)).to.eql(null);
          pm.expect(m.otp()).to.eql("4829");
          pm.expect(m.otp(4)).to.eql("4829");
          pm.expect(m.otp(6)).to.eql(null);
        });
        "#,
        format!("{}/", server.uri()),
    );
    run(&cap, &js).await;
    let py = collection(
        ScriptLang::Python,
        "",
        "m = pm.mail.wait_for({\"subject\": \"Verify\", \"runOnly\": True})\n\
         pm.test(\"otp\", lambda: pm.expect(m.otp()).to.equal(\"4829\"))\n\
         pm.test(\"otp6\", lambda: pm.expect(m.otp(6)).to.equal(None))\n\
         pm.test(\"link\", lambda: pm.expect(m.link()).to.equal(\"https://app.test/help\"))\n",
        format!("{}/", server.uri()),
    );
    run(&cap, &py).await;
}
