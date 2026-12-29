//! Pure config/property tests plus a hand-rolled AMQP 0-9-1 fake broker.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;

#[test]
fn url_parsing() {
    let c = AmqpConfig::from_url("amqps://bob:p%40ss@mq.example.com:5671/%2fprod?heartbeat=10")
        .unwrap();
    assert_eq!(c.host, "mq.example.com");
    assert_eq!(c.port, 5671);
    assert_eq!(c.vhost, "/prod");
    assert_eq!(c.username, "bob");
    assert_eq!(c.password.as_deref(), Some("p@ss"));
    assert!(c.tls.enabled);
    assert_eq!(c.heartbeat_secs, 10);
    let d = AmqpConfig::from_url("amqp://localhost").unwrap();
    assert_eq!(
        (d.port, d.vhost.as_str(), d.tls.enabled),
        (5672, "/", false)
    );
    assert!(AmqpConfig::from_url("http://x").is_err());
}

#[test]
fn uri_from_config_keeps_vhost_and_scheme() {
    let c = AmqpConfig {
        vhost: "my vhost".into(),
        tls: TlsOptions {
            enabled: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let u = c.to_uri().unwrap();
    assert_eq!(u.vhost, "my vhost");
    assert!(matches!(u.scheme, AMQPScheme::AMQPS));
    assert_eq!(u.query.heartbeat, Some(30));
    assert!(
        AmqpConfig {
            host: " ".into(),
            ..Default::default()
        }
        .to_uri()
        .is_err()
    );
}

#[test]
fn message_properties() {
    let p = AmqpPublish {
        persistent: true,
        content_type: Some("application/json".into()),
        headers: vec![("k".into(), "v".into())],
        reply_to: Some("rq".into()),
        correlation_id: Some("c1".into()),
        message_id: Some("m1".into()),
        expiration_ms: Some(5000),
        priority: Some(3),
        ..Default::default()
    };
    let props = properties(&p);
    assert_eq!(props.delivery_mode(), &Some(2));
    assert_eq!(
        props.content_type().as_ref().unwrap().as_str(),
        "application/json"
    );
    assert_eq!(props.expiration().as_ref().unwrap().as_str(), "5000");
    assert_eq!(props.priority(), &Some(3));
    assert_eq!(props.correlation_id().as_ref().unwrap().as_str(), "c1");
    let h = props.headers().as_ref().unwrap();
    assert_eq!(h.inner().len(), 1);
}

#[test]
fn tls_material_mapping() {
    let insecure = crate::tls::TlsMaterial {
        insecure: true,
        ..Default::default()
    };
    assert!(tls_config(Some(&insecure)).is_err());
    let m = crate::tls::TlsMaterial {
        ca_pem: Some(b"CA".to_vec()),
        cert_pem: Some(b"CERT".to_vec()),
        key_pem: Some(b"KEY".to_vec()),
        insecure: false,
    };
    let c = tls_config(Some(&m)).unwrap();
    assert_eq!(c.cert_chain.as_deref(), Some("CA"));
    assert!(c.identity.is_some());
    assert!(tls_config(None).unwrap().identity.is_none());
}

#[test]
fn exchange_type_parse_and_debug_redaction() {
    assert_eq!(
        "Topic".parse::<ExchangeType>().unwrap(),
        ExchangeType::Topic
    );
    assert!("x".parse::<ExchangeType>().is_err());
    let c = AmqpConfig {
        password: Some("hunter2".into()),
        ..Default::default()
    };
    assert!(!format!("{c:?}").contains("hunter2"));
}

// ---- fake broker --------------------------------------------------------------------------

fn ss(s: &str) -> Vec<u8> {
    let mut v = vec![s.len() as u8];
    v.extend_from_slice(s.as_bytes());
    v
}

fn ls(b: &[u8]) -> Vec<u8> {
    let mut v = (b.len() as u32).to_be_bytes().to_vec();
    v.extend_from_slice(b);
    v
}

fn frame(kind: u8, chan: u16, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![kind];
    v.extend_from_slice(&chan.to_be_bytes());
    v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    v.extend_from_slice(payload);
    v.push(0xCE);
    v
}

fn method(chan: u16, class: u16, m: u16, args: &[u8]) -> Vec<u8> {
    let mut p = class.to_be_bytes().to_vec();
    p.extend_from_slice(&m.to_be_bytes());
    p.extend_from_slice(args);
    frame(1, chan, &p)
}

fn read_ss(b: &[u8], i: &mut usize) -> String {
    let n = usize::from(b[*i]);
    let s = String::from_utf8_lossy(&b[*i + 1..*i + 1 + n]).into_owned();
    *i += 1 + n;
    s
}

#[derive(Default, Debug)]
struct Seen {
    plain_response: Vec<u8>,
    vhost: String,
    declared: Vec<String>,
    bound: Vec<(String, String, String)>,
    published: Vec<(String, String, Vec<u8>)>,
    acked: Vec<u64>,
    /// (delivery tag, requeue) of each basic.nack.
    nacked: Vec<(u64, bool)>,
    prefetch: Vec<u16>,
    /// Channels the client closed.
    closed: Vec<u16>,
    /// The channel of each basic.get.
    get_chans: Vec<u16>,
    /// The `no-ack` bit of the last basic.consume.
    no_ack: Option<bool>,
}

async fn read_frame(s: &mut TcpStream) -> Option<(u8, u16, Vec<u8>)> {
    let mut h = [0u8; 7];
    s.read_exact(&mut h).await.ok()?;
    let size = u32::from_be_bytes([h[3], h[4], h[5], h[6]]) as usize;
    let mut body = vec![0u8; size + 1];
    s.read_exact(&mut body).await.ok()?;
    body.pop();
    Some((h[0], u16::from_be_bytes([h[1], h[2]]), body))
}

async fn serve(mut s: TcpStream, seen: Arc<Mutex<Seen>>) {
    let mut hdr = [0u8; 8];
    if s.read_exact(&mut hdr).await.is_err() || &hdr[..4] != b"AMQP" {
        return;
    }
    let mut start = vec![0, 9];
    start.extend_from_slice(&0u32.to_be_bytes()); // empty server-properties table
    start.extend_from_slice(&ls(b"PLAIN"));
    start.extend_from_slice(&ls(b"en_US"));
    s.write_all(&method(0, 10, 10, &start)).await.unwrap();

    let mut pending_publish: Option<(String, String, u64, Vec<u8>)> = None;
    let mut publish_count = 0u64;
    let mut consumer_chan = 0u16;
    let mut gets = 0u32;
    while let Some((kind, chan, body)) = read_frame(&mut s).await {
        match kind {
            1 => {
                let class = u16::from_be_bytes([body[0], body[1]]);
                let m = u16::from_be_bytes([body[2], body[3]]);
                let a = &body[4..];
                match (class, m) {
                    (10, 11) => {
                        // StartOk: client-properties table, mechanism, response, locale
                        let tl = u32::from_be_bytes([a[0], a[1], a[2], a[3]]) as usize;
                        let mut i = 4 + tl;
                        let _mech = read_ss(a, &mut i);
                        let rl = u32::from_be_bytes([a[i], a[i + 1], a[i + 2], a[i + 3]]) as usize;
                        seen.lock().unwrap().plain_response = a[i + 4..i + 4 + rl].to_vec();
                        let mut tune = 2047u16.to_be_bytes().to_vec();
                        tune.extend_from_slice(&131072u32.to_be_bytes());
                        tune.extend_from_slice(&0u16.to_be_bytes());
                        s.write_all(&method(0, 10, 30, &tune)).await.unwrap();
                    }
                    (10, 31) => {}
                    (10, 40) => {
                        let mut i = 0;
                        seen.lock().unwrap().vhost = read_ss(a, &mut i);
                        s.write_all(&method(0, 10, 41, &ss(""))).await.unwrap();
                    }
                    (10, 50) => {
                        s.write_all(&method(0, 10, 51, &[])).await.unwrap();
                        return;
                    }
                    (20, 10) => {
                        s.write_all(&method(chan, 20, 11, &ls(b""))).await.unwrap();
                    }
                    (20, 40) => {
                        seen.lock().unwrap().closed.push(chan);
                        s.write_all(&method(chan, 20, 41, &[])).await.unwrap();
                    }
                    (85, 10) => {
                        s.write_all(&method(chan, 85, 11, &[])).await.unwrap();
                    }
                    (50, 10) => {
                        let mut i = 2;
                        let name = read_ss(a, &mut i);
                        seen.lock().unwrap().declared.push(name.clone());
                        // The queue "missing" closes the channel with 404, like RabbitMQ.
                        if name == "missing" {
                            let mut close = 404u16.to_be_bytes().to_vec();
                            close.extend_from_slice(&ss("NOT_FOUND"));
                            close.extend_from_slice(&50u16.to_be_bytes());
                            close.extend_from_slice(&10u16.to_be_bytes());
                            s.write_all(&method(chan, 20, 40, &close)).await.unwrap();
                            continue;
                        }
                        let mut ok = ss(&name);
                        // The queue "busy" reports 3 ready messages and 1 consumer.
                        let (n, c) = if name == "busy" { (3u32, 1u32) } else { (0, 0) };
                        ok.extend_from_slice(&n.to_be_bytes());
                        ok.extend_from_slice(&c.to_be_bytes());
                        s.write_all(&method(chan, 50, 11, &ok)).await.unwrap();
                    }
                    (50, 20) => {
                        let mut i = 2;
                        let q = read_ss(a, &mut i);
                        let e = read_ss(a, &mut i);
                        let k = read_ss(a, &mut i);
                        seen.lock().unwrap().bound.push((q, e, k));
                        s.write_all(&method(chan, 50, 21, &[])).await.unwrap();
                    }
                    (60, 10) => {
                        let p = u16::from_be_bytes([a[4], a[5]]);
                        seen.lock().unwrap().prefetch.push(p);
                        s.write_all(&method(chan, 60, 11, &[])).await.unwrap();
                    }
                    (60, 20) => {
                        let mut i = 2;
                        let _queue = read_ss(a, &mut i);
                        let _tag = read_ss(a, &mut i);
                        // Bits: no-local (0), no-ack (1), exclusive (2), no-wait (3).
                        seen.lock().unwrap().no_ack = a.get(i).map(|b| b & 0b10 != 0);
                        consumer_chan = chan;
                        s.write_all(&method(chan, 60, 21, &ss("ctag-1")))
                            .await
                            .unwrap();
                        // Deliver one message with a header property.
                        let mut d = ss("ctag-1");
                        d.extend_from_slice(&1u64.to_be_bytes());
                        d.push(0);
                        d.extend_from_slice(&ss("amq.topic"));
                        d.extend_from_slice(&ss("a.b"));
                        s.write_all(&method(chan, 60, 60, &d)).await.unwrap();
                        let mut h = 60u16.to_be_bytes().to_vec();
                        h.extend_from_slice(&0u16.to_be_bytes());
                        h.extend_from_slice(&5u64.to_be_bytes());
                        // flags: content-type (bit 15)
                        h.extend_from_slice(&0x8000u16.to_be_bytes());
                        h.extend_from_slice(&ss("text/plain"));
                        s.write_all(&frame(2, chan, &h)).await.unwrap();
                        s.write_all(&frame(3, chan, b"hello")).await.unwrap();
                    }
                    (60, 40) => {
                        let mut i = 2;
                        let ex = read_ss(a, &mut i);
                        let rk = read_ss(a, &mut i);
                        pending_publish = Some((ex, rk, 0, vec![]));
                    }
                    (60, 80) => {
                        let tag = u64::from_be_bytes(a[..8].try_into().unwrap());
                        seen.lock().unwrap().acked.push(tag);
                    }
                    (60, 70) => {
                        // basic.get: two messages, then get-empty.
                        gets += 1;
                        seen.lock().unwrap().get_chans.push(chan);
                        let mut i = 2;
                        let queue = read_ss(a, &mut i);
                        // "flaky" fails after one message; "stall" never answers the second get.
                        if gets == 2 && queue == "flaky" {
                            let mut close = 406u16.to_be_bytes().to_vec();
                            close.extend_from_slice(&ss("PRECONDITION_FAILED"));
                            close.extend_from_slice(&60u16.to_be_bytes());
                            close.extend_from_slice(&70u16.to_be_bytes());
                            s.write_all(&method(chan, 20, 40, &close)).await.unwrap();
                            continue;
                        }
                        if gets == 2 && queue == "stall" {
                            continue;
                        }
                        if gets > 2 {
                            s.write_all(&method(chan, 60, 72, &ss(""))).await.unwrap();
                        } else {
                            let mut d = u64::from(gets).to_be_bytes().to_vec();
                            d.push(0);
                            d.extend_from_slice(&ss("amq.topic"));
                            d.extend_from_slice(&ss("a.b"));
                            d.extend_from_slice(&(2 - gets).to_be_bytes());
                            s.write_all(&method(chan, 60, 71, &d)).await.unwrap();
                            let mut h = 60u16.to_be_bytes().to_vec();
                            h.extend_from_slice(&0u16.to_be_bytes());
                            h.extend_from_slice(&3u64.to_be_bytes());
                            h.extend_from_slice(&0u16.to_be_bytes());
                            s.write_all(&frame(2, chan, &h)).await.unwrap();
                            s.write_all(&frame(3, chan, format!("m-{gets}").as_bytes()))
                                .await
                                .unwrap();
                        }
                    }
                    (60, 120) => {
                        // basic.nack: delivery tag, then bits (multiple, requeue).
                        let tag = u64::from_be_bytes(a[..8].try_into().unwrap());
                        seen.lock().unwrap().nacked.push((tag, a[8] & 0b10 != 0));
                    }
                    _ => {}
                }
            }
            2 => {
                if let Some(p) = pending_publish.as_mut() {
                    p.2 = u64::from_be_bytes(body[4..12].try_into().unwrap());
                }
            }
            3 => {
                if let Some(p) = pending_publish.as_mut() {
                    p.3.extend_from_slice(&body);
                    if p.3.len() as u64 >= p.2 {
                        let (ex, rk, _, data) = pending_publish.take().unwrap();
                        seen.lock().unwrap().published.push((ex, rk, data));
                        publish_count += 1;
                        let mut ack = publish_count.to_be_bytes().to_vec();
                        ack.push(0);
                        s.write_all(&method(chan, 60, 80, &ack)).await.unwrap();
                    }
                }
            }
            _ => {}
        }
    }
    let _ = consumer_chan;
}

async fn broker() -> (u16, Arc<Mutex<Seen>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = l.accept().await else {
                break;
            };
            tokio::spawn(serve(sock, s2.clone()));
        }
    });
    (port, seen)
}

fn cfg(port: u16) -> AmqpConfig {
    AmqpConfig {
        host: "127.0.0.1".into(),
        port,
        vhost: "/prod".into(),
        username: "bob".into(),
        password: Some("hunter2".into()),
        connect_timeout: Duration::from_secs(5),
        ..Default::default()
    }
}

#[tokio::test]
async fn publish_gets_confirm_and_sends_credentials() {
    let (port, seen) = broker().await;
    let c = AmqpClient::connect(&cfg(port)).await.unwrap();
    c.publish(
        &AmqpPublish {
            exchange: "amq.topic".into(),
            routing_key: "a.b".into(),
            content_type: Some("text/plain".into()),
            ..Default::default()
        },
        b"payload!",
    )
    .await
    .unwrap();
    {
        let s = seen.lock().unwrap();
        assert_eq!(s.plain_response, b"\0bob\0hunter2");
        assert_eq!(s.vhost, "/prod");
        assert_eq!(
            s.published,
            vec![("amq.topic".into(), "a.b".into(), b"payload!".to_vec())]
        );
    }
    c.close().await;
}

#[tokio::test]
async fn declare_bind_consume_and_ack() {
    let (port, seen) = broker().await;
    let c = AmqpClient::connect(&cfg(port)).await.unwrap();
    let sub = c
        .consume(&AmqpConsume {
            queue: "q1".into(),
            declare: Some(QueueDeclare {
                durable: true,
                exclusive: false,
                auto_delete: false,
            }),
            bindings: vec![Binding {
                exchange: "amq.topic".into(),
                declare_type: None,
                routing_key: "a.#".into(),
            }],
            prefetch: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    let m = sub.recv(Duration::from_secs(5)).await.unwrap().unwrap();
    assert_eq!(m.text(), Some("hello"));
    assert_eq!(m.destination, "a.b");
    assert!(m.info.contains(&("exchange".into(), "amq.topic".into())));
    assert!(
        m.info
            .contains(&("content_type".into(), "text/plain".into()))
    );
    // The ack is sent right after buffering.
    for _ in 0..50 {
        if !seen.lock().unwrap().acked.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let s = seen.lock().unwrap();
    assert_eq!(s.declared, vec!["q1"]);
    assert_eq!(
        s.bound,
        vec![("q1".into(), "amq.topic".into(), "a.#".into())]
    );
    assert_eq!(s.prefetch, vec![10]);
    assert_eq!(s.acked, vec![1]);
}

/// Peeking never acks, so the broker requeues every delivery when the channel closes.
#[tokio::test]
async fn peek_consume_never_acks() {
    let (port, seen) = broker().await;
    let c = AmqpClient::connect(&cfg(port)).await.unwrap();
    let sub = c
        .consume(&AmqpConsume {
            queue: "q1".into(),
            prefetch: 10,
            // `peek` wins over an auto-ack request too.
            no_ack: true,
            peek: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let m = sub.recv(Duration::from_secs(5)).await.unwrap().unwrap();
    assert_eq!(m.text(), Some("hello"));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let s = seen.lock().unwrap();
    assert!(s.acked.is_empty(), "peek acked {:?}", s.acked);
    assert_eq!(s.no_ack, Some(false), "consumer must use manual-ack mode");
}

#[tokio::test]
async fn queue_status_reports_depth_without_creating() {
    let (port, _seen) = broker().await;
    let c = AmqpClient::connect(&cfg(port)).await.unwrap();
    let s = c.queue_status("busy").await.unwrap();
    assert_eq!(
        s,
        QueueStatus {
            messages: 3,
            consumers: 1
        }
    );
}

#[tokio::test]
async fn peek_get_reads_then_requeues_every_message() {
    let (port, seen) = broker().await;
    let c = AmqpClient::connect(&cfg(port)).await.unwrap();
    let msgs = c.peek_get("q1", 10).await.unwrap();
    let bodies: Vec<_> = msgs.iter().filter_map(Received::text).collect();
    assert_eq!(bodies, ["m-1", "m-2"]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let s = seen.lock().unwrap();
    assert!(s.acked.is_empty(), "peek acked {:?}", s.acked);
    assert_eq!(s.nacked, vec![(1, true), (2, true)]);
}

#[tokio::test]
async fn peek_get_is_bounded_by_max() {
    let (port, seen) = broker().await;
    let c = AmqpClient::connect(&cfg(port)).await.unwrap();
    let msgs = c.peek_get("q1", 1).await.unwrap();
    assert_eq!(msgs.len(), 1);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(seen.lock().unwrap().nacked, vec![(1, true)]);
}

/// The fake broker reads the no-ack bit correctly (so the peek test is meaningful).
#[tokio::test]
async fn auto_ack_consume_sets_the_no_ack_bit() {
    let (port, seen) = broker().await;
    let c = AmqpClient::connect(&cfg(port)).await.unwrap();
    let sub = c
        .consume(&AmqpConsume {
            queue: "q1".into(),
            no_ack: true,
            ..Default::default()
        })
        .await
        .unwrap();
    sub.recv(Duration::from_secs(5)).await.unwrap().unwrap();
    assert_eq!(seen.lock().unwrap().no_ack, Some(true));
}

#[tokio::test]
async fn a_missing_queue_leaves_the_shared_channel_usable() {
    let (port, _seen) = broker().await;
    let c = AmqpClient::connect(&cfg(port)).await.unwrap();
    assert!(c.queue_status("missing").await.is_err());
    c.queue_status("busy").await.unwrap();
    assert!(c.peek_get("missing", 1).await.is_ok());
    c.publish(&AmqpPublish::default(), b"x").await.unwrap();
}

#[tokio::test]
async fn a_cancelled_peek_closes_its_channel_so_messages_return() {
    let (port, seen) = broker().await;
    let c = AmqpClient::connect(&cfg(port)).await.unwrap();
    let r = tokio::time::timeout(Duration::from_millis(500), c.peek_get("stall", 10)).await;
    assert!(r.is_err(), "cancelled");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let s = seen.lock().unwrap();
    assert!(s.closed.contains(&s.get_chans[0]), "{s:?}");
}

#[tokio::test]
async fn a_peek_that_fails_part_way_is_an_error() {
    let (port, _seen) = broker().await;
    let c = AmqpClient::connect(&cfg(port)).await.unwrap();
    let e = c.peek_get("flaky", 10).await.unwrap_err().to_string();
    assert!(e.contains("after 1 message"), "{e}");
    c.queue_status("busy").await.unwrap();
}
