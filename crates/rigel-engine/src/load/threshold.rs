//! Pass/fail thresholds over load-test metrics.
//!
//! Syntax: `[Request name] metric op value`, for example `p95<300ms`,
//! `error_rate < 1%`, `rps>100`, `[Login] p99<=800ms`.
//!
//! Metrics: `min`, `avg`/`mean`, `p50`/`med`, `p90`, `p95`, `p99`, `max`
//! (latency, default unit ms; `us`, `ms`, `s` accepted), `error_rate` (percent;
//! a bare number below 1 is read as a fraction), `rps`, `requests`, `failed`.

use serde::{Deserialize, Serialize};

use super::metrics::{LatencySummary, LiveStats};
use rigel_model::load::ThresholdSpec;

/// A parsed threshold.
#[derive(Debug, Clone, PartialEq)]
pub struct Threshold {
    /// The text it was parsed from.
    pub expr: String,
    /// Restrict to one request (name or path); `None` is the whole run.
    pub request: Option<String>,
    metric: Metric,
    op: Op,
    limit: f64,
    /// Stop the run when this fails.
    pub abort: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Metric {
    Min,
    Mean,
    P(u8),
    Max,
    ErrorRate,
    Rps,
    Requests,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Lt,
    Le,
    Gt,
    Ge,
}

/// The verdict on one threshold.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThresholdResult {
    /// The rule as written.
    pub expr: String,
    /// Request it applies to, if not the whole run.
    pub request: Option<String>,
    /// Metric name.
    pub metric: String,
    /// What the run measured (ms, percent or a count, per the metric).
    pub value: f64,
    /// The limit the metric was compared with, same unit.
    pub limit: f64,
    /// Comparison operator.
    pub op: String,
    /// Whether the rule holds.
    pub passed: bool,
    /// Unit of `value` and `limit`.
    pub unit: String,
}

impl Threshold {
    /// Parse one threshold.
    pub fn parse(spec: &ThresholdSpec) -> Result<Self, String> {
        let mut t = Self::parse_expr(&spec.expr)?;
        t.abort = spec.abort;
        Ok(t)
    }

    /// Parse a threshold string.
    pub fn parse_expr(expr: &str) -> Result<Self, String> {
        let text = expr.trim();
        let (request, rest) = match text.strip_prefix('[') {
            Some(r) => {
                let (name, rest) = r
                    .split_once(']')
                    .ok_or_else(|| format!("threshold {expr:?}: missing ]"))?;
                (Some(name.trim().to_owned()), rest.trim())
            }
            None => (None, text),
        };
        let at = rest
            .find(['<', '>'])
            .ok_or_else(|| format!("threshold {expr:?}: expected a comparison like p95<300ms"))?;
        let (metric_s, tail) = rest.split_at(at);
        let (op, value_s) = if let Some(v) = tail.strip_prefix("<=") {
            (Op::Le, v)
        } else if let Some(v) = tail.strip_prefix(">=") {
            (Op::Ge, v)
        } else if let Some(v) = tail.strip_prefix('<') {
            (Op::Lt, v)
        } else {
            (Op::Gt, &tail[1..])
        };
        let metric = match metric_s.trim().to_ascii_lowercase().as_str() {
            "min" => Metric::Min,
            "avg" | "mean" => Metric::Mean,
            "med" | "p50" => Metric::P(50),
            "p90" => Metric::P(90),
            "p95" => Metric::P(95),
            "p99" => Metric::P(99),
            "max" => Metric::Max,
            "error_rate" | "errors" => Metric::ErrorRate,
            "rps" => Metric::Rps,
            "requests" => Metric::Requests,
            "failed" => Metric::Failed,
            other => return Err(format!("threshold {expr:?}: unknown metric {other:?}")),
        };
        let limit = parse_limit(metric, value_s.trim())
            .map_err(|e| format!("threshold {expr:?}: {e}"))?;
        Ok(Self {
            expr: expr.trim().to_owned(),
            request,
            metric,
            op,
            limit,
            abort: false,
        })
    }

    fn unit(&self) -> &'static str {
        match self.metric {
            Metric::Min | Metric::Mean | Metric::P(_) | Metric::Max => "ms",
            Metric::ErrorRate => "%",
            Metric::Rps => "req/s",
            Metric::Requests | Metric::Failed => "",
        }
    }

    fn metric_name(&self) -> String {
        match self.metric {
            Metric::Min => "min".into(),
            Metric::Mean => "avg".into(),
            Metric::P(n) => format!("p{n}"),
            Metric::Max => "max".into(),
            Metric::ErrorRate => "error_rate".into(),
            Metric::Rps => "rps".into(),
            Metric::Requests => "requests".into(),
            Metric::Failed => "failed".into(),
        }
    }

    /// Whether the verdict is meaningful before the run ends (rates and totals
    /// are not: they grow or settle over time).
    pub fn usable_live(&self) -> bool {
        !matches!(
            self.metric,
            Metric::Rps | Metric::Requests | Metric::Min
        ) && !(matches!(self.metric, Metric::Failed) && matches!(self.op, Op::Gt | Op::Ge))
    }

    fn eval_one(&self, lat: &LatencySummary, requests: u64, failed: u64, secs: f64) -> f64 {
        match self.metric {
            Metric::Min => lat.min_ms,
            Metric::Mean => lat.mean_ms,
            Metric::P(50) => lat.p50_ms,
            Metric::P(90) => lat.p90_ms,
            Metric::P(95) => lat.p95_ms,
            Metric::P(_) => lat.p99_ms,
            Metric::Max => lat.max_ms,
            Metric::ErrorRate => {
                if requests == 0 {
                    0.0
                } else {
                    failed as f64 * 100.0 / requests as f64
                }
            }
            Metric::Rps => requests as f64 / secs.max(0.001),
            Metric::Requests => requests as f64,
            Metric::Failed => failed as f64,
        }
    }

    /// Judge this threshold against the stats. With no samples a latency or
    /// rate rule cannot hold, so it fails; error rules pass on zero requests.
    pub fn check(&self, s: &LiveStats) -> ThresholdResult {
        let secs = s.elapsed_ms as f64 / 1000.0;
        let (lat, requests, failed) = match &self.request {
            None => (&s.latency, s.requests, s.failed),
            Some(want) => match s
                .per_request
                .iter()
                .find(|r| &r.name == want || &r.path == want)
            {
                Some(r) => (&r.latency, r.requests, r.failed),
                None => (&s.latency, 0, 0),
            },
        };
        let value = self.eval_one(lat, requests, failed, secs);
        let no_data = requests == 0 && !matches!(self.metric, Metric::ErrorRate | Metric::Failed);
        let holds = match self.op {
            Op::Lt => value < self.limit,
            Op::Le => value <= self.limit,
            Op::Gt => value > self.limit,
            Op::Ge => value >= self.limit,
        };
        ThresholdResult {
            expr: self.expr.clone(),
            request: self.request.clone(),
            metric: self.metric_name(),
            value,
            limit: self.limit,
            op: match self.op {
                Op::Lt => "<",
                Op::Le => "<=",
                Op::Gt => ">",
                Op::Ge => ">=",
            }
            .into(),
            passed: holds && !no_data,
            unit: self.unit().into(),
        }
    }
}

fn parse_limit(metric: Metric, v: &str) -> Result<f64, String> {
    let split = v.find(|c: char| c.is_ascii_alphabetic() || c == '%');
    let (num, unit) = match split {
        Some(i) => v.split_at(i),
        None => (v, ""),
    };
    let n: f64 = num
        .trim()
        .parse()
        .map_err(|_| format!("bad value {v:?}"))?;
    match metric {
        Metric::Min | Metric::Mean | Metric::P(_) | Metric::Max => match unit {
            "" | "ms" => Ok(n),
            "us" => Ok(n / 1000.0),
            "s" => Ok(n * 1000.0),
            _ => Err(format!("unknown unit {unit:?} (use us, ms, s)")),
        },
        Metric::ErrorRate => match unit {
            "%" => Ok(n),
            "" => Ok(if n < 1.0 && n > 0.0 { n * 100.0 } else { n }),
            _ => Err(format!("unknown unit {unit:?} (use %)")),
        },
        _ => {
            if unit.is_empty() || unit == "/s" {
                Ok(n)
            } else {
                Err(format!("unexpected unit {unit:?}"))
            }
        }
    }
}

/// Parse every spec, naming the first bad one.
pub fn parse_all(specs: &[ThresholdSpec]) -> Result<Vec<Threshold>, String> {
    specs.iter().map(Threshold::parse).collect()
}

/// Check every threshold.
pub fn check_all(ts: &[Threshold], s: &LiveStats) -> Vec<ThresholdResult> {
    ts.iter().map(|t| t.check(s)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::metrics::RequestStats;

    fn stats(p95: f64, requests: u64, failed: u64) -> LiveStats {
        LiveStats {
            elapsed_ms: 10_000,
            requests,
            failed,
            latency: LatencySummary {
                count: requests,
                p95_ms: p95,
                ..Default::default()
            },
            per_request: vec![RequestStats {
                name: "Login".into(),
                path: "login.req.toml".into(),
                requests: 10,
                latency: LatencySummary {
                    count: 10,
                    p95_ms: 900.0,
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn parses_forms() {
        let t = Threshold::parse_expr("p95<300ms").unwrap();
        assert_eq!(t.limit, 300.0);
        assert_eq!(Threshold::parse_expr("p99 <= 0.5s").unwrap().limit, 500.0);
        assert_eq!(Threshold::parse_expr("error_rate<1%").unwrap().limit, 1.0);
        assert_eq!(Threshold::parse_expr("error_rate<0.01").unwrap().limit, 1.0);
        let r = Threshold::parse_expr("[Login] p95<200ms").unwrap();
        assert_eq!(r.request.as_deref(), Some("Login"));
        assert!(Threshold::parse_expr("p95=300").is_err());
        assert!(Threshold::parse_expr("bogus<1").is_err());
        assert!(Threshold::parse_expr("p95<3parsec").is_err());
    }

    #[test]
    fn pass_and_fail_pairs() {
        let t = Threshold::parse_expr("p95<300ms").unwrap();
        assert!(t.check(&stats(120.0, 100, 0)).passed);
        assert!(!t.check(&stats(320.0, 100, 0)).passed);
        let e = Threshold::parse_expr("error_rate<1%").unwrap();
        assert!(e.check(&stats(1.0, 1000, 5)).passed);
        assert!(!e.check(&stats(1.0, 1000, 100)).passed);
        let r = Threshold::parse_expr("rps>100").unwrap();
        assert!(r.check(&stats(1.0, 2000, 0)).passed);
        assert!(!r.check(&stats(1.0, 500, 0)).passed);
    }

    #[test]
    fn per_request_and_no_data() {
        let t = Threshold::parse_expr("[Login] p95<500ms").unwrap();
        assert!(!t.check(&stats(10.0, 100, 0)).passed);
        let empty = Threshold::parse_expr("p95<300ms").unwrap();
        assert!(!empty.check(&stats(0.0, 0, 0)).passed);
    }
}
