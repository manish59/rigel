//! Per-org budget for audit records caused by failed or unauthenticated requests.
//!
//! Attacker-driven records must be bounded, but one tenant must never be able to use up
//! another tenant's budget (a single global budget can be exhausted by anyone). Budgets are
//! keyed by chain (org) and, inside it, by actor. Dropped records are counted in a bounded
//! per-chain table; the count is itself written to the chain as `audit.records_dropped`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use uuid::Uuid;

use crate::ratelimit::Throttle;

/// Most distinct chains whose drops are tracked; the rest share the overflow counter.
const MAX_TRACKED_CHAINS: usize = 10_000;

/// Admission control for failure-path audit records.
pub struct AuditGuard {
    per_actor: Throttle,
    per_org: Throttle,
    drops: Mutex<HashMap<Uuid, u64>>,
    overflow: Mutex<u64>,
}

impl AuditGuard {
    /// `per_actor` and `per_org` records per `window`.
    pub fn new(per_actor: u32, per_org: u32, window: Duration) -> Self {
        Self {
            per_actor: Throttle::new(per_actor, window),
            per_org: Throttle::new(per_org, window),
            drops: Mutex::new(HashMap::new()),
            overflow: Mutex::new(0),
        }
    }

    /// Admit one record for `chain` caused by `actor_key`; false (and counted) when over budget.
    pub fn admit(&self, chain: Uuid, actor_key: &str) -> bool {
        let ok = self.per_actor.allow(&format!("{chain}|{actor_key}"))
            && self.per_org.allow(&chain.to_string());
        if !ok {
            self.count_drop(chain);
        }
        ok
    }

    fn count_drop(&self, chain: Uuid) {
        let Ok(mut m) = self.drops.lock() else { return };
        if m.len() >= MAX_TRACKED_CHAINS && !m.contains_key(&chain) {
            if let Ok(mut o) = self.overflow.lock() {
                *o += 1;
            }
            return;
        }
        *m.entry(chain).or_insert(0) += 1;
    }

    /// Take (and reset) the number of records dropped for `chain`.
    pub fn take_drops(&self, chain: Uuid) -> u64 {
        self.drops
            .lock()
            .ok()
            .and_then(|mut m| m.remove(&chain))
            .unwrap_or(0)
    }

    /// Take every pending drop count: `(chain, dropped)`. Untracked overflow is attributed
    /// to the platform chain.
    pub fn take_all(&self) -> Vec<(Uuid, u64)> {
        let mut out: Vec<(Uuid, u64)> = self
            .drops
            .lock()
            .map(|mut m| m.drain().collect())
            .unwrap_or_default();
        if let Ok(mut o) = self.overflow.lock()
            && *o > 0
        {
            out.push((super::PLATFORM_CHAIN, std::mem::take(&mut *o)));
        }
        out
    }

    /// Number of chains with pending drops (for tests).
    pub fn pending_chains(&self) -> usize {
        self.drops.lock().map_or(0, |m| m.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_a_cannot_exhaust_org_b() {
        let g = AuditGuard::new(1000, 5, Duration::from_secs(60));
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        // Many different actors flood org A.
        let admitted = (0..50).filter(|i| g.admit(a, &format!("ip:{i}"))).count();
        assert_eq!(admitted, 5);
        // Org B is untouched.
        assert!((0..5).all(|i| g.admit(b, &format!("ip:{i}"))));
        assert!(!g.admit(b, "ip:99"));
        assert_eq!(g.take_drops(a), 45);
        assert_eq!(g.take_drops(a), 0);
        assert_eq!(g.take_drops(b), 1);
    }

    #[test]
    fn per_actor_budget_is_inside_the_org() {
        let g = AuditGuard::new(2, 100, Duration::from_secs(60));
        let a = Uuid::from_u128(1);
        assert!(g.admit(a, "x") && g.admit(a, "x") && !g.admit(a, "x"));
        assert!(g.admit(a, "y"));
        // The same actor key in another org has its own budget.
        assert!(g.admit(Uuid::from_u128(2), "x"));
    }

    #[test]
    fn drop_table_is_bounded() {
        let g = AuditGuard::new(0, 0, Duration::from_secs(60));
        for i in 0..(MAX_TRACKED_CHAINS as u128 + 25) {
            g.admit(Uuid::from_u128(i + 1), "x");
        }
        assert_eq!(g.pending_chains(), MAX_TRACKED_CHAINS);
        let all = g.take_all();
        let overflow = all.iter().find(|(c, _)| *c == crate::audit::PLATFORM_CHAIN);
        assert_eq!(overflow.map(|o| o.1), Some(25));
    }
}
