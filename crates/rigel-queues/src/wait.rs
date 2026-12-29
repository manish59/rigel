//! Protocol-neutral messages and the `wait_for_message` assertion helper.
//!
//! Any client that can hand out messages one at a time implements [`MessageSource`]
//! (Redis subscriptions, SQS, Pub/Sub and Service Bus here; MQTT, AMQP and NATS in
//! `rigel-messaging` plug in the same way). [`wait_for_message`] then returns the first
//! message matching a [`MessageFilter`], or a [`WaitError`] on timeout.
//!
//! Cloud queues (SQS, Pub/Sub, Service Bus) have no true peek: every receive hides the
//! message from the app's own consumers and raises its receive or delivery count. So a
//! wait ends with [`MessageSource::settle`]: the queue consumer removes only the match
//! (when it was asked to take it) and releases every other message it holds at once
//! (ADR 0024).

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use serde::Serialize;
use serde_json::Value;
use thiserror::Error;
use tokio::time::Instant;

/// One message from any queue, topic or stream.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Message {
    /// Where it came from: channel, queue URL, subscription or stream name.
    pub source: String,
    /// Backend message id (SQS MessageId, stream entry id, ...), when there is one.
    pub id: Option<String>,
    /// Routing or ordering key (Pub/Sub ordering key, stream entry id, ...), when there is one.
    pub key: Option<String>,
    /// Message body.
    #[serde(serialize_with = "ser_body")]
    pub body: Bytes,
    /// Headers, attributes or properties, in arrival order.
    pub headers: Vec<(String, String)>,
    /// Typed attributes exactly as the backend sent them (SQS `MessageAttributes`: data type
    /// and string or base64 binary value), so a redrive can copy them unchanged.
    #[serde(skip)]
    pub typed_attributes: Vec<(String, Value)>,
    /// Handle needed to acknowledge or delete the message (receipt handle, ack id, lock token).
    #[serde(skip)]
    pub ack: Option<String>,
}

fn ser_body<S: serde::Serializer>(b: &Bytes, s: S) -> Result<S::Ok, S::Error> {
    match std::str::from_utf8(b) {
        Ok(t) => s.serialize_str(t),
        Err(_) => s.serialize_str(&format!("base64:{}", crate::b64(b))),
    }
}

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Message")
            .field("source", &self.source)
            .field("id", &self.id)
            .field("key", &self.key)
            .field("body_len", &self.body.len())
            .field(
                "headers",
                &self.headers.iter().map(|h| &h.0).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Message {
    /// A message with just a source and a body.
    pub fn new(source: impl Into<String>, body: impl Into<Bytes>) -> Self {
        Self {
            source: source.into(),
            id: None,
            key: None,
            body: body.into(),
            headers: Vec::new(),
            typed_attributes: Vec::new(),
            ack: None,
        }
    }

    /// The body as UTF-8 text (lossy).
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    /// First header value with this name (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// A boxed, sendable future (keeps [`MessageSource`] usable as `dyn`).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Something that yields messages one at a time. Implement this to plug a new protocol
/// into [`wait_for_message`] (and later `pm.messages.waitFor`).
pub trait MessageSource: Send {
    /// The next message. Resolves to `Ok(None)` when the source has ended. Must be
    /// cancel-safe: [`wait_for_message`] drops the future when the deadline passes, and no
    /// message may be lost when that happens.
    fn next_message(&mut self) -> BoxFuture<'_, Result<Option<Message>>>;

    /// Called once when a [`wait_for_message`] ends: with the match, or `None` when the
    /// wait failed. Queue consumers delete (ack, complete) the match if they take it and
    /// release every other message they hold. The default does nothing.
    fn settle(&mut self, matched: Option<&Message>) -> BoxFuture<'_, Result<()>> {
        let _ = matched;
        Box::pin(async { Ok(()) })
    }
}

/// Messages read by an explicit "Receive N" action on a cloud queue, after they were
/// released back to the queue (never deleted).
#[derive(Debug, Default)]
pub struct Browsed {
    /// The messages, in receive order.
    pub messages: Vec<Message>,
    /// Why some messages could not be released (they stay hidden until their visibility
    /// timeout or lock expires). `None` when every message was released.
    pub release_error: Option<String>,
    /// A receive that failed after some messages were already read (they were released).
    pub receive_error: Option<String>,
}

/// Most messages one "Receive N" action reads.
pub const MAX_BROWSE: u32 = 50;

/// How long a release may take before it is reported as failed.
pub(crate) const RELEASE_TIMEOUT: Duration = Duration::from_secs(10);

impl MessageSource for tokio::sync::mpsc::Receiver<Message> {
    fn next_message(&mut self) -> BoxFuture<'_, Result<Option<Message>>> {
        Box::pin(async move { Ok(self.recv().await) })
    }
}

/// A source backed by a request/response API that returns batches (SQS, Pub/Sub, Service Bus).
pub trait BatchReceive: Send {
    /// Fetch up to one batch, waiting at most `wait` on the server (long poll). An empty
    /// batch means nothing arrived yet.
    fn receive_batch(&mut self, wait: Duration) -> BoxFuture<'_, Result<Vec<Message>>>;

    /// See [`MessageSource::settle`]. The default does nothing.
    fn settle(&mut self, matched: Option<&Message>) -> BoxFuture<'_, Result<()>> {
        let _ = matched;
        Box::pin(async { Ok(()) })
    }

    /// `true` when [`Self::settle`] releases messages still buffered and unread, so the
    /// buffer must be dropped (they will be received again). Queue consumers say yes;
    /// stream readers keep their buffer.
    fn releases_unread(&self) -> bool {
        false
    }
}

/// Adapts a [`BatchReceive`] into a [`MessageSource`], buffering each batch.
pub struct BatchSource<R> {
    inner: R,
    buf: VecDeque<Message>,
    wait: Duration,
}

impl<R: BatchReceive> BatchSource<R> {
    /// Wraps `inner`; each underlying call long-polls for `wait`.
    pub fn new(inner: R, wait: Duration) -> Self {
        Self {
            inner,
            buf: VecDeque::new(),
            wait,
        }
    }
}

impl<R: BatchReceive> MessageSource for BatchSource<R> {
    fn next_message(&mut self) -> BoxFuture<'_, Result<Option<Message>>> {
        Box::pin(async move {
            loop {
                if let Some(m) = self.buf.pop_front() {
                    return Ok(Some(m));
                }
                // Cancel-safety: a dropped future here loses only an in-flight request,
                // and the messages it would have returned stay unacknowledged server-side.
                let batch = self.inner.receive_batch(self.wait).await?;
                self.buf.extend(batch);
            }
        })
    }

    fn settle(&mut self, matched: Option<&Message>) -> BoxFuture<'_, Result<()>> {
        if self.inner.releases_unread() {
            self.buf.clear();
        }
        self.inner.settle(matched)
    }
}

/// Conditions a message must satisfy. Every condition that is set must match.
#[derive(Debug, Clone, Default)]
pub struct MessageFilter {
    /// Message key equals this.
    pub key: Option<String>,
    /// Body (as text) contains this substring.
    pub body_contains: Option<String>,
    /// Body is JSON and the value at this path equals the given value. Paths look like
    /// `$.order.items[0].sku` (`$` optional; also `a.b`, `["a b"]`).
    pub json_path: Option<(String, Value)>,
    /// A header with this name exists and, if a value is given, equals it.
    pub header: Option<(String, Option<String>)>,
    /// A header with this name exists and its value contains this text.
    pub header_contains: Option<(String, String)>,
    /// Message key matches this regular expression (unanchored; no key never matches).
    pub key_regex: Option<regex::Regex>,
    /// Body (as text) matches this regular expression (unanchored).
    pub body_regex: Option<regex::Regex>,
}

impl MessageFilter {
    /// A filter that matches every message.
    pub fn any() -> Self {
        Self::default()
    }

    /// Whether `m` satisfies every condition.
    pub fn matches(&self, m: &Message) -> bool {
        if let Some(k) = &self.key
            && m.key.as_deref() != Some(k.as_str())
        {
            return false;
        }
        if let Some(s) = &self.body_contains
            && !m.text().contains(s.as_str())
        {
            return false;
        }
        if let Some((path, want)) = &self.json_path {
            let Ok(doc) = serde_json::from_slice::<Value>(&m.body) else {
                return false;
            };
            if json_at(&doc, path).as_ref() != Some(want) {
                return false;
            }
        }
        if let Some((name, want)) = &self.header {
            match (m.header(name), want) {
                (None, _) => return false,
                (Some(have), Some(w)) if have != w => return false,
                _ => {}
            }
        }
        if let Some((name, part)) = &self.header_contains
            && !m.header(name).is_some_and(|v| v.contains(part.as_str()))
        {
            return false;
        }
        if let Some(re) = &self.key_regex
            && !m.key.as_deref().is_some_and(|k| re.is_match(k))
        {
            return false;
        }
        if let Some(re) = &self.body_regex
            && !re.is_match(&m.text())
        {
            return false;
        }
        true
    }
}

/// Compile a user-supplied regular expression for a message filter. The size limit keeps a
/// hostile or careless pattern from using much memory; the `regex` crate never backtracks.
pub fn compile_match_regex(what: &str, pattern: &str) -> Result<regex::Regex> {
    regex::RegexBuilder::new(pattern)
        .size_limit(1 << 20)
        .build()
        .map_err(|e| anyhow::anyhow!("{what} is not a valid regular expression: {e}"))
}

/// Evaluate a simple path (`$.a.b[0]`, `a["b c"]`) against `doc`.
pub fn json_at(doc: &Value, path: &str) -> Option<Value> {
    let p = path.trim();
    let p = p.strip_prefix('$').unwrap_or(p);
    let b = p.as_bytes();
    let mut cur = doc;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'.' => {
                let start = i + 1;
                let mut end = start;
                while end < b.len() && b[end] != b'.' && b[end] != b'[' {
                    end += 1;
                }
                if end == start {
                    return None;
                }
                cur = cur.get(&p[start..end])?;
                i = end;
            }
            b'[' => {
                let close = p[i..].find(']')? + i;
                let inner = p[i + 1..close].trim();
                if let Some(q) = inner
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .or_else(|| inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                {
                    cur = cur.get(q)?;
                } else {
                    cur = cur.get(inner.parse::<usize>().ok()?)?;
                }
                i = close + 1;
            }
            _ if i == 0 => {
                let mut end = 0;
                while end < b.len() && b[end] != b'.' && b[end] != b'[' {
                    end += 1;
                }
                cur = cur.get(&p[..end])?;
                i = end;
            }
            _ => return None,
        }
    }
    Some(cur.clone())
}

/// Why [`wait_for_message`] returned without a match.
#[derive(Debug, Error)]
pub enum WaitError {
    /// The deadline passed.
    #[error("timed out after {waited:?} waiting for a matching message ({seen} others seen)")]
    Timeout {
        /// How long it waited.
        waited: Duration,
        /// Messages received that did not match.
        seen: usize,
    },
    /// The source ended first.
    #[error("message source ended before a match ({seen} messages seen)")]
    Ended {
        /// Messages received that did not match.
        seen: usize,
    },
    /// The source failed.
    #[error("message source failed: {0:#}")]
    Source(anyhow::Error),
}

/// Wait up to `timeout` for the first message from `source` that satisfies `filter`.
/// Non-matching messages are counted and skipped. On streams and topics they are gone for
/// this wait; cloud queue consumers release them when the wait ends
/// ([`MessageSource::settle`]), so they stay on the queue for the app.
pub async fn wait_for_message(
    source: &mut dyn MessageSource,
    filter: &MessageFilter,
    timeout: Duration,
) -> Result<Message, WaitError> {
    let start = Instant::now();
    let deadline = start + timeout;
    let mut seen = 0usize;
    let out = loop {
        match tokio::time::timeout_at(deadline, source.next_message()).await {
            Err(_) => {
                break Err(WaitError::Timeout {
                    waited: start.elapsed(),
                    seen,
                });
            }
            Ok(Err(e)) => break Err(WaitError::Source(e)),
            Ok(Ok(None)) => break Err(WaitError::Ended { seen }),
            Ok(Ok(Some(m))) => {
                if filter.matches(&m) {
                    break Ok(m);
                }
                seen += 1;
            }
        }
    };
    let settled = tokio::time::timeout(RELEASE_TIMEOUT, source.settle(out.as_ref().ok()))
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out releasing received messages")));
    match (out, settled) {
        // A failed source stays the error to report; a failed release is secondary.
        (Err(e @ WaitError::Source(_)), _) => Err(e),
        (_, Err(e)) => Err(WaitError::Source(e.context(
            "releasing the received messages failed (they stay hidden until their visibility timeout or lock expires)",
        ))),
        (out, Ok(())) => out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(body: &str) -> Message {
        Message::new("s", body.to_owned())
    }

    #[test]
    fn json_paths() {
        let d = json!({"a": {"b": [10, {"c": "x"}]}, "k y": 1});
        assert_eq!(json_at(&d, "$.a.b[0]"), Some(json!(10)));
        assert_eq!(json_at(&d, "a.b[1].c"), Some(json!("x")));
        assert_eq!(json_at(&d, "$[\"k y\"]"), Some(json!(1)));
        assert_eq!(json_at(&d, "$.a.zzz"), None);
        assert_eq!(json_at(&d, "$.a.b[9]"), None);
        assert_eq!(json_at(&d, "$"), Some(d.clone()));
    }

    #[test]
    fn filter_combines_conditions() {
        let mut m = msg(r#"{"order":{"id":7},"ok":true}"#);
        m.key = Some("k1".into());
        m.headers.push(("Type".into(), "created".into()));
        let f = MessageFilter {
            key: Some("k1".into()),
            body_contains: Some("order".into()),
            json_path: Some(("$.order.id".into(), json!(7))),
            header: Some(("type".into(), Some("created".into()))),
            ..Default::default()
        };
        assert!(f.matches(&m));
        let mut g = f.clone();
        g.header = Some(("type".into(), Some("deleted".into())));
        assert!(!g.matches(&m));
        g = f.clone();
        g.json_path = Some(("$.order.id".into(), json!(8)));
        assert!(!g.matches(&m));
        assert!(
            !MessageFilter {
                key: Some("z".into()),
                ..Default::default()
            }
            .matches(&m)
        );
        assert!(
            !MessageFilter {
                json_path: Some(("$.a".into(), json!(1))),
                ..Default::default()
            }
            .matches(&msg("not json"))
        );
        assert!(MessageFilter::any().matches(&msg("anything")));
    }

    #[test]
    fn header_contains_and_regex_filters() {
        let mut m = msg("order 17 created");
        m.key = Some("order-17".into());
        m.headers.push(("Type".into(), "order.created.v2".into()));
        let ok = MessageFilter {
            header_contains: Some(("type".into(), "created".into())),
            key_regex: Some(compile_match_regex("k", r"^order-\d+$").unwrap()),
            body_regex: Some(compile_match_regex("b", r"order \d+ (created|updated)").unwrap()),
            ..Default::default()
        };
        assert!(ok.matches(&m));
        let no_header = MessageFilter {
            header_contains: Some(("type".into(), "deleted".into())),
            ..Default::default()
        };
        assert!(!no_header.matches(&m));
        let bad_key = MessageFilter {
            key_regex: Some(compile_match_regex("k", r"^cart-").unwrap()),
            ..Default::default()
        };
        assert!(!bad_key.matches(&m));
        // A message without a key never matches a key regex.
        assert!(!bad_key.matches(&msg("x")));
        assert!(compile_match_regex("body regex", "(").is_err());
    }

    #[tokio::test]
    async fn returns_first_match_and_counts_skipped() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        for b in ["a", "b", "hit", "later"] {
            tx.send(msg(b)).await.unwrap();
        }
        let f = MessageFilter {
            body_contains: Some("hit".into()),
            ..Default::default()
        };
        let m = wait_for_message(&mut rx, &f, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(m.text(), "hit");
        // The message after the match is still there.
        assert_eq!(rx.recv().await.unwrap().text(), "later");
    }

    #[tokio::test]
    async fn times_out_and_reports_ended() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        tx.send(msg("x")).await.unwrap();
        let f = MessageFilter {
            body_contains: Some("nope".into()),
            ..Default::default()
        };
        let e = wait_for_message(&mut rx, &f, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(e, WaitError::Timeout { seen: 1, .. }), "{e}");
        drop(tx);
        let e = wait_for_message(&mut rx, &f, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert!(matches!(e, WaitError::Ended { seen: 0 }), "{e}");
    }

    struct Batches(Vec<Vec<Message>>);
    impl BatchReceive for Batches {
        fn receive_batch(&mut self, _w: Duration) -> BoxFuture<'_, Result<Vec<Message>>> {
            Box::pin(async move {
                if self.0.is_empty() {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                }
                Ok(self.0.remove(0))
            })
        }
    }

    #[tokio::test]
    async fn batch_source_flattens_batches() {
        let mut s = BatchSource::new(
            Batches(vec![vec![msg("1"), msg("2")], vec![msg("target")]]),
            Duration::from_secs(1),
        );
        let f = MessageFilter {
            body_contains: Some("target".into()),
            ..Default::default()
        };
        let m = wait_for_message(&mut s, &f, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(m.text(), "target");
        let e = wait_for_message(&mut s, &f, Duration::from_millis(30))
            .await
            .unwrap_err();
        assert!(matches!(e, WaitError::Timeout { .. }));
    }
}
