//! A small SMTP client for tests that send mail: EHLO, STARTTLS or implicit TLS,
//! AUTH PLAIN / LOGIN, MAIL / RCPT / DATA with dot-stuffing, and a MIME message builder
//! (text, HTML, attachments, custom headers).
//!
//! Safety rules, all enforced here so every caller (items, scripts, the desktop) gets them:
//!
//! - A CR, LF or other control character in an address, subject, header name or header value
//!   is refused ([`MessagingError::Config`]); it is the way to inject extra headers or SMTP
//!   commands.
//! - Attachments together may not exceed [`MAX_ATTACHMENT_BYTES`].
//! - A password is never sent without encryption, except to a loopback server (local mail
//!   catchers speak plain SMTP). STARTTLS is never silently skipped: a server that does not
//!   offer it is an error, not a downgrade.
//! - Nothing is logged. Error text never contains the password or the AUTH exchange: the
//!   server's reply to a failed login is reduced to its code, and every error is scrubbed of
//!   the password (raw and base64) before it leaves this module.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::tls::TlsMaterial;
use crate::{MessagingError, Result};

/// Most recipients (To, Cc and Bcc together) of one message.
pub const MAX_RECIPIENTS: usize = 100;
/// Longest header line (name, separator and value) Rigel writes.
const MAX_HEADER_BYTES: usize = 998;

/// Attachments of one message may not add up to more than this many bytes (10 MiB).
pub const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;

/// Longest reply line accepted from a server.
const MAX_REPLY_LINE: usize = 4096;
/// Most lines of one (multi-line) reply.
const MAX_REPLY_LINES: usize = 200;
/// Lines of text longer than this are sent base64 encoded (RFC 5321 allows 998).
const MAX_PLAIN_LINE: usize = 900;

/// How the connection is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Security {
    /// Plain SMTP.
    #[default]
    None,
    /// Connect in plain text, then upgrade with STARTTLS (required).
    StartTls,
    /// TLS from the first byte (SMTPS).
    Tls,
}

impl Security {
    /// Parse `none`, `starttls` or `tls` (also `ssl`, `smtps`); empty means `none`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "none" | "plain" => Some(Self::None),
            "starttls" | "start-tls" => Some(Self::StartTls),
            "tls" | "ssl" | "smtps" => Some(Self::Tls),
            _ => None,
        }
    }

    /// The name used in connection files.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::StartTls => "starttls",
            Self::Tls => "tls",
        }
    }
}

/// Where and how to send.
#[derive(Clone)]
pub struct SmtpConfig {
    /// Server host name (also the name its certificate is checked against).
    pub host: String,
    /// Server port.
    pub port: u16,
    /// Connection protection.
    pub security: Security,
    /// Login name; `None` sends without authenticating.
    pub username: Option<String>,
    /// Password for `username`.
    pub password: Option<String>,
    /// TLS trust settings (`insecure` skips certificate verification).
    pub tls: TlsMaterial,
    /// Name announced in EHLO (a host name or address literal; checked before connecting).
    pub helo: String,
    /// Connect to this host or IP instead of `host` (a `[hosts]` alias); the certificate and
    /// the TLS server name are still checked against `host`.
    pub connect_host: Option<String>,
    /// Bound for each step (connect, one command and its reply).
    pub timeout: Duration,
}

impl SmtpConfig {
    /// Settings for `host:port` with no protection, no login and a 30 s step timeout.
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            security: Security::None,
            username: None,
            password: None,
            tls: TlsMaterial::default(),
            helo: "rigel.local".into(),
            connect_host: None,
            timeout: Duration::from_secs(30),
        }
    }
}

impl std::fmt::Debug for SmtpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("security", &self.security)
            .field("username", &self.username)
            .field("password", &crate::secret(&self.password))
            .field("tls", &self.tls)
            .finish()
    }
}

/// One file attached to a message.
#[derive(Clone)]
pub struct Attachment {
    /// File name shown to the reader.
    pub filename: String,
    /// MIME type; empty: `application/octet-stream`.
    pub content_type: String,
    /// The bytes.
    pub data: Vec<u8>,
}

impl std::fmt::Debug for Attachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attachment")
            .field("filename", &self.filename)
            .field("content_type", &self.content_type)
            .field("bytes", &self.data.len())
            .finish()
    }
}

/// A message to send. Addresses are `user@host` or `Name <user@host>`.
#[derive(Debug, Clone, Default)]
pub struct Email {
    /// Sender (header and envelope).
    pub from: String,
    /// Recipients.
    pub to: Vec<String>,
    /// Carbon copies.
    pub cc: Vec<String>,
    /// Blind copies (envelope only; never in the headers).
    pub bcc: Vec<String>,
    /// Subject line.
    pub subject: String,
    /// Plain-text body.
    pub text: Option<String>,
    /// HTML body (with `text`: the message offers both).
    pub html: Option<String>,
    /// Extra headers, in order (`Reply-To`, `X-Request-Id`, ...).
    pub headers: Vec<(String, String)>,
    /// Attached files.
    pub attachments: Vec<Attachment>,
}

/// What the server said about a sent message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmtpReceipt {
    /// Recipients the server accepted.
    pub accepted: Vec<String>,
    /// Recipients it refused, with its reply.
    pub rejected: Vec<(String, String)>,
    /// The `Message-ID` header Rigel put on the message (without the angle brackets).
    pub message_id: String,
    /// The server's reply to the end of DATA (`250 2.0.0 Ok: queued as ...`).
    pub reply: String,
    /// Size of the message as sent, in bytes.
    pub size: usize,
}

/// A message ready for the wire.
#[derive(Debug, Clone)]
pub struct Built {
    /// RFC 5322 message with CRLF line ends (not yet dot-stuffed).
    pub data: Vec<u8>,
    /// Envelope sender address.
    pub envelope_from: String,
    /// Envelope recipients (To, Cc, Bcc), without duplicates.
    pub recipients: Vec<String>,
    /// `Message-ID` without the angle brackets.
    pub message_id: String,
}

fn config_err(msg: impl Into<String>) -> MessagingError {
    MessagingError::Config(msg.into())
}

// ------------------------------------------------------------------ validation

fn has_control(s: &str) -> bool {
    s.chars().any(|c| c.is_control() && c != '\t')
}

/// Refuse line breaks and other control characters in a header-bound value.
fn check_value(what: &str, v: &str) -> Result<()> {
    if v.contains(['\r', '\n']) {
        return Err(config_err(format!(
            "{what} contains a line break; refused (it could inject extra headers)"
        )));
    }
    if has_control(v) {
        return Err(config_err(format!(
            "{what} contains a control character; refused"
        )));
    }
    Ok(())
}

/// A parsed mailbox: optional display name and the bare address.
fn parse_mailbox(what: &str, raw: &str) -> Result<(Option<String>, String)> {
    check_value(what, raw)?;
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(config_err(format!("{what} is empty")));
    }
    let (name, addr) = match (raw.rfind('<'), raw.ends_with('>')) {
        (Some(i), true) => {
            let name = raw[..i].trim().trim_matches('"').trim();
            (
                (!name.is_empty()).then(|| name.to_owned()),
                raw[i + 1..raw.len() - 1].trim().to_owned(),
            )
        }
        (None, false) => (None, raw.to_owned()),
        _ => return Err(config_err(format!("{what} `{raw}` is not a valid address"))),
    };
    let bad = || config_err(format!("{what} `{raw}` is not a valid address"));
    let (local, domain) = addr.split_once('@').ok_or_else(bad)?;
    let ok_char = |c: char| c.is_ascii_graphic() && !"<>(),;:\\\"[]".contains(c);
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || !local.chars().all(ok_char)
        || !domain.chars().all(|c| ok_char(c) || c == '[' || c == ']')
        || domain.starts_with('.')
        || domain.ends_with('.')
    {
        return Err(bad());
    }
    if let Some(n) = &name
        && n.contains(['<', '>', '"'])
    {
        return Err(bad());
    }
    Ok((name, addr))
}

fn format_mailbox(name: &Option<String>, addr: &str) -> String {
    match name {
        None => addr.to_owned(),
        Some(n) if n.is_ascii() => {
            let plain = n
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '.' || c == '-');
            if plain {
                format!("{n} <{addr}>")
            } else {
                format!("\"{}\" <{addr}>", n.replace('\\', "\\\\"))
            }
        }
        Some(n) => format!("{} <{addr}>", encode_words(n)),
    }
}

fn is_token(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c))
}

/// Headers Rigel writes itself: a caller may not set them.
const RESERVED_HEADERS: &[&str] = &[
    "from",
    "to",
    "cc",
    "bcc",
    "subject",
    "date",
    "message-id",
    "mime-version",
    "content-type",
    "content-transfer-encoding",
    "content-disposition",
    "content-id",
];

/// RFC 2047 encoded words (UTF-8, base64), folded; ASCII text is returned unchanged.
fn encode_words(s: &str) -> String {
    if s.is_ascii() {
        return s.to_owned();
    }
    let mut words = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if cur.len() + c.len_utf8() > 42 {
            words.push(std::mem::take(&mut cur));
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
        .iter()
        .map(|w| format!("=?UTF-8?B?{}?=", B64.encode(w.as_bytes())))
        .collect::<Vec<_>>()
        .join("\r\n ")
}

/// A header line value: encoded when needed, bounded in length.
fn header_value(what: &str, v: &str) -> Result<String> {
    check_value(what, v)?;
    let v = v.trim();
    if v.is_ascii() && v.len() > MAX_PLAIN_LINE {
        return Err(config_err(format!(
            "{what} is longer than {MAX_PLAIN_LINE} characters"
        )));
    }
    Ok(encode_words(v))
}

// -------------------------------------------------------------------- building

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// 64 bits that differ between calls and processes (identifiers, never secrets).
fn entropy() -> u64 {
    let mut h = RandomState::new().build_hasher();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    h.write_u128(now);
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    h.write_u32(std::process::id());
    h.finish()
}

fn unique_id() -> String {
    format!("{:016x}{:016x}", entropy(), entropy())
}

/// `Thu, 10 Dec 2026 12:00:00 +0000` for `secs` after the Unix epoch.
fn rfc2822_date(secs: u64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{}, {day} {} {year} {:02}:{:02}:{:02} +0000",
        DAYS[(days.rem_euclid(7)) as usize],
        MONTHS[(month - 1) as usize],
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn crlf(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\r\n");
            }
            '\n' => out.push_str("\r\n"),
            c => out.push(c),
        }
    }
    out
}

fn wrap76(bytes: &[u8]) -> String {
    let enc = B64.encode(bytes);
    let mut out = String::with_capacity(enc.len() + enc.len() / 76 * 2 + 2);
    for chunk in enc.as_bytes().chunks(76) {
        // Base64 output is ASCII.
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push_str("\r\n");
    }
    out
}

/// A text or HTML body as MIME part headers plus encoded content.
fn text_part(subtype: &str, body: &str) -> String {
    let body = crlf(body);
    let plain = body.is_ascii()
        && !body.contains('\0')
        && body.split("\r\n").all(|l| l.len() <= MAX_PLAIN_LINE);
    if plain {
        let mut s = format!(
            "Content-Type: text/{subtype}; charset=utf-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\n{body}"
        );
        if !s.ends_with("\r\n") {
            s.push_str("\r\n");
        }
        s
    } else {
        format!(
            "Content-Type: text/{subtype}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
            wrap76(body.as_bytes())
        )
    }
}

fn boundary_for(parts: &[&str]) -> String {
    loop {
        let b = format!("rigel-{}", unique_id());
        if !parts.iter().any(|p| p.contains(&b)) {
            return b;
        }
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn attachment_part(a: &Attachment) -> Result<String> {
    check_value("attachment file name", &a.filename)?;
    let name = a
        .filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
        .to_owned();
    if name.is_empty() {
        return Err(config_err("an attachment has no file name"));
    }
    let ctype = if a.content_type.trim().is_empty() {
        "application/octet-stream".to_owned()
    } else {
        let t = a.content_type.trim().to_ascii_lowercase();
        check_value("attachment content type", &t)?;
        let ok = t
            .split_once('/')
            .is_some_and(|(a, b)| is_token(a) && is_token(b));
        if !ok {
            return Err(config_err(format!(
                "attachment content type `{t}` is not type/subtype"
            )));
        }
        t
    };
    let (name_param, file_param) = if name.is_ascii() {
        let q = name.replace('\\', "\\\\").replace('"', "\\\"");
        (format!("name=\"{q}\""), format!("filename=\"{q}\""))
    } else {
        (
            format!("name=\"{}\"", encode_words(&name).replace("\r\n ", " ")),
            format!("filename*=UTF-8''{}", percent_encode(&name)),
        )
    };
    Ok(format!(
        "Content-Type: {ctype}; {name_param}\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; {file_param}\r\n\r\n{}",
        wrap76(&a.data)
    ))
}

impl Email {
    /// Validate the message and render it: headers, MIME structure, envelope.
    pub fn build(&self) -> Result<Built> {
        let (from_name, from_addr) = parse_mailbox("From", &self.from)?;
        let mut header_to = Vec::new();
        let mut header_cc = Vec::new();
        let mut recipients: Vec<String> = Vec::new();
        let mut add = |what: &str, list: &[String], keep: Option<&mut Vec<String>>| -> Result<()> {
            let mut keep = keep;
            for raw in list {
                let (name, addr) = parse_mailbox(what, raw)?;
                if let Some(k) = keep.as_mut() {
                    k.push(format_mailbox(&name, &addr));
                }
                if !recipients.iter().any(|r| r.eq_ignore_ascii_case(&addr)) {
                    recipients.push(addr);
                }
            }
            Ok(())
        };
        add("To", &self.to, Some(&mut header_to))?;
        add("Cc", &self.cc, Some(&mut header_cc))?;
        add("Bcc", &self.bcc, None)?;
        if recipients.len() > MAX_RECIPIENTS {
            return Err(config_err(format!(
                "the message has {} recipients; the limit is {MAX_RECIPIENTS} (To, Cc and Bcc together)",
                recipients.len()
            )));
        }
        if recipients.is_empty() {
            return Err(config_err(
                "the message has no recipient: set To (or Cc / Bcc)",
            ));
        }
        let subject = header_value("Subject", &self.subject)?;
        for (name, value) in &self.headers {
            check_value("header name", name)?;
            if !is_token(name) {
                return Err(config_err(format!(
                    "header name `{name}` is not valid (letters, digits and - _ . only)"
                )));
            }
            if RESERVED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
                return Err(config_err(format!(
                    "header `{name}` is set from the message fields; use the matching field instead"
                )));
            }
            check_value(&format!("header `{name}`"), value)?;
            if name.len() + value.len() + 2 > MAX_HEADER_BYTES {
                return Err(config_err(format!(
                    "header `{name}` is longer than {MAX_HEADER_BYTES} bytes"
                )));
            }
        }
        let total: usize = self.attachments.iter().map(|a| a.data.len()).sum();
        if total > MAX_ATTACHMENT_BYTES {
            return Err(config_err(format!(
                "attachments are {} together; the limit is {}",
                human_bytes(total),
                human_bytes(MAX_ATTACHMENT_BYTES)
            )));
        }

        let domain = from_addr.rsplit('@').next().unwrap_or("rigel.local");
        let message_id = format!("{}@{domain}", unique_id());
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());

        let mut head = String::new();
        head.push_str(&format!("Date: {}\r\n", rfc2822_date(secs)));
        head.push_str(&format!(
            "From: {}\r\n",
            format_mailbox(&from_name, &from_addr)
        ));
        if !header_to.is_empty() {
            head.push_str(&format!("To: {}\r\n", header_to.join(", ")));
        }
        if !header_cc.is_empty() {
            head.push_str(&format!("Cc: {}\r\n", header_cc.join(", ")));
        }
        head.push_str(&format!("Subject: {subject}\r\n"));
        head.push_str(&format!("Message-ID: <{message_id}>\r\n"));
        head.push_str("MIME-Version: 1.0\r\n");
        for (name, value) in &self.headers {
            head.push_str(&format!("{name}: {}\r\n", header_value(name, value)?));
        }

        // The body: text and/or HTML, then attachments around it.
        let body = match (&self.text, &self.html) {
            (Some(t), Some(h)) => {
                let (tp, hp) = (text_part("plain", t), text_part("html", h));
                let b = boundary_for(&[&tp, &hp]);
                format!(
                    "Content-Type: multipart/alternative; boundary=\"{b}\"\r\n\r\n--{b}\r\n{tp}--{b}\r\n{hp}--{b}--\r\n"
                )
            }
            (None, Some(h)) => text_part("html", h),
            (t, None) => text_part("plain", t.as_deref().unwrap_or("")),
        };
        let content = if self.attachments.is_empty() {
            body
        } else {
            let parts = self
                .attachments
                .iter()
                .map(attachment_part)
                .collect::<Result<Vec<_>>>()?;
            let mut all: Vec<&str> = parts.iter().map(String::as_str).collect();
            all.push(&body);
            let b = boundary_for(&all);
            let mut s =
                format!("Content-Type: multipart/mixed; boundary=\"{b}\"\r\n\r\n--{b}\r\n{body}");
            for p in &parts {
                s.push_str(&format!("--{b}\r\n{p}"));
            }
            s.push_str(&format!("--{b}--\r\n"));
            s
        };
        Ok(Built {
            data: format!("{head}{content}").into_bytes(),
            envelope_from: from_addr,
            recipients,
            message_id,
        })
    }
}

/// `1.5 MiB`, `300 B`.
fn human_bytes(n: usize) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

/// The DATA section as sent: every line that starts with `.` gets a second `.`, and the
/// message ends with `CRLF . CRLF`. `data` must already use CRLF line ends.
pub fn dot_stuff(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 8);
    let mut at_line_start = true;
    for &b in data {
        if at_line_start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        at_line_start = b == b'\n';
    }
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

// -------------------------------------------------------------------- protocol

trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}
type Stream = Pin<Box<dyn Io>>;

struct Reply {
    code: u16,
    lines: Vec<String>,
}

impl Reply {
    fn text(&self) -> String {
        self.lines.join(" ")
    }
}

struct Session {
    io: BufReader<Stream>,
    cfg: SmtpConfig,
}

impl Session {
    /// Remove the password (raw and base64) from text about to leave this module.
    fn scrub(&self, s: &str) -> String {
        let mut out = s.to_owned();
        if let Some(p) = self.cfg.password.as_deref().filter(|p| !p.is_empty()) {
            out = out.replace(p, "***");
            out = out.replace(&B64.encode(p), "***");
            if let Some(u) = &self.cfg.username {
                let blob = format!("\0{u}\0{p}");
                out = out.replace(&B64.encode(blob), "***");
            }
        }
        out
    }

    fn err(&self, msg: impl std::fmt::Display) -> MessagingError {
        MessagingError::Transport(self.scrub(&msg.to_string()))
    }

    async fn read_reply(&mut self) -> Result<Reply> {
        let mut lines = Vec::new();
        loop {
            let mut line = Vec::new();
            let read = async {
                let mut taken = (&mut self.io).take(MAX_REPLY_LINE as u64);
                taken.read_until(b'\n', &mut line).await
            };
            let n = match tokio::time::timeout(self.cfg.timeout, read).await {
                Err(_) => return Err(MessagingError::Timeout("reply")),
                Ok(Err(e)) => return Err(self.err(format!("smtp reply: {e}"))),
                Ok(Ok(n)) => n,
            };
            if n == 0 {
                return Err(self.err("smtp: the server closed the connection"));
            }
            if !line.ends_with(b"\n") {
                return Err(self.err("smtp: the server sent an over-long reply line"));
            }
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end_matches(['\r', '\n']);
            let code: u16 = text
                .get(..3)
                .and_then(|c| c.parse().ok())
                .ok_or_else(|| self.err("smtp: the server sent a reply that is not SMTP"))?;
            let sep = text.as_bytes().get(3).copied().unwrap_or(b' ');
            lines.push(text.get(4..).unwrap_or("").to_owned());
            if sep != b'-' {
                return Ok(Reply { code, lines });
            }
            if lines.len() >= MAX_REPLY_LINES {
                return Err(self.err("smtp: the server sent too many reply lines"));
            }
        }
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let io = &mut self.io;
        let w = async {
            io.get_mut().write_all(bytes).await?;
            io.get_mut().flush().await
        };
        match tokio::time::timeout(self.cfg.timeout, w).await {
            Err(_) => Err(MessagingError::Timeout("write")),
            Ok(Err(e)) => Err(self.err(format!("smtp write: {e}"))),
            Ok(Ok(())) => Ok(()),
        }
    }

    /// Send one command line and read its reply.
    async fn command(&mut self, line: &str) -> Result<Reply> {
        self.write(format!("{line}\r\n").as_bytes()).await?;
        self.read_reply().await
    }

    fn expect(&self, r: &Reply, ok: &[u16], step: &str) -> Result<()> {
        if ok.contains(&r.code) {
            Ok(())
        } else {
            Err(self.err(format!("smtp {step} failed: {} {}", r.code, r.text())))
        }
    }

    async fn ehlo(&mut self) -> Result<Vec<String>> {
        let r = self.command(&format!("EHLO {}", self.cfg.helo)).await?;
        self.expect(&r, &[250], "EHLO")?;
        Ok(r.lines
            .iter()
            .skip(1)
            .map(|l| l.to_ascii_uppercase())
            .collect())
    }

    async fn authenticate(&mut self, caps: &[String]) -> Result<()> {
        let (Some(user), Some(pass)) = (self.cfg.username.clone(), self.cfg.password.clone())
        else {
            if self.cfg.username.is_some() {
                return Err(self.err("smtp: a user name is set but no password"));
            }
            return Ok(());
        };
        let mechs: Vec<&str> = caps
            .iter()
            .filter_map(|c| c.strip_prefix("AUTH"))
            .flat_map(|rest| rest.trim_start_matches([' ', '=']).split_whitespace())
            .collect();
        // Failed logins report only the code: the server's text may echo the exchange.
        let failed =
            |r: &Reply| MessagingError::Transport(format!("smtp login failed ({})", r.code));
        if mechs.contains(&"PLAIN") {
            let blob = B64.encode(format!("\0{user}\0{pass}"));
            let r = self.command(&format!("AUTH PLAIN {blob}")).await?;
            if r.code != 235 {
                return Err(failed(&r));
            }
        } else if mechs.contains(&"LOGIN") {
            let r = self.command("AUTH LOGIN").await?;
            if r.code != 334 {
                return Err(failed(&r));
            }
            let r = self.command(&B64.encode(&user)).await?;
            if r.code != 334 {
                return Err(failed(&r));
            }
            let r = self.command(&B64.encode(&pass)).await?;
            if r.code != 235 {
                return Err(failed(&r));
            }
        } else {
            return Err(
                self.err("smtp: the server offers no login method Rigel supports (PLAIN or LOGIN)")
            );
        }
        Ok(())
    }
}

/// An EHLO argument: a host name or `[address literal]`, nothing that could end the line.
fn check_helo(h: &str) -> Result<()> {
    let ok = !h.is_empty()
        && h.len() <= 255
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'));
    if ok {
        Ok(())
    } else {
        Err(config_err(
            "the EHLO name must be a host name or [address] (letters, digits, . - _ : only)",
        ))
    }
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

async fn tls_wrap(
    cfg: &SmtpConfig,
    tcp: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
) -> Result<Stream> {
    let client = cfg.tls.client_config()?;
    let name = rustls::pki_types::ServerName::try_from(cfg.host.clone())
        .map_err(|_| config_err(format!("`{}` is not a valid server name for TLS", cfg.host)))?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
    let tls = tokio::time::timeout(cfg.timeout, connector.connect(name, tcp))
        .await
        .map_err(|_| MessagingError::Timeout("tls handshake"))?
        .map_err(|e| MessagingError::Transport(format!("smtp tls handshake: {e}")))?;
    Ok(Box::pin(tls))
}

/// Send `email` through the server in `cfg`.
pub async fn send(cfg: &SmtpConfig, email: &Email) -> Result<SmtpReceipt> {
    let built = email.build()?;
    let mut s = open(cfg).await?;
    let r = run(&mut s, &built).await;
    // Politeness only; the outcome is already known.
    let _ = tokio::time::timeout(Duration::from_secs(2), s.command("QUIT")).await;
    r
}

/// Check that the server answers: connect, greeting, EHLO, STARTTLS or TLS as configured,
/// and the login when a user is set; then QUIT. Sends no mail. Returns the server's greeting.
pub async fn check(cfg: &SmtpConfig) -> Result<String> {
    let mut s = open(cfg).await?;
    let r = handshake(&mut s).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), s.command("QUIT")).await;
    r.map(|(greeting, _)| greeting)
}

/// Connect to the server (TLS from the start for `security = tls`), refusing a password
/// over an unencrypted connection to a remote host.
async fn open(cfg: &SmtpConfig) -> Result<Session> {
    check_helo(&cfg.helo)?;
    if cfg.username.is_some() && cfg.security == Security::None && !is_loopback(&cfg.host) {
        return Err(config_err(format!(
            "refusing to send a password to {} without encryption: set security to starttls or tls",
            cfg.host
        )));
    }
    let tcp = tokio::time::timeout(
        cfg.timeout,
        TcpStream::connect((
            cfg.connect_host.as_deref().unwrap_or(cfg.host.as_str()),
            cfg.port,
        )),
    )
    .await
    // Name the server on a timeout too: Windows retries a refused localhost connect for
    // about 2 s, so a server that is not there often ends here, not in the error below.
    .map_err(|_| {
        MessagingError::Transport(format!(
            "smtp connect to {}:{}: no answer in {} s",
            cfg.host,
            cfg.port,
            cfg.timeout.as_secs_f32()
        ))
    })?
    .map_err(|e| {
        MessagingError::Transport(format!("smtp connect to {}:{}: {e}", cfg.host, cfg.port))
    })?;
    let _ = tcp.set_nodelay(true);
    let stream: Stream = if cfg.security == Security::Tls {
        tls_wrap(cfg, tcp).await?
    } else {
        Box::pin(tcp)
    };
    Ok(Session {
        io: BufReader::new(stream),
        cfg: cfg.clone(),
    })
}

/// Greeting, EHLO, STARTTLS when configured, and the login: the server's greeting text and
/// its capabilities.
async fn handshake(s: &mut Session) -> Result<(String, Vec<String>)> {
    let greeting = s.read_reply().await?;
    s.expect(&greeting, &[220], "greeting")?;
    let mut caps = s.ehlo().await?;
    if s.cfg.security == Security::StartTls {
        if !caps.iter().any(|c| c == "STARTTLS") {
            return Err(
                s.err("smtp: the server does not offer STARTTLS; not sending without encryption")
            );
        }
        let r = s.command("STARTTLS").await?;
        s.expect(&r, &[220], "STARTTLS")?;
        // Anything the server sent before the handshake is an injection attempt.
        if !s.io.buffer().is_empty() {
            return Err(s.err("smtp: unexpected data before the TLS handshake"));
        }
        let plain = std::mem::replace(&mut s.io, BufReader::new(Box::pin(tokio::io::duplex(1).0)))
            .into_inner();
        let cfg = s.cfg.clone();
        s.io = BufReader::new(tls_wrap(&cfg, plain).await?);
        caps = s.ehlo().await?;
    }
    s.authenticate(&caps).await?;
    Ok((greeting.text(), caps))
}

async fn run(s: &mut Session, built: &Built) -> Result<SmtpReceipt> {
    let (_, caps) = handshake(s).await?;
    if let Some(max) = caps
        .iter()
        .find_map(|c| c.strip_prefix("SIZE "))
        .and_then(|n| n.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        && built.data.len() > max
    {
        return Err(s.err(format!(
            "smtp: the message is {} but the server accepts at most {}",
            human_bytes(built.data.len()),
            human_bytes(max)
        )));
    }

    let r = s
        .command(&format!("MAIL FROM:<{}>", built.envelope_from))
        .await?;
    s.expect(&r, &[250], "MAIL FROM")?;
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    for rcpt in &built.recipients {
        let r = s.command(&format!("RCPT TO:<{rcpt}>")).await?;
        if matches!(r.code, 250 | 251) {
            accepted.push(rcpt.clone());
        } else {
            rejected.push((rcpt.clone(), format!("{} {}", r.code, r.text())));
        }
    }
    if accepted.is_empty() {
        let why = rejected
            .iter()
            .map(|(a, w)| format!("{a}: {w}"))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(s.err(format!("smtp: every recipient was refused ({why})")));
    }
    let r = s.command("DATA").await?;
    s.expect(&r, &[354], "DATA")?;
    s.write(&dot_stuff(&built.data)).await?;
    let r = s.read_reply().await?;
    s.expect(&r, &[250], "end of message")?;
    Ok(SmtpReceipt {
        accepted,
        rejected,
        message_id: built.message_id.clone(),
        reply: format!("{} {}", r.code, r.text()),
        size: built.data.len(),
    })
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_more;
#[cfg(test)]
mod tests_tls;
