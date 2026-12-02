//! Tests against an in-process fake NATS server speaking the text protocol.

use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::*;

struct Sub {
    conn: usize,
    sid: String,
    subject: String,
    queue: Option<String>,
    tx: UnboundedSender<Vec<u8>>,
}

#[derive(Default)]
struct State {
    subs: Vec<Sub>,
    connects: Vec<Value>,
    next_conn: usize,
}

type Shared = Arc<Mutex<State>>;

fn subject_matches(filter: &str, subject: &str) -> bool {
    let mut f = filter.split('.');
    let mut s = subject.split('.');
    loop {
        match (f.next(), s.next()) {
            (Some(">"), Some(_)) => return true,
            (Some("*"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

fn route(st: &Shared, subject: &str, reply: Option<&str>, hdr: &[u8], payload: &[u8]) {
    let st = st.lock().unwrap();
    let mut groups: Vec<String> = vec![];
    for s in st
        .subs
        .iter()
        .filter(|s| subject_matches(&s.subject, subject))
    {
        if let Some(q) = &s.queue {
            if groups.contains(q) {
                continue;
            }
            groups.push(q.clone());
        }
        let r = reply.map(|r| format!("{r} ")).unwrap_or_default();
        let mut out = if hdr.is_empty() {
            format!("MSG {subject} {} {r}{}\r\n", s.sid, payload.len()).into_bytes()
        } else {
            format!(
                "HMSG {subject} {} {r}{} {}\r\n",
                s.sid,
                hdr.len(),
                hdr.len() + payload.len()
            )
            .into_bytes()
        };
        out.extend_from_slice(hdr);
        out.extend_from_slice(payload);
        out.extend_from_slice(b"\r\n");
        let _ = s.tx.send(out);
    }
}

async fn serve(sock: TcpStream, st: Shared) {
    let (r, mut w) = sock.into_split();
    let (tx, mut rx) = unbounded_channel::<Vec<u8>>();
    tokio::spawn(async move {
        while let Some(b) = rx.recv().await {
            if w.write_all(&b).await.is_err() {
                break;
            }
        }
    });
    let conn = {
        let mut g = st.lock().unwrap();
        g.next_conn += 1;
        g.next_conn
    };
    let _ = tx.send(
        b"INFO {\"server_id\":\"fake\",\"server_name\":\"fake\",\"version\":\"2.10.0\",\"proto\":1,\"headers\":true,\"max_payload\":1048576,\"auth_required\":false}\r\n"
            .to_vec(),
    );
    let mut r = BufReader::new(r);
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let parts: Vec<&str> = line.trim_end().split(' ').collect();
        match parts[0] {
            "CONNECT" => {
                let v: Value = serde_json::from_str(&line.trim_end()[8..]).unwrap();
                st.lock().unwrap().connects.push(v);
            }
            "PING" => {
                let _ = tx.send(b"PONG\r\n".to_vec());
            }
            "SUB" => {
                let (subject, queue, sid) = match parts.len() {
                    3 => (parts[1], None, parts[2]),
                    _ => (parts[1], Some(parts[2].to_owned()), parts[3]),
                };
                st.lock().unwrap().subs.push(Sub {
                    conn,
                    sid: sid.into(),
                    subject: subject.into(),
                    queue,
                    tx: tx.clone(),
                });
            }
            "UNSUB" => {
                let sid = parts[1];
                st.lock()
                    .unwrap()
                    .subs
                    .retain(|s| !(s.conn == conn && s.sid == sid));
            }
            cmd @ ("PUB" | "HPUB") => {
                let h = cmd == "HPUB";
                let n = parts.len();
                let total: usize = parts[n - 1].parse().unwrap();
                let hdr_len: usize = if h { parts[n - 2].parse().unwrap() } else { 0 };
                let reply = (n > if h { 4 } else { 3 }).then(|| parts[2]);
                let reply = reply.map(str::to_owned);
                let mut data = vec![0u8; total + 2];
                r.read_exact(&mut data).await.unwrap();
                let (hdr, payload) = (&data[..hdr_len], &data[hdr_len..total]);
                let subject = parts[1];
                route(&st, subject, reply.as_deref(), hdr, payload);
                if let Some(rp) = reply.as_deref() {
                    if subject.starts_with("svc.") {
                        let mut echo = b"echo:".to_vec();
                        echo.extend_from_slice(payload);
                        route(&st, rp, None, &[], &echo);
                    } else if subject.starts_with("orders.") {
                        route(&st, rp, None, &[], br#"{"stream":"ORDERS","seq":7}"#);
                    }
                }
            }
            _ => {}
        }
    }
}

async fn server() -> (String, Shared) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
    let st: Shared = Arc::default();
    let st2 = st.clone();
    tokio::spawn(async move {
        loop {
            let Ok((s, _)) = l.accept().await else { break };
            tokio::spawn(serve(s, st2.clone()));
        }
    });
    (addr, st)
}

fn cfg(addr: &str) -> NatsConfig {
    NatsConfig {
        servers: vec![addr.into()],
        request_timeout: Duration::from_secs(3),
        ..Default::default()
    }
}

#[tokio::test]
async fn pub_sub_with_wildcards_headers_and_queue_groups() {
    let (addr, _) = server().await;
    let c = NatsClient::connect(&cfg(&addr)).await.unwrap();
    let sub = c.subscribe("events.>", None).await.unwrap();
    c.publish(
        "events.user.created",
        Some("reply.here"),
        &[("X-Trace".into(), "abc".into())],
        b"hello".to_vec(),
    )
    .await
    .unwrap();
    c.publish("other.thing", None, &[], b"no".to_vec())
        .await
        .unwrap();
    let m = sub.recv(Duration::from_secs(3)).await.unwrap().unwrap();
    assert_eq!(m.destination, "events.user.created");
    assert_eq!(m.text(), Some("hello"));
    assert_eq!(m.reply_to.as_deref(), Some("reply.here"));
    assert!(
        m.headers.contains(&("X-Trace".into(), "abc".into())),
        "{:?}",
        m.headers
    );
    assert!(
        sub.recv(Duration::from_millis(100))
            .await
            .unwrap()
            .is_none()
    );

    // Queue group: two members, each message goes to exactly one of them.
    let q1 = c.subscribe("work", Some("workers")).await.unwrap();
    let q2 = c.subscribe("work", Some("workers")).await.unwrap();
    c.publish("work", None, &[], b"job".to_vec()).await.unwrap();
    let a = q1.recv(Duration::from_millis(300)).await.unwrap();
    let b = q2.recv(Duration::from_millis(300)).await.unwrap();
    assert_eq!(a.is_some() as u8 + b.is_some() as u8, 1);
}

#[tokio::test]
async fn request_reply() {
    let (addr, _) = server().await;
    let c = NatsClient::connect(&cfg(&addr)).await.unwrap();
    let r = c.request("svc.echo", &[], b"ping".to_vec()).await.unwrap();
    assert_eq!(r.text(), Some("echo:ping"));
}

#[tokio::test]
async fn jetstream_publish_returns_ack() {
    let (addr, _) = server().await;
    let c = NatsClient::connect(&cfg(&addr)).await.unwrap();
    let ack = c
        .jetstream_publish("orders.new", &[], b"{}".to_vec())
        .await
        .unwrap();
    assert_eq!(ack.stream, "ORDERS");
    assert_eq!(ack.sequence, 7);
    assert!(!ack.duplicate);
}

#[tokio::test]
async fn sends_credentials_and_name() {
    let (addr, st) = server().await;
    let mut conf = cfg(&addr);
    conf.name = Some("rigel-test".into());
    conf.auth = NatsAuth::UserPass {
        user: "bob".into(),
        password: "hunter2".into(),
    };
    let c = NatsClient::connect(&conf).await.unwrap();
    c.publish("x", None, &[], vec![]).await.unwrap();
    {
        let g = st.lock().unwrap();
        assert_eq!(g.connects[0]["user"], "bob");
        assert_eq!(g.connects[0]["pass"], "hunter2");
        assert_eq!(g.connects[0]["name"], "rigel-test");
    }

    let (addr, st) = server().await;
    let mut conf = cfg(&addr);
    conf.auth = NatsAuth::Token("s3cr3t".into());
    let c = NatsClient::connect(&conf).await.unwrap();
    c.publish("x", None, &[], vec![]).await.unwrap();
    assert_eq!(st.lock().unwrap().connects[0]["auth_token"], "s3cr3t");
}

#[tokio::test]
async fn connect_failure_is_an_error() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
    drop(l);
    let mut conf = cfg(&addr);
    conf.connect_timeout = Duration::from_secs(2);
    assert!(NatsClient::connect(&conf).await.is_err());
}

#[test]
fn validates_subjects_and_servers() {
    assert!(check_subject("", false).is_err());
    assert!(check_subject("a b", false).is_err());
    assert!(check_subject("a.*", false).is_err());
    assert!(check_subject("a.>", true).is_ok());
    assert_eq!(normalize_server("h:1"), "nats://h:1");
    assert_eq!(normalize_server("tls://h"), "tls://h");
    assert!(
        build_options(
            &NatsConfig {
                servers: vec![],
                ..Default::default()
            },
            None
        )
        .is_err()
    );
    assert!(
        build_options(
            &NatsConfig {
                auth: NatsAuth::Creds("garbage".into()),
                ..Default::default()
            },
            None
        )
        .is_err()
    );
    assert_eq!(
        "explicit".parse::<NatsAckPolicy>().unwrap(),
        NatsAckPolicy::Explicit
    );
    assert!("x".parse::<NatsDeliver>().is_err());
}

#[test]
fn debug_redacts_secrets() {
    let c = NatsConfig {
        servers: vec!["nats://bob:hunter2@host:4222".into()],
        auth: NatsAuth::UserPass {
            user: "bob".into(),
            password: "pw-secret".into(),
        },
        ..Default::default()
    };
    let d = format!("{c:?}");
    assert!(!d.contains("hunter2") && !d.contains("pw-secret"), "{d}");
    for a in [
        NatsAuth::Token("tok-secret".into()),
        NatsAuth::Nkey("SUAseed".into()),
        NatsAuth::Creds("jwt-secret".into()),
    ] {
        let d = format!("{a:?}");
        assert!(!d.contains("secret") && !d.contains("SUAseed"), "{d}");
    }
}
