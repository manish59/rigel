//! Raw RFC 5322 message -> [`Mail`].

use std::sync::OnceLock;

use mail_parser::{Address, HeaderValue, MessageParser, MimeHeaders};
use regex::Regex;

use crate::model::{Attachment, Mail, Mailbox};

fn mailboxes(list: Option<&Address<'_>>) -> Vec<Mailbox> {
    list.map(|l| {
        l.iter()
            .filter_map(|m| {
                Some(Mailbox {
                    name: m.name().map(str::to_owned),
                    address: m.address()?.to_owned(),
                })
            })
            .collect()
    })
    .unwrap_or_default()
}

fn unfold(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .replace("\r\n", "")
        .replace('\n', "")
        .trim()
        .to_owned()
}

fn url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // A fixed pattern; `unwrap` cannot fail.
    RE.get_or_init(|| Regex::new(r#"https?://[^\s<>"'`\\)\]]+"#).unwrap())
}

/// Distinct http(s) links in `texts`, in first-seen order. Trailing punctuation
/// and `&amp;` entities are cleaned up.
pub fn extract_links<'a>(texts: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in texts {
        for m in url_re().find_iter(t) {
            let link = m
                .as_str()
                .replace("&amp;", "&")
                .trim_end_matches(['.', ',', ';', ':', '!', '?'])
                .to_owned();
            if !out.contains(&link) {
                out.push(link);
            }
        }
    }
    out
}

/// Parse a message received over SMTP. Parsing is lenient: a body that is not
/// MIME at all still yields a mail with the raw text.
pub fn parse_mail(raw: &[u8], envelope_from: &str, envelope_to: &[String]) -> Mail {
    let mut mail = Mail {
        envelope_from: envelope_from.to_owned(),
        envelope_to: envelope_to.to_vec(),
        size: raw.len(),
        raw: String::from_utf8_lossy(raw).into_owned(),
        ..Mail::default()
    };
    let Some(msg) = MessageParser::new().parse(raw) else {
        mail.text = Some(String::from_utf8_lossy(raw).into_owned());
        return mail;
    };
    mail.from = mailboxes(msg.from());
    mail.to = mailboxes(msg.to());
    mail.cc = mailboxes(msg.cc());
    mail.bcc = mailboxes(msg.bcc());
    mail.subject = msg.subject().unwrap_or_default().to_owned();
    mail.date = msg.date().map(|d| d.to_rfc3339());
    mail.text = msg.body_text(0).map(|c| c.into_owned());
    mail.html = msg.body_html(0).map(|c| c.into_owned());
    for h in msg.headers() {
        let value = match &h.value {
            HeaderValue::Text(t) => t.to_string(),
            HeaderValue::Address(a) => a
                .iter()
                .map(|m| match (m.name(), m.address()) {
                    (Some(n), Some(a)) => format!("{n} <{a}>"),
                    (None, Some(a)) => a.to_owned(),
                    (Some(n), None) => n.to_owned(),
                    (None, None) => String::new(),
                })
                .collect::<Vec<_>>()
                .join(", "),
            _ => unfold(
                raw.get(h.offset_start as usize..h.offset_end as usize)
                    .unwrap_or_default(),
            ),
        };
        mail.headers.push((h.name.as_str().to_owned(), value));
    }
    for part in msg.attachments() {
        let data = part.contents().to_vec();
        let content_type = part.content_type().map_or_else(
            || "application/octet-stream".to_owned(),
            |c| match c.subtype() {
                Some(s) => format!("{}/{}", c.ctype(), s),
                None => c.ctype().to_owned(),
            },
        );
        mail.attachments.push(Attachment {
            filename: part.attachment_name().map(str::to_owned),
            content_type,
            size: data.len(),
            data,
        });
    }
    let html_text = mail.html.as_deref();
    mail.links = extract_links(mail.text.as_deref().into_iter().chain(html_text));
    mail
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALT: &str = "From: =?UTF-8?B?SsO8cmdlbg==?= <j@example.test>\r\n\
To: Ann <ann@example.test>, bob@example.test\r\n\
Cc: cy@example.test\r\n\
Subject: =?UTF-8?Q?Welcome_=E2=9C=93?=\r\n\
Date: Tue, 1 Dec 2026 10:00:00 +0000\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
\r\n\
--outer\r\n\
Content-Type: multipart/alternative; boundary=\"inner\"\r\n\
\r\n\
--inner\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Your code is 482913. Visit https://app.test/verify?t=abc&u=1.\r\n\
--inner\r\n\
Content-Type: text/html; charset=utf-8\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
<p>Click <a href=3D\"https://app.test/confirm?x=3D1&amp;y=3D2\">here</a></p>\r\n\
--inner--\r\n\
--outer\r\n\
Content-Type: application/pdf; name=\"inv.pdf\"\r\n\
Content-Disposition: attachment; filename=\"inv.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
SGVsbG8gUERG\r\n\
--outer--\r\n";

    #[test]
    fn multipart_alternative_with_attachment() {
        let m = parse_mail(ALT.as_bytes(), "bounce@x", &["ann@example.test".into()]);
        assert_eq!(m.subject, "Welcome \u{2713}");
        assert_eq!(m.from[0].name.as_deref(), Some("J\u{fc}rgen"));
        assert_eq!(m.from[0].address, "j@example.test");
        assert_eq!(m.to.len(), 2);
        assert_eq!(m.cc[0].address, "cy@example.test");
        assert!(m.text.as_deref().unwrap().contains("482913"));
        assert!(
            m.html
                .as_deref()
                .unwrap()
                .contains("<a href=\"https://app.test/confirm")
        );
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.attachments[0].filename.as_deref(), Some("inv.pdf"));
        assert_eq!(m.attachments[0].data, b"Hello PDF");
        assert_eq!(m.attachments[0].content_type, "application/pdf");
        assert_eq!(
            m.links,
            vec![
                "https://app.test/verify?t=abc&u=1",
                "https://app.test/confirm?x=1&y=2"
            ]
        );
        assert!(
            m.date
                .as_deref()
                .unwrap()
                .starts_with("2026-12-01T10:00:00")
        );
        assert!(
            m.headers
                .iter()
                .any(|(k, v)| k == "Subject" && v == "Welcome \u{2713}")
        );
        assert_eq!(m.envelope_from, "bounce@x");
    }

    #[test]
    fn plain_message() {
        let m = parse_mail(b"Subject: hi\r\n\r\nhello\r\n", "a@b", &[]);
        assert_eq!(m.subject, "hi");
        assert_eq!(m.text.as_deref().map(str::trim), Some("hello"));
        assert!(m.attachments.is_empty());
    }
}
