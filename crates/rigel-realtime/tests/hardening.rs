//! Regression tests for hostile / misbehaving peers (resource bounds,
//! timeouts, overflow) against in-process servers.

use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use rigel_realtime::gqlws::{GqlWsClient, GqlWsOptions};
use rigel_realtime::socketio::{SioOptions, SocketIo};
use rigel_realtime::sse::{SseItem, SseOptions, SseStream};
use rigel_realtime::ws::{WsClient, WsOptions};
use rigel_realtime::{Direction, EntryKind, Payload};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

const T: Duration = Duration::from_secs(10);

async fn listener() -> (TcpListener, u16) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    (l, port)
}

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

// A1: hostile Engine.IO ping values must not overflow.
#[tokio::test]
async fn socketio_hostile_ping_values_do_not_panic() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        ws.send(Message::text(
            r#"0{"sid":"x","pingInterval":18446744073709551615,"pingTimeout":1}"#,
        ))
        .await
        .unwrap();
        let _ = ws.next().await;
        ws.send(Message::text(r#"40{"sid":"s"}"#)).await.unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
    });
    let c = tokio::time::timeout(
        T,
        SocketIo::connect(&format!("http://127.0.0.1:{port}"), SioOptions::default()),
    )
    .await
    .unwrap()
    .unwrap();
    // The driver task must still be alive (a panic would close the channel).
    let r = tokio::time::timeout(Duration::from_millis(500), c.next_event()).await;
    assert!(r.is_err(), "driver died: {r:?}");
}

// A4: a flood of events with a slow consumer must not buffer without bound.
#[tokio::test]
async fn socketio_event_flood_is_bounded() {
    const FLOOD: usize = 50_000;
    let (l, port) = listener().await;
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        ws.send(Message::text(
            r#"0{"sid":"x","pingInterval":25000,"pingTimeout":20000}"#,
        ))
        .await
        .unwrap();
        let _ = ws.next().await;
        ws.send(Message::text(r#"40{"sid":"s"}"#)).await.unwrap();
        for i in 0..FLOOD {
            if ws
                .send(Message::text(format!(r#"42["e",{i}]"#)))
                .await
                .is_err()
            {
                return;
            }
        }
        while ws.next().await.is_some() {}
    });
    let c = SocketIo::connect(&format!("http://127.0.0.1:{port}"), SioOptions::default())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await; // never read meanwhile
    let mut n = 0usize;
    while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(300), c.next_event()).await {
        n += 1;
    }
    assert!(n < FLOOD / 2, "buffered {n} events without bound");
}

// A4: same for GraphQL subscriptions.
#[tokio::test]
async fn graphql_subscription_flood_is_bounded() {
    const FLOOD: usize = 50_000;
    let (l, port) = listener().await;
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let cb = |_: &Request, mut resp: Response| {
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                "graphql-transport-ws".parse().unwrap(),
            );
            Ok(resp)
        };
        let mut ws = tokio_tungstenite::accept_hdr_async(s, cb).await.unwrap();
        let _ = ws.next().await;
        ws.send(Message::text(r#"{"type":"connection_ack"}"#))
            .await
            .unwrap();
        let sub: serde_json::Value =
            serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        let id = sub["id"].as_str().unwrap().to_owned();
        for i in 0..FLOOD {
            let m = format!(r#"{{"id":"{id}","type":"next","payload":{{"data":{{"n":{i}}}}}}}"#);
            if ws.send(Message::text(m)).await.is_err() {
                return;
            }
        }
        while ws.next().await.is_some() {}
    });
    let c = GqlWsClient::connect(&format!("ws://127.0.0.1:{port}"), GqlWsOptions::default())
        .await
        .unwrap();
    let mut sub = c.subscribe("subscription { n }", None, None).unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut n = 0usize;
    while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(300), sub.recv()).await {
        n += 1;
    }
    assert!(n < FLOOD / 2, "buffered {n} events without bound");
}

// A6: a peer that stops reading must not wedge close handling forever.
#[tokio::test]
async fn ws_stalled_peer_does_not_wedge_client() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(s).await.unwrap();
        tokio::time::sleep(Duration::from_secs(120)).await; // never reads
        drop(ws);
    });
    let c = WsClient::connect(&format!("ws://127.0.0.1:{port}"), WsOptions::default())
        .await
        .unwrap();
    let chunk = vec![7u8; 4 * 1024 * 1024];
    for _ in 0..24 {
        c.send_binary(chunk.clone()).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = c.close(1000, "bye").await;
    let info = tokio::time::timeout(Duration::from_secs(40), c.join()).await;
    assert!(info.is_ok(), "client wedged on a peer that stopped reading");
}

// A3: an oversized frame is rejected instead of being buffered and logged.
#[tokio::test]
async fn ws_oversized_message_is_rejected() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        let _ = ws
            .send(Message::Binary(vec![1u8; 12 * 1024 * 1024].into()))
            .await;
        while ws.next().await.is_some() {}
    });
    let c = WsClient::connect(&format!("ws://127.0.0.1:{port}"), WsOptions::default())
        .await
        .unwrap();
    let log = c.log();
    let _ = tokio::time::timeout(T, c.join()).await;
    let s = log.snapshot();
    assert!(
        !s.iter()
            .any(|e| e.dir == Direction::Received && e.kind == EntryKind::Binary),
        "a 12 MiB frame was accepted"
    );
}

// A6: `retry: 0` must not produce a tight reconnect loop.
#[tokio::test]
async fn sse_retry_zero_is_clamped() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let _ = read_request(&mut s).await;
            let _ = s.write_all(SSE_HEAD.as_bytes()).await;
            let _ = s.write_all(b"retry: 0\ndata: x\n\n").await;
        }
    });
    let mut st = SseStream::new(
        &format!("http://127.0.0.1:{port}/e"),
        SseOptions {
            max_retries: None,
            ..Default::default()
        },
    )
    .unwrap();
    let t0 = Instant::now();
    let mut n = 0;
    while n < 4 {
        if let Some(SseItem::Event(_)) = tokio::time::timeout(T, st.next()).await.unwrap().unwrap()
        {
            n += 1;
        }
    }
    assert!(
        t0.elapsed() >= Duration::from_millis(300),
        "reconnected in a tight loop: {:?}",
        t0.elapsed()
    );
}

// A9: a partial line from a dropped connection must not merge into the next.
#[tokio::test]
async fn sse_parser_reset_on_reconnect() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let _ = read_request(&mut s).await;
        s.write_all(SSE_HEAD.as_bytes()).await.unwrap();
        s.write_all(b"retry: 100\ndata: par").await.unwrap();
        drop(s);
        let (mut s, _) = l.accept().await.unwrap();
        let _ = read_request(&mut s).await;
        s.write_all(SSE_HEAD.as_bytes()).await.unwrap();
        s.write_all(b"data: ok\n\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    });
    let mut st =
        SseStream::new(&format!("http://127.0.0.1:{port}/e"), SseOptions::default()).unwrap();
    let ev = loop {
        if let Some(SseItem::Event(e)) = tokio::time::timeout(T, st.next()).await.unwrap().unwrap()
        {
            break e;
        }
    };
    assert_eq!(ev.data, "ok");
}

// A9: an `id:` that is not a valid header value must not break reconnects.
#[tokio::test]
async fn sse_invalid_last_event_id_is_ignored() {
    let (l, port) = listener().await;
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let _ = read_request(&mut s).await;
        s.write_all(SSE_HEAD.as_bytes()).await.unwrap();
        s.write_all(b"retry: 100\nid: a\x01b\ndata: one\n\n")
            .await
            .unwrap();
        drop(s);
        let (mut s, _) = l.accept().await.unwrap();
        let _ = read_request(&mut s).await;
        s.write_all(SSE_HEAD.as_bytes()).await.unwrap();
        s.write_all(b"data: two\n\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    });
    let mut st = SseStream::new(
        &format!("http://127.0.0.1:{port}/e"),
        SseOptions {
            max_retries: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    let mut got = vec![];
    while got.len() < 2 {
        match tokio::time::timeout(T, st.next()).await.unwrap() {
            Ok(Some(SseItem::Event(e))) => got.push(e.data),
            Ok(Some(_)) => {}
            other => panic!("stream failed: {other:?}"),
        }
    }
    assert_eq!(got, ["one", "two"]);
}

// A7: Debug output must not leak secrets.
#[test]
fn debug_output_redacts_secrets() {
    let secret = "S3CR3T-VALUE";
    let h = vec![("Authorization".to_owned(), secret.to_owned())];
    let j = serde_json::json!({"token": secret});
    let outs = [
        format!(
            "{:?}",
            WsOptions {
                headers: h.clone(),
                ..Default::default()
            }
        ),
        format!(
            "{:?}",
            SseOptions {
                headers: h.clone(),
                last_event_id: None,
                ..Default::default()
            }
        ),
        format!(
            "{:?}",
            SioOptions {
                headers: h.clone(),
                auth: Some(j.clone()),
                ..Default::default()
            }
        ),
        format!(
            "{:?}",
            GqlWsOptions {
                headers: h,
                init_payload: Some(j),
                ..Default::default()
            }
        ),
    ];
    for o in outs {
        assert!(!o.contains(secret), "leaked: {o}");
    }
}

#[test]
fn log_is_byte_bounded() {
    let log = rigel_realtime::MessageLog::new(100_000);
    for _ in 0..2000 {
        log.push(
            Direction::Received,
            EntryKind::Text,
            Payload::Text("x".repeat(200 * 1024)),
        );
    }
    let total: usize = log
        .snapshot()
        .iter()
        .map(|e| match &e.payload {
            Payload::Text(s) => s.len(),
            Payload::Binary(b) => b.len(),
        })
        .sum();
    assert!(total <= 64 * 1024 * 1024, "log holds {total} bytes");
    let e = log.push(
        Direction::Received,
        EntryKind::Text,
        Payload::Text("y".repeat(10 * 1024 * 1024)),
    );
    match e.payload {
        Payload::Text(s) => assert!(s.len() < 1024 * 1024, "entry not truncated"),
        Payload::Binary(_) => unreachable!(),
    }
}
