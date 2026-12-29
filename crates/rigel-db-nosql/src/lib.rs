//! Non-SQL database drivers (MongoDB, Redis as a store, DynamoDB over signed HTTP).
//!
//! Each backend implements `rigel_db::DbDriver` (kinds `mongodb`, `redis`, `dynamodb`) so the
//! UI, scripts and runner treat them like SQL connections. A statement is
//! `<VERB> {"op":..,"target":..,"args":..}`: see [`statement`]. Drivers are read-only unless the
//! connection has `allow_writes`, and cap rows and bytes.
//! Config types have redacting `Debug`; secrets are read from the environment by the caller.

pub mod conn;
pub mod dynamo;
pub mod mongo;
pub mod redis_store;

pub use conn::{DynamoDriver, MongoDriver, NoSqlConn, RedisDriver, register, statement};

use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::{Map, Value};

/// A driver-neutral query: an operation name, an optional target and JSON arguments.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    /// Operation, e.g. `find`, `get_item`, `hgetall` (case-insensitive).
    pub op: String,
    /// Collection (Mongo), table (DynamoDB) or key (Redis).
    pub target: Option<String>,
    /// Operation arguments (extended JSON for Mongo, plain JSON for DynamoDB, string array for Redis).
    pub args: Value,
}

impl Query {
    /// Build a query with no arguments.
    pub fn new(op: &str, target: Option<&str>) -> Self {
        Self {
            op: op.to_owned(),
            target: target.map(str::to_owned),
            args: Value::Null,
        }
    }

    /// Attach arguments.
    pub fn with_args(mut self, args: Value) -> Self {
        self.args = args;
        self
    }
}

/// Result of a query.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResultSet {
    /// Union of top-level keys of object rows, in first-seen order.
    pub columns: Vec<String>,
    /// Result rows as JSON.
    pub rows: Vec<Value>,
    /// Rows affected by a write (inserted, modified, deleted).
    pub affected: u64,
    /// Wall-clock time spent.
    pub elapsed: Duration,
    /// True when the row or byte cap cut the result short.
    pub truncated: bool,
    /// Continuation token (DynamoDB `LastEvaluatedKey`, plain JSON) when more rows exist.
    pub next_page: Option<Value>,
}

/// Kind of a schema entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaKind {
    /// Mongo collection.
    Collection,
    /// DynamoDB table.
    Table,
    /// Redis key (the type is in `detail`).
    Key,
}

/// One collection, table or key.
#[derive(Clone, Debug, PartialEq)]
pub struct SchemaItem {
    /// Name.
    pub name: String,
    /// Kind.
    pub kind: SchemaKind,
    /// Extra info (Redis type).
    pub detail: Option<String>,
}

/// Row, byte and time limits shared by all drivers.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Maximum rows returned.
    pub max_rows: usize,
    /// Maximum serialized bytes of rows (and of any HTTP response body).
    pub max_bytes: usize,
    /// Per-operation timeout.
    pub timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_rows: 1000,
            max_bytes: 16 * 1024 * 1024,
            timeout: Duration::from_secs(30),
        }
    }
}

/// Internal engine contract each backend implements; [`NoSqlConn`] adapts it to
/// `rigel_db::DbConnection`.
pub trait Engine: Send + Sync + 'static {
    /// Run a query.
    fn query(&self, q: &Query) -> impl std::future::Future<Output = Result<ResultSet>> + Send;
    /// Check connectivity.
    fn ping(&self) -> impl std::future::Future<Output = Result<()>> + Send;
    /// List collections, tables or (a sample of) keys.
    fn schema(&self) -> impl std::future::Future<Output = Result<Vec<SchemaItem>>> + Send;
    /// True when writes are refused.
    fn read_only(&self) -> bool;
    /// True when the query would modify data.
    fn is_write(&self, q: &Query) -> Result<bool>;
    /// Name of the current database (for the schema tree).
    fn database(&self) -> String;
}

/// Accumulates rows while enforcing the row and byte caps.
pub(crate) struct Collector {
    limits: Limits,
    rows: Vec<Value>,
    bytes: usize,
    pub truncated: bool,
}

impl Collector {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            rows: Vec::new(),
            bytes: 0,
            truncated: false,
        }
    }

    /// Remaining row budget.
    pub fn remaining(&self) -> usize {
        self.limits.max_rows.saturating_sub(self.rows.len())
    }

    /// True when no row has been added.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// True when every row of `page` fits under the caps, so a page is never half kept.
    pub fn fits(&self, page: &[Value]) -> bool {
        let bytes: usize = page.iter().map(|r| r.to_string().len()).sum();
        page.len() <= self.remaining() && self.bytes + bytes <= self.limits.max_bytes
    }

    /// Add a row; returns false (and marks truncated) when a cap is hit.
    pub fn push(&mut self, row: Value) -> bool {
        let size = row.to_string().len();
        if self.rows.len() >= self.limits.max_rows || self.bytes + size > self.limits.max_bytes {
            self.truncated = true;
            return false;
        }
        self.bytes += size;
        self.rows.push(row);
        true
    }

    pub fn finish(self, affected: u64, started: std::time::Instant) -> ResultSet {
        ResultSet {
            columns: columns_of(&self.rows),
            rows: self.rows,
            affected,
            elapsed: started.elapsed(),
            truncated: self.truncated,
            next_page: None,
        }
    }
}

fn columns_of(rows: &[Value]) -> Vec<String> {
    let mut cols: Vec<String> = Vec::new();
    for r in rows {
        if let Value::Object(m) = r {
            for k in m.keys() {
                if !cols.iter().any(|c| c == k) {
                    cols.push(k.clone());
                }
            }
        }
    }
    cols
}

/// `args` as an object map (`Null` is an empty map).
pub(crate) fn args_map(q: &Query) -> Result<Map<String, Value>> {
    match &q.args {
        Value::Null => Ok(Map::new()),
        Value::Object(m) => Ok(m.clone()),
        _ => bail!("`{}` arguments must be a JSON object", q.op),
    }
}

/// The query target or an error naming what is missing.
pub(crate) fn target<'a>(q: &'a Query, what: &str) -> Result<&'a str> {
    match q.target.as_deref() {
        Some(t) if !t.is_empty() => Ok(t),
        _ => bail!("`{}` needs a {what}", q.op),
    }
}

/// Read a secret from an environment variable.
pub fn secret_from_env(var: &str) -> Result<String> {
    std::env::var(var).map_err(|_| anyhow::anyhow!("environment variable {var} is not set"))
}

pub(crate) fn redact(s: &Option<String>) -> Option<&'static str> {
    s.as_ref().map(|_| "***")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn collector_caps_rows_and_bytes() {
        let mut c = Collector::new(Limits {
            max_rows: 2,
            ..Limits::default()
        });
        assert!(c.push(json!({"a": 1})));
        assert!(c.push(json!({"b": 1})));
        assert!(!c.push(json!({"c": 1})));
        let r = c.finish(0, std::time::Instant::now());
        assert!(r.truncated);
        assert_eq!(r.columns, ["a", "b"]);

        let mut c = Collector::new(Limits {
            max_bytes: 10,
            ..Limits::default()
        });
        assert!(!c.push(json!({"long_field_name": "value"})));
        assert!(c.truncated);
    }
}
