//! A bounded FIFO of received messages. When full, the oldest message is dropped and counted.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use crate::payload::Received;
use crate::{MessagingError, Result};

/// Bounded message buffer (drop-oldest).
#[derive(Debug)]
pub struct MessageBuffer<T> {
    items: VecDeque<T>,
    capacity: usize,
    dropped: u64,
}

impl<T> MessageBuffer<T> {
    /// New buffer holding at most `capacity` (minimum 1) messages.
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            items: VecDeque::with_capacity(capacity.min(1024)),
            capacity,
            dropped: 0,
        }
    }

    /// Append, evicting the oldest message when full.
    pub fn push(&mut self, item: T) {
        if self.items.len() == self.capacity {
            self.items.pop_front();
            self.dropped += 1;
        }
        self.items.push_back(item);
    }

    /// Remove and return the oldest message.
    pub fn pop(&mut self) -> Option<T> {
        self.items.pop_front()
    }

    /// Messages currently held.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Messages evicted because the buffer was full.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

/// A [`MessageBuffer`] shared between a pump task (producer) and a consumer.
#[derive(Debug)]
pub struct SharedQueue {
    buf: Mutex<MessageBuffer<Received>>,
    notify: Notify,
    closed: Mutex<Option<String>>,
}

impl SharedQueue {
    /// New queue holding at most `capacity` messages.
    pub fn new(capacity: usize) -> Self {
        Self {
            buf: Mutex::new(MessageBuffer::new(capacity)),
            notify: Notify::new(),
            closed: Mutex::new(None),
        }
    }

    /// Producer side: enqueue a message and wake the consumer.
    pub fn push(&self, m: Received) {
        if let Ok(mut b) = self.buf.lock() {
            b.push(m);
        }
        self.notify.notify_waiters();
    }

    /// Producer side: mark the source as ended with a reason.
    pub fn close(&self, reason: impl Into<String>) {
        if let Ok(mut c) = self.closed.lock() {
            c.get_or_insert_with(|| reason.into());
        }
        self.notify.notify_waiters();
    }

    /// Messages evicted because the buffer was full.
    pub fn dropped(&self) -> u64 {
        self.buf.lock().map_or(0, |b| b.dropped())
    }

    /// Next message; `Ok(None)` after `wait`; `Err` once closed and drained.
    pub async fn recv(&self, wait: Duration) -> Result<Option<Received>> {
        let deadline = Instant::now() + wait;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(m) = self.buf.lock().ok().and_then(|mut b| b.pop()) {
                return Ok(Some(m));
            }
            if let Some(reason) = self.closed.lock().ok().and_then(|g| g.clone()) {
                return Err(MessagingError::Transport(reason));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if tokio::time::timeout(left, notified).await.is_err() {
                return Ok(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shared_queue_delivers_then_reports_close() {
        let q = std::sync::Arc::new(SharedQueue::new(4));
        let q2 = q.clone();
        tokio::spawn(async move {
            q2.push(Received {
                destination: "d".into(),
                payload: b"x".to_vec(),
                headers: vec![],
                reply_to: None,
                info: vec![],
            });
            q2.close("bye");
        });
        let m = q.recv(Duration::from_secs(2)).await.unwrap().unwrap();
        assert_eq!(m.destination, "d");
        assert!(q.recv(Duration::from_secs(2)).await.is_err());
    }

    #[tokio::test]
    async fn shared_queue_times_out() {
        let q = SharedQueue::new(1);
        assert!(q.recv(Duration::from_millis(20)).await.unwrap().is_none());
    }

    #[test]
    fn drops_oldest() {
        let mut b = MessageBuffer::new(2);
        b.push(1);
        b.push(2);
        b.push(3);
        assert_eq!(b.dropped(), 1);
        assert_eq!(b.pop(), Some(2));
        assert_eq!(b.pop(), Some(3));
        assert!(b.is_empty());
    }
}
