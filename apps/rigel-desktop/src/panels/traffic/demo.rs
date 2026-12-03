//! Demo data for screenshot runs (`rigel-desktop --demo` with `RIGEL_OPEN_TOOL=mock|proxy|netcheck|inbox`).
//! Everything is local: a built-in orders API served by the mock, and requests
//! sent to it through the proxy.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use gpui::{Context, Window};
use rigel_model::{
    Auth, Collection, CollectionMeta, Example, FORMAT_VERSION, Folder, Item, KeyValue, Request,
    RequestItem, Scripts,
};

use super::{mock::MockView, netcheck::NetCheckView, proxy::ProxyView};
use crate::app::AppView;
use crate::exec::runtime;
use crate::panels::host::Tool;

fn example(status: u16, body: &str) -> Example {
    Example {
        name: if status < 300 {
            "ok".into()
        } else {
            "error".into()
        },
        status,
        body: body.into(),
        content_type: Some("application/json".into()),
        ..Default::default()
    }
}

/// A small orders API with saved examples.
pub fn collection() -> Collection {
    let mut reqs = Vec::new();
    let mut add = |name: &str, method: &str, path: &str, ex: Vec<Example>| {
        let mut r = Request::new(name, method, format!("{{{{base}}}}{path}"));
        r.examples = ex;
        reqs.push(r);
    };
    add(
        "List users",
        "GET",
        "/users",
        vec![example(
            200,
            "[{\"id\":1,\"name\":\"Ada\"},{\"id\":2,\"name\":\"Linus\"}]",
        )],
    );
    add(
        "Get user",
        "GET",
        "/users/:id",
        vec![example(200, "{\"id\":1,\"name\":\"Ada\"}")],
    );
    add(
        "Create order",
        "POST",
        "/orders",
        vec![example(201, "{\"id\":7,\"status\":\"created\"}")],
    );
    let mut paid = Example {
        match_query: vec![KeyValue::new("status", "paid")],
        delay_ms: Some(120),
        ..example(200, "[{\"id\":7}]")
    };
    paid.name = "paid".into();
    add(
        "List orders",
        "GET",
        "/orders",
        vec![example(200, "[]"), paid],
    );
    add(
        "Cancel order",
        "DELETE",
        "/orders/:id",
        vec![example(204, "")],
    );
    add(
        "Health",
        "GET",
        "/health",
        vec![example(200, "{\"ok\":true}")],
    );
    Collection {
        meta: CollectionMeta {
            git: Default::default(),
            name: "Orders API".into(),
            format: FORMAT_VERSION,
            description: None,
            variables: vec![],
            auth: Auth::None,
            scripts: Scripts::default(),
            network: None,
        },
        root: Folder {
            name: "Orders API".into(),
            seq: 0,
            path: String::new(),
            auth: Auth::None,
            scripts: Scripts::default(),
            items: reqs
                .into_iter()
                .map(|request| {
                    Item::Request(RequestItem {
                        path: String::new(),
                        request,
                    })
                })
                .collect(),
        },
        environments: vec![],
    }
}

/// Serve the demo API on a free loopback port; the address comes back once bound.
async fn origin() -> Option<SocketAddr> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = std::sync::Arc::new(std::sync::Mutex::new(Some(tx)));
    let mock = rigel_mock::Mock::new(&collection(), Path::new("."));
    runtime().spawn(async move {
        let _ = rigel_mock::serve(mock, "127.0.0.1:0".parse().ok()?, move |a| {
            if let Some(t) = tx.lock().ok().and_then(|mut g| g.take()) {
                let _ = t.send(a);
            }
        })
        .await;
        Some(())
    });
    rx.await.ok()
}

/// Seed the window that was just opened.
pub fn seed(tool: Tool, window: &mut Window, app: &mut AppView, cx: &mut Context<AppView>) {
    match tool {
        Tool::Mock => app.tools.mock.update(cx, |m, cx| demo_mock(m, window, cx)),
        Tool::Proxy => app
            .tools
            .proxy
            .update(cx, |p, cx| demo_proxy(p, window, cx)),
        Tool::NetCheck => app
            .tools
            .netcheck
            .update(cx, |_, cx| demo_netcheck(window, cx)),
        Tool::Inbox if std::env::var("RIGEL_DEMO_SETTINGS").is_ok() => {
            app.tools.inbox.update(cx, |i, cx| i.toggle_settings(cx))
        }
        _ => {}
    }
}

fn demo_mock(m: &mut MockView, window: &mut Window, cx: &mut Context<MockView>) {
    m.demo_load(collection(), window, cx);
    cx.spawn(async move |this, cx| {
        let base = loop {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            if let Ok(Some(b)) = this.update(cx, |t, _| t.base_url()) {
                break b;
            }
        };
        runtime().spawn(async move {
            let c = reqwest::Client::new();
            let _ = c.get(format!("{base}/users")).send().await;
            let _ = c.get(format!("{base}/users/1")).send().await;
            let _ = c
                .post(format!("{base}/orders"))
                .header("content-type", "application/json")
                .body("{\"sku\":\"sku-42\",\"qty\":2}")
                .send()
                .await;
            let _ = c.get(format!("{base}/orders?status=paid")).send().await;
            let _ = c.get(format!("{base}/health")).send().await;
            let _ = c.delete(format!("{base}/orders/7")).send().await;
            let _ = c.get(format!("{base}/nope")).send().await;
        });
    })
    .detach();
}

fn demo_proxy(p: &mut ProxyView, window: &mut Window, cx: &mut Context<ProxyView>) {
    p.demo_start(window, cx);
    cx.spawn(async move |this, cx| {
        let proxy = loop {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            if let Ok(Some(a)) = this.update(cx, |t, _| t.addr()) {
                break a;
            }
        };
        runtime().spawn(async move {
            let Some(o) = origin().await else { return };
            let Ok(px) = reqwest::Proxy::all(format!("http://{proxy}")) else {
                return;
            };
            let Ok(c) = reqwest::Client::builder().proxy(px).build() else {
                return;
            };
            let _ = c
                .get(format!("http://127.0.0.1:{}/users", o.port()))
                .header("x-trace-id", "9f2c")
                .send()
                .await;
            let _ = c
                .post(format!("http://127.0.0.1:{}/orders", o.port()))
                .header("content-type", "application/json")
                .body("{\"sku\":\"sku-42\",\"qty\":2}")
                .send()
                .await;
            let _ = c
                .get(format!("http://127.0.0.1:{}/orders?status=paid", o.port()))
                .send()
                .await;
            let _ = c
                .get(format!("http://127.0.0.1:{}/missing", o.port()))
                .send()
                .await;
            // Blocked by the demo rule (host name `localhost`).
            let _ = c
                .get(format!("http://localhost:{}/health", o.port()))
                .send()
                .await;
            // An HTTPS-style tunnel.
            if let Ok(mut s) = tokio::net::TcpStream::connect(proxy).await {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let _ = s
                    .write_all(
                        format!("CONNECT 127.0.0.1:{} HTTP/1.1\r\n\r\n", o.port()).as_bytes(),
                    )
                    .await;
                let mut b = [0u8; 64];
                let _ = s.read(&mut b).await;
                let _ = s
                    .write_all(b"GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
                    .await;
                let _ = s.read(&mut b).await;
            }
        });
    })
    .detach();
}

fn demo_netcheck(window: &mut Window, cx: &mut Context<NetCheckView>) {
    let env = std::env::var("RIGEL_DEMO_TARGET").ok();
    let job = runtime().spawn(origin());
    cx.spawn_in(window, async move |this, cx| {
        let target = match env {
            Some(t) => t,
            None => match job.await {
                Ok(Some(a)) => format!("http://{a}/health"),
                _ => return,
            },
        };
        this.update_in(cx, |n, window, cx| {
            n.set_target(&target, window, cx);
            n.run(cx);
        })
        .ok();
    })
    .detach();
}
