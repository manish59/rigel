use std::path::Path;
use std::sync::Arc;

use rigel_capture::{CaptureStore, Filter, Payload, SmtpConfig as CaptureSmtp, StoreConfig};
use serde_json::json;

use super::super::{HubContext, MessageHub};
use super::*;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn hub(dir: &Path, env: &str, allow_prod: bool) -> Arc<MessageHub> {
    let mut vars = rigel_script::VariableScopes::default();
    vars.environment
        .insert("smtp_host".into(), "127.0.0.1".into());
    vars.environment
        .insert("SMTP_PW".into(), "pw-from-vars".into());
    let h = MessageHub::new(dir.to_path_buf());
    h.set_context(HubContext {
        vars,
        env_name: Some(env.into()),
        scope: "scope".into(),
        store: Some(Arc::new(rigel_secrets::MemoryStore::new())),
        production: rigel_model::env::is_production(env, false),
        allow_prod_publish: allow_prod,
        aliases: Default::default(),
    });
    h
}

async fn server() -> (Arc<CaptureStore>, rigel_capture::ServerHandle) {
    let store = CaptureStore::new(StoreConfig::default());
    let h = rigel_capture::serve_smtp(
        "127.0.0.1:0".parse().unwrap(),
        store.clone(),
        CaptureSmtp::default(),
    )
    .await
    .unwrap();
    (store, h)
}

fn connection(dir: &Path, port: u16, extra: &str) {
    write(
        dir,
        "connections/messaging/smtp.toml",
        &format!(
            "kind = \"smtp\"\nhost = \"{{{{smtp_host}}}}\"\nport = {port}\nsecurity = \"none\"\nusername = \"mailer\"\npassword_var = \"SMTP_PW\"\nfrom = \"App <app@example.test>\"\n{extra}"
        ),
    );
}

fn arg() -> serde_json::Value {
    json!({
        "op": "mail",
        "to": "qa@example.test, Ann <ann@example.test>",
        "subject": "Welcome",
        "html": "<p>hi</p>",
        "headers": {"X-Run": "7"},
        "attachments": [{"filename": "a.txt", "content": "hello"}],
    })
}

fn err_of(r: Result<serde_json::Value>) -> String {
    format!("{:#}", r.unwrap_err())
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_through_a_named_connection_and_returns_the_receipt() {
    let (store, srv) = server().await;
    let dir = tempfile::tempdir().unwrap();
    connection(dir.path(), srv.local_addr.port(), "");
    let h = hub(dir.path(), "dev", false);
    let v = h.run(arg(), Duration::from_secs(10)).await.unwrap();
    assert_eq!(v["accepted"].as_array().unwrap().len(), 2);
    assert!(v["messageId"].as_str().unwrap().ends_with("@example.test"));
    assert!(v["reply"].as_str().unwrap().starts_with("250"));
    assert!(!v.to_string().contains("pw-from-vars"));
    let items = store.list(&Filter::default());
    let Payload::Mail(m) = &items[0].payload else {
        panic!("not mail")
    };
    assert_eq!(m.subject, "Welcome");
    assert_eq!(m.from[0].address, "app@example.test", "default sender");
    assert!(m.html.as_deref().unwrap().contains("<p>hi</p>"));
    assert_eq!(m.attachments[0].data, b"hello");
    assert!(m.headers.iter().any(|(k, v)| k == "X-Run" && v == "7"));
}

#[tokio::test(flavor = "multi_thread")]
async fn literal_passwords_in_the_file_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    connection(dir.path(), 1, "password = \"hunter2\"\n");
    let h = hub(dir.path(), "dev", false);
    let e = err_of(h.run(arg(), Duration::from_secs(5)).await);
    assert!(e.contains("password") && e.contains("password_var"), "{e}");
    assert!(!e.contains("hunter2"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_password_variable_works_and_an_unset_one_is_not_sent() {
    let (_store, srv) = server().await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/messaging/smtp.toml",
        &format!(
            "kind = \"smtp\"\nhost = \"127.0.0.1\"\nport = {}\nusername = \"u\"\npassword = \"{{{{SMTP_PW}}}}\"\n",
            srv.local_addr.port()
        ),
    );
    let h = hub(dir.path(), "dev", false);
    let mut a = arg();
    a["from"] = json!("t@example.test");
    h.run(a.clone(), Duration::from_secs(10)).await.unwrap();
    // Without the variable the placeholder is not sent as a password.
    let bare = MessageHub::new(dir.path().to_path_buf());
    bare.set_context(HubContext::default());
    let e = err_of(bare.run(a, Duration::from_secs(5)).await);
    assert!(e.contains("not set"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn production_asks_first_like_a_publish() {
    let (store, srv) = server().await;
    let dir = tempfile::tempdir().unwrap();
    connection(dir.path(), srv.local_addr.port(), "");
    let e = err_of(
        hub(dir.path(), "production", false)
            .run(arg(), Duration::from_secs(5))
            .await,
    );
    assert!(
        e.contains("production") && e.contains("--allow-prod-publish"),
        "{e}"
    );
    assert!(store.is_empty(), "nothing was sent");
    hub(dir.path(), "production", true)
        .run(arg(), Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(store.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn injection_and_oversized_attachments_are_refused_before_connecting() {
    let dir = tempfile::tempdir().unwrap();
    connection(dir.path(), 1, "");
    let h = hub(dir.path(), "dev", false);
    let mut a = arg();
    a["subject"] = json!("Hi\r\nBcc: evil@example.test");
    let e = err_of(h.run(a, Duration::from_secs(5)).await);
    assert!(e.contains("line break"), "{e}");
    let mut a = arg();
    a["headers"] = json!({"X-A": "v\nInjected: 1"});
    assert!(h.run(a, Duration::from_secs(5)).await.is_err());
    let mut a = arg();
    a["attachments"] = json!([{
        "filename": "big.bin",
        "content": "x".repeat(smtp::MAX_ATTACHMENT_BYTES + 1),
    }]);
    let e = err_of(h.run(a, Duration::from_secs(5)).await);
    assert!(e.contains("limit is 10.0 MiB"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn allow_publish_false_turns_sending_off() {
    let dir = tempfile::tempdir().unwrap();
    connection(dir.path(), 1, "allow_publish = false\n");
    let e = err_of(
        hub(dir.path(), "dev", false)
            .run(arg(), Duration::from_secs(5))
            .await,
    );
    assert!(e.contains("allow_publish"), "{e}");
}

#[test]
fn address_lists_split_outside_quotes_and_angle_brackets() {
    assert_eq!(
        split_addresses("a@x.test, \"B, C\" <b@x.test>; c@x.test\nd@x.test"),
        vec!["a@x.test", "\"B, C\" <b@x.test>", "c@x.test", "d@x.test"]
    );
    assert!(split_addresses("  ,; ").is_empty());
}

fn hub_with(dir: &Path, k: &str, v: &str) -> Arc<MessageHub> {
    let mut vars = rigel_script::VariableScopes::default();
    vars.environment.insert(k.into(), v.into());
    vars.environment
        .insert("smtp_host".into(), "127.0.0.1".into());
    let h = MessageHub::new(dir.to_path_buf());
    h.set_context(HubContext {
        vars,
        env_name: Some("dev".into()),
        scope: "scope".into(),
        store: Some(Arc::new(rigel_secrets::MemoryStore::new())),
        ..HubContext::default()
    });
    h
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unset_variable_error_never_prints_a_secret_value() {
    let dir = tempfile::tempdir().unwrap();
    // `A` is set, `B` is not: the half-filled value must not be echoed.
    write(
        dir.path(),
        "connections/messaging/smtp.toml",
        "kind = \"smtp\"\nhost = \"127.0.0.1\"\nport = 1\nusername = \"{{A}}{{B}}\"\n",
    );
    let h = hub_with(dir.path(), "A", "topsecret");
    let mut a = arg();
    a["from"] = json!("t@example.test");
    let e = err_of(h.run(a, Duration::from_secs(5)).await);
    assert!(e.contains("`username`") && e.contains("not set"), "{e}");
    assert!(!e.contains("topsecret") && !e.contains("{{"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_real_password_with_braces_from_password_var_is_not_mistaken_for_a_variable() {
    let dir = tempfile::tempdir().unwrap();
    connection(dir.path(), 1, "");
    let h = hub_with(dir.path(), "SMTP_PW", "p{{w}}d");
    let mut a = arg();
    a["from"] = json!("t@example.test");
    let e = err_of(h.run(a, Duration::from_secs(5)).await);
    assert!(!e.contains("not set") && !e.contains("p{{w}}d"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ehlo_name_with_a_line_break_is_refused() {
    let (store, srv) = server().await;
    let dir = tempfile::tempdir().unwrap();
    connection(
        dir.path(),
        srv.local_addr.port(),
        "helo = \"a\\r\\nRCPT TO:<x@y>\"\n",
    );
    let h = hub(dir.path(), "dev", false);
    let e = err_of(h.run(arg(), Duration::from_secs(5)).await);
    assert!(e.contains("EHLO name"), "{e}");
    assert!(store.list(&Filter::default()).is_empty());
}
