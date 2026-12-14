//! Policy tests for `pm.browser` (always run) and a real-browser test that runs only with
//! `RIGEL_TEST_BROWSER=1` and an installed Chrome, Chromium or Edge.

mod common;

use std::time::Duration;

use common::{ctx, hub, write};
use serde_json::{Value, json};

async fn run(h: &rigel_integrations::Integrations, arg: Value) -> Result<Value, String> {
    h.dispatch("browser", arg, Duration::from_secs(30)).await
}

#[tokio::test]
async fn the_browser_is_off_unless_the_collection_enables_it() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(ctx(dir.path()));
    let e = run(&h, json!({"op": "open", "url": "http://localhost:1"}))
        .await
        .unwrap_err();
    assert!(
        e.contains("not enabled for this collection") && e.contains("browser.toml"),
        "{e}"
    );

    write(dir.path(), "browser.toml", "enabled = false\n");
    let h = hub(ctx(dir.path()));
    assert!(
        run(&h, json!({"op": "open", "url": "http://localhost:1"}))
            .await
            .unwrap_err()
            .contains("not enabled")
    );

    write(dir.path(), "browser.toml", "enabled = true\nbogus = 1\n");
    let h = hub(ctx(dir.path()));
    assert!(
        run(&h, json!({"op": "open", "url": "http://localhost:1"}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn actions_need_an_open_page_and_a_missing_browser_is_explained() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "browser.toml",
        "enabled = true\nexecutable = \"/nonexistent/chrome\"\n",
    );
    let h = hub(ctx(dir.path()));
    let e = run(&h, json!({"op": "click", "selector": "#x"}))
        .await
        .unwrap_err();
    assert!(e.contains("no page is open"), "{e}");
    let e = run(&h, json!({"op": "open", "url": "http://localhost:1"}))
        .await
        .unwrap_err();
    assert!(e.contains("no Chrome, Chromium or Edge found"), "{e}");
    // Closing nothing is fine.
    run(&h, json!({"op": "close"})).await.unwrap();
}

/// Serve `body` as HTML from a local port until the process ends.
async fn serve_html(body: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nSet-Cookie: sid=abc123; Path=/\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    url
}

/// Ignored by default; asked for, it fails (never passes unrun) without the variable or a
/// browser (RIGEL-AUDIT-021, -056).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome, Chromium or Edge; run with RIGEL_TEST_BROWSER=1 cargo test -p rigel-integrations --test browser -- --ignored"]
async fn drives_a_real_browser() {
    assert_eq!(
        std::env::var("RIGEL_TEST_BROWSER").ok().as_deref(),
        Some("1"),
        "set RIGEL_TEST_BROWSER=1 to run the real-browser test"
    );
    let cfg = rigel_integrations::config::BrowserConfig::default();
    assert!(
        rigel_integrations::browser::find_browser(&cfg).is_some(),
        "no Chrome, Chromium or Edge found"
    );
    let url = serve_html(
        "<html><head><title>Login</title></head><body><h1 id=t>Hello</h1>\
         <input id=email><button id=go onclick=\"document.getElementById('t').textContent='Welcome '+document.getElementById('email').value;localStorage.setItem('seen','1')\">Go</button></body></html>",
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "browser.toml",
        "enabled = true\nno_sandbox = true\n",
    );
    let h = hub(ctx(dir.path()));

    let r = run(&h, json!({"op": "open", "url": url})).await.unwrap();
    assert_eq!(r["title"], "Login");
    run(
        &h,
        json!({"op": "fill", "selector": "#email", "text": "ava@example.com"}),
    )
    .await
    .unwrap();
    run(&h, json!({"op": "click", "selector": "#go"}))
        .await
        .unwrap();
    run(
        &h,
        json!({"op": "waitFor", "selector": "#t", "timeout_ms": 5000}),
    )
    .await
    .unwrap();
    let t = run(&h, json!({"op": "text", "selector": "#t"}))
        .await
        .unwrap();
    assert_eq!(t, "Welcome ava@example.com");
    assert_eq!(
        run(&h, json!({"op": "evaluate", "js": "1 + 2"}))
            .await
            .unwrap(),
        json!(3)
    );
    assert_eq!(
        run(&h, json!({"op": "localStorage", "key": "seen"}))
            .await
            .unwrap(),
        json!("1")
    );
    let cookies = run(&h, json!({"op": "cookies"})).await.unwrap();
    assert!(
        cookies
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "sid" && c["value"] == "abc123"),
        "{cookies}"
    );
    let shot = run(&h, json!({"op": "screenshot"})).await.unwrap();
    let bytes = std::fs::read(shot["path"].as_str().unwrap()).unwrap();
    assert_eq!(&bytes[..4], b"\x89PNG");
    assert!(
        run(
            &h,
            json!({"op": "waitFor", "selector": "#never", "timeout_ms": 300})
        )
        .await
        .unwrap_err()
        .contains("timed out")
    );
    assert!(
        run(&h, json!({"op": "open", "url": "file:///etc/hosts"}))
            .await
            .unwrap_err()
            .contains("refuses")
    );
    h.close_all().await;
}
