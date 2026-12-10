//! `pm.mail` / `pm.webhook` / `pm.sms` end to end through the collection runner.

use std::net::SocketAddr;
use std::time::Duration;

use rigel_capture::{Capture, CaptureOptions};
use rigel_engine::{RunOptions, Runner};
use rigel_model::{
    Auth, Collection, CollectionMeta, Folder, Item, Request, RequestItem, Script, ScriptLang,
    Scripts,
};
use rigel_script::{Limits, TestStatus};
mod common;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection(tests: &str, url: String) -> Collection {
    let mut r = Request::new("A", "GET", url);
    r.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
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

/// A tiny SMTP client: one message, no error handling beyond unwraps.
async fn send_mail(addr: SocketAddr, rcpt: &str, data: &str) {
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
    assert!(line.starts_with("250"), "{line}");
    wr.write_all(b"QUIT\r\n").await.unwrap();
}

async fn ok_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    server
}

fn opts(cap: &Capture, run_id: &str) -> RunOptions {
    RunOptions {
        capture: Some(cap.handler(Some(run_id.into()))),
        script_limits: Limits {
            timeout: Duration::from_secs(8),
            ..Limits::default()
        },
        ..RunOptions::default()
    }
}

async fn capture() -> Capture {
    Capture::start(CaptureOptions {
        smtp: Some("127.0.0.1:0".parse().unwrap()),
        http: Some("127.0.0.1:0".parse().unwrap()),
        ..CaptureOptions::default()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn mail_wait_for_finds_mail_that_arrives_during_the_script() {
    let cap = capture().await;
    let server = ok_server().await;
    let smtp = cap.smtp_addr.unwrap();
    // Mail for another run must be ignored by `runOnly`.
    send_mail(
        smtp,
        "run-other+x@example.test",
        "Subject: Welcome\r\n\r\ncode 111111",
    )
    .await;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        send_mail(
            smtp,
            "run-r42+signup@example.test",
            "From: App <app@example.test>\r\nTo: run-r42+signup@example.test\r\n\
             Subject: Welcome aboard\r\n\r\nYour code is 482913.\r\nConfirm: https://app.test/c?t=1",
        )
        .await;
    });
    let c = collection(
        r#"
        pm.test("mail arrives", async () => {
          const m = await pm.mail.waitFor({ subject: "^Welcome", runOnly: true }, { timeout: 5000 });
          pm.expect(m.subject).to.eql("Welcome aboard");
          pm.expect(m.from).to.eql("app@example.test");
          pm.expect(m.code()).to.eql("482913");
          pm.expect(m.code("code is (\\d+)")).to.eql("482913");
          pm.expect(m.links[0]).to.eql("https://app.test/c?t=1");
          pm.expect(m.headers.subject).to.eql("Welcome aboard");
        });
        pm.test("list and clear", async () => {
          const all = await pm.mail.list({});
          pm.expect(all.length).to.eql(2);
          await pm.mail.clear({ runOnly: true });
          pm.expect((await pm.mail.list({ runOnly: true })).length).to.eql(0);
          pm.expect((await pm.mail.list({})).length).to.eql(1);
        });
        "#,
        format!("{}/", server.uri()),
    );
    let summary = Runner::default().run(&c, &opts(&cap, "r42"), |_| {}).await;
    let r = &summary.results[0];
    assert!(r.error.is_none(), "{:?}", r.error);
    let failed: Vec<_> = r
        .tests
        .iter()
        .filter(|t| t.status != TestStatus::Passed)
        .collect();
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(r.tests.len(), 2);
}

#[tokio::test]
async fn webhook_and_sms_wait_for_and_timeouts() {
    let cap = capture().await;
    let server = ok_server().await;
    let http = cap.http_addr.unwrap();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        common::http(http, "POST", "/hooks/run-w1/orders", &[], br#"{"order":7}"#).await;
        let body = common::form(&[
            ("To", "+15550001"),
            ("From", "+1"),
            ("Body", "Code: 998877 for you"),
        ]);
        common::http(
            http,
            "POST",
            "/2010-04-01/Accounts/AC1/Messages.json",
            &[common::FORM],
            &body,
        )
        .await;
    });
    let c = collection(
        r#"
        pm.test("webhook", async () => {
          const h = await pm.webhook.waitFor({ path: "/hooks/run-w1/*", method: "POST" }, { timeout: 5000 });
          pm.expect(h.json.order).to.eql(7);
          pm.expect(h.path).to.eql("/hooks/run-w1/orders");
        });
        pm.test("sms", async () => {
          const s = await pm.sms.waitFor({ to: "+15550001" }, { timeout: 5000 });
          pm.expect(s.code()).to.eql("998877");
          pm.expect(s.provider).to.eql("twilio");
        });
        pm.test("timeout is a clean failure", async () => {
          await pm.mail.waitFor({ to: "nobody@example.test" }, { timeout: 150 });
        });
        pm.test("bad regex", async () => {
          await pm.mail.list({ subject: "(" });
        });
        "#,
        format!("{}/", server.uri()),
    );
    let summary = Runner::default().run(&c, &opts(&cap, "w1"), |_| {}).await;
    let r = &summary.results[0];
    assert!(r.error.is_none(), "{:?}", r.error);
    let by_name = |n: &str| r.tests.iter().find(|t| t.name == n).unwrap();
    assert_eq!(
        by_name("webhook").status,
        TestStatus::Passed,
        "{:?}",
        by_name("webhook")
    );
    assert_eq!(
        by_name("sms").status,
        TestStatus::Passed,
        "{:?}",
        by_name("sms")
    );
    let t = by_name("timeout is a clean failure");
    assert_eq!(t.status, TestStatus::Failed);
    assert!(t.error.as_deref().unwrap().contains("timed out"), "{t:?}");
    assert_eq!(by_name("bad regex").status, TestStatus::Failed);
}

#[tokio::test]
async fn disabled_without_capture() {
    let server = ok_server().await;
    let c = collection(
        r#"pm.test("off", async () => { await pm.mail.waitFor({}); });"#,
        format!("{}/", server.uri()),
    );
    let summary = Runner::default()
        .run(&c, &RunOptions::default(), |_| {})
        .await;
    let t = &summary.results[0].tests[0];
    assert_eq!(t.status, TestStatus::Failed);
    assert!(t.error.as_deref().unwrap().contains("not enabled"), "{t:?}");
}

/// One run id: the capture store's id, `pm.run.id` and `pm.run.email()` agree, so a
/// `runOnly` filter finds mail sent to `pm.run.email(..)` (BUG-019).
#[tokio::test]
async fn run_only_matches_mail_sent_to_pm_run_email() {
    let cap = capture().await;
    let server = ok_server().await;
    let smtp = cap.smtp_addr.unwrap();
    let run_id = rigel_capture::new_run_id();
    let to = format!("run-{run_id}+x@test.local");
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        send_mail(smtp, &to, "Subject: Hello\r\n\r\nbody").await;
    });
    let c = collection(
        r#"
        pm.test("runOnly matches run email", async () => {
          pm.expect(pm.run.email("x")).to.eql("run-" + pm.run.id + "+x@test.local");
          const m = await pm.mail.waitFor({ runOnly: true }, { timeout: 5000 });
          pm.expect(m.subject).to.eql("Hello");
          pm.expect((await pm.mail.list({ runOnly: true })).length).to.eql(1);
        });
        "#,
        format!("{}/", server.uri()),
    );
    let mut o = opts(&cap, &run_id);
    o.run_id = Some(run_id);
    let summary = Runner::default().run(&c, &o, |_| {}).await;
    let r = &summary.results[0];
    assert!(r.error.is_none(), "{:?}", r.error);
    let failed: Vec<_> = r
        .tests
        .iter()
        .filter(|t| t.status != TestStatus::Passed)
        .collect();
    assert!(failed.is_empty() && r.tests.len() == 1, "{:?}", r.tests);
}
