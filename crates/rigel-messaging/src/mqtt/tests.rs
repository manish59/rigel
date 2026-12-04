use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc};

use super::*;

#[derive(Debug, Clone, Default)]
struct Seen {
    client_id: String,
    clean: bool,
    keep_alive: u16,
    will_topic: Option<String>,
    will_payload: Vec<u8>,
    user: Option<String>,
    pass: Option<String>,
}

fn take_str(b: &[u8], i: &mut usize) -> String {
    let n = usize::from(u16::from_be_bytes([b[*i], b[*i + 1]]));
    let s = String::from_utf8_lossy(&b[*i + 2..*i + 2 + n]).into_owned();
    *i += 2 + n;
    s
}

fn parse_connect(b: &[u8]) -> Seen {
    let mut i = 0;
    let _proto = take_str(b, &mut i);
    let _level = b[i];
    let flags = b[i + 1];
    let keep_alive = u16::from_be_bytes([b[i + 2], b[i + 3]]);
    i += 4;
    let client_id = take_str(b, &mut i);
    let mut seen = Seen {
        client_id,
        clean: flags & 0x02 != 0,
        keep_alive,
        ..Default::default()
    };
    if flags & 0x04 != 0 {
        seen.will_topic = Some(take_str(b, &mut i));
        let n = usize::from(u16::from_be_bytes([b[i], b[i + 1]]));
        seen.will_payload = b[i + 2..i + 2 + n].to_vec();
        i += 2 + n;
    }
    if flags & 0x80 != 0 {
        seen.user = Some(take_str(b, &mut i));
    }
    if flags & 0x40 != 0 {
        seen.pass = Some(take_str(b, &mut i));
    }
    seen
}

fn frame(first: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![first];
    let mut n = body.len();
    loop {
        let mut d = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            d |= 0x80;
        }
        out.push(d);
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(body);
    out
}

async fn read_packet(r: &mut tokio::net::tcp::OwnedReadHalf) -> Option<(u8, Vec<u8>)> {
    let first = r.read_u8().await.ok()?;
    let (mut len, mut mult) = (0usize, 1usize);
    loop {
        let d = r.read_u8().await.ok()?;
        len += usize::from(d & 0x7f) * mult;
        mult *= 128;
        if d & 0x80 == 0 {
            break;
        }
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).await.ok()?;
    Some((first, body))
}

type Bus = broadcast::Sender<(String, Vec<u8>)>;

async fn serve(sock: TcpStream, bus: Bus, seen: Arc<Mutex<Vec<Seen>>>) {
    let (mut r, mut w) = sock.into_split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    tokio::spawn(async move {
        while let Some(p) = out_rx.recv().await {
            if w.write_all(&p).await.is_err() {
                break;
            }
        }
    });
    let filters = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let (mut rx, tx, filters) = (bus.subscribe(), out_tx.clone(), filters.clone());
        tokio::spawn(async move {
            while let Ok((topic, payload)) = rx.recv().await {
                let hit = filters
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|f| rumqttc::matches(&topic, f));
                if hit {
                    let mut body = (topic.len() as u16).to_be_bytes().to_vec();
                    body.extend_from_slice(topic.as_bytes());
                    body.extend_from_slice(&payload);
                    let _ = tx.send(frame(0x30, &body));
                }
            }
        });
    }
    while let Some((first, body)) = read_packet(&mut r).await {
        match first >> 4 {
            1 => {
                seen.lock().unwrap().push(parse_connect(&body));
                let _ = out_tx.send(frame(0x20, &[0, 0]));
            }
            8 => {
                let pid = [body[0], body[1]];
                let mut i = 2;
                let mut codes = vec![];
                while i < body.len() {
                    let f = take_str(&body, &mut i);
                    codes.push(body[i].min(1));
                    i += 1;
                    filters.lock().unwrap().push(f);
                }
                let mut b = pid.to_vec();
                b.extend(codes);
                let _ = out_tx.send(frame(0x90, &b));
            }
            10 => {
                let _ = out_tx.send(frame(0xB0, &body[..2]));
            }
            3 => {
                let qos = (first >> 1) & 3;
                let mut i = 0;
                let topic = take_str(&body, &mut i);
                if qos > 0 {
                    let _ = out_tx.send(frame(0x40, &body[i..i + 2]));
                    i += 2;
                }
                let _ = bus.send((topic, body[i..].to_vec()));
            }
            12 => {
                let _ = out_tx.send(frame(0xD0, &[]));
            }
            14 => break,
            _ => {}
        }
    }
}

async fn broker() -> (u16, Arc<Mutex<Vec<Seen>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(vec![]));
    let (bus, _) = broadcast::channel(64);
    let s2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = l.accept().await else {
                break;
            };
            tokio::spawn(serve(sock, bus.clone(), s2.clone()));
        }
    });
    (port, seen)
}

fn cfg(port: u16) -> MqttConfig {
    MqttConfig {
        host: "127.0.0.1".into(),
        port,
        connect_timeout: Duration::from_secs(5),
        ..Default::default()
    }
}

#[tokio::test]
async fn connect_sends_settings() {
    let (port, seen) = broker().await;
    let mut c = cfg(port);
    c.client_id = Some("rigel-test".into());
    c.clean_session = false;
    c.keep_alive_secs = 45;
    c.username = Some("bob".into());
    c.password = Some("hunter2".into());
    c.will = Some(MqttWill {
        topic: "lwt".into(),
        payload: b"gone".to_vec(),
        qos: 1,
        retain: true,
    });
    let client = MqttClient::connect(&c).await.unwrap();
    {
        let s = seen.lock().unwrap();
        let s = &s[0];
        assert_eq!(s.client_id, "rigel-test");
        assert!(!s.clean);
        assert_eq!(s.keep_alive, 45);
        assert_eq!(s.user.as_deref(), Some("bob"));
        assert_eq!(s.pass.as_deref(), Some("hunter2"));
        assert_eq!(s.will_topic.as_deref(), Some("lwt"));
        assert_eq!(s.will_payload, b"gone");
    }
    client.disconnect().await;
}

#[tokio::test]
async fn publish_subscribe_with_wildcards() {
    let (port, _) = broker().await;
    let sub = MqttClient::connect(&cfg(port)).await.unwrap();
    sub.subscribe("sensors/+/temp", 1).await.unwrap();
    let publ = MqttClient::connect(&cfg(port)).await.unwrap();
    publ.publish("sensors/a/temp", b"21.5".to_vec(), 1, false)
        .await
        .unwrap();
    publ.publish("sensors/a/humidity", b"nope".to_vec(), 0, false)
        .await
        .unwrap();
    publ.publish("sensors/b/temp", vec![0xff, 0x01], 0, false)
        .await
        .unwrap();
    let m1 = sub.recv(Duration::from_secs(5)).await.unwrap().unwrap();
    assert_eq!(m1.destination, "sensors/a/temp");
    assert_eq!(m1.text(), Some("21.5"));
    let m2 = sub.recv(Duration::from_secs(5)).await.unwrap().unwrap();
    assert_eq!(m2.destination, "sensors/b/temp");
    assert_eq!(m2.payload, vec![0xff, 0x01]);
    assert!(
        sub.recv(Duration::from_millis(100))
            .await
            .unwrap()
            .is_none()
    );
    sub.unsubscribe("sensors/+/temp").await.unwrap();
    sub.disconnect().await;
    publ.disconnect().await;
}

#[tokio::test]
async fn refused_connection_is_error() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let (mut r, mut w) = s.into_split();
        let _ = read_packet(&mut r).await;
        // CONNACK, return code 5: not authorized
        w.write_all(&frame(0x20, &[0, 5])).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    });
    let e = MqttClient::connect(&cfg(port)).await.unwrap_err();
    assert!(e.to_string().contains("refused"), "{e}");
}

#[tokio::test]
async fn dropping_the_client_closes_the_connection() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let (gone_tx, gone_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let (mut r, mut w) = s.into_split();
        let _ = read_packet(&mut r).await;
        w.write_all(&frame(0x20, &[0, 0])).await.unwrap();
        // Read until the client goes away (EOF or reset).
        let mut buf = [0u8; 64];
        while matches!(r.read(&mut buf).await, Ok(n) if n > 0) {}
        let _ = gone_tx.send(());
    });
    let c = MqttClient::connect(&cfg(port)).await.unwrap();
    drop(c);
    tokio::time::timeout(Duration::from_secs(1), gone_rx)
        .await
        .expect("connection still open 1 s after the client was dropped")
        .unwrap();
}

#[test]
fn validates_inputs() {
    assert!(qos(3).is_err());
    assert!(
        build_options(
            &MqttConfig {
                host: " ".into(),
                ..Default::default()
            },
            None
        )
        .is_err()
    );
    let o = build_options(&cfg(1), None).unwrap();
    assert!(o.client_id().starts_with("rigel-"));
    assert!(topic_matches("a/b/c", "a/#"));
    assert!(!topic_matches("a/b/c", "a/+"));
}

#[test]
fn debug_redacts_password() {
    let mut c = cfg(1);
    c.password = Some("hunter2".into());
    c.username = Some("bob".into());
    let d = format!("{c:?}");
    assert!(!d.contains("hunter2"));
    assert!(d.contains("<redacted>"));
}
