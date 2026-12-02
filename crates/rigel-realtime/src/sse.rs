//! Server-Sent Events: a streaming, spec-compliant parser and a client that
//! reconnects with `Last-Event-ID`.

use std::collections::VecDeque;
use std::time::Duration;

use crate::{RealtimeError, Result};

/// A dispatched SSE event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// Event type (`message` when unspecified).
    pub event: String,
    /// Data lines joined with `\n`.
    pub data: String,
    /// The last event ID in effect (persists across events).
    pub id: Option<String>,
    /// A `retry:` value seen in this event block (milliseconds).
    pub retry: Option<u64>,
}

/// Something the parser produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseItem {
    /// An event.
    Event(SseEvent),
    /// A comment line (text after the colon, without one leading space).
    Comment(String),
}

/// Incremental SSE parser. Feed it arbitrary byte chunks.
#[derive(Debug, Default)]
pub struct SseParser {
    line: Vec<u8>,
    last_cr: bool,
    started: bool,
    data: String,
    has_data: bool,
    event: String,
    retry_in_block: Option<u64>,
    last_id: Option<String>,
    retry_ms: Option<u64>,
}

impl SseParser {
    /// New parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// The last event ID seen (for `Last-Event-ID` on reconnect).
    pub fn last_event_id(&self) -> Option<&str> {
        self.last_id.as_deref()
    }

    /// The most recent `retry:` value (milliseconds), if any.
    pub fn retry_ms(&self) -> Option<u64> {
        self.retry_ms
    }

    /// Feed bytes, returning items completed by them.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<SseItem> {
        let mut out = Vec::new();
        for &b in chunk {
            if self.last_cr {
                self.last_cr = false;
                if b == b'\n' {
                    continue;
                }
            }
            match b {
                b'\r' => {
                    self.last_cr = true;
                    self.end_line(&mut out);
                }
                b'\n' => self.end_line(&mut out),
                _ => self.line.push(b),
            }
        }
        out
    }

    fn end_line(&mut self, out: &mut Vec<SseItem>) {
        let raw = std::mem::take(&mut self.line);
        let mut bytes = raw.as_slice();
        if !self.started {
            self.started = true;
            if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
                bytes = rest;
            }
        }
        let line = String::from_utf8_lossy(bytes);
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        if let Some(c) = line.strip_prefix(':') {
            out.push(SseItem::Comment(
                c.strip_prefix(' ').unwrap_or(c).to_owned(),
            ));
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (&*line, ""),
        };
        match field {
            "event" => self.event = value.to_owned(),
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            "id" if !value.contains('\0') => self.last_id = Some(value.to_owned()),
            "retry" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                if let Ok(n) = value.parse::<u64>() {
                    self.retry_ms = Some(n);
                    self.retry_in_block = Some(n);
                }
            }
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut Vec<SseItem>) {
        let retry = self.retry_in_block.take();
        let event = std::mem::take(&mut self.event);
        if !self.has_data {
            return;
        }
        self.has_data = false;
        out.push(SseItem::Event(SseEvent {
            event: if event.is_empty() {
                "message".into()
            } else {
                event
            },
            data: std::mem::take(&mut self.data),
            id: self.last_id.clone(),
            retry,
        }));
    }
}

/// SSE connection options.
#[derive(Debug, Clone)]
pub struct SseOptions {
    /// Request headers.
    pub headers: Vec<(String, String)>,
    /// Skip TLS verification.
    pub insecure: bool,
    /// Reconnect when the stream ends or fails.
    pub reconnect: bool,
    /// Give up after this many consecutive failed attempts (None = never).
    pub max_retries: Option<u32>,
    /// Reconnect delay when the server sent no `retry:`.
    pub default_retry: Duration,
    /// Initial `Last-Event-ID`.
    pub last_event_id: Option<String>,
    /// Connect timeout.
    pub connect_timeout: Duration,
}

impl Default for SseOptions {
    fn default() -> Self {
        Self {
            headers: vec![],
            insecure: false,
            reconnect: true,
            max_retries: Some(5),
            default_retry: Duration::from_millis(3000),
            last_event_id: None,
            connect_timeout: Duration::from_secs(10),
        }
    }
}

/// A pull-based SSE stream with automatic reconnection.
pub struct SseStream {
    client: reqwest::Client,
    url: String,
    opts: SseOptions,
    parser: SseParser,
    resp: Option<reqwest::Response>,
    queue: VecDeque<SseItem>,
    failures: u32,
    ever_connected: bool,
    reconnects: u32,
}

impl SseStream {
    /// Build a stream; no I/O happens until [`SseStream::next`].
    pub fn new(url: &str, opts: SseOptions) -> Result<Self> {
        let client = reqwest::Client::builder()
            .danger_accept_invalid_certs(opts.insecure)
            .connect_timeout(opts.connect_timeout)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .map_err(|e| RealtimeError::Transport(e.to_string()))?;
        let mut parser = SseParser::new();
        parser.last_id = opts.last_event_id.clone();
        Ok(Self {
            client,
            url: url.to_owned(),
            opts,
            parser,
            resp: None,
            queue: VecDeque::new(),
            failures: 0,
            ever_connected: false,
            reconnects: 0,
        })
    }

    /// Number of times the stream has reconnected.
    pub fn reconnects(&self) -> u32 {
        self.reconnects
    }

    /// The last event ID seen.
    pub fn last_event_id(&self) -> Option<&str> {
        self.parser.last_event_id()
    }

    async fn connect(&mut self) -> Result<()> {
        let mut rb = self
            .client
            .get(&self.url)
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-cache");
        for (k, v) in &self.opts.headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        if let Some(id) = self.parser.last_event_id() {
            rb = rb.header("Last-Event-ID", id);
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| RealtimeError::Transport(format!("SSE connect failed: {e}")))?;
        let status = resp.status();
        if status.as_u16() == 204 {
            return Err(RealtimeError::Closed);
        }
        if status != reqwest::StatusCode::OK {
            return Err(RealtimeError::Invalid(format!(
                "SSE server returned HTTP {status}"
            )));
        }
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !ct.starts_with("text/event-stream") {
            return Err(RealtimeError::Invalid(format!(
                "SSE server sent content-type {ct:?}, expected text/event-stream"
            )));
        }
        self.resp = Some(resp);
        if self.ever_connected {
            self.reconnects += 1;
        }
        self.ever_connected = true;
        Ok(())
    }

    /// Next item, `Ok(None)` when the stream ended for good, or an error
    /// when connecting failed and reconnecting is off or exhausted.
    pub async fn next(&mut self) -> Result<Option<SseItem>> {
        loop {
            if let Some(it) = self.queue.pop_front() {
                if matches!(it, SseItem::Event(_)) {
                    self.failures = 0;
                }
                return Ok(Some(it));
            }
            if self.resp.is_none() {
                if self.ever_connected || self.failures > 0 {
                    let ms = self
                        .parser
                        .retry_ms()
                        .map_or(self.opts.default_retry, Duration::from_millis);
                    tokio::time::sleep(ms).await;
                }
                match self.connect().await {
                    Ok(()) => {}
                    Err(RealtimeError::Closed) => return Ok(None),
                    Err(e @ RealtimeError::Invalid(_)) => return Err(e),
                    Err(e) => {
                        self.failures += 1;
                        if !self.opts.reconnect
                            || self.opts.max_retries.is_some_and(|m| self.failures > m)
                        {
                            return Err(e);
                        }
                        continue;
                    }
                }
            }
            let Some(resp) = self.resp.as_mut() else {
                continue;
            };
            match resp.chunk().await {
                Ok(Some(chunk)) => self.queue.extend(self.parser.feed(&chunk)),
                Ok(None) | Err(_) => {
                    self.resp = None;
                    if !self.opts.reconnect {
                        return Ok(None);
                    }
                    self.failures += 1;
                    if self.opts.max_retries.is_some_and(|m| self.failures > m) {
                        return Ok(None);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(chunks: &[&[u8]]) -> (Vec<SseItem>, SseParser) {
        let mut p = SseParser::new();
        let mut v = vec![];
        for c in chunks {
            v.extend(p.feed(c));
        }
        (v, p)
    }

    fn ev(event: &str, data: &str, id: Option<&str>) -> SseItem {
        SseItem::Event(SseEvent {
            event: event.into(),
            data: data.into(),
            id: id.map(Into::into),
            retry: None,
        })
    }

    #[test]
    fn basic_and_multiline_data() {
        let (v, _) = events(&[b"data: a\ndata: b\n\nevent: ping\ndata:x\n\n"]);
        assert_eq!(v, vec![ev("message", "a\nb", None), ev("ping", "x", None)]);
    }

    #[test]
    fn line_endings_and_chunk_splits() {
        let (v, _) = events(&[b"data: one\r", b"\n\r", b"\ndata: two\r\rdata: three\n\n"]);
        assert_eq!(
            v,
            vec![
                ev("message", "one", None),
                ev("message", "two", None),
                ev("message", "three", None)
            ]
        );
    }

    #[test]
    fn split_inside_field_and_utf8() {
        let bytes = "data: h\u{e9}llo\n\n".as_bytes();
        let (a, b) = bytes.split_at(8); // splits the 2-byte char
        let (v, _) = events(&[a, b]);
        assert_eq!(v, vec![ev("message", "h\u{e9}llo", None)]);
    }

    #[test]
    fn comments_bom_and_unknown_fields() {
        let (v, _) = events(&[b"\xEF\xBB\xBF: hi there\nfoo: bar\ndata: x\n\n"]);
        assert_eq!(
            v,
            vec![
                SseItem::Comment("hi there".into()),
                ev("message", "x", None)
            ]
        );
    }

    #[test]
    fn id_persists_and_nul_ignored() {
        let (v, p) = events(&[b"id: 7\ndata: a\n\ndata: b\n\nid: x\0y\ndata: c\n\n"]);
        assert_eq!(
            v,
            vec![
                ev("message", "a", Some("7")),
                ev("message", "b", Some("7")),
                ev("message", "c", Some("7"))
            ]
        );
        assert_eq!(p.last_event_id(), Some("7"));
    }

    #[test]
    fn empty_data_and_no_data_not_dispatched() {
        let (v, _) = events(&[b"event: x\n\ndata\n\ndata:\n\n"]);
        // `data` with no value and `data:` both yield an (empty) data buffer.
        assert_eq!(v, vec![ev("message", "", None), ev("message", "", None)]);
    }

    #[test]
    fn retry_validation() {
        let (v, p) = events(&[b"retry: abc\ndata: a\n\nretry: 1500\ndata: b\n\n"]);
        assert_eq!(p.retry_ms(), Some(1500));
        match &v[1] {
            SseItem::Event(e) => assert_eq!(e.retry, Some(1500)),
            _ => panic!(),
        }
        match &v[0] {
            SseItem::Event(e) => assert_eq!(e.retry, None),
            _ => panic!(),
        }
    }

    #[test]
    fn one_leading_space_only() {
        let (v, _) = events(&[b"data:  two spaces\n\n"]);
        assert_eq!(v, vec![ev("message", " two spaces", None)]);
    }
}
