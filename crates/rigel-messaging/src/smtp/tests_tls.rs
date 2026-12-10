//! Implicit TLS and STARTTLS against a small TLS-capable SMTP fake (throw-away PKI).

use rigel_testkit::tls::Pki;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

enum End {
    Upgrade,
    Done(String),
}

async fn read_line<S: AsyncRead + Unpin>(s: &mut S) -> Option<String> {
    let mut line = Vec::new();
    loop {
        let mut b = [0u8; 1];
        if s.read(&mut b).await.ok()? == 0 {
            return None;
        }
        line.push(b[0]);
        if b[0] == b'\n' {
            return Some(String::from_utf8_lossy(&line).trim_end().to_owned());
        }
    }
}

async fn dialog<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, offer_starttls: bool) -> End {
    let mut data = String::new();
    while let Some(line) = read_line(s).await {
        let up = line.to_ascii_uppercase();
        let reply: &str = if up.starts_with("EHLO") {
            if offer_starttls {
                "250-localhost\r\n250-STARTTLS\r\n250 AUTH PLAIN\r\n"
            } else {
                "250-localhost\r\n250 AUTH PLAIN\r\n"
            }
        } else if up == "STARTTLS" {
            s.write_all(b"220 go ahead\r\n").await.unwrap();
            return End::Upgrade;
        } else if up.starts_with("AUTH") {
            "235 ok\r\n"
        } else if up.starts_with("DATA") {
            s.write_all(b"354 go\r\n").await.unwrap();
            while let Some(l) = read_line(s).await {
                if l == "." {
                    break;
                }
                data.push_str(&l);
                data.push('\n');
            }
            "250 2.0.0 queued as TLS1\r\n"
        } else if up.starts_with("QUIT") {
            s.write_all(b"221 bye\r\n").await.unwrap();
            return End::Done(data);
        } else {
            "250 ok\r\n"
        };
        s.write_all(reply.as_bytes()).await.unwrap();
    }
    End::Done(data)
}

async fn server(pki: &Pki, implicit: bool) -> (u16, tokio::task::JoinHandle<(bool, String)>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let acceptor = pki.acceptor();
    let h = tokio::spawn(async move {
        let (mut tcp, _) = l.accept().await.unwrap();
        if implicit {
            let mut tls = acceptor.accept(tcp).await.unwrap();
            tls.write_all(b"220 hi\r\n").await.unwrap();
            let End::Done(d) = dialog(&mut tls, false).await else {
                panic!("no STARTTLS on implicit TLS")
            };
            return (true, d);
        }
        tcp.write_all(b"220 hi\r\n").await.unwrap();
        match dialog(&mut tcp, true).await {
            End::Upgrade => {
                let mut tls = acceptor.accept(tcp).await.unwrap();
                let End::Done(d) = dialog(&mut tls, false).await else {
                    panic!("second upgrade")
                };
                (true, d)
            }
            End::Done(d) => (false, d),
        }
    });
    (port, h)
}

fn email() -> Email {
    Email {
        from: "a@example.test".into(),
        to: vec!["b@example.test".into()],
        subject: "Over TLS".into(),
        text: Some("secret body\r\n.dot".into()),
        ..Default::default()
    }
}

fn config(pki: &Pki, port: u16, security: Security) -> SmtpConfig {
    let mut c = SmtpConfig::new("localhost", port);
    c.security = security;
    c.tls.ca_pem = Some(std::fs::read(pki.file("ca.pem")).unwrap());
    c.username = Some("mailer".into());
    c.password = Some("pw".into());
    c
}

#[tokio::test]
async fn starttls_upgrades_then_logs_in_and_sends() {
    let pki = Pki::new();
    let (port, srv) = server(&pki, false).await;
    let r = send(&config(&pki, port, Security::StartTls), &email())
        .await
        .unwrap();
    assert!(r.reply.contains("queued as TLS1"), "{}", r.reply);
    let (upgraded, data) = srv.await.unwrap();
    assert!(upgraded, "the message must travel after STARTTLS");
    assert!(data.contains("Subject: Over TLS"), "{data}");
    assert!(
        data.contains("\n..dot\n"),
        "dot-stuffed on the wire: {data}"
    );
}

#[tokio::test]
async fn implicit_tls_sends() {
    let pki = Pki::new();
    let (port, srv) = server(&pki, true).await;
    send(&config(&pki, port, Security::Tls), &email())
        .await
        .unwrap();
    let (_, data) = srv.await.unwrap();
    assert!(data.contains("secret body"), "{data}");
}

#[tokio::test]
async fn an_untrusted_certificate_is_refused_unless_insecure() {
    let pki = Pki::new();
    let (port, _srv) = server(&pki, true).await;
    let mut cfg = config(&pki, port, Security::Tls);
    cfg.tls.ca_pem = None;
    let err = send(&cfg, &email()).await.unwrap_err().to_string();
    assert!(err.contains("tls handshake"), "{err}");
    assert!(!err.contains("pw"), "{err}");
}
