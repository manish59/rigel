//! Small in-memory limiters (per process): a sliding-window attempt limiter for logins
//! and a fixed-window throttle for unauthenticated, attacker-driven work.
//! Both are atomic (check-and-record under one lock) and hard-capped in memory.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Maximum number of distinct keys either limiter keeps.
const DEFAULT_CAP: usize = 50_000;

/// Drop roughly half of the entries (arbitrary ones) to make room.
fn evict_half<V>(m: &mut HashMap<String, V>) {
    let drop: Vec<String> = m.keys().take(m.len() / 2 + 1).cloned().collect();
    for k in drop {
        m.remove(&k);
    }
}

/// Counts login attempts per key inside a sliding window.
#[derive(Debug)]
pub struct FailureLimiter {
    max: u32,
    window: Duration,
    cap: usize,
    hits: Mutex<HashMap<String, Vec<Instant>>>,
}

impl FailureLimiter {
    /// Allow at most `max` attempts per `window` for each key.
    pub fn new(max: u32, window: Duration) -> Self {
        Self::with_cap(max, window, DEFAULT_CAP)
    }

    /// Like [`new`](Self::new) with an explicit bound on the number of tracked keys.
    pub fn with_cap(max: u32, window: Duration, cap: usize) -> Self {
        Self {
            max,
            window,
            cap: cap.max(2),
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// Atomically reserve one attempt for `key`; false (nothing recorded) if locked out.
    /// Call [`refund`](Self::refund) or [`clear`](Self::clear) when the attempt succeeds.
    pub fn try_attempt(&self, key: &str) -> bool {
        let Ok(mut m) = self.hits.lock() else {
            return false;
        };
        let now = Instant::now();
        if !m.contains_key(key) && m.len() >= self.cap {
            m.retain(|_, v| {
                v.last()
                    .is_some_and(|t| now.duration_since(*t) < self.window)
            });
            if m.len() >= self.cap {
                evict_half(&mut m);
            }
        }
        let v = m.entry(key.to_string()).or_default();
        v.retain(|t| now.duration_since(*t) < self.window);
        if v.len() as u32 >= self.max {
            return false;
        }
        v.push(now);
        true
    }

    /// Give back the most recent reserved attempt (the attempt turned out fine).
    pub fn refund(&self, key: &str) {
        if let Ok(mut m) = self.hits.lock()
            && let Some(v) = m.get_mut(key)
        {
            v.pop();
            if v.is_empty() {
                m.remove(key);
            }
        }
    }

    /// True if `key` is currently locked out.
    pub fn blocked(&self, key: &str) -> bool {
        let Ok(mut m) = self.hits.lock() else {
            return true;
        };
        let now = Instant::now();
        match m.get_mut(key) {
            Some(v) => {
                v.retain(|t| now.duration_since(*t) < self.window);
                v.len() as u32 >= self.max
            }
            None => false,
        }
    }

    /// Record a failed attempt.
    pub fn fail(&self, key: &str) {
        let _ = self.try_attempt(key);
    }

    /// Forget attempts after a successful login.
    pub fn clear(&self, key: &str) {
        if let Ok(mut m) = self.hits.lock() {
            m.remove(key);
        }
    }

    /// Number of tracked keys (for tests and metrics).
    pub fn len(&self) -> usize {
        self.hits.lock().map_or(0, |m| m.len())
    }

    /// True when no key is tracked.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Fixed-window counter: at most `max` events per key per window, atomically.
#[derive(Debug)]
pub struct Throttle {
    max: u32,
    window: Duration,
    cap: usize,
    state: Mutex<HashMap<String, (Instant, u32)>>,
}

impl Throttle {
    /// Allow `max` events per `window` per key.
    pub fn new(max: u32, window: Duration) -> Self {
        Self {
            max,
            window,
            cap: DEFAULT_CAP,
            state: Mutex::new(HashMap::new()),
        }
    }

    /// Count one event for `key`; false if the key is over its budget (event not counted).
    pub fn allow(&self, key: &str) -> bool {
        let Ok(mut m) = self.state.lock() else {
            return false;
        };
        let now = Instant::now();
        if !m.contains_key(key) && m.len() >= self.cap {
            m.retain(|_, (start, _)| now.duration_since(*start) < self.window);
            if m.len() >= self.cap {
                evict_half(&mut m);
            }
        }
        let e = m.entry(key.to_string()).or_insert((now, 0));
        if now.duration_since(e.0) >= self.window {
            *e = (now, 0);
        }
        if e.1 >= self.max {
            return false;
        }
        e.1 += 1;
        true
    }

    /// Number of tracked keys.
    pub fn len(&self) -> usize {
        self.state.lock().map_or(0, |m| m.len())
    }

    /// True when no key is tracked.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_max_attempts_and_clears() {
        let l = FailureLimiter::new(3, Duration::from_secs(60));
        for _ in 0..3 {
            assert!(!l.blocked("k"));
            l.fail("k");
        }
        assert!(l.blocked("k"));
        assert!(!l.blocked("other"));
        l.clear("k");
        assert!(!l.blocked("k"));
    }

    #[test]
    fn window_expires() {
        let l = FailureLimiter::new(1, Duration::from_millis(20));
        l.fail("k");
        assert!(l.blocked("k"));
        std::thread::sleep(Duration::from_millis(40));
        assert!(!l.blocked("k"));
    }

    #[test]
    fn try_attempt_is_atomic_under_contention() {
        let l = std::sync::Arc::new(FailureLimiter::new(5, Duration::from_secs(60)));
        let hs: Vec<_> = (0..64)
            .map(|_| {
                let l = l.clone();
                std::thread::spawn(move || l.try_attempt("k"))
            })
            .collect();
        let granted = hs.into_iter().map(|h| h.join().unwrap());
        assert_eq!(granted.filter(|g| *g).count(), 5);
    }

    #[test]
    fn refund_returns_a_slot() {
        let l = FailureLimiter::new(1, Duration::from_secs(60));
        assert!(l.try_attempt("k"));
        assert!(!l.try_attempt("k"));
        l.refund("k");
        assert!(l.try_attempt("k"));
    }

    #[test]
    fn key_space_is_hard_capped() {
        let l = FailureLimiter::with_cap(5, Duration::from_secs(60), 100);
        for i in 0..1000 {
            l.try_attempt(&format!("acct:{i}"));
        }
        assert!(l.len() <= 100, "len {}", l.len());
        let t = Throttle {
            cap: 100,
            ..Throttle::new(5, Duration::from_secs(60))
        };
        for i in 0..1000 {
            t.allow(&format!("ip:{i}"));
        }
        assert!(t.len() <= 100, "len {}", t.len());
    }

    #[test]
    fn throttle_caps_events_per_window() {
        let t = Throttle::new(3, Duration::from_millis(30));
        assert!((0..3).all(|_| t.allow("k")));
        assert!(!t.allow("k"));
        assert!(t.allow("other"));
        std::thread::sleep(Duration::from_millis(50));
        assert!(t.allow("k"));
    }
}
