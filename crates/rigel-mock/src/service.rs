//! The script-facing side: `pm.mock.verify`, `pm.mock.calls` and `pm.mock.fault`
//! served from a mock's [`Traffic`].

use std::sync::Arc;
use std::time::Duration;

use rigel_script::CaptureService;
use serde_json::{Value, json};

use crate::traffic::{Expect, FaultRule, Traffic};

/// Serves the `channel: "mock"` script calls for one mock server.
#[derive(Debug, Clone)]
pub struct MockHandler {
    traffic: Arc<Traffic>,
}

impl MockHandler {
    /// Serve calls against `traffic`.
    pub fn new(traffic: Arc<Traffic>) -> Self {
        Self { traffic }
    }

    /// Does this script call target the mock?
    pub fn is_mock_call(arg: &Value) -> bool {
        arg.get("channel").and_then(Value::as_str) == Some("mock")
    }
}

fn expects(arg: &Value) -> Result<Vec<Expect>, String> {
    match arg.get("spec") {
        Some(Value::Array(a)) => a.iter().map(Expect::from_json).collect(),
        Some(v) => Ok(vec![Expect::from_json(v)?]),
        None => Err("pm.mock: missing call expectation".into()),
    }
}

impl CaptureService for MockHandler {
    fn call(&self, arg: Value, _timeout: Duration) -> Result<Value, String> {
        match arg.get("op").and_then(Value::as_str) {
            Some("verify") => self.traffic.verify(&expects(&arg)?).map(|()| json!(true)),
            Some("verifyOrder") => self
                .traffic
                .verify_in_order(&expects(&arg)?)
                .map(|()| json!(true)),
            Some("calls") => {
                let all = self.traffic.calls();
                let filter = match arg.get("spec") {
                    Some(v) if v.is_object() => Some(Expect::from_json(v)?),
                    _ => None,
                };
                Ok(Value::Array(
                    all.iter()
                        .filter(|c| filter.as_ref().is_none_or(|f| f.matches(c)))
                        .map(|c| c.to_json())
                        .collect(),
                ))
            }
            Some("clear") => {
                self.traffic.clear_calls();
                Ok(json!(true))
            }
            Some("fault") => {
                self.traffic.add_fault(FaultRule::from_json(
                    arg.get("spec").ok_or("pm.mock.fault: missing fault")?,
                )?);
                Ok(json!(true))
            }
            Some("clearFaults") => {
                self.traffic.clear_faults();
                Ok(json!(true))
            }
            other => Err(format!("unknown mock operation {other:?}")),
        }
    }
}
