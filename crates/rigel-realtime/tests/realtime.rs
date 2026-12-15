//! Protocol tests against in-process servers.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rigel_realtime::gqlws::{GqlEvent, GqlWsClient, GqlWsOptions};
use rigel_realtime::socketio::{SioEvent, SioOptions, SocketIo};
use rigel_realtime::sse::{SseItem, SseOptions, SseStream};
use rigel_realtime::ws::{PayloadFormat, Reconnect, WsClient, WsOptions};
use rigel_realtime::{Direction, EntryKind, Payload};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

const T: Duration = Duration::from_secs(5);

async fn listener() -> (TcpListener, u16) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    (l, port)
}

fn text(m: Message) -> String {
    match m {
        Message::Text(t) => t.to_string(),
        other => panic!("expected text, got {other:?}"),
    }
}

// ---------------------------------------------------------------- WebSocket

#[tokio::test]
async fn ws_echo_headers_subprotocol_ping_close() {
    let (l, port) = listener().await;
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let seen2 = seen.clone();
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let cb = move |req: &Request, mut resp: Response| {
            let mut g = seen2.lock().unwrap();
            for (k, v) in req.headers() {
                g.push((k.to_string(), v.to_str().unwrap().to_string()));
            }
            resp.headers_mut()
                .insert("sec-websocket-protocol", "chat.v2".parse().unwrap());
            Ok(resp)
        };
        let mut ws = tokio_tungstenite::accept_hdr_async(s, cb).await.unwrap();
        ws.send(Message::Ping(b"srv".to_vec().into()))
            .await
            .unwrap();
        while let Some(Ok(m)) = ws.next().await {
            match m {
                Message::Text(_) | Message::Binary(_) => ws.send(m).await.unwrap(),
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = ws.close(None).await;
    });

    let opts = WsOptions {
        headers: vec![("X-Token".into(), "abc".into())],
        subprotocols: vec!["chat.v1".into(), "chat.v2".into()],
        ..Default::default()
    };
    let c = WsClient::connect(&format!("ws://127.0.0.1:{port}/x"), opts)
        .await
        .unwrap();
    assert_eq!(c.subprotocol(), Some("chat.v2"));
    let mut sub = c.subscribe();
    c.send_text("hello").await.unwrap();
    c.send_json(r#"{"a":1}"#).await.unwrap();
    assert!(c.send_json("{nope").await.is_err());
    c.send_input(PayloadFormat::Hex, "00ff").await.unwrap();
    c.ping(&b"cli"[..]).await.unwrap();

    // Wait until the echo of the binary frame and the pong have both arrived.
    let log = c.log();
    tokio::time::timeout(T, async {
        loop {
            let _ = sub.recv().await;
            let s = log.snapshot();
            let has = |k, d| s.iter().any(|e| e.kind == k && e.dir == d);
            if has(EntryKind::Binary, Direction::Received)
                && has(EntryKind::Pong, Direction::Received)
            {
                break;
            }
        }
    })
    .await
    .unwrap();

    let s = log.snapshot();
    let recv_text: Vec<_> = s
        .iter()
        .filter(|e| e.dir == Direction::Received && e.kind == EntryKind::Text)
        .map(|e| e.payload.to_text_lossy())
        .collect();
    assert_eq!(recv_text, vec!["hello", r#"{"a":1}"#]);
    assert!(
        s.iter()
            .any(|e| e.kind == EntryKind::Ping && e.dir == Direction::Received)
    );
    assert!(
        s.windows(2)
            .all(|w| w[0].seq < w[1].seq && w[0].ts_ms <= w[1].ts_ms)
    );
    assert!(
        s.iter()
            .any(|e| e.payload == Payload::Binary(vec![0, 0xff].into()))
    );
    {
        let g = seen.lock().unwrap();
        assert!(g.contains(&("x-token".into(), "abc".into())));
        assert!(
            g.iter()
                .any(|(k, v)| k == "sec-websocket-protocol" && v == "chat.v1, chat.v2")
        );
    }

    c.close(4001, "bye").await.unwrap();
    let info = tokio::time::timeout(T, c.join()).await.unwrap();
    assert_eq!(info.code, 4001);
    assert_eq!(info.reason, "bye");
}

#[tokio::test]
async fn ws_server_close_code_reported() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        ws.close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
            code: 1008.into(),
            reason: "policy".into(),
        }))
        .await
        .unwrap();
        while ws.next().await.is_some() {}
    });
    let c = WsClient::connect(&format!("ws://127.0.0.1:{port}"), WsOptions::default())
        .await
        .unwrap();
    let log = c.log();
    let info = tokio::time::timeout(T, c.join()).await.unwrap();
    assert_eq!((info.code, info.reason.as_str()), (1008, "policy"));
    assert!(
        log.snapshot()
            .iter()
            .any(|e| e.kind == EntryKind::Close && e.payload.to_text_lossy() == "1008 policy")
    );
}

#[tokio::test]
async fn ws_reconnects_after_drop() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        // First connection: greet, then drop the TCP stream abruptly.
        let (s, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        ws.send(Message::text("one")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(ws);
        // Second: greet, then close cleanly.
        let (s, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        ws.send(Message::text("two")).await.unwrap();
        let _ = ws.close(None).await;
        while ws.next().await.is_some() {}
    });
    let opts = WsOptions {
        reconnect: Some(Reconnect {
            max_attempts: 3,
            delay: Duration::from_millis(20),
        }),
        ..Default::default()
    };
    let c = WsClient::connect(&format!("ws://127.0.0.1:{port}"), opts)
        .await
        .unwrap();
    let log = c.log();
    let info = tokio::time::timeout(T, c.join()).await.unwrap();
    assert_eq!(info.code, 1005);
    let s = log.snapshot();
    let got: Vec<_> = s
        .iter()
        .filter(|e| e.kind == EntryKind::Text && e.dir == Direction::Received)
        .map(|e| e.payload.to_text_lossy())
        .collect();
    assert_eq!(got, vec!["one", "two"]);
    assert!(
        s.iter()
            .any(|e| e.payload.to_text_lossy().starts_with("reconnecting"))
    );
    assert!(
        s.iter()
            .any(|e| e.payload.to_text_lossy().starts_with("reconnected"))
    );
}

#[tokio::test]
async fn ws_no_reconnect_and_connect_errors() {
    let (l, port) = listener().await;
    drop(l);
    let r = WsClient::connect(&format!("ws://127.0.0.1:{port}"), WsOptions::default()).await;
    assert!(r.is_err());
    let r = WsClient::connect("not a url", WsOptions::default()).await;
    assert!(r.is_err());
    let opts = WsOptions {
        headers: vec![("bad header".into(), "x".into())],
        ..Default::default()
    };
    assert!(WsClient::connect("ws://127.0.0.1:1", opts).await.is_err());
}

#[tokio::test]
async fn ws_log_is_bounded() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        for i in 0..20 {
            ws.send(Message::text(i.to_string())).await.unwrap();
        }
        let _ = ws.close(None).await;
        while ws.next().await.is_some() {}
    });
    let opts = WsOptions {
        log_capacity: 5,
        ..Default::default()
    };
    let c = WsClient::connect(&format!("ws://127.0.0.1:{port}"), opts)
        .await
        .unwrap();
    let log = c.log();
    tokio::time::timeout(T, c.join()).await.unwrap();
    assert_eq!(log.len(), 5);
    assert!(log.evicted() > 15);
}

#[tokio::test]
async fn wss_verification_toggle() {
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let cert = ck.cert.der().clone();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(ck.signing_key.serialize_der().into());
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let (l, port) = listener().await;
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            let acc = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acc.accept(s).await else { return };
                let Ok(mut ws) = tokio_tungstenite::accept_async(tls).await else {
                    return;
                };
                let _ = ws.send(Message::text("secure")).await;
                let _ = ws.close(None).await;
                while ws.next().await.is_some() {}
            });
        }
    });
    let url = format!("wss://localhost:{port}");
    assert!(WsClient::connect(&url, WsOptions::default()).await.is_err());
    let c = WsClient::connect(
        &url,
        WsOptions {
            insecure: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let log = c.log();
    tokio::time::timeout(T, c.join()).await.unwrap();
    assert!(
        log.snapshot()
            .iter()
            .any(|e| e.payload.to_text_lossy() == "secure")
    );
}

#[tokio::test]
async fn wss_trusts_a_configured_ca_only() {
    // Defect proto.websocket: WebSocket ignored custom CA bundles, so a server behind a
    // private CA could only be reached with verification switched off.
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let cert = ck.cert.der().clone();
    let pem = ck.cert.pem().into_bytes();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(ck.signing_key.serialize_der().into());
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let (l, port) = listener().await;
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            let acc = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acc.accept(s).await else { return };
                let Ok(mut ws) = tokio_tungstenite::accept_async(tls).await else {
                    return;
                };
                let _ = ws.send(Message::text("private-ca")).await;
                let _ = ws.close(None).await;
                while ws.next().await.is_some() {}
            });
        }
    });
    let url = format!("wss://localhost:{port}");
    // Without the CA the handshake is refused (pass/fail pair) ...
    assert!(WsClient::connect(&url, WsOptions::default()).await.is_err());
    // ... a bundle with no certificate is an error, not "trust nothing extra" ...
    let junk = WsOptions {
        ca_pem: vec![b"not a pem".to_vec()],
        ..Default::default()
    };
    assert!(WsClient::connect(&url, junk).await.is_err());
    // ... and with the CA the connection verifies and works.
    let c = WsClient::connect(
        &url,
        WsOptions {
            ca_pem: vec![pem],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let log = c.log();
    tokio::time::timeout(T, c.join()).await.unwrap();
    assert!(
        log.snapshot()
            .iter()
            .any(|e| e.payload.to_text_lossy() == "private-ca")
    );
}

// ---------------------------------------------------------------------- SSE

async fn read_request(s: &mut TcpStream) -> String {
    let mut buf = vec![0u8; 8192];
    let mut n = 0;
    loop {
        let k = s.read(&mut buf[n..]).await.unwrap();
        if k == 0 {
            break;
        }
        n += k;
        if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

const SSE_HEAD: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n";

#[tokio::test]
async fn sse_reconnects_with_last_event_id() {
    let (l, port) = listener().await;
    let reqs: Arc<Mutex<Vec<String>>> = Arc::default();
    let reqs2 = reqs.clone();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let r = read_request(&mut s).await;
        reqs2.lock().unwrap().push(r);
        s.write_all(SSE_HEAD.as_bytes()).await.unwrap();
        s.write_all(
            b": hello\nretry: 30\nid: 1\ndata: a\n\nid: 2\nevent: tick\ndata: b\r\ndata: c\r\n\r\n",
        )
        .await
        .unwrap();
        s.flush().await.unwrap();
        drop(s); // connection ends -> client must reconnect
        let (mut s, _) = l.accept().await.unwrap();
        let r = read_request(&mut s).await;
        reqs2.lock().unwrap().push(r);
        s.write_all(SSE_HEAD.as_bytes()).await.unwrap();
        s.write_all(b"id: 3\ndata: d\n\n").await.unwrap();
        s.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    });
    let mut st = SseStream::new(
        &format!("http://127.0.0.1:{port}/events"),
        SseOptions {
            headers: vec![("X-Auth".into(), "k".into())],
            ..Default::default()
        },
    )
    .unwrap();
    let mut items = vec![];
    while items.len() < 4 {
        match tokio::time::timeout(T, st.next()).await.unwrap().unwrap() {
            Some(i) => items.push(i),
            None => break,
        }
    }
    assert_eq!(items[0], SseItem::Comment("hello".into()));
    let ev = |i: usize| match &items[i] {
        SseItem::Event(e) => e.clone(),
        o => panic!("{o:?}"),
    };
    assert_eq!((ev(1).data.as_str(), ev(1).id.as_deref()), ("a", Some("1")));
    assert_eq!(
        (ev(2).event.as_str(), ev(2).data.as_str()),
        ("tick", "b\nc")
    );
    assert_eq!((ev(3).data.as_str(), ev(3).id.as_deref()), ("d", Some("3")));
    assert_eq!(st.reconnects(), 1);
    let r = reqs.lock().unwrap();
    assert!(r[0].to_lowercase().contains("accept: text/event-stream"));
    assert!(r[0].to_lowercase().contains("x-auth: k"));
    assert!(!r[0].to_lowercase().contains("last-event-id"));
    assert!(r[1].to_lowercase().contains("last-event-id: 2"), "{}", r[1]);
}

#[tokio::test]
async fn sse_rejects_wrong_status_and_content_type_and_no_reconnect() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let req = read_request(&mut s).await;
            let resp = if req.contains("/notfound") {
                "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            } else if req.contains("/html") {
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            } else if req.contains("/gone") {
                "HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n"
            } else {
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 10\r\nconnection: close\r\n\r\ndata: x\n\n\n"
            };
            s.write_all(resp.as_bytes()).await.unwrap();
        }
    });
    let base = format!("http://127.0.0.1:{port}");
    for p in ["/notfound", "/html"] {
        let mut st = SseStream::new(&format!("{base}{p}"), SseOptions::default()).unwrap();
        assert!(st.next().await.is_err(), "{p}");
    }
    let mut st = SseStream::new(&format!("{base}/gone"), SseOptions::default()).unwrap();
    assert!(st.next().await.unwrap().is_none());
    let mut st = SseStream::new(
        &format!("{base}/ok"),
        SseOptions {
            reconnect: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(st.next().await.unwrap(), Some(SseItem::Event(_))));
    assert!(st.next().await.unwrap().is_none());
}

/// RIGEL-AUDIT-097: an SSE stream follows a redirect only within the origin the policy
/// judged (same scheme, host and port); a redirect to another origin is not followed, so
/// that origin is never contacted, and the stream reports the redirect as its error.
#[tokio::test]
async fn sse_follows_redirects_only_within_its_origin() {
    let (other, other_port) = listener().await;
    let contacted = Arc::new(Mutex::new(0u32));
    let contacted2 = contacted.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = other.accept().await.unwrap();
            let _ = read_request(&mut s).await;
            *contacted2.lock().unwrap() += 1;
            s.write_all(SSE_HEAD.as_bytes()).await.unwrap();
            s.write_all(b"data: elsewhere\n\n").await.unwrap();
        }
    });
    let (l, port) = listener().await;
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let req = read_request(&mut s).await;
            let resp = if req.starts_with("GET /away ") {
                format!(
                    "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{other_port}/events\r\n\
                     content-length: 0\r\nconnection: close\r\n\r\n"
                )
            } else if req.starts_with("GET /moved ") {
                "HTTP/1.1 302 Found\r\nlocation: /events\r\ncontent-length: 0\r\n\
                 connection: close\r\n\r\n"
                    .to_owned()
            } else {
                format!("{SSE_HEAD}data: here\n\n")
            };
            s.write_all(resp.as_bytes()).await.unwrap();
        }
    });
    let no_reconnect = || SseOptions {
        reconnect: false,
        ..Default::default()
    };
    // Same origin: followed.
    let mut st = SseStream::new(&format!("http://127.0.0.1:{port}/moved"), no_reconnect()).unwrap();
    match tokio::time::timeout(T, st.next()).await.unwrap().unwrap() {
        Some(SseItem::Event(e)) => assert_eq!(e.data, "here"),
        o => panic!("{o:?}"),
    }
    // Another origin: not followed, said so, and not retried (reconnect on).
    let mut st = SseStream::new(
        &format!("http://127.0.0.1:{port}/away"),
        SseOptions::default(),
    )
    .unwrap();
    let r = tokio::time::timeout(T, st.next()).await.unwrap();
    let e = r.expect_err("followed").to_string();
    assert!(e.contains("redirect to another origin"), "{e}");
    assert_eq!(st.reconnects(), 0);
    assert_eq!(
        *contacted.lock().unwrap(),
        0,
        "the other origin was contacted"
    );
}

// ---------------------------------------------------------------- Socket.IO

#[tokio::test]
async fn socketio_namespace_events_and_acks() {
    let (l, port) = listener().await;
    let server = tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        ws.send(Message::text(
            r#"0{"sid":"eio1","upgrades":[],"pingInterval":25000,"pingTimeout":20000,"maxPayload":1000000}"#,
        ))
        .await
        .unwrap();
        let connect = text(ws.next().await.unwrap().unwrap());
        assert_eq!(connect, r#"40/chat,{"token":"t0k"}"#);
        ws.send(Message::text(r#"40/chat,{"sid":"sio1"}"#))
            .await
            .unwrap();
        // Engine.IO ping must be answered with pong.
        ws.send(Message::text("2")).await.unwrap();
        assert_eq!(text(ws.next().await.unwrap().unwrap()), "3");
        // Server-initiated event with an ack request.
        ws.send(Message::text(r#"42/chat,5["news",{"n":1}]"#))
            .await
            .unwrap();
        assert_eq!(
            text(ws.next().await.unwrap().unwrap()),
            r#"43/chat,5["thanks"]"#
        );
        // Client emit with ack.
        let m = text(ws.next().await.unwrap().unwrap());
        assert_eq!(m, r#"42/chat,0["add",1,2]"#);
        ws.send(Message::text(r#"43/chat,0[3]"#)).await.unwrap();
        // Plain emit, then an event for another namespace that must be ignored.
        assert_eq!(
            text(ws.next().await.unwrap().unwrap()),
            r#"42/chat,["fire","x"]"#
        );
        ws.send(Message::text(r#"42/other,["nope"]"#))
            .await
            .unwrap();
        ws.send(Message::text(r#"42/chat,["last"]"#)).await.unwrap();
        // Disconnect packet from client.
        assert_eq!(text(ws.next().await.unwrap().unwrap()), "41/chat");
    });
    let c = SocketIo::connect(
        &format!("http://127.0.0.1:{port}"),
        SioOptions {
            namespace: "/chat".into(),
            auth: Some(json!({"token": "t0k"})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(c.sid(), "sio1");
    let ev = tokio::time::timeout(T, c.next_event())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ev,
        SioEvent::Event {
            name: "news".into(),
            args: vec![json!({"n": 1})],
            ack_id: Some(5)
        }
    );
    c.ack(5, vec![json!("thanks")]).unwrap();
    let r = c
        .emit_with_ack("add", vec![json!(1), json!(2)], T)
        .await
        .unwrap();
    assert_eq!(r, vec![json!(3)]);
    c.emit("fire", vec![json!("x")]).unwrap();
    let ev = tokio::time::timeout(T, c.next_event())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(&ev, SioEvent::Event { name, .. } if name == "last"));
    c.disconnect();
    let ev = tokio::time::timeout(T, c.next_event())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, SioEvent::Disconnected(_)));
    server.await.unwrap();
}

#[tokio::test]
async fn socketio_default_namespace_and_connect_error() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        for deny in [false, true] {
            let (s, _) = l.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
            ws.send(Message::text(
                r#"0{"sid":"e","pingInterval":25000,"pingTimeout":20000}"#,
            ))
            .await
            .unwrap();
            let c = text(ws.next().await.unwrap().unwrap());
            assert_eq!(c, "40");
            if deny {
                ws.send(Message::text(r#"44{"message":"nope"}"#))
                    .await
                    .unwrap();
            } else {
                ws.send(Message::text(r#"40{"sid":"s"}"#)).await.unwrap();
                ws.send(Message::text(r#"42["hi","there"]"#)).await.unwrap();
            }
            while ws.next().await.is_some() {}
        }
    });
    let url = format!("ws://127.0.0.1:{port}");
    let c = SocketIo::connect(&url, SioOptions::default())
        .await
        .unwrap();
    let ev = tokio::time::timeout(T, c.next_event())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ev,
        SioEvent::Event {
            name: "hi".into(),
            args: vec![json!("there")],
            ack_id: None
        }
    );
    drop(c);
    let e = SocketIo::connect(&url, SioOptions::default())
        .await
        .err()
        .unwrap();
    assert!(e.to_string().contains("nope"), "{e}");
}

// ------------------------------------------------------- GraphQL subscriptions

#[tokio::test]
async fn graphql_subscriptions() {
    let (l, port) = listener().await;
    let server = tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let cb = |req: &Request, mut resp: Response| {
            assert_eq!(
                req.headers().get("sec-websocket-protocol").unwrap(),
                "graphql-transport-ws"
            );
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "graphql-transport-ws".parse().unwrap(),
            );
            Ok(resp)
        };
        let mut ws = tokio_tungstenite::accept_hdr_async(s, cb).await.unwrap();
        let init: Value = serde_json::from_str(&text(ws.next().await.unwrap().unwrap())).unwrap();
        assert_eq!(
            init,
            json!({"type": "connection_init", "payload": {"auth": "x"}})
        );
        ws.send(Message::text(r#"{"type":"ping"}"#)).await.unwrap();
        let pong: Value = serde_json::from_str(&text(ws.next().await.unwrap().unwrap())).unwrap();
        assert_eq!(pong, json!({"type": "pong"}));
        ws.send(Message::text(r#"{"type":"connection_ack"}"#))
            .await
            .unwrap();

        // Subscription 1: two nexts then complete.
        let sub: Value = serde_json::from_str(&text(ws.next().await.unwrap().unwrap())).unwrap();
        assert_eq!(sub["type"], "subscribe");
        assert_eq!(sub["payload"]["query"], "subscription { count }");
        assert_eq!(sub["payload"]["variables"], json!({"a": 1}));
        assert_eq!(sub["payload"]["operationName"], "C");
        let id = sub["id"].as_str().unwrap().to_owned();
        for n in 1..=2 {
            ws.send(Message::text(
                json!({"id": id, "type": "next", "payload": {"data": {"count": n}}}).to_string(),
            ))
            .await
            .unwrap();
        }
        ws.send(Message::text(
            json!({"id": id, "type": "complete"}).to_string(),
        ))
        .await
        .unwrap();

        // Subscription 2: error.
        let sub: Value = serde_json::from_str(&text(ws.next().await.unwrap().unwrap())).unwrap();
        let id2 = sub["id"].as_str().unwrap().to_owned();
        assert_ne!(id, id2);
        ws.send(Message::text(
            json!({"id": id2, "type": "error", "payload": [{"message": "boom"}]}).to_string(),
        ))
        .await
        .unwrap();

        // Subscription 3: client cancels.
        let sub: Value = serde_json::from_str(&text(ws.next().await.unwrap().unwrap())).unwrap();
        let id3 = sub["id"].as_str().unwrap().to_owned();
        ws.send(Message::text(
            json!({"id": id3, "type": "next", "payload": {"data": 1}}).to_string(),
        ))
        .await
        .unwrap();
        let done: Value = serde_json::from_str(&text(ws.next().await.unwrap().unwrap())).unwrap();
        assert_eq!(done, json!({"id": id3, "type": "complete"}));
    });
    let c = GqlWsClient::connect(
        &format!("ws://127.0.0.1:{port}/graphql"),
        GqlWsOptions {
            init_payload: Some(json!({"auth": "x"})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut s1 = c
        .subscribe("subscription { count }", Some(json!({"a": 1})), Some("C"))
        .unwrap();
    assert_eq!(
        s1.recv().await,
        Some(GqlEvent::Next(json!({"data": {"count": 1}})))
    );
    assert_eq!(
        s1.recv().await,
        Some(GqlEvent::Next(json!({"data": {"count": 2}})))
    );
    assert_eq!(s1.recv().await, Some(GqlEvent::Complete));
    assert_eq!(s1.recv().await, None);
    let mut s2 = c.subscribe("subscription { bad }", None, None).unwrap();
    assert_eq!(
        s2.recv().await,
        Some(GqlEvent::Error(json!([{"message": "boom"}])))
    );
    let mut s3 = c.subscribe("subscription { x }", None, None).unwrap();
    assert!(matches!(s3.recv().await, Some(GqlEvent::Next(_))));
    s3.cancel();
    tokio::time::timeout(T, server).await.unwrap().unwrap();
    assert!(c.log().len() >= 8);
}

#[tokio::test]
async fn graphql_requires_subprotocol() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        while ws.next().await.is_some() {}
    });
    let r = GqlWsClient::connect(&format!("ws://127.0.0.1:{port}"), GqlWsOptions::default()).await;
    assert!(r.is_err());
}

// ---------------------------------------------------------------- handshake

#[tokio::test]
async fn handshake_resolves_variables_and_auth() {
    use rigel_model::{Auth, KeyValue};
    use rigel_script::VariableScopes;
    let mut vars = VariableScopes::default();
    vars.environment
        .insert("host".into(), "example.test".into());
    vars.environment.insert("tok".into(), "s3".into());
    let h = rigel_realtime::handshake::resolve(
        "wss://{{host}}/ws",
        &[KeyValue::new("X-Env", "{{host}}")],
        &Auth::Bearer {
            token: "{{tok}}".into(),
        },
        &vars,
    )
    .await
    .unwrap();
    assert_eq!(h.url, "wss://example.test/ws");
    assert!(h.headers.contains(&("X-Env".into(), "example.test".into())));
    assert!(
        h.headers
            .contains(&("Authorization".into(), "Bearer s3".into()))
    );
}
