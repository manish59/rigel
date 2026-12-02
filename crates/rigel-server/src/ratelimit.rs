//! Small in-memory sliding-window limiter for failed logins (per process).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Counts failures per key inside a window.
#[derive(Debug)]
pub struct FailureLimiter {
    max: u32,
    window: Duration,
    hits: Mutex<HashMap<String, Vec<Instant>>>,
}

impl FailureLimiter {
    /// Allow at most `max` failures per `window` for each key.
    pub fn new(max: u32, window: Duration) -> Self {
        Self {
            max,
            window,
            hits: Mutex::new(HashMap::new()),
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
        let Ok(mut m) = self.hits.lock() else { return };
        let now = Instant::now();
        if m.len() > 50_000 {
            m.retain(|_, v| {
                v.last()
                    .is_some_and(|t| now.duration_since(*t) < self.window)
            });
        }
        m.entry(key.to_string()).or_default().push(now);
    }

    /// Forget failures after a successful login.
    pub fn clear(&self, key: &str) {
        if let Ok(mut m) = self.hits.lock() {
            m.remove(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_max_failures_and_clears() {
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
}
