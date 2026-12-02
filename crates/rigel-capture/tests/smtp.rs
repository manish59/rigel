//! SMTP protocol transcript tests against a local listener.

use std::net::SocketAddr;
use std::time::Duration;

use regex::Regex;
use rigel_capture::{
    CaptureStore, Faults, Filter, Payload, ServerHandle, SmtpConfig, StoreConfig, serve_smtp,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

struct Client {
    rd: BufReader<OwnedReadHalf>,
    wr: OwnedWriteHalf,
}

impl Client {
    async fn connect(addr: SocketAddr) -> (Self, String) {
        let s = TcpStream::connect(addr).await.unwrap();
        let (rd, wr) = s.into_split();
        let mut c = Self {
            rd: BufReader::new(rd),
            wr,
        };
        let greet = c.reply().await;
        (c, greet)
    }

    /// Read one (possibly multi-line) reply.
    async fn reply(&mut self) -> String {
        let mut all = String::new();
        loop {
            let mut l = String::new();
            self.rd.read_line(&mut l).await.unwrap();
            let done = l.len() < 4 || l.as_bytes()[3] == b' ';
            all.push_str(&l);
            if done {
                return all;
            }
        }
    }

    async fn cmd(&mut self, c: &str) -> String {
        self.wr
            .write_all(format!("{c}\r\n").as_bytes())
            .await
            .unwrap();
        self.reply().await
    }

    async fn raw(&mut self, b: &[u8]) {
        self.wr.write_all(b).await.unwrap();
    }
}

async fn start(cfg: SmtpConfig) -> (std::sync::Arc<CaptureStore>, ServerHandle, SocketAddr) {
    let store = CaptureStore::new(StoreConfig::default());
    let h = serve_smtp("127.0.0.1:0".parse().unwrap(), store.clone(), cfg)
        .await
        .unwrap();
    let addr = h.local_addr;
    (store, h, addr)
}

#[tokio::test]
async fn full_transcript_with_dot_unstuffing_and_multiple_recipients() {
    let (store, _h, addr) = start(SmtpConfig::default()).await;
    let (mut c, greet) = Client::connect(addr).await;
    assert!(greet.starts_with("220 "));
    let ehlo = c.cmd("EHLO client.test").await;
    assert!(ehlo.starts_with("250-") && ehlo.contains("AUTH PLAIN LOGIN") && ehlo.contains("SIZE"));
    assert!(c.cmd("NOOP").await.starts_with("250"));
    assert!(
        c.cmd("MAIL FROM:<app@example.test>")
            .await
            .starts_with("250")
    );
    assert!(
        c.cmd("RCPT TO:<run-r1+a@example.test>")
            .await
            .starts_with("250")
    );
    assert!(c.cmd("RCPT TO:<b@example.test>").await.starts_with("250"));
    assert!(c.cmd("DATA").await.starts_with("354"));
    c.raw(
        b"From: App <app@example.test>\r\nTo: a@example.test\r\nSubject: Dots\r\n\r\n\
          line one\r\n..leading dot\r\n...two dots\r\n.\r\n",
    )
    .await;
    assert!(c.reply().await.starts_with("250"));
    assert!(c.cmd("QUIT").await.starts_with("221"));

    let all = store.list(&Filter::default());
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].run_id.as_deref(), Some("r1"));
    let Payload::Mail(m) = &all[0].payload else {
        panic!()
    };
    assert_eq!(m.envelope_from, "app@example.test");
    assert_eq!(
        m.envelope_to,
        vec!["run-r1+a@example.test", "b@example.test"]
    );
    assert_eq!(m.subject, "Dots");
    let text = m.text.as_deref().unwrap();
    assert!(text.contains("\n.leading dot"), "{text:?}");
    assert!(text.contains("\n..two dots"), "{text:?}");
}

#[tokio::test]
async fn sequencing_rset_auth_and_unsupported() {
    let (store, _h, addr) = start(SmtpConfig::default()).await;
    let (mut c, _) = Client::connect(addr).await;
    assert!(c.cmd("HELO x").await.starts_with("250"));
    assert!(c.cmd("RCPT TO:<a@b.test>").await.starts_with("503"));
    assert!(c.cmd("DATA").await.starts_with("503"));
    assert!(c.cmd("AUTH PLAIN AGFAYg==").await.starts_with("235"));
    assert!(c.cmd("AUTH LOGIN").await.starts_with("334"));
    assert!(c.cmd("dXNlcg==").await.starts_with("334"));
    assert!(c.cmd("cGFzcw==").await.starts_with("235"));
    assert!(c.cmd("STARTTLS").await.starts_with("502"));
    assert!(c.cmd("BOGUS").await.starts_with("500"));
    assert!(c.cmd("MAIL FROM:<a@b.test>").await.starts_with("250"));
    assert!(c.cmd("RSET").await.starts_with("250"));
    assert!(c.cmd("RCPT TO:<a@b.test>").await.starts_with("503"));
    assert!(store.is_empty());
}

#[tokio::test]
async fn size_limit_declared_and_actual() {
    let (store, _h, addr) = start(SmtpConfig {
        max_message_bytes: 200,
        ..SmtpConfig::default()
    })
    .await;
    let (mut c, _) = Client::connect(addr).await;
    c.cmd("EHLO x").await;
    assert!(
        c.cmd("MAIL FROM:<a@b.test> SIZE=5000")
            .await
            .starts_with("552")
    );
    assert!(c.cmd("MAIL FROM:<a@b.test>").await.starts_with("250"));
    c.cmd("RCPT TO:<c@d.test>").await;
    c.cmd("DATA").await;
    let mut body = b"Subject: big\r\n\r\n".to_vec();
    for _ in 0..50 {
        body.extend_from_slice(b"0123456789abcdef0123456789\r\n");
    }
    body.extend_from_slice(b".\r\n");
    c.raw(&body).await;
    assert!(c.reply().await.starts_with("552"));
    // The session is still usable afterwards.
    assert!(c.cmd("NOOP").await.starts_with("250"));
    assert!(store.is_empty());
}

#[tokio::test]
async fn fault_reject_rcpt_delay_and_tempfail() {
    let (store, _h, addr) = start(SmtpConfig {
        faults: Faults {
            reject_rcpt: Some(Regex::new("^bad@").unwrap()),
            tempfail_first: 1,
            delay: Duration::from_millis(150),
            ..Faults::default()
        },
        ..SmtpConfig::default()
    })
    .await;
    let (mut c, _) = Client::connect(addr).await;
    c.cmd("EHLO x").await;
    c.cmd("MAIL FROM:<a@b.test>").await;
    assert!(c.cmd("RCPT TO:<bad@x.test>").await.starts_with("550"));
    assert!(c.cmd("RCPT TO:<good@x.test>").await.starts_with("250"));
    c.cmd("DATA").await;
    let t = std::time::Instant::now();
    c.raw(b"Subject: one\r\n\r\nhi\r\n.\r\n").await;
    // First message: delayed, then a temporary failure; nothing stored.
    assert!(c.reply().await.starts_with("451"));
    assert!(t.elapsed() >= Duration::from_millis(140));
    assert!(store.is_empty());
    // The retry succeeds.
    c.cmd("MAIL FROM:<a@b.test>").await;
    c.cmd("RCPT TO:<good@x.test>").await;
    c.cmd("DATA").await;
    c.raw(b"Subject: two\r\n\r\nhi\r\n.\r\n").await;
    assert!(c.reply().await.starts_with("250"));
    assert_eq!(store.len(), 1);
}

#[tokio::test]
async fn two_messages_in_one_session_and_wait_for() {
    let (store, _h, addr) = start(SmtpConfig::default()).await;
    let s2 = store.clone();
    let waiter = tokio::spawn(async move {
        let f = Filter {
            subject: Some(Regex::new("second").unwrap()),
            ..Filter::default()
        };
        s2.wait_for(&f, Duration::from_secs(5)).await
    });
    let (mut c, _) = Client::connect(addr).await;
    c.cmd("EHLO x").await;
    for subj in ["first", "second"] {
        c.cmd("MAIL FROM:<a@b.test>").await;
        c.cmd("RCPT TO:<c@d.test>").await;
        c.cmd("DATA").await;
        c.raw(format!("Subject: {subj}\r\n\r\nbody\r\n.\r\n").as_bytes())
            .await;
        assert!(c.reply().await.starts_with("250"));
    }
    let hit = waiter.await.unwrap().expect("wait_for woke up");
    assert!(matches!(&hit.payload, Payload::Mail(m) if m.subject == "second"));
    assert_eq!(store.len(), 2);
}
