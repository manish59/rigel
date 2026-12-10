//! Hardening tests: EHLO injection, limits, hostile servers, bare-LF smuggling, aliases.

use rigel_testkit::tls::Pki;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use super::*;

fn email() -> Email {
    Email {
        from: "a@example.test".into(),
        to: vec!["b@example.test".into()],
        subject: "s".into(),
        text: Some("body".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn an_ehlo_name_with_a_line_break_is_refused_before_connecting() {
    let mut cfg = SmtpConfig::new("127.0.0.1", 1);
    cfg.helo = "a\r\nRCPT TO:<x@y>".into();
    let err = send(&cfg, &email()).await.unwrap_err().to_string();
    assert!(err.contains("EHLO name"), "{err}");
    for bad in ["", "a b", "a;b", "a\nb", "é.test"] {
        cfg.helo = bad.into();
        assert!(send(&cfg, &email()).await.is_err(), "{bad:?}");
    }
}

#[test]
fn header_length_and_recipient_count_are_capped() {
    let mut e = email();
    e.headers = vec![("X-Long".into(), "v".repeat(990))];
    let err = e.build().unwrap_err().to_string();
    assert!(err.contains("longer than"), "{err}");
    e.headers = vec![("X-Ok".into(), "v".repeat(800))];
    assert!(e.build().is_ok());

    let mut e = email();
    e.to = (0..60).map(|i| format!("t{i}@example.test")).collect();
    e.bcc = (0..41).map(|i| format!("b{i}@example.test")).collect();
    let err = e.build().unwrap_err().to_string();
    assert!(
        err.contains("101 recipients") && err.contains("limit is 100"),
        "{err}"
    );
    e.bcc.pop();
    assert!(e.build().is_ok());
}

#[test]
fn bare_line_feeds_cannot_smuggle_the_end_of_data() {
    let mut e = email();
    e.text = Some("x\n.\nQUIT\r.\rMAIL FROM:<evil@x.test>".into());
    let built = e.build().unwrap();
    let data = &built.data;
    for (i, b) in data.iter().enumerate() {
        if *b == b'\n' {
            assert!(i > 0 && data[i - 1] == b'\r', "bare LF at {i}");
        }
        if *b == b'\r' {
            assert_eq!(data.get(i + 1), Some(&b'\n'), "bare CR at {i}");
        }
    }
    let wire = String::from_utf8(dot_stuff(data)).unwrap();
    assert!(!wire.contains("\r\n.\r\nQUIT"), "{wire}");
    assert!(wire.contains("\r\n..\r\nQUIT"), "{wire}");
    // Raw data with bare LFs is stuffed as well.
    assert_eq!(dot_stuff(b"a\n.\nb"), b"a\n..\nb\r\n.\r\n");
}

/// A server that answers EHLO, then runs `after`.
async fn rogue(
    caps: &'static str,
    starttls_reply: &'static [u8],
) -> (u16, tokio::task::JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let h = tokio::spawn(async move {
        let (sock, _) = l.accept().await.unwrap();
        let (rd, mut wr) = sock.into_split();
        let mut rd = BufReader::new(rd);
        wr.write_all(b"220 hi\r\n").await.unwrap();
        loop {
            let mut line = String::new();
            if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
                break;
            }
            let reply: &[u8] = if line.starts_with("EHLO") {
                caps.as_bytes()
            } else if line.starts_with("STARTTLS") {
                starttls_reply
            } else {
                b"250 ok\r\n"
            };
            if wr.write_all(reply).await.is_err() {
                break;
            }
        }
    });
    (port, h)
}

#[tokio::test]
async fn data_buffered_before_the_tls_handshake_is_refused() {
    // The 250 line arrives in the same packet as 220: a STARTTLS command-injection attempt.
    let (port, _h) = rogue(
        "250-hi\r\n250 STARTTLS\r\n",
        b"220 go ahead\r\n250 AUTH PLAIN injected\r\n",
    )
    .await;
    let mut cfg = SmtpConfig::new("127.0.0.1", port);
    cfg.security = Security::StartTls;
    let err = send(&cfg, &email()).await.unwrap_err().to_string();
    assert!(err.contains("before the TLS handshake"), "{err}");
}

#[tokio::test]
async fn an_over_long_reply_line_is_refused() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let mut long = b"220 ".to_vec();
        long.extend(vec![b'a'; 6000]);
        long.extend_from_slice(b"\r\n");
        let _ = s.write_all(&long).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    });
    let cfg = SmtpConfig::new("127.0.0.1", port);
    let err = send(&cfg, &email()).await.unwrap_err().to_string();
    assert!(err.contains("over-long reply line"), "{err}");
}

#[tokio::test]
async fn a_certificate_for_another_host_name_is_refused() {
    let pki = Pki::new();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let acceptor = pki.acceptor();
    tokio::spawn(async move {
        let (tcp, _) = l.accept().await.unwrap();
        let _ = acceptor.accept(tcp).await;
    });
    let mut cfg = SmtpConfig::new("mail.other.example", port);
    cfg.connect_host = Some("127.0.0.1".into());
    cfg.security = Security::Tls;
    cfg.tls.ca_pem = Some(std::fs::read(pki.file("ca.pem")).unwrap());
    let err = send(&cfg, &email()).await.unwrap_err().to_string();
    assert!(err.contains("tls handshake"), "{err}");
}

#[tokio::test]
async fn an_alias_connects_to_the_ip_but_verifies_the_original_name() {
    let pki = Pki::new();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let acceptor = pki.acceptor();
    let srv = tokio::spawn(async move {
        let (tcp, _) = l.accept().await.unwrap();
        let mut tls = acceptor.accept(tcp).await.unwrap();
        tls.write_all(b"220 hi\r\n").await.unwrap();
        let (rd, mut wr) = tokio::io::split(tls);
        let mut rd = BufReader::new(rd);
        let mut data = false;
        loop {
            let mut line = String::new();
            if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
                break;
            }
            let reply: &[u8] = if data {
                if line == ".\r\n" {
                    data = false;
                    b"250 queued\r\n"
                } else {
                    continue;
                }
            } else if line.starts_with("DATA") {
                data = true;
                b"354 go\r\n"
            } else if line.starts_with("QUIT") {
                let _ = wr.write_all(b"221 bye\r\n").await;
                break;
            } else {
                b"250 ok\r\n"
            };
            wr.write_all(reply).await.unwrap();
        }
    });
    // `localhost` is the name in the certificate; the connection goes to the alias IP.
    let mut cfg = SmtpConfig::new("localhost", port);
    cfg.connect_host = Some("127.0.0.1".into());
    cfg.security = Security::Tls;
    cfg.tls.ca_pem = Some(std::fs::read(pki.file("ca.pem")).unwrap());
    let r = send(&cfg, &email()).await.unwrap();
    assert!(r.reply.contains("queued"));
    srv.await.unwrap();
}
