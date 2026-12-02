//! A bounded, time-stamped message log shared by all protocols.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;

/// Who produced an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// We sent it.
    Sent,
    /// The peer sent it.
    Received,
    /// Local notice (connect, reconnect, close).
    Info,
}

/// What an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// Text frame / event data.
    Text,
    /// Binary frame.
    Binary,
    /// WebSocket ping.
    Ping,
    /// WebSocket pong.
    Pong,
    /// Close frame.
    Close,
    /// Connection lifecycle notice.
    Info,
}

/// Entry content. Binary payloads are reference counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// UTF-8 text.
    Text(String),
    /// Raw bytes.
    Binary(Bytes),
}

impl Payload {
    /// Text view; binary is rendered as lossy UTF-8.
    pub fn to_text_lossy(&self) -> String {
        match self {
            Payload::Text(s) => s.clone(),
            Payload::Binary(b) => String::from_utf8_lossy(b).into_owned(),
        }
    }
}

/// One logged message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// Monotonic sequence number (never reused, even after eviction).
    pub seq: u64,
    /// Milliseconds since the Unix epoch.
    pub ts_ms: u64,
    /// Direction.
    pub dir: Direction,
    /// Kind.
    pub kind: EntryKind,
    /// Content.
    pub payload: Payload,
}

/// Current time in Unix milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

struct Inner {
    entries: VecDeque<LogEntry>,
    next_seq: u64,
    evicted: u64,
}

/// A bounded ring of [`LogEntry`]; the oldest entries are evicted first.
pub struct MessageLog {
    capacity: usize,
    inner: Mutex<Inner>,
}

impl MessageLog {
    /// Create a log holding at most `capacity` entries (min 1).
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            inner: Mutex::new(Inner {
                entries: VecDeque::new(),
                next_seq: 0,
                evicted: 0,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Append an entry and return a copy of it.
    pub fn push(&self, dir: Direction, kind: EntryKind, payload: Payload) -> LogEntry {
        let mut g = self.lock();
        let entry = LogEntry {
            seq: g.next_seq,
            ts_ms: now_ms(),
            dir,
            kind,
            payload,
        };
        g.next_seq += 1;
        if g.entries.len() == self.capacity {
            g.entries.pop_front();
            g.evicted += 1;
        }
        g.entries.push_back(entry.clone());
        entry
    }

    /// Snapshot of all retained entries, oldest first.
    pub fn snapshot(&self) -> Vec<LogEntry> {
        self.lock().entries.iter().cloned().collect()
    }

    /// Retained entries with `seq >= from`.
    pub fn since(&self, from: u64) -> Vec<LogEntry> {
        self.lock()
            .entries
            .iter()
            .filter(|e| e.seq >= from)
            .cloned()
            .collect()
    }

    /// Number of retained entries.
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many entries have been evicted so far.
    pub fn evicted(&self) -> u64 {
        self.lock().evicted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_and_sequenced() {
        let log = MessageLog::new(3);
        for i in 0..5 {
            log.push(
                Direction::Sent,
                EntryKind::Text,
                Payload::Text(i.to_string()),
            );
        }
        let s = log.snapshot();
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].seq, 2);
        assert_eq!(log.evicted(), 2);
        assert_eq!(log.since(4).len(), 1);
        assert!(s[0].ts_ms > 0);
    }
}
