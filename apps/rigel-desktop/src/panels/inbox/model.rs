//! Inbox view-model: search, row summaries, safe text rendering of messages.
//! Pure logic, no gpui, unit tested.

use rigel_capture::{Channel, Item, Mail, Payload};

/// Largest body shown in the detail pane (the stored item keeps everything).
pub const BODY_CHARS: usize = 20_000;
/// Rows listed at once (newest first); the rest stay in the store.
pub const MAX_ROWS: usize = 300;

/// Parse a port box: 1..=65535 (0 asks the OS for a free port, which the
/// UI does not offer because the app under test needs a known address).
#[allow(dead_code)]
pub fn parse_port(s: &str) -> Result<u16, String> {
    match s.trim().parse::<u16>() {
        Ok(p) if p > 0 => Ok(p),
        _ => Err(format!("\"{}\" is not a port (1-65535)", s.trim())),
    }
}

/// Channel tag shown in the row.
pub fn tag(c: Channel) -> &'static str {
    match c {
        Channel::Mail => "MAIL",
        Channel::Webhook => "HOOK",
        Channel::Sms => "SMS",
    }
}

/// `(title, subtitle)` for a list row.
pub fn summary(item: &Item) -> (String, String) {
    match &item.payload {
        Payload::Mail(m) => (
            if m.subject.is_empty() {
                "(no subject)".to_owned()
            } else {
                m.subject.clone()
            },
            format!("to {}", mailboxes(&m.to, &m.envelope_to)),
        ),
        Payload::Webhook(w) => (
            format!("{} {}", w.method, w.path),
            format!("{} bytes", w.body.len()),
        ),
        Payload::Sms(s) => (s.body.clone(), format!("{} to {}", s.provider, s.to)),
    }
}

fn mailboxes(list: &[rigel_capture::Mailbox], envelope: &[String]) -> String {
    let v: Vec<&str> = if list.is_empty() {
        envelope.iter().map(String::as_str).collect()
    } else {
        list.iter().map(|m| m.address.as_str()).collect()
    };
    if v.is_empty() {
        "(nobody)".to_owned()
    } else {
        v.join(", ")
    }
}

/// Case-insensitive search over the visible text of an item (and its run id).
pub fn matches(item: &Item, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let has = |s: &str| s.to_lowercase().contains(&q);
    if item.run_id.as_deref().is_some_and(has) {
        return true;
    }
    match &item.payload {
        Payload::Mail(m) => {
            has(&m.subject)
                || m.from
                    .iter()
                    .any(|b| has(&b.address) || b.name.as_deref().is_some_and(has))
                || m.to.iter().any(|b| has(&b.address))
                || m.envelope_to.iter().any(|a| has(a))
                || m.text.as_deref().is_some_and(has)
                || m.html.as_deref().is_some_and(|h| has(&html_to_text(h)))
        }
        Payload::Webhook(w) => {
            has(&w.method)
                || has(&w.path)
                || has(&w.query)
                || has(&String::from_utf8_lossy(&w.body))
        }
        Payload::Sms(s) => {
            has(&s.body) || has(&s.to) || has(&s.provider) || s.from.as_deref().is_some_and(has)
        }
    }
}

/// Items newest first, filtered by channel and query, capped at [`MAX_ROWS`].
#[cfg(test)]
pub fn select<'a>(
    items: &'a [std::sync::Arc<Item>],
    channel: Option<Channel>,
    query: &str,
) -> Vec<&'a std::sync::Arc<Item>> {
    select_run(items, channel, None, query)
}

/// [`select`], limited to one run's inbox when `run` is set.
pub fn select_run<'a>(
    items: &'a [std::sync::Arc<Item>],
    channel: Option<Channel>,
    run: Option<&str>,
    query: &str,
) -> Vec<&'a std::sync::Arc<Item>> {
    items
        .iter()
        .rev()
        .filter(|i| channel.is_none_or(|c| i.channel() == c))
        .filter(|i| run.is_none_or(|r| i.run_id.as_deref() == Some(r)))
        .filter(|i| matches(i, query))
        .take(MAX_ROWS)
        .collect()
}

/// Most run inboxes offered as filter chips.
pub const MAX_RUN_CHIPS: usize = 6;

/// Distinct run ids, newest first (the per-run inboxes).
pub fn run_ids(items: &[std::sync::Arc<Item>]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for i in items.iter().rev() {
        if let Some(r) = &i.run_id
            && !out.contains(r)
        {
            out.push(r.clone());
            if out.len() == MAX_RUN_CHIPS {
                break;
            }
        }
    }
    out
}

/// The views of a mail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MailTab {
    /// The text/plain part.
    #[default]
    Plain,
    /// The HTML part: sanitized, shown as text; a sanitized preview opens in the browser.
    Html,
    /// The message as received.
    Raw,
}

impl MailTab {
    /// Every tab with its label.
    pub const ALL: [(MailTab, &'static str); 3] = [
        (MailTab::Plain, "Plain"),
        (MailTab::Html, "HTML"),
        (MailTab::Raw, "Raw"),
    ];
}

/// The text a mail tab shows (inert: HTML is never rendered in the app).
pub fn mail_tab_text(m: &Mail, tab: MailTab) -> String {
    let t = match tab {
        MailTab::Plain => match &m.text {
            Some(t) if !t.trim().is_empty() => t.clone(),
            _ => "(no plain-text part)".to_owned(),
        },
        MailTab::Html => match &m.html {
            Some(h) => html_to_text(&rigel_capture::html::sanitize_html(h, false).html),
            None => "(no HTML part)".to_owned(),
        },
        MailTab::Raw => {
            if m.raw.is_empty() {
                "(not kept)".to_owned()
            } else {
                m.raw.clone()
            }
        }
    };
    truncate(&t)
}

/// Write the sanitized preview page of mail `id` under `dir`; returns its path.
/// Remote images and CSS stay blocked unless `allow_remote`.
pub fn write_preview(
    dir: &std::path::Path,
    id: u64,
    html: &str,
    allow_remote: bool,
) -> std::io::Result<(std::path::PathBuf, usize)> {
    let (doc, blocked) = rigel_capture::html::preview_document(html, allow_remote);
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("mail-{id}.html"));
    std::fs::write(&path, doc)?;
    Ok((path, blocked))
}

/// Turn HTML into plain text without ever interpreting it: `script`, `style`
/// and `head` content and comments are dropped, tags removed, block tags
/// become line breaks, and common entities are decoded.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.push_str(&decode_entities(&rest[..lt]));
        rest = &rest[lt..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |e| &after[e + 3..]);
            continue;
        }
        let Some(gt) = rest.find('>') else {
            // An unterminated tag: drop it rather than show markup.
            rest = "";
            break;
        };
        let tag = &rest[1..gt];
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        rest = &rest[gt + 1..];
        if !tag.starts_with('/') && matches!(name.as_str(), "script" | "style" | "head") {
            let close = format!("</{name}");
            rest = match find_ci(rest, &close) {
                Some(i) => rest[i..].find('>').map_or("", |g| &rest[i + g + 1..]),
                None => "",
            };
            continue;
        }
        if matches!(
            name.as_str(),
            "br" | "p" | "div" | "tr" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "table"
        ) && !out.ends_with('\n')
        {
            out.push('\n');
        } else if matches!(name.as_str(), "td" | "th") && !out.ends_with(['\n', ' ']) {
            out.push(' ');
        }
    }
    out.push_str(&decode_entities(rest));
    collapse(&out)
}

fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    let h = hay.to_ascii_lowercase();
    h.find(&needle.to_ascii_lowercase())
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest.find(';').filter(|e| *e <= 10).and_then(|e| {
            let ent = &rest[1..e];
            let ch = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ => ent
                    .strip_prefix('#')
                    .and_then(|n| match n.strip_prefix(['x', 'X']) {
                        Some(h) => u32::from_str_radix(h, 16).ok(),
                        None => n.parse().ok(),
                    })
                    .and_then(char::from_u32),
            }?;
            Some((ch, e + 1))
        });
        match decoded {
            Some((ch, used)) => {
                out.push(ch);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Trim lines, collapse runs of spaces and more than one blank line.
fn collapse(s: &str) -> String {
    let mut out = String::new();
    let mut blank = 0;
    for line in s.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            blank += 1;
            if blank > 1 || out.is_empty() {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out.trim_end().to_owned()
}

/// Cut `s` to at most [`BODY_CHARS`] characters, noting the cut.
pub fn truncate(s: &str) -> String {
    match s.char_indices().nth(BODY_CHARS) {
        Some((i, _)) => format!("{}\n… (truncated)", &s[..i]),
        None => s.to_owned(),
    }
}

/// The message body as text: the text part, else the HTML part as text.
pub fn mail_body(m: &Mail) -> String {
    match (&m.text, &m.html) {
        (Some(t), _) if !t.trim().is_empty() => t.clone(),
        (_, Some(h)) => html_to_text(h),
        _ => String::new(),
    }
}

/// One labelled line per field for the detail pane.
pub fn detail_fields(item: &Item) -> Vec<(String, String)> {
    let mut f = Vec::new();
    match &item.payload {
        Payload::Mail(m) => {
            f.push(("Subject".into(), m.subject.clone()));
            f.push(("From".into(), people(&m.from, &m.envelope_from)));
            f.push(("To".into(), mailboxes(&m.to, &m.envelope_to)));
            if !m.cc.is_empty() {
                f.push(("Cc".into(), mailboxes(&m.cc, &[])));
            }
            if let Some(d) = &m.date {
                f.push(("Date".into(), d.clone()));
            }
            for a in &m.attachments {
                f.push((
                    "Attachment".into(),
                    format!(
                        "{} ({}, {} bytes)",
                        a.filename.as_deref().unwrap_or("unnamed"),
                        a.content_type,
                        a.size
                    ),
                ));
            }
        }
        Payload::Webhook(w) => {
            f.push(("Request".into(), format!("{} {}", w.method, w.path)));
            if !w.query.is_empty() {
                f.push(("Query".into(), w.query.clone()));
            }
        }
        Payload::Sms(s) => {
            f.push(("Provider".into(), s.provider.clone()));
            f.push(("To".into(), s.to.clone()));
            if let Some(from) = &s.from {
                f.push(("From".into(), from.clone()));
            }
        }
    }
    if let Some(r) = &item.run_id {
        f.push(("Run".into(), r.clone()));
    }
    f
}

fn people(list: &[rigel_capture::Mailbox], envelope: &str) -> String {
    if list.is_empty() {
        return envelope.to_owned();
    }
    list.iter()
        .map(|m| match &m.name {
            Some(n) if !n.is_empty() => format!("{n} <{}>", m.address),
            _ => m.address.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Headers of the item (mail headers or webhook request headers).
pub fn headers(item: &Item) -> &[(String, String)] {
    match &item.payload {
        Payload::Mail(m) => &m.headers,
        Payload::Webhook(w) => &w.headers,
        Payload::Sms(_) => &[],
    }
}

/// The body text of the item (lossy UTF-8 for webhooks), truncated for display.
pub fn body_text(item: &Item) -> String {
    let t = match &item.payload {
        Payload::Mail(m) => mail_body(m),
        Payload::Webhook(w) => String::from_utf8_lossy(&w.body).into_owned(),
        Payload::Sms(s) => s.body.clone(),
    };
    truncate(&t)
}

/// Links found in a mail (never opened by the app).
pub fn links(item: &Item) -> &[String] {
    match &item.payload {
        Payload::Mail(m) => &m.links,
        _ => &[],
    }
}

#[cfg(test)]
mod mail_tests {
    use super::*;
    use rigel_capture::Payload;
    use std::sync::Arc;

    fn mail(id: u64, run: Option<&str>, html: Option<&str>) -> Arc<Item> {
        Arc::new(Item {
            id,
            run_id: run.map(str::to_owned),
            received_ms: id,
            payload: Payload::Mail(Box::new(Mail {
                subject: format!("m{id}"),
                text: Some("plain body".into()),
                html: html.map(str::to_owned),
                raw: "Subject: m\r\n\r\nplain body".into(),
                ..Mail::default()
            })),
        })
    }

    #[test]
    fn per_run_inboxes() {
        let items = vec![
            mail(1, Some("alpha"), None),
            mail(2, Some("beta"), None),
            mail(3, None, None),
            mail(4, Some("alpha"), None),
        ];
        assert_eq!(run_ids(&items), vec!["alpha", "beta"]);
        let a = select_run(&items, None, Some("alpha"), "");
        assert_eq!(a.iter().map(|i| i.id).collect::<Vec<_>>(), vec![4, 1]);
        assert_eq!(
            select_run(&items, None, None, "beta").len(),
            1,
            "search finds run ids"
        );
    }

    #[test]
    fn tabs_never_render_markup() {
        let m = mail(
            1,
            None,
            Some("<p>Hi <script>steal()</script><b>there</b></p>"),
        );
        let Payload::Mail(m) = &m.payload else {
            unreachable!()
        };
        assert_eq!(mail_tab_text(m, MailTab::Plain), "plain body");
        let html = mail_tab_text(m, MailTab::Html);
        assert!(
            html.contains("Hi") && html.contains("there") && !html.contains("steal"),
            "{html}"
        );
        assert!(mail_tab_text(m, MailTab::Raw).starts_with("Subject: m"));
    }

    #[test]
    fn preview_file_is_sanitized() {
        let dir = tempfile::tempdir().unwrap();
        let (p, blocked) = write_preview(
            dir.path(),
            7,
            "<img src=\"https://t.test/p.gif\"><a href=\"javascript:x\">a</a><script>x</script>",
            false,
        )
        .unwrap();
        let doc = std::fs::read_to_string(p).unwrap();
        assert_eq!(blocked, 1);
        assert!(!doc.contains("t.test") && !doc.contains("javascript") && !doc.contains("<script"));
        assert!(doc.contains("Content-Security-Policy"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_capture::{Mailbox, Sms, Webhook};
    use std::sync::Arc;

    fn mail(subject: &str, text: Option<&str>, html: Option<&str>) -> Item {
        Item {
            id: 1,
            run_id: None,
            received_ms: 0,
            payload: Payload::Mail(Box::new(Mail {
                envelope_from: "a@x.test".into(),
                envelope_to: vec!["b@x.test".into()],
                from: vec![Mailbox {
                    name: Some("Alice".into()),
                    address: "a@x.test".into(),
                }],
                to: vec![Mailbox {
                    name: None,
                    address: "b@x.test".into(),
                }],
                subject: subject.into(),
                text: text.map(Into::into),
                html: html.map(Into::into),
                ..Mail::default()
            })),
        }
    }

    fn hook(path: &str, body: &str) -> Item {
        Item {
            id: 2,
            run_id: None,
            received_ms: 0,
            payload: Payload::Webhook(Webhook {
                method: "POST".into(),
                path: path.into(),
                query: String::new(),
                headers: vec![("x-sig".into(), "abc".into())],
                body: body.as_bytes().to_vec(),
            }),
        }
    }

    #[test]
    fn ports_are_validated() {
        assert_eq!(parse_port(" 1025 "), Ok(1025));
        assert!(parse_port("0").is_err());
        assert!(parse_port("70000").is_err());
        assert!(parse_port("smtp").is_err());
    }

    #[test]
    fn html_is_rendered_as_inert_text() {
        let h = "<html><head><title>t</title><style>p{}</style></head><body>\
                 <script>alert(1)</script><!-- hidden --><p>Hi &amp; welcome</p>\
                 <p>Click <a href=\"https://x.test/v?a=1\">here</a>&nbsp;now</p><br>bye</body></html>";
        let t = html_to_text(h);
        assert_eq!(t, "Hi & welcome\nClick here now\nbye");
        assert!(!t.contains("alert") && !t.contains('<') && !t.contains("hidden"));
    }

    #[test]
    fn unterminated_or_hostile_markup_is_dropped() {
        assert_eq!(html_to_text("a<b <script>x"), "ax");
        assert_eq!(html_to_text("a<b"), "a");
        assert_eq!(
            html_to_text("1 &lt; 2 &#65;&#x42; &bogus; &"),
            "1 < 2 AB &bogus; &"
        );
        assert_eq!(html_to_text("<SCRIPT>x</SCRIPT>ok"), "ok");
    }

    #[test]
    fn search_covers_each_channel() {
        let m = mail("Reset your password", Some("code 4821"), None);
        assert!(matches(&m, "PASSWORD") && matches(&m, "4821") && matches(&m, "alice"));
        assert!(!matches(&m, "invoice"));
        let h = hook("/stripe/events", r#"{"type":"charge"}"#);
        assert!(matches(&h, "stripe") && matches(&h, "charge") && matches(&h, "post"));
        let s = Item {
            id: 3,
            run_id: None,
            received_ms: 0,
            payload: Payload::Sms(Sms {
                provider: "twilio".into(),
                to: "+15550100".into(),
                from: None,
                body: "Your code is 99".into(),
                raw: serde_json::Value::Null,
            }),
        };
        assert!(matches(&s, "5550100") && matches(&s, "code is"));
        assert!(matches(&s, "  "));
    }

    #[test]
    fn select_is_newest_first_and_filters_by_channel() {
        let items: Vec<Arc<Item>> = vec![
            Arc::new(mail("first", Some("x"), None)),
            Arc::new(hook("/h", "{}")),
            Arc::new(mail("third", Some("x"), None)),
        ];
        let all = select(&items, None, "");
        assert_eq!(all.len(), 3);
        assert_eq!(summary(all[0]).0, "third");
        let mails = select(&items, Some(Channel::Mail), "first");
        assert_eq!(mails.len(), 1);
        assert_eq!(select(&items, Some(Channel::Sms), "").len(), 0);
    }

    #[test]
    fn body_prefers_text_then_html_and_truncates() {
        let both = mail("s", Some("plain"), Some("<p>html</p>"));
        assert_eq!(body_text(&both), "plain");
        let html_only = mail("s", None, Some("<p>html</p>"));
        assert_eq!(body_text(&html_only), "html");
        let long = "x".repeat(BODY_CHARS + 5);
        assert!(truncate(&long).ends_with("(truncated)"));
    }

    #[test]
    fn detail_and_summary_fields() {
        let m = mail("", Some("t"), None);
        assert_eq!(summary(&m), ("(no subject)".into(), "to b@x.test".into()));
        let f = detail_fields(&m);
        assert!(f.contains(&("From".into(), "Alice <a@x.test>".into())));
        let h = hook("/p", "abc");
        assert_eq!(summary(&h), ("POST /p".into(), "3 bytes".into()));
        assert_eq!(headers(&h).len(), 1);
    }
}
