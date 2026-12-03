//! Fixed-memory, mergeable latency histogram (log-linear, HDR-style).
//!
//! Values are microseconds. Below 128 each value has its own bucket; above,
//! every power of two is split into 128 equal sub-buckets, so a recorded
//! value is reported within 1/128 (under 0.8%) of its true size. Memory is a
//! constant ~36 KB whatever the sample count, and two histograms merge by
//! adding bucket counts.

const SUB_BITS: u32 = 7;
const SUB: u64 = 1 << SUB_BITS;
/// Largest exponent kept: values up to 2^41 us (about 25 days).
const MAX_EXP: u32 = 40;
const BUCKETS: usize = (SUB as usize) * (1 + (MAX_EXP - SUB_BITS + 1) as usize);
const MAX_VALUE: u64 = (1 << (MAX_EXP + 1)) - 1;

/// A latency histogram in microseconds.
#[derive(Clone)]
pub struct Histogram {
    counts: Vec<u64>,
    total: u64,
    sum: u128,
    min: u64,
    max: u64,
}

impl Default for Histogram {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Histogram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Histogram({} samples, max {}us)", self.total, self.max)
    }
}

fn index_of(v: u64) -> usize {
    if v < SUB {
        return v as usize;
    }
    let exp = 63 - v.leading_zeros();
    let shift = exp - SUB_BITS;
    let sub = (v >> shift) - SUB;
    (SUB + u64::from(shift) * SUB + sub) as usize
}

/// Highest value that falls in bucket `idx`.
fn upper_of(idx: usize) -> u64 {
    let idx = idx as u64;
    if idx < SUB {
        return idx;
    }
    let shift = (idx - SUB) / SUB;
    let sub = (idx - SUB) % SUB;
    let lower = (SUB + sub) << shift;
    lower + (1 << shift) - 1
}

impl Histogram {
    /// An empty histogram.
    pub fn new() -> Self {
        Self {
            counts: vec![0; BUCKETS],
            total: 0,
            sum: 0,
            min: u64::MAX,
            max: 0,
        }
    }

    /// Record one value in microseconds.
    pub fn record(&mut self, us: u64) {
        let v = us.min(MAX_VALUE);
        self.counts[index_of(v)] += 1;
        self.total += 1;
        self.sum += u128::from(v);
        self.min = self.min.min(v);
        self.max = self.max.max(v);
    }

    /// Add every sample of `other`.
    pub fn merge(&mut self, other: &Histogram) {
        for (a, b) in self.counts.iter_mut().zip(&other.counts) {
            *a += b;
        }
        self.total += other.total;
        self.sum += other.sum;
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
    }

    /// Forget every sample.
    pub fn clear(&mut self) {
        self.counts.iter_mut().for_each(|c| *c = 0);
        self.total = 0;
        self.sum = 0;
        self.min = u64::MAX;
        self.max = 0;
    }

    /// Number of samples.
    pub fn count(&self) -> u64 {
        self.total
    }

    /// Smallest sample in microseconds (0 when empty).
    pub fn min(&self) -> u64 {
        if self.total == 0 { 0 } else { self.min }
    }

    /// Largest sample in microseconds (exact).
    pub fn max(&self) -> u64 {
        self.max
    }

    /// Mean in microseconds (0 when empty).
    pub fn mean(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.sum as f64 / self.total as f64
        }
    }

    /// The value at percentile `p` (0..=100) in microseconds; 0 when empty.
    /// Never exceeds the largest sample.
    pub fn percentile(&self, p: f64) -> u64 {
        if self.total == 0 {
            return 0;
        }
        let rank = ((p.clamp(0.0, 100.0) / 100.0) * self.total as f64)
            .ceil()
            .max(1.0) as u64;
        let mut seen = 0u64;
        for (i, c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= rank {
                return upper_of(i).clamp(self.min, self.max);
            }
        }
        self.max
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_values_are_exact() {
        let mut h = Histogram::new();
        for v in 0..100 {
            h.record(v);
        }
        assert_eq!(h.percentile(50.0), 49);
        assert_eq!(h.max(), 99);
        assert_eq!(h.count(), 100);
    }

    #[test]
    fn relative_error_is_bounded_for_a_uniform_range() {
        let mut h = Histogram::new();
        // 1 ms .. 1 s, one sample per ms.
        for ms in 1..=1000u64 {
            h.record(ms * 1000);
        }
        for p in [50.0, 90.0, 95.0, 99.0] {
            let want = (p / 100.0 * 1000.0) * 1000.0;
            let got = h.percentile(p) as f64;
            assert!((got - want).abs() / want < 0.01, "p{p}: {got} vs {want}");
        }
        assert_eq!(h.max(), 1_000_000);
        assert_eq!(h.min(), 1000);
        assert!((h.mean() - 500_500.0).abs() < 1.0);
    }

    #[test]
    fn exponential_distribution_matches_the_analytic_quantiles() {
        // Deterministic inverse-CDF samples of Exp(mean 50 ms).
        let mut h = Histogram::new();
        let n = 200_000u64;
        for i in 0..n {
            let u = (i as f64 + 0.5) / n as f64;
            h.record((-(1.0 - u).ln() * 50_000.0) as u64);
        }
        for p in [50.0, 90.0, 99.0, 99.9] {
            let want = -(1.0f64 - p / 100.0).ln() * 50_000.0;
            let got = h.percentile(p) as f64;
            assert!((got - want).abs() / want < 0.01, "p{p}: {got} vs {want}");
        }
    }

    #[test]
    fn merge_equals_recording_into_one() {
        let (mut a, mut b, mut all) = (Histogram::new(), Histogram::new(), Histogram::new());
        for v in (0..50_000u64).map(|i| (i * 37) % 900_000 + 10) {
            if v % 2 == 0 {
                a.record(v);
            } else {
                b.record(v);
            }
            all.record(v);
        }
        a.merge(&b);
        assert_eq!(a.count(), all.count());
        for p in [1.0, 50.0, 95.0, 99.0, 100.0] {
            assert_eq!(a.percentile(p), all.percentile(p));
        }
        assert_eq!(a.max(), all.max());
    }

    #[test]
    fn empty_and_huge_values_are_safe() {
        let mut h = Histogram::new();
        assert_eq!(h.percentile(99.0), 0);
        h.record(u64::MAX);
        assert!(h.percentile(50.0) > 0);
        h.clear();
        assert_eq!(h.count(), 0);
    }
}
