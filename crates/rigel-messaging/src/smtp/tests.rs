use std::sync::Arc;
use std::time::Duration;

use rigel_capture::{CaptureStore, Filter, Payload, SmtpConfig as CaptureSmtp, StoreConfig};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use super::*;

fn email() -> Email {
    Email {
        from: "Rigel Tests <tests@example.test>".into(),
        to: vec![
            "support@example.test".into(),
            "Ann <ann@example.test>".into(),
        ],
        cc: vec!["cc@example.test".into()],
        bcc: vec!["bcc@example.test".into()],
        subject: "Reply by email".into(),
        text: Some("hello\r\n.hidden line\r\nbye".into()),
        ..Default::default()
    }
}

async fn capture() -> (Arc<CaptureStore>, rigel_capture::ServerHandle, SmtpConfig) {
    let store = CaptureStore::new(StoreConfig::default());
    let h = rigel_capture::serve_smtp(
        "127.0.0.1:0".parse().unwrap(),
        store.clone(),
        CaptureSmtp::default(),
    )
    .await
    .unwrap();
    let cfg = SmtpConfig::new("127.0.0.1", h.local_addr.port());
    (store, h, cfg)
}

fn last_mail(store: &CaptureStore) -> rigel_capture::Mail {
    let items = store.list(&Filter::default());
    match &items.last().expect("a captured mail").payload {
        Payload::Mail(m) => (**m).clone(),
        _ => panic!("not mail"),
    }
}

#[tokio::test]
async fn message_arrives_with_subject_body_headers_and_attachment() {
    let (store, _h, cfg) = capture().await;
    let mut e = email();
    e.html = Some("<p>Hi <b>there</b></p>".into());
    e.headers = vec![
        ("Reply-To".into(), "noreply@example.test".into()),
        ("X-Run".into(), "r-1".into()),
    ];
    e.attachments = vec![Attachment {
        filename: "report.csv".into(),
        content_type: "text/csv".into(),
        data: b"a,b\n1,2\n".to_vec(),
    }];
    let r = send(&cfg, &e).await.unwrap();
    assert_eq!(r.accepted.len(), 4, "to, to, cc, bcc: {r:?}");
    assert!(r.rejected.is_empty());
    assert!(r.reply.starts_with("250"), "{}", r.reply);
    assert!(r.message_id.ends_with("@example.test"));

    let m = last_mail(&store);
    assert_eq!(m.subject, "Reply by email");
    assert_eq!(m.envelope_from, "tests@example.test");
    assert!(m.envelope_to.contains(&"bcc@example.test".to_owned()));
    assert_eq!(m.to.len(), 2);
    assert_eq!(m.to[1].name.as_deref(), Some("Ann"));
    assert!(m.text.as_deref().unwrap().contains("hello"));
    assert!(m.html.as_deref().unwrap().contains("<b>there</b>"));
    let h = |n: &str| {
        m.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.clone())
    };
    assert_eq!(h("X-Run").as_deref(), Some("r-1"));
    assert_eq!(h("Reply-To").as_deref(), Some("noreply@example.test"));
    assert!(h("Message-ID").unwrap().contains(&r.message_id));
    assert!(h("Bcc").is_none(), "Bcc is envelope only");
    assert_eq!(m.attachments.len(), 1);
    assert_eq!(m.attachments[0].filename.as_deref(), Some("report.csv"));
    assert_eq!(m.attachments[0].data, b"a,b\n1,2\n");
}

#[tokio::test]
async fn a_line_starting_with_a_dot_survives_dot_stuffing() {
    let (store, _h, cfg) = capture().await;
    send(&cfg, &email()).await.unwrap();
    let text = last_mail(&store).text.unwrap();
    assert!(text.contains("\n.hidden line"), "{text:?}");
    // A body line that is only a dot must not end the message early.
    let mut e = email();
    e.text = Some(".\r\nafter the dot".into());
    send(&cfg, &e).await.unwrap();
    assert!(last_mail(&store).text.unwrap().contains("after the dot"));
}

#[test]
fn dot_stuffing_doubles_leading_dots_and_terminates() {
    assert_eq!(
        dot_stuff(b"a\r\n.b\r\n..c\r\n"),
        b"a\r\n..b\r\n...c\r\n.\r\n"
    );
    assert_eq!(dot_stuff(b".x"), b"..x\r\n.\r\n");
}

#[test]
fn line_breaks_in_any_field_are_refused() {
    const BAD: &str = "x\r\nBcc: victim@example.test";
    type Mutate = Box<dyn Fn(&mut Email)>;
    let cases: Vec<Mutate> = vec![
        Box::new(|e| e.subject = BAD.into()),
        Box::new(|e| e.from = format!("a@example.test{BAD}")),
        Box::new(|e| e.to = vec![format!("a@example.test\n{BAD}")]),
        Box::new(|e| e.cc = vec!["a@example.test\r".into()]),
        Box::new(|e| e.headers = vec![("X-A".into(), BAD.into())]),
        Box::new(|e| e.headers = vec![("X-A\r\nBcc".into(), "v".into())]),
        Box::new(|e| e.headers = vec![("X: y".into(), "v".into())]),
        Box::new(|e| {
            e.attachments = vec![Attachment {
                filename: "a\r\nb".into(),
                content_type: String::new(),
                data: vec![1],
            }]
        }),
        Box::new(|e| {
            e.attachments = vec![Attachment {
                filename: "a.txt".into(),
                content_type: "text/plain\r\nX: y".into(),
                data: vec![1],
            }]
        }),
    ];
    for (i, mutate) in cases.iter().enumerate() {
        let mut e = email();
        mutate(&mut e);
        assert!(e.build().is_err(), "case {i} was accepted");
    }
}

#[test]
fn reserved_headers_and_bad_addresses_are_refused() {
    for name in ["Subject", "bcc", "Content-Type", "MIME-Version", "From"] {
        let mut e = email();
        e.headers = vec![(name.into(), "x".into())];
        assert!(e.build().is_err(), "{name}");
    }
    for addr in [
        "",
        "no-at-sign",
        "a@",
        "@b",
        "a b@c.test",
        "a@b@c.test",
        "<a@b.test",
        "a,b@c.test",
    ] {
        let mut e = email();
        e.to = vec![addr.into()];
        assert!(e.build().is_err(), "{addr:?}");
    }
    let mut e = email();
    e.to.clear();
    e.cc.clear();
    e.bcc.clear();
    assert!(e.build().unwrap_err().to_string().contains("no recipient"));
}

#[test]
fn non_ascii_subject_and_names_are_encoded() {
    let mut e = email();
    e.subject = "Grüße aus Köln".into();
    e.from = "Jörg <j@example.test>".into();
    let b = String::from_utf8(e.build().unwrap().data).unwrap();
    assert!(b.contains("Subject: =?UTF-8?B?"), "{b}");
    assert!(b.contains("From: =?UTF-8?B?"), "{b}");
    assert!(b.is_ascii());
}

#[test]
fn attachments_over_the_cap_are_refused_with_a_clear_error() {
    let mut e = email();
    e.attachments = vec![Attachment {
        filename: "big.bin".into(),
        content_type: String::new(),
        data: vec![0; MAX_ATTACHMENT_BYTES + 1],
    }];
    let err = e.build().unwrap_err().to_string();
    assert!(
        err.contains("attachments are") && err.contains("limit is 10.0 MiB"),
        "{err}"
    );
    e.attachments[0].data.truncate(MAX_ATTACHMENT_BYTES);
    assert!(e.build().is_ok());
}

#[test]
fn dates_are_rfc2822() {
    assert_eq!(rfc2822_date(0), "Thu, 1 Jan 1970 00:00:00 +0000");
    assert_eq!(
        rfc2822_date(1_781_092_800),
        "Wed, 10 Jun 2026 12:00:00 +0000"
    );
    assert_eq!(rfc2822_date(951_782_400), "Tue, 29 Feb 2000 00:00:00 +0000");
}

#[test]
fn debug_hides_the_password() {
    let mut c = SmtpConfig::new("h", 25);
    c.password = Some("hunter2-secret".into());
    assert!(!format!("{c:?}").contains("hunter2"));
}

/// A scripted server: answers each command after EHLO with the next canned reply.
async fn scripted(
    replies: Vec<&'static str>,
    caps: &'static str,
) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let h = tokio::spawn(async move {
        let (sock, _) = l.accept().await.unwrap();
        let (rd, mut wr) = sock.into_split();
        let mut rd = BufReader::new(rd);
        wr.write_all(b"220 hi\r\n").await.unwrap();
        let mut seen = Vec::new();
        let mut script = replies.into_iter();
        loop {
            let mut line = String::new();
            if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
                break;
            }
            let line = line.trim_end().to_owned();
            seen.push(line.clone());
            let reply = if line.starts_with("EHLO") {
                caps
            } else if line.starts_with("QUIT") {
                "221 bye\r\n"
            } else {
                script.next().unwrap_or("500 no more replies\r\n")
            };
            if wr.write_all(reply.as_bytes()).await.is_err() {
                break;
            }
        }
        seen
    });
    (port, h)
}

#[tokio::test]
async fn failed_login_never_shows_the_password_or_the_exchange() {
    let (port, srv) = scripted(
        // The server echoes the password, as a careless one might.
        vec!["535 5.7.8 bad credentials for s3cr3t-pw\r\n"],
        "250-hi\r\n250 AUTH PLAIN LOGIN\r\n",
    )
    .await;
    let mut cfg = SmtpConfig::new("127.0.0.1", port);
    cfg.username = Some("mailer".into());
    cfg.password = Some("s3cr3t-pw".into());
    let err = send(&cfg, &email()).await.unwrap_err().to_string();
    assert!(err.contains("login failed (535)"), "{err}");
    assert!(!err.contains("s3cr3t-pw"), "{err}");
    let blob = B64.encode("\0mailer\0s3cr3t-pw");
    assert!(!err.contains(&blob), "{err}");
    let seen = srv.await.unwrap();
    assert!(seen.iter().any(|l| l == &format!("AUTH PLAIN {blob}")));
}

#[tokio::test]
async fn login_falls_back_to_auth_login_when_plain_is_not_offered() {
    let (port, srv) = scripted(
        vec![
            "334 VXNlcm5hbWU6\r\n",
            "334 UGFzc3dvcmQ6\r\n",
            "235 ok\r\n",
            "250 ok\r\n",
            "250 ok\r\n",
            "250 ok\r\n",
            "250 ok\r\n",
            "250 ok\r\n",
            "354 go\r\n",
            "250 2.0.0 Ok: queued as ABC123\r\n",
        ],
        "250-hi\r\n250 AUTH LOGIN\r\n",
    )
    .await;
    let mut cfg = SmtpConfig::new("127.0.0.1", port);
    cfg.username = Some("mailer".into());
    cfg.password = Some("pw".into());
    let r = send(&cfg, &email()).await.unwrap();
    assert!(r.reply.contains("queued as ABC123"), "{}", r.reply);
    let seen = srv.await.unwrap();
    assert!(seen.contains(&B64.encode("mailer")));
    assert!(seen.contains(&B64.encode("pw")));
}

#[tokio::test]
async fn server_replies_are_scrubbed_of_the_password() {
    let (port, _srv) = scripted(
        vec!["250 ok\r\n", "550 mailbox s3cr3t-pw unavailable\r\n"],
        "250 hi\r\n",
    )
    .await;
    let mut cfg = SmtpConfig::new("127.0.0.1", port);
    cfg.password = Some("s3cr3t-pw".into());
    let mut e = email();
    e.to = vec!["a@example.test".into()];
    e.cc.clear();
    e.bcc.clear();
    let err = send(&cfg, &e).await.unwrap_err().to_string();
    assert!(err.contains("every recipient was refused"), "{err}");
    assert!(!err.contains("s3cr3t-pw"), "{err}");
}

#[tokio::test]
async fn passwords_are_not_sent_in_clear_to_a_remote_host() {
    let mut cfg = SmtpConfig::new("mail.example.test", 25);
    cfg.username = Some("u".into());
    cfg.password = Some("p".into());
    let err = send(&cfg, &email()).await.unwrap_err().to_string();
    assert!(err.contains("without encryption"), "{err}");
}

#[tokio::test]
async fn starttls_is_required_not_skipped() {
    let (port, srv) = scripted(vec![], "250 hi\r\n").await;
    let mut cfg = SmtpConfig::new("127.0.0.1", port);
    cfg.security = Security::StartTls;
    let err = send(&cfg, &email()).await.unwrap_err().to_string();
    assert!(err.contains("does not offer STARTTLS"), "{err}");
    let seen = srv.await.unwrap();
    assert!(!seen.iter().any(|l| l.starts_with("MAIL")), "{seen:?}");
}

#[tokio::test]
async fn partial_rejection_is_reported_per_recipient() {
    let store = CaptureStore::new(StoreConfig::default());
    let mut cc = CaptureSmtp::default();
    cc.faults.reject_rcpt = Some(regex::Regex::new("bad@").unwrap());
    let h = rigel_capture::serve_smtp("127.0.0.1:0".parse().unwrap(), store.clone(), cc)
        .await
        .unwrap();
    let cfg = SmtpConfig::new("127.0.0.1", h.local_addr.port());
    let mut e = email();
    e.to = vec!["good@example.test".into(), "bad@example.test".into()];
    e.cc.clear();
    e.bcc.clear();
    let r = send(&cfg, &e).await.unwrap();
    assert_eq!(r.accepted, vec!["good@example.test"]);
    assert_eq!(r.rejected.len(), 1);
    assert!(r.rejected[0].1.starts_with("550"));
}

#[tokio::test]
async fn a_silent_server_times_out_with_a_clear_error() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let mut cfg = SmtpConfig::new("127.0.0.1", port);
    cfg.timeout = Duration::from_millis(150);
    let err = send(&cfg, &email()).await.unwrap_err().to_string();
    assert!(err.contains("timed out"), "{err}");
}

#[tokio::test]
async fn check_talks_to_the_server_and_sends_no_mail() {
    let (store, _h, cfg) = capture().await;
    let greeting = check(&cfg).await.unwrap();
    assert!(!greeting.is_empty());
    assert!(
        store.list(&Filter::default()).is_empty(),
        "a check sends nothing"
    );
}

#[tokio::test]
async fn check_reports_a_server_that_is_not_there() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut cfg = SmtpConfig::new("127.0.0.1", port);
    cfg.timeout = Duration::from_secs(2);
    let e = check(&cfg).await.unwrap_err().to_string();
    assert!(e.contains("smtp connect"), "{e}");
}

#[tokio::test]
async fn check_refuses_a_password_without_encryption_to_a_remote_host() {
    let mut cfg = SmtpConfig::new("mail.example.test", 25);
    cfg.username = Some("me".into());
    cfg.password = Some("pw".into());
    let e = check(&cfg).await.unwrap_err().to_string();
    assert!(e.contains("without encryption") && !e.contains("pw"), "{e}");
}
