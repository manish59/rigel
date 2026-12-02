//! A minimal SMTP receiver that stores mail and never relays it.
//!
//! Supported: EHLO/HELO, MAIL FROM (with `SIZE=`), RCPT TO, DATA (dot
//! unstuffing, size limit), RSET, NOOP, VRFY, QUIT and `AUTH PLAIN|LOGIN`
//! (accepts any credentials). STARTTLS is not supported; clients must connect
//! without TLS (disable TLS verification / STARTTLS in the app under test).

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine;
use regex::Regex;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use crate::mime::parse_mail;
use crate::model::{Payload, run_id_from_address};
use crate::store::CaptureStore;

const MAX_RCPT: usize = 100;
const MAX_LINE: u64 = 8192;

/// Failures to inject, for testing an application's retry logic.
#[derive(Debug, Clone)]
pub struct Faults {
    /// Reject `RCPT TO` addresses matching this pattern.
    pub reject_rcpt: Option<Regex>,
    /// Reply code for a rejected recipient (5xx permanent, 4xx temporary).
    pub reject_code: u16,
    /// Wait this long before answering the end of DATA.
    pub delay: Duration,
    /// Answer `451` (temporary failure) to the first N messages and drop them.
    pub tempfail_first: usize,
}

impl Default for Faults {
    fn default() -> Self {
        Self {
            reject_rcpt: None,
            reject_code: 550,
            delay: Duration::ZERO,
            tempfail_first: 0,
        }
    }
}

/// SMTP server settings.
#[derive(Debug, Clone)]
pub struct SmtpConfig {
    /// Largest accepted message in bytes (`552` beyond it).
    pub max_message_bytes: usize,
    /// Name announced in the greeting.
    pub hostname: String,
    /// Fault simulation.
    pub faults: Faults,
}

impl Default for SmtpConfig {
    fn default() -> Self {
        Self {
            max_message_bytes: 10 * 1024 * 1024,
            hostname: "rigel.capture".into(),
            faults: Faults::default(),
        }
    }
}

/// A running server; dropping it stops accepting connections.
pub struct ServerHandle {
    /// The address actually bound (useful with port 0).
    pub local_addr: SocketAddr,
    task: JoinHandle<()>,
}

impl ServerHandle {
    pub(crate) fn new(local_addr: SocketAddr, task: JoinHandle<()>) -> Self {
        Self { local_addr, task }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Shared {
    store: Arc<CaptureStore>,
    cfg: SmtpConfig,
    messages_seen: AtomicUsize,
}

/// Bind `addr` and serve SMTP into `store`.
pub async fn serve_smtp(
    addr: SocketAddr,
    store: Arc<CaptureStore>,
    cfg: SmtpConfig,
) -> std::io::Result<ServerHandle> {
    let listener = TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;
    let shared = Arc::new(Shared {
        store,
        cfg,
        messages_seen: AtomicUsize::new(0),
    });
    let task = tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let shared = shared.clone();
            tokio::spawn(async move {
                // A broken connection is the client's problem.
                let _ = session(sock, shared).await;
            });
        }
    });
    Ok(ServerHandle::new(local_addr, task))
}

/// Read one line (including the terminator). `Ok(None)` at EOF.
async fn read_line<R: AsyncBufReadExt + Unpin>(
    r: &mut R,
    buf: &mut Vec<u8>,
) -> std::io::Result<Option<()>> {
    buf.clear();
    let n = r.take(MAX_LINE).read_until(b'\n', buf).await?;
    if n == 0 {
        return Ok(None);
    }
    if !buf.ends_with(b"\n") && n as u64 >= MAX_LINE {
        return Err(std::io::Error::other("line too long"));
    }
    Ok(Some(()))
}

fn trim_eol(b: &[u8]) -> &[u8] {
    let b = b.strip_suffix(b"\n").unwrap_or(b);
    b.strip_suffix(b"\r").unwrap_or(b)
}

/// `<addr>` or bare `addr` after the `FROM:` / `TO:` keyword.
fn path_arg(rest: &str) -> Option<String> {
    let rest = rest.trim();
    if let Some(inner) = rest.strip_prefix('<') {
        let end = inner.find('>')?;
        return Some(inner[..end].trim().to_owned());
    }
    rest.split_whitespace().next().map(str::to_owned)
}

async fn session(sock: TcpStream, sh: Arc<Shared>) -> std::io::Result<()> {
    let (rd, mut wr) = sock.into_split();
    let mut rd = BufReader::new(rd);
    let host = sh.cfg.hostname.clone();
    wr.write_all(format!("220 {host} Rigel capture ESMTP ready\r\n").as_bytes())
        .await?;
    let mut line = Vec::new();
    let mut from: Option<String> = None;
    let mut rcpts: Vec<String> = Vec::new();
    loop {
        if read_line(&mut rd, &mut line).await?.is_none() {
            return Ok(());
        }
        let text = String::from_utf8_lossy(trim_eol(&line)).into_owned();
        let upper = text.to_ascii_uppercase();
        let verb = upper.split_whitespace().next().unwrap_or("");
        match verb {
            "EHLO" => {
                let size = sh.cfg.max_message_bytes;
                wr.write_all(
                    format!(
                        "250-{host}\r\n250-SIZE {size}\r\n250-8BITMIME\r\n250 AUTH PLAIN LOGIN\r\n"
                    )
                    .as_bytes(),
                )
                .await?;
            }
            "HELO" => wr.write_all(format!("250 {host}\r\n").as_bytes()).await?,
            "MAIL" => {
                let Some(rest) = upper.strip_prefix("MAIL FROM:") else {
                    wr.write_all(b"501 Syntax: MAIL FROM:<address>\r\n").await?;
                    continue;
                };
                if let Some(declared) = rest
                    .split_whitespace()
                    .find_map(|p| p.strip_prefix("SIZE="))
                    .and_then(|n| n.parse::<usize>().ok())
                    && declared > sh.cfg.max_message_bytes
                {
                    wr.write_all(b"552 Message size exceeds fixed maximum\r\n")
                        .await?;
                    continue;
                }
                // Keep the address's original case.
                let orig = &text["MAIL FROM:".len()..];
                from = path_arg(orig);
                rcpts.clear();
                if from.is_some() {
                    wr.write_all(b"250 OK\r\n").await?;
                } else {
                    wr.write_all(b"501 Bad sender address\r\n").await?;
                }
            }
            "RCPT" => {
                if from.is_none() {
                    wr.write_all(b"503 Need MAIL before RCPT\r\n").await?;
                    continue;
                }
                if !upper.starts_with("RCPT TO:") {
                    wr.write_all(b"501 Syntax: RCPT TO:<address>\r\n").await?;
                    continue;
                }
                let Some(addr) = path_arg(&text["RCPT TO:".len()..]).filter(|a| !a.is_empty())
                else {
                    wr.write_all(b"501 Bad recipient address\r\n").await?;
                    continue;
                };
                if sh
                    .cfg
                    .faults
                    .reject_rcpt
                    .as_ref()
                    .is_some_and(|re| re.is_match(&addr))
                {
                    let code = sh.cfg.faults.reject_code;
                    wr.write_all(format!("{code} Recipient rejected by fault rule\r\n").as_bytes())
                        .await?;
                } else if rcpts.len() >= MAX_RCPT {
                    wr.write_all(b"452 Too many recipients\r\n").await?;
                } else {
                    rcpts.push(addr);
                    wr.write_all(b"250 OK\r\n").await?;
                }
            }
            "DATA" => {
                let Some(sender) = from.clone().filter(|_| !rcpts.is_empty()) else {
                    wr.write_all(b"503 Need MAIL and RCPT before DATA\r\n")
                        .await?;
                    continue;
                };
                wr.write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                    .await?;
                let (data, too_big) = read_data(&mut rd, sh.cfg.max_message_bytes).await?;
                from = None;
                let to = std::mem::take(&mut rcpts);
                if too_big {
                    wr.write_all(b"552 Message size exceeds fixed maximum\r\n")
                        .await?;
                    continue;
                }
                if !sh.cfg.faults.delay.is_zero() {
                    tokio::time::sleep(sh.cfg.faults.delay).await;
                }
                let n = sh.messages_seen.fetch_add(1, Ordering::SeqCst);
                if n < sh.cfg.faults.tempfail_first {
                    wr.write_all(b"451 Temporary failure, try again later\r\n")
                        .await?;
                    continue;
                }
                let parsed = tokio::task::spawn_blocking(move || {
                    let mail = parse_mail(&data, &sender, &to);
                    (mail, to)
                })
                .await
                .map_err(std::io::Error::other)?;
                let (mail, to) = parsed;
                let run_id = to.iter().find_map(|a| run_id_from_address(a)).or_else(|| {
                    mail.headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("x-rigel-run-id"))
                        .map(|(_, v)| v.trim().to_owned())
                });
                let item = sh.store.insert(run_id, Payload::Mail(Box::new(mail)));
                wr.write_all(format!("250 OK queued as {}\r\n", item.id).as_bytes())
                    .await?;
            }
            "RSET" => {
                from = None;
                rcpts.clear();
                wr.write_all(b"250 OK\r\n").await?;
            }
            "NOOP" => wr.write_all(b"250 OK\r\n").await?,
            "VRFY" => {
                wr.write_all(b"252 Cannot VRFY user, but will accept message\r\n")
                    .await?;
            }
            "QUIT" => {
                wr.write_all(b"221 Bye\r\n").await?;
                return Ok(());
            }
            "AUTH" => auth(&mut rd, &mut wr, &text).await?,
            "STARTTLS" => {
                wr.write_all(b"502 STARTTLS is not supported by the capture server\r\n")
                    .await?;
            }
            "" => wr.write_all(b"500 Empty command\r\n").await?,
            _ => wr.write_all(b"500 Command not recognized\r\n").await?,
        }
    }
}

async fn auth<R, W>(rd: &mut R, wr: &mut W, text: &str) -> std::io::Result<()>
where
    R: AsyncBufReadExt + Unpin,
    W: AsyncWriteExt + Unpin,
{
    let mut parts = text.split_whitespace().skip(1);
    let b64 = base64::engine::general_purpose::STANDARD;
    match parts.next().map(str::to_ascii_uppercase).as_deref() {
        Some("PLAIN") => {
            if parts.next().is_none() {
                wr.write_all(b"334 \r\n").await?;
                let mut l = Vec::new();
                if read_line(rd, &mut l).await?.is_none() {
                    return Ok(());
                }
            }
            wr.write_all(b"235 Authentication successful\r\n").await
        }
        Some("LOGIN") => {
            let mut l = Vec::new();
            // Username (may arrive inline), then password.
            if parts.next().is_none() {
                wr.write_all(format!("334 {}\r\n", b64.encode("Username:")).as_bytes())
                    .await?;
                if read_line(rd, &mut l).await?.is_none() {
                    return Ok(());
                }
            }
            wr.write_all(format!("334 {}\r\n", b64.encode("Password:")).as_bytes())
                .await?;
            if read_line(rd, &mut l).await?.is_none() {
                return Ok(());
            }
            wr.write_all(b"235 Authentication successful\r\n").await
        }
        _ => {
            wr.write_all(b"504 Unrecognized authentication type\r\n")
                .await
        }
    }
}

/// Read the DATA section until the lone `.`; returns the unstuffed message and
/// whether it exceeded `max` (in which case the rest is discarded).
async fn read_data<R: AsyncBufReadExt + Unpin>(
    rd: &mut R,
    max: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut data = Vec::new();
    let mut too_big = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        // Lines are read in bounded pieces so a newline-free flood cannot grow memory.
        let n = rd.take(MAX_LINE).read_until(b'\n', &mut line).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        if trim_eol(&line) == b"." && line.ends_with(b"\n") {
            return Ok((data, too_big));
        }
        if too_big {
            continue;
        }
        let at_line_start = data.is_empty() || data.ends_with(b"\n");
        let slice: &[u8] = if at_line_start && line.starts_with(b"..") {
            &line[1..]
        } else {
            &line
        };
        if data.len() + slice.len() > max {
            too_big = true;
            data = Vec::new();
            continue;
        }
        data.extend_from_slice(slice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_args() {
        assert_eq!(path_arg("<a@b.c> SIZE=5").as_deref(), Some("a@b.c"));
        assert_eq!(path_arg("<>").as_deref(), Some(""));
        assert_eq!(path_arg(" a@b.c").as_deref(), Some("a@b.c"));
        assert_eq!(path_arg("<a@b"), None);
    }
}
