//! `rigel sqs|servicebus` end to end against local mock servers.

use std::process::Command;

use wiremock::matchers::{header, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn rigel() -> Command {
    rigel_isolated()
}

#[tokio::test(flavor = "multi_thread")]
async fn sqs_send_json_envelope_and_secrets_stay_out_of_output() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header("x-amz-target", "AmazonSQS.SendMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"MessageId":"m-42"}"#))
        .expect(1)
        .mount(&server)
        .await;
    let uri = server.uri();
    let out = tokio::task::spawn_blocking(move || {
        rigel()
            .args([
                "sqs",
                "send",
                "http://q/1/orders",
                "hello",
                "--region",
                "us-east-1",
                "--endpoint",
                &uri,
                "--json",
            ])
            .env("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE")
            .env("AWS_SECRET_ACCESS_KEY", "super-secret-key")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["command"], "sqs");
    assert_eq!(v["ok"], true);
    assert_eq!(v["data"]["message_id"], "m-42");
    assert!(!text.contains("super-secret-key"));
}

#[tokio::test(flavor = "multi_thread")]
async fn servicebus_receive_times_out_with_exit_code_1() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let uri = server.uri();
    let out = tokio::task::spawn_blocking(move || {
        rigel()
            .args(["servicebus", "receive", "orders", "--endpoint", &uri, "--timeout", "1", "--json"])
            .env(
                "AZURE_SERVICEBUS_CONNECTION_STRING",
                "Endpoint=sb://x.servicebus.windows.net/;SharedAccessKeyName=root;SharedAccessKey=k3y",
            )
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["timed_out"], true);
}

/// `rigel` with config, data and cache directories of this test process only, so tests never
/// write to the developer's trust store, history or vault (RIGEL-AUDIT-053).
fn rigel_isolated() -> Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"));
    c
}
