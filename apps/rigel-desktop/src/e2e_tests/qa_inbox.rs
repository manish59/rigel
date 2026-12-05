//! QA suite L1 (docs/qa/cases/L.md): the capture Inbox driven by clicks — ports, Start,
//! mail / webhook / SMS arrive, channel chips, search, the detail with its links, Clear,
//! Stop; fault simulation (reject a recipient); and `pm.mail` / `pm.webhook` waiting in a
//! request's tests while the Inbox runs in the app (the beta.1 crash path). Loopback only.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::qa_ui::{click, closed_port, palette, type_into, visible};
use super::{Collection, open_app, open_view, send, test_counts, wait_until};
use crate::panels::inbox::InboxView;

/// Send one mail over SMTP; returns the reply code to RCPT TO.
pub fn smtp_send(port: u16, to: &str, data: &str) -> u16 {
    let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut w = s;
    let reply = |r: &mut BufReader<TcpStream>| -> u16 {
        // Multi-line replies: `250-...` continues, `250 ...` ends.
        loop {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            if line.len() < 4 || line.as_bytes()[3] != b'-' {
                return line.get(..3).and_then(|c| c.parse().ok()).unwrap_or(0);
            }
        }
    };
    assert_eq!(reply(&mut r), 220);
    write!(w, "EHLO qa.test\r\n").unwrap();
    assert_eq!(reply(&mut r), 250);
    write!(w, "MAIL FROM:<app@example.test>\r\n").unwrap();
    assert_eq!(reply(&mut r), 250);
    write!(w, "RCPT TO:<{to}>\r\n").unwrap();
    let rcpt = reply(&mut r);
    if rcpt != 250 {
        let _ = write!(w, "QUIT\r\n");
        return rcpt;
    }
    write!(w, "DATA\r\n").unwrap();
    assert_eq!(reply(&mut r), 354);
    write!(w, "{data}\r\n.\r\n").unwrap();
    assert_eq!(reply(&mut r), 250);
    let _ = write!(w, "QUIT\r\n");
    rcpt
}

/// POST `body` to the capture HTTP server; returns the status.
fn http_post(port: u16, path: &str, ctype: &str, body: &str) -> u16 {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(
        s,
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: {ctype}\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out.split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0)
}

const MAIL: &str = "From: App <app@example.test>\r\nTo: qa@example.test\r\n\
                    Subject: Welcome aboard\r\n\r\nYour code is 482913.\r\n\
                    Confirm: https://app.test/confirm?t=qa1";

fn inbox(cx: &mut TestAppContext) -> (Entity<InboxView>, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap().keep();
    let path = dir.join("capture.toml");
    open_view(cx, move |w, cx| {
        let mut v = InboxView::new(0, w, cx);
        v.set_settings_path(path);
        v
    })
}

fn start(view: &Entity<InboxView>, vcx: &mut VisualTestContext) -> (u16, u16) {
    let (smtp, http) = (closed_port(), closed_port());
    type_into(vcx, "inbox-port-SMTP", &smtp.to_string());
    type_into(vcx, "inbox-port-HTTP", &http.to_string());
    click(vcx, "inbox-start");
    wait_until(vcx, "the capture servers", |c| {
        view.read_with(c, |v, _| v.running())
    });
    let status = view.read_with(vcx, |v, _| v.status_text().map(str::to_owned));
    assert!(
        status
            .as_deref()
            .is_some_and(|s| s.starts_with("Listening")),
        "{status:?}"
    );
    (smtp, http)
}

fn rows(view: &Entity<InboxView>, c: &mut VisualTestContext) -> usize {
    view.read_with(c, |v, _| v.e2e_rows())
}

/// L1.1 Start; L1.2 mail, webhook and SMS arrive; L1.3 channel chips filter; L1.4 search;
/// L1.5 the detail lists the link (click copies, never opens); L1.6 Clear; L1.7 Stop.
#[gpui::test]
async fn qa_l1_inbox_receive_filter_clear_stop(cx: &mut TestAppContext) {
    let (view, vcx) = inbox(cx);
    let (smtp, http) = start(&view, vcx);

    assert_eq!(smtp_send(smtp, "qa@example.test", MAIL), 250);
    assert_eq!(
        http_post(http, "/hooks/stripe", "application/json", "{\"order\":7}"),
        200
    );
    assert!(
        (200..300).contains(&http_post(
            http,
            "/2010-04-01/Accounts/AC1/Messages.json",
            "application/x-www-form-urlencoded",
            "To=%2B15550001&From=%2B1&Body=Code%3A+998877",
        )),
        "the Twilio-style SMS endpoint answers"
    );
    wait_until(vcx, "three captured items", |c| rows(&view, c) == 3);

    // Chips: All, Mail, Webhooks, SMS.
    for (chip, n) in [(1, 1), (2, 1), (3, 1), (0, 3)] {
        click(vcx, &format!("inbox-chip-{chip}"));
        assert_eq!(rows(&view, vcx), n, "chip {chip}");
    }
    type_into(vcx, "inbox-search", "Welcome");
    assert_eq!(rows(&view, vcx), 1, "search finds the mail");
    click(vcx, "inbox-row-0");
    visible(vcx, "inbox-link-0");
    click(vcx, "inbox-link-0");
    assert_eq!(
        view.read_with(vcx, |v, _| v.status_text().map(str::to_owned))
            .as_deref(),
        Some("Link copied")
    );
    let clip = vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(clip.as_deref(), Some("https://app.test/confirm?t=qa1"));
    type_into(vcx, "inbox-search", "");

    click(vcx, "inbox-clear");
    assert_eq!(rows(&view, vcx), 0);

    click(vcx, "inbox-stop");
    assert!(!view.read_with(vcx, |v, _| v.running()));
    // Stop aborts the server task; the listener closes when the runtime drops it.
    wait_until(vcx, "Stop to close the SMTP port", |_| {
        TcpStream::connect(("127.0.0.1", smtp)).is_err()
    });
}

/// L1.8 Fault simulation: a recipient matching the reject pattern gets 550, others 250.
#[gpui::test]
async fn qa_l1_inbox_reject_recipient(cx: &mut TestAppContext) {
    let (view, vcx) = inbox(cx);
    click(vcx, "inbox-settings");
    type_into(vcx, "inbox-cfg-Reject recipients matching", "^bounce@");
    click(vcx, "inbox-cfg-save");
    let (smtp, _) = start(&view, vcx);
    assert_eq!(smtp_send(smtp, "bounce@example.test", MAIL), 550);
    assert_eq!(smtp_send(smtp, "qa@example.test", MAIL), 250);
}

/// L1.9 A port already in use: Start fails with a message, nothing runs.
#[gpui::test]
async fn qa_l1_inbox_port_in_use_fails_correctly(cx: &mut TestAppContext) {
    let (view, vcx) = inbox(cx);
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    type_into(vcx, "inbox-port-SMTP", &port.to_string());
    type_into(vcx, "inbox-port-HTTP", &closed_port().to_string());
    click(vcx, "inbox-start");
    wait_until(vcx, "the start to finish", |c| {
        view.read_with(c, |v, _| {
            v.status_text().is_some_and(|s| !s.starts_with("Starting"))
        })
    });
    assert!(!view.read_with(vcx, |v, _| v.running()));
    let status = view
        .read_with(vcx, |v, _| v.status_text().map(str::to_owned))
        .unwrap();
    assert!(!status.starts_with("Listening"), "{status}");
}

/// The app with the Inbox open (palette) and started by clicks; returns the ports.
fn app_inbox<'a>(
    cx: &'a mut TestAppContext,
    tests: &str,
) -> (
    gpui::Entity<crate::app::AppView>,
    &'a mut VisualTestContext,
    String,
    u16,
) {
    let mut c = Collection::new();
    crate::trust::WorkspaceTrust::trust_created(&c.dir);
    let (smtp, http) = (closed_port(), closed_port());
    c.env("local", &[("base", &format!("http://127.0.0.1:{http}"))]);
    let rel = c.request("signup", "POST", "/hooks/qa", "", tests);
    let (app, vcx) = open_app(cx, &c.dir);
    super::qa_live::select_env(&app, vcx, "local");
    palette(&app, vcx, "Capture: open inbox");
    type_into(vcx, "inbox-port-SMTP", &smtp.to_string());
    type_into(vcx, "inbox-port-HTTP", &http.to_string());
    click(vcx, "inbox-start");
    let inbox = app.read_with(vcx, |v, _| v.tools.inbox.clone());
    wait_until(vcx, "the capture servers", |c| {
        inbox.read_with(c, |v, _| v.running())
    });
    // Close the Inbox window: the servers keep running for the session.
    palette(&app, vcx, "Capture: open inbox");
    (app, vcx, rel, smtp)
}

/// L1.10 Send with the Inbox running: the test waits for the mail, reads the OTP and the
/// link, and the request itself is the webhook it waits for.
#[gpui::test]
async fn qa_l1_inbox_wait_for_in_a_request_passes(cx: &mut TestAppContext) {
    let tests = r#"
pm.test("mail with OTP and link", async () => {
  const m = await pm.mail.waitFor({ to: "qa@example.test" }, { timeout: 5000 });
  pm.expect(m.code()).to.eql("482913");
  pm.expect(m.links[0]).to.eql("https://app.test/confirm?t=qa1");
});
pm.test("webhook", async () => {
  const h = await pm.webhook.waitFor({ path: "/hooks/qa", method: "POST" }, { timeout: 5000 });
  pm.expect(h.path).to.eql("/hooks/qa");
});
"#;
    let (app, vcx, rel, smtp) = app_inbox(cx, tests);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        smtp_send(smtp, "qa@example.test", MAIL);
    });
    let shown = send(&app, vcx, &rel);
    let r = shown.response();
    assert_eq!(test_counts(r), (2, 0), "{:?}", r.tests);
}

/// L1.11 A mail that never comes: the test fails with "timed out", the app stays up.
#[gpui::test]
async fn qa_l1_inbox_wait_for_timeout_fails_correctly(cx: &mut TestAppContext) {
    let tests = r#"
pm.test("nobody", async () => {
  await pm.mail.waitFor({ to: "nobody@example.test" }, { timeout: 200 });
});
"#;
    let (app, vcx, rel, _) = app_inbox(cx, tests);
    let shown = send(&app, vcx, &rel);
    let r = shown.response();
    assert_eq!(test_counts(r), (0, 1));
    let err = r.tests[0].error.clone().unwrap_or_default();
    assert!(err.contains("timed out"), "{err}");
}
