//! Request validation: check each incoming request against an API contract
//! (an OpenAPI spec, through `rigel_spec::contract::SpecContract`) and answer
//! `400 application/problem+json` (RFC 9457) when it does not match.
//!
//! Only request-side violations count: required query/header parameters,
//! parameter schemas, a required body and the JSON body schema. Requests for
//! operations the contract does not describe pass through to the normal
//! example matching (and get its `404` hint).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use rigel_engine::contract::{ContractChecker, Exchange, Side, Violation};
use rigel_script::Header;
use serde_json::{Value, json};

/// Validates mock requests with a [`ContractChecker`].
#[derive(Debug, Clone)]
pub struct RequestValidator {
    checker: Arc<dyn ContractChecker>,
}

/// Why a request was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// `METHOD /path/template` of the operation the request matched.
    pub operation: String,
    /// Request-side violations, never empty.
    pub errors: Vec<Violation>,
}

impl RequestValidator {
    /// Validate requests with `checker`.
    pub fn new(checker: Arc<dyn ContractChecker>) -> Self {
        Self { checker }
    }

    /// The problem with this request, or `None` when it is valid or not covered.
    pub fn check(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Option<Problem> {
        let url = if query.is_empty() {
            format!("http://mock{path}")
        } else {
            format!("http://mock{path}?{query}")
        };
        let request_headers: Vec<Header> = headers
            .iter()
            .map(|(k, v)| Header {
                key: k.as_str().to_owned(),
                value: String::from_utf8_lossy(v.as_bytes()).into_owned(),
            })
            .collect();
        let ex = Exchange {
            method,
            url: &url,
            request_headers: &request_headers,
            request_body: Some(body),
            // No response yet: response-side findings are discarded below.
            status: 0,
            response_headers: &[],
            response_body: &[],
        };
        let report = self.checker.check(&ex)?;
        let errors: Vec<Violation> = report
            .violations
            .into_iter()
            .filter(|v| v.side == Side::Request)
            .collect();
        (!errors.is_empty()).then_some(Problem {
            operation: report.operation,
            errors,
        })
    }
}

impl Problem {
    /// RFC 9457 problem details.
    pub fn to_json(&self) -> Value {
        let errors: Vec<Value> = self
            .errors
            .iter()
            .map(|v| json!({ "in": v.kind, "name": v.path, "message": v.message }))
            .collect();
        let first = self.errors.first().map(Violation::line).unwrap_or_default();
        json!({
            "type": "about:blank",
            "title": "Request does not match the API spec",
            "status": 400,
            "detail": format!("{}: {first}", self.operation),
            "operation": self.operation,
            "errors": errors,
        })
    }

    /// The `400` reply.
    pub(crate) fn response(&self) -> Response {
        Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .header(header::CONTENT_TYPE, "application/problem+json")
            .body(Body::from(self.to_json().to_string()))
            .unwrap_or_default()
    }
}
