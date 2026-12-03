//! Contract checks during runs: the engine hands every exchange to a
//! [`ContractChecker`] (implemented over an OpenAPI spec by `rigel-spec`) and
//! records the outcome as a test named `contract: METHOD /path`.

use rigel_script::{Header, TestResult, TestStatus};
use serde::{Deserialize, Serialize};

/// One request/response pair as it went over the wire.
#[derive(Debug, Clone, Copy)]
pub struct Exchange<'a> {
    /// Upper-case method.
    pub method: &'a str,
    /// Final request URL.
    pub url: &'a str,
    /// Request headers as sent.
    pub request_headers: &'a [Header],
    /// Request body when it is in memory.
    pub request_body: Option<&'a [u8]>,
    /// Response status code.
    pub status: u16,
    /// Response headers.
    pub response_headers: &'a [Header],
    /// Response body.
    pub response_body: &'a [u8],
}

/// Which side of the exchange broke the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    /// What the client sent (consumer side).
    Request,
    /// What the server returned (provider side).
    Response,
}

/// One contract violation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    /// Request or response.
    pub side: Side,
    /// `status`, `header`, `body`, `parameter` or `media-type`.
    pub kind: String,
    /// JSON path inside the body (`$.items[0].name`), or the header/parameter name.
    pub path: String,
    /// What is wrong.
    pub message: String,
}

impl Violation {
    /// `response body $.name: expected string, got number`.
    pub fn line(&self) -> String {
        let side = match self.side {
            Side::Request => "request",
            Side::Response => "response",
        };
        if self.path.is_empty() {
            format!("{side} {}: {}", self.kind, self.message)
        } else {
            format!("{side} {} {}: {}", self.kind, self.path, self.message)
        }
    }
}

/// The verdict for one exchange.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractReport {
    /// `METHOD /path/template` of the matched operation.
    pub operation: String,
    /// Everything that does not match; empty means the contract holds.
    pub violations: Vec<Violation>,
}

impl ContractReport {
    /// The outcome as a test result (`contract: GET /pets/{id}`).
    pub fn to_test(&self) -> TestResult {
        let name = format!("contract: {}", self.operation);
        if self.violations.is_empty() {
            return TestResult {
                name,
                status: TestStatus::Passed,
                error: None,
            };
        }
        let lines: Vec<String> = self.violations.iter().map(Violation::line).collect();
        TestResult {
            name,
            status: TestStatus::Failed,
            error: Some(lines.join("\n")),
        }
    }
}

/// Checks exchanges against a contract. `None` means the exchange is not
/// covered (no matching operation), which is not a failure.
pub trait ContractChecker: Send + Sync + std::fmt::Debug {
    /// Check one exchange.
    fn check(&self, exchange: &Exchange<'_>) -> Option<ContractReport>;
}
