//! Parsers for RabbitMQ management API listings (`/api/exchanges/<vhost>` and
//! `/api/bindings/<vhost>`). AMQP 0-9-1 itself cannot list exchanges or bindings, so the
//! caller fetches the JSON over HTTP (read-only GETs) and hands it here. Pure functions.

use std::collections::{HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::wildcard::{self, WildcardKind};
use crate::{MessagingError, Result};

/// One exchange from the management API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExchangeInfo {
    /// Exchange name (empty for the default exchange).
    pub name: String,
    /// `direct`, `fanout`, `topic`, `headers`, ...
    #[serde(rename = "type")]
    pub kind: String,
    /// Survives a broker restart.
    #[serde(default)]
    pub durable: bool,
    /// Deleted when its last binding goes.
    #[serde(default)]
    pub auto_delete: bool,
    /// Only usable by exchange-to-exchange bindings.
    #[serde(default)]
    pub internal: bool,
}

/// One binding from the management API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingInfo {
    /// Source exchange.
    pub source: String,
    /// Destination queue or exchange name.
    pub destination: String,
    /// `queue` or `exchange`.
    pub destination_type: String,
    /// Binding key or pattern.
    #[serde(default)]
    pub routing_key: String,
}

impl BindingInfo {
    /// True when a message published with `routing_key` to a source exchange of type
    /// `exchange_kind` would reach this binding's destination. `headers` exchanges depend
    /// on arguments and are reported as not matching.
    pub fn routes(&self, exchange_kind: &str, routing_key: &str) -> bool {
        match exchange_kind {
            "fanout" => true,
            "direct" => self.routing_key == routing_key,
            "topic" => wildcard::matches(WildcardKind::Amqp, &self.routing_key, routing_key),
            _ => false,
        }
    }
}

fn parse<T: for<'de> Deserialize<'de>>(what: &str, json: &str) -> Result<Vec<T>> {
    serde_json::from_str(json)
        .map_err(|e| MessagingError::Config(format!("not a RabbitMQ {what} listing: {e}")))
}

/// Parse an `/api/exchanges/<vhost>` response.
pub fn parse_exchanges(json: &str) -> Result<Vec<ExchangeInfo>> {
    parse("exchange", json)
}

/// Parse an `/api/bindings/<vhost>` (or per-queue) response.
pub fn parse_bindings(json: &str) -> Result<Vec<BindingInfo>> {
    parse("binding", json)
}

/// Bindings whose destination is the queue `queue`.
pub fn bindings_for_queue<'a>(all: &'a [BindingInfo], queue: &str) -> Vec<&'a BindingInfo> {
    all.iter()
        .filter(|b| b.destination_type == "queue" && b.destination == queue)
        .collect()
}

/// Queues a publish to `exchange` with `routing_key` would reach, each once, following
/// exchange-to-exchange bindings and using the exchange list for each exchange's type.
/// Unknown exchanges route nowhere. Alternate exchanges are not followed (the listing does
/// not show them).
pub fn would_route(
    exchanges: &[ExchangeInfo],
    bindings: &[BindingInfo],
    exchange: &str,
    routing_key: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut queues = HashSet::new();
    let mut visited = HashSet::from([exchange]);
    let mut todo = VecDeque::from([exchange]);
    while let Some(name) = todo.pop_front() {
        let Some(ex) = exchanges.iter().find(|e| e.name == name) else {
            continue;
        };
        for b in bindings
            .iter()
            .filter(|b| b.source == name && b.routes(&ex.kind, routing_key))
        {
            let dest = b.destination.as_str();
            if b.destination_type == "exchange" {
                if visited.insert(dest) {
                    todo.push_back(dest);
                }
            } else if queues.insert(dest) {
                out.push(dest.to_owned());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXCHANGES: &str = r#"[
      {"name":"","type":"direct","durable":true,"auto_delete":false,"internal":false,"vhost":"/"},
      {"name":"orders","type":"topic","durable":true,"auto_delete":false,"internal":false},
      {"name":"events","type":"fanout"}]"#;
    const BINDINGS: &str = r#"[
      {"source":"orders","vhost":"/","destination":"billing","destination_type":"queue","routing_key":"order.*.paid","arguments":{}},
      {"source":"orders","destination":"audit","destination_type":"queue","routing_key":"order.#"},
      {"source":"events","destination":"audit","destination_type":"queue","routing_key":""}]"#;

    #[test]
    fn parses_listings_ignoring_unknown_fields() {
        let ex = parse_exchanges(EXCHANGES).unwrap();
        assert_eq!(ex.len(), 3);
        assert_eq!(ex[1].kind, "topic");
        assert!(ex[0].durable && !ex[2].durable);
        let b = parse_bindings(BINDINGS).unwrap();
        assert_eq!(b.len(), 3);
        assert_eq!(bindings_for_queue(&b, "audit").len(), 2);
        assert!(bindings_for_queue(&b, "orders").is_empty());
    }

    #[test]
    fn bad_json_is_a_config_error_without_the_body() {
        let e = parse_bindings("{\"secret\":\"hunter2\"}")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("binding listing") && !e.contains("hunter2"),
            "{e}"
        );
    }

    #[test]
    fn would_route_follows_the_exchange_type() {
        let ex = parse_exchanges(EXCHANGES).unwrap();
        let b = parse_bindings(BINDINGS).unwrap();
        assert_eq!(
            would_route(&ex, &b, "orders", "order.eu.paid"),
            ["billing", "audit"]
        );
        assert_eq!(would_route(&ex, &b, "orders", "order"), ["audit"]);
        assert!(would_route(&ex, &b, "orders", "refund.x").is_empty());
        assert_eq!(would_route(&ex, &b, "events", "ignored"), ["audit"]);
        assert!(would_route(&ex, &b, "missing", "k").is_empty());
    }

    #[test]
    fn would_route_lists_each_queue_once_and_follows_exchange_bindings() {
        let ex =
            parse_exchanges(r#"[{"name":"in","type":"topic"},{"name":"mid","type":"fanout"}]"#)
                .unwrap();
        let b = parse_bindings(
            r##"[
            {"source":"in","destination":"q1","destination_type":"queue","routing_key":"a.#"},
            {"source":"in","destination":"q2","destination_type":"queue","routing_key":"a.b"},
            {"source":"in","destination":"q1","destination_type":"queue","routing_key":"#"},
            {"source":"in","destination":"mid","destination_type":"exchange","routing_key":"a.*"},
            {"source":"mid","destination":"q3","destination_type":"queue","routing_key":""},
            {"source":"mid","destination":"in","destination_type":"exchange","routing_key":""}]"##,
        )
        .unwrap();
        assert_eq!(would_route(&ex, &b, "in", "a.b"), ["q1", "q2", "q3"]);
    }
}
