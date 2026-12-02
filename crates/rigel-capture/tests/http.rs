//! Webhook catcher and Twilio / SNS / FCM fakes over a local socket.

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use common::{FORM, JSON, form, http};
use rigel_capture::{
    Capture, CaptureOptions, Channel, Filter, HttpConfig, Payload, StoreConfig, WebhookRoute,
};
use serde_json::json;

async fn start(routes: Vec<WebhookRoute>) -> (Capture, SocketAddr) {
    let cap = Capture::start(CaptureOptions {
        smtp: None,
        http: Some("127.0.0.1:0".parse().unwrap()),
        store: StoreConfig::default(),
        http_config: HttpConfig {
            routes,
            ..HttpConfig::default()
        },
        ..CaptureOptions::default()
    })
    .await
    .unwrap();
    let addr = cap.http_addr.unwrap();
    (cap, addr)
}

#[tokio::test]
async fn webhook_records_request_and_uses_route() {
    let mut route = WebhookRoute::new("/hooks/pay/*", 202);
    route.method = Some("POST".into());
    route.body = "accepted".into();
    route.content_type = "text/plain".into();
    route.delay = Duration::from_millis(100);
    // The run id is the first path segment, so this route needs it in the pattern.
    route.path = "/hooks/run-r7/pay/*".into();
    let (cap, addr) = start(vec![route]).await;

    let t = std::time::Instant::now();
    let r = http(
        addr,
        "POST",
        "/hooks/run-r7/pay/done?x=1&y=2",
        &[("X-Sig", "abc")],
        br#"{"id":5}"#,
    )
    .await;
    assert_eq!(r.status, 202);
    assert!(t.elapsed() >= Duration::from_millis(90));
    assert_eq!(r.body, "accepted");

    // Default response for an unmatched route.
    let r = http(addr, "GET", "/hooks/other", &[], b"").await;
    assert_eq!(r.status, 200);

    let items = cap.store.list(&Filter {
        channel: Some(Channel::Webhook),
        run_id: Some("r7".into()),
        ..Filter::default()
    });
    assert_eq!(items.len(), 1);
    let Payload::Webhook(w) = &items[0].payload else {
        panic!()
    };
    assert_eq!(w.method, "POST");
    assert_eq!(w.path, "/hooks/run-r7/pay/done");
    assert_eq!(w.query, "x=1&y=2");
    assert_eq!(w.body, br#"{"id":5}"#);
    assert!(w.headers.iter().any(|(k, v)| k == "x-sig" && v == "abc"));
    assert_eq!(cap.store.len(), 2);

    // Header run id wins over the path.
    http(addr, "POST", "/hooks/z", &[("x-rigel-run-id", "hdr")], b"").await;
    let f = Filter {
        run_id: Some("hdr".into()),
        ..Filter::default()
    };
    assert_eq!(cap.store.list(&f).len(), 1);
}

#[tokio::test]
async fn webhook_body_limit_and_unknown_paths() {
    let cap = Capture::start(CaptureOptions {
        smtp: None,
        http: Some("127.0.0.1:0".parse().unwrap()),
        store: StoreConfig {
            max_message_bytes: 16,
            ..StoreConfig::default()
        },
        ..CaptureOptions::default()
    })
    .await
    .unwrap();
    let addr = cap.http_addr.unwrap();
    let r = http(addr, "POST", "/hooks/a", &[], &[b'x'; 64]).await;
    assert_eq!(r.status, 413);
    assert!(cap.store.is_empty());
    assert_eq!(http(addr, "GET", "/nope", &[], b"").await.status, 404);
}

const TWILIO: &str = "/2010-04-01/Accounts/AC123/Messages.json";

#[tokio::test]
async fn twilio_fake() {
    let (cap, addr) = start(vec![]).await;
    let body = form(&[
        ("To", "+15550001111"),
        ("From", "+15552223333"),
        ("Body", "Your code is 123456"),
    ]);
    let r = http(addr, "POST", TWILIO, &[FORM], &body).await;
    assert_eq!(r.status, 201);
    let v = r.json();
    assert_eq!(v["status"], "queued");
    assert_eq!(v["to"], "+15550001111");
    assert_eq!(v["account_sid"], "AC123");
    assert!(v["sid"].as_str().unwrap().starts_with("SM"));

    let hit = cap
        .store
        .wait_for(
            &Filter {
                channel: Some(Channel::Sms),
                to: Some("0001111".into()),
                ..Filter::default()
            },
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    let Payload::Sms(s) = &hit.payload else {
        panic!()
    };
    assert_eq!(s.provider, "twilio");
    assert_eq!(s.body, "Your code is 123456");

    // A missing Body is an API error, like the real service.
    let r = http(
        addr,
        "POST",
        TWILIO,
        &[FORM],
        &form(&[("To", "+1"), ("From", "+2")]),
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["code"], 21602);
    assert_eq!(cap.store.len(), 1);
}

#[tokio::test]
async fn sns_fake() {
    let (cap, addr) = start(vec![]).await;
    let body = form(&[
        ("Action", "Publish"),
        ("Version", "2010-03-31"),
        ("PhoneNumber", "+15550009999"),
        ("Message", "otp 424242"),
    ]);
    let r = http(addr, "POST", "/", &[FORM], &body).await;
    assert_eq!(r.status, 200);
    assert!(r.body.contains("<PublishResponse") && r.body.contains("<MessageId>"));
    let items = cap.store.list(&Filter {
        channel: Some(Channel::Sms),
        ..Filter::default()
    });
    let Payload::Sms(s) = &items[0].payload else {
        panic!()
    };
    assert_eq!(
        (s.provider.as_str(), s.to.as_str()),
        ("sns", "+15550009999")
    );
    assert_eq!(s.body, "otp 424242");

    let r = http(
        addr,
        "POST",
        "/",
        &[FORM],
        &form(&[("Action", "Publish"), ("Message", "no target")]),
    )
    .await;
    assert_eq!(r.status, 400);
    // Other SNS actions are not faked.
    let r = http(
        addr,
        "POST",
        "/",
        &[FORM],
        &form(&[("Action", "ListTopics")]),
    )
    .await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn fcm_fake() {
    let (cap, addr) = start(vec![]).await;
    let path = "/v1/projects/my-app/messages:send";
    let body = json!({"message": {"token": "dev-token-1", "notification": {"title": "Hi", "body": "Order shipped"}}});
    let r = http(
        addr,
        "POST",
        path,
        &[JSON, ("Authorization", "Bearer ya29.token")],
        body.to_string().as_bytes(),
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(
        r.json()["name"]
            .as_str()
            .unwrap()
            .starts_with("projects/my-app/messages/")
    );
    let items = cap.store.list(&Filter::default());
    let Payload::Sms(s) = &items[0].payload else {
        panic!()
    };
    assert_eq!(s.provider, "fcm");
    assert_eq!(s.to, "dev-token-1");
    assert_eq!(s.body, "Order shipped");
    assert_eq!(s.raw["message"]["notification"]["title"], "Hi");

    let bad = json!({"message": {"notification": {"body": "x"}}});
    let r = http(addr, "POST", path, &[JSON], bad.to_string().as_bytes()).await;
    assert_eq!(r.status, 400);
}

#[tokio::test]
async fn refuses_non_loopback_without_flag() {
    let err = Capture::start(CaptureOptions {
        smtp: None,
        http: Some("0.0.0.0:0".parse().unwrap()),
        ..CaptureOptions::default()
    })
    .await
    .err()
    .expect("must refuse");
    assert!(err.to_string().contains("--allow-remote"));
}
