//! The driver contract: object-safe async traits and plain-data value types.
//!
//! Everything here is deliberately free of driver crates and of lifetimes that
//! borrow the connection, so a WASM plugin can implement [`DbDriver`] by
//! marshalling these types as JSON (all of them are `serde`).

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::ConnectionSpec;

/// A boxed, sendable future (object-safe async).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Result alias for database operations.
pub type DbResult<T> = Result<T, DbError>;

/// Errors from the database layer.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// The connection definition is invalid or incomplete.
    #[error("invalid connection: {0}")]
    Config(String),
    /// No driver is registered for this kind.
    #[error("no database driver for kind `{0}`")]
    UnknownKind(String),
    /// Connecting (or tunnelling) failed.
    #[error("connect failed: {0}")]
    Connect(String),
    /// The server rejected or failed the statement.
    #[error("query failed: {0}")]
    Query(String),
    /// The statement writes but the connection is read-only.
    #[error(
        "refused: {0}; this connection is read-only (set `allow_writes = true` to permit writes)"
    )]
    WriteRefused(String),
    /// The statement writes against a production environment and was not confirmed.
    #[error("write to a production environment needs confirmation: {0}")]
    ConfirmationRequired(String),
    /// The statement exceeded its timeout and was cancelled.
    #[error("query timed out after {0} ms")]
    Timeout(u64),
    /// The statement was cancelled.
    #[error("query cancelled")]
    Cancelled,
    /// The driver does not support this operation or value.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// File or process I/O failed.
    #[error("io: {0}")]
    Io(String),
}

/// One value in a result row or a bound parameter.
///
/// Dates, times, timestamps and UUIDs are ISO-8601 / canonical text so the
/// type is trivially serialisable; `Decimal` keeps exact digits as a string.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum DbValue {
    /// SQL NULL.
    Null,
    /// Boolean.
    Bool(bool),
    /// 64-bit signed integer (smaller ints widen).
    Int(i64),
    /// Unsigned integer too large for `i64`, as decimal text.
    UInt(u64),
    /// Floating point.
    Float(f64),
    /// Exact decimal / numeric, as a string.
    Decimal(String),
    /// Text.
    Text(String),
    /// Binary data (serialised as an array of numbers).
    Bytes(Vec<u8>),
    /// JSON / JSONB document.
    Json(serde_json::Value),
    /// `YYYY-MM-DD`.
    Date(String),
    /// `HH:MM:SS[.fff]`.
    Time(String),
    /// `YYYY-MM-DDTHH:MM:SS[.fff][Z|+hh:mm]`.
    Timestamp(String),
    /// Canonical hyphenated UUID.
    Uuid(String),
    /// Array of values.
    Array(Vec<DbValue>),
}

impl DbValue {
    /// Plain-text rendering for tables and CSV (`NULL` for null).
    pub fn display(&self) -> String {
        match self {
            DbValue::Null => "NULL".into(),
            DbValue::Bool(b) => b.to_string(),
            DbValue::Int(i) => i.to_string(),
            DbValue::UInt(i) => i.to_string(),
            DbValue::Float(f) => f.to_string(),
            DbValue::Decimal(s)
            | DbValue::Text(s)
            | DbValue::Date(s)
            | DbValue::Time(s)
            | DbValue::Timestamp(s)
            | DbValue::Uuid(s) => s.clone(),
            DbValue::Bytes(b) => {
                let mut s = String::with_capacity(2 + b.len() * 2);
                s.push_str("\\x");
                for byte in b {
                    s.push_str(&format!("{byte:02x}"));
                }
                s
            }
            DbValue::Json(v) => v.to_string(),
            DbValue::Array(a) => {
                let parts: Vec<String> = a.iter().map(DbValue::display).collect();
                format!("[{}]", parts.join(", "))
            }
        }
    }

    /// Lossless-as-possible JSON (decimals and 64-bit values stay exact via strings only
    /// where JSON numbers would lose precision).
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::Value as J;
        match self {
            DbValue::Null => J::Null,
            DbValue::Bool(b) => J::Bool(*b),
            DbValue::Int(i) => J::from(*i),
            DbValue::UInt(u) => J::from(*u),
            DbValue::Float(f) => serde_json::Number::from_f64(*f).map_or(J::Null, J::Number),
            DbValue::Json(v) => v.clone(),
            DbValue::Array(a) => J::Array(a.iter().map(DbValue::to_json).collect()),
            DbValue::Bytes(_) => J::String(self.display()),
            other => J::String(other.display()),
        }
    }

    /// The text of a `Text`/`Decimal`/etc. value, tolerant of UTF-8 `Bytes`.
    pub fn as_text(&self) -> Option<String> {
        match self {
            DbValue::Null => None,
            DbValue::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
            other => Some(other.display()),
        }
    }

    /// The value as an integer, if it is one (or numeric text).
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            DbValue::Int(i) => Some(*i),
            DbValue::UInt(u) => i64::try_from(*u).ok(),
            DbValue::Bool(b) => Some(i64::from(*b)),
            DbValue::Text(s) | DbValue::Decimal(s) => s.parse().ok(),
            _ => None,
        }
    }
}

/// A result column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    /// Column name (or alias).
    pub name: String,
    /// Driver type name, e.g. `INT4`, `VARCHAR`, `TEXT`.
    pub type_name: String,
}

/// Per-query limits requested by the caller (already merged with connection defaults).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryOptions {
    /// Give up (and cancel) after this long.
    pub timeout: Duration,
    /// Stop streaming after this many rows and mark the result truncated.
    pub max_rows: usize,
}

impl Default for QueryOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_millis(crate::config::DEFAULT_TIMEOUT_MS),
            max_rows: crate::config::DEFAULT_MAX_ROWS,
        }
    }
}

/// A pull-based stream of rows. Owned (`'static`) so it can cross a plugin boundary.
pub trait RowStream: Send {
    /// Result columns, known before the first row.
    fn columns(&self) -> &[Column];
    /// Next row, or `None` at the end.
    fn next(&mut self) -> BoxFuture<'_, DbResult<Option<Vec<DbValue>>>>;
}

/// Opens connections of one kind. Implemented by built-in drivers and WASM plugins.
pub trait DbDriver: Send + Sync {
    /// The `kind` string this driver serves (`postgres`, `mysql`, ...).
    fn kind(&self) -> &'static str;
    /// Open a connection. `spec` is fully resolved (no `{{vars}}`).
    fn connect<'a>(
        &'a self,
        spec: &'a ConnectionSpec,
    ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>>;
}

/// One open database connection.
pub trait DbConnection: Send + Sync {
    /// Run a statement and stream its rows. `params` bind to the driver's native placeholders.
    fn query<'a>(
        &'a self,
        sql: &'a str,
        params: &'a [DbValue],
        opts: &'a QueryOptions,
    ) -> BoxFuture<'a, DbResult<Box<dyn RowStream>>>;
    /// Rows of the *estimated* plan of `sql`, for servers where asking for a plan is a session
    /// mode rather than a statement (SQL Server). Must never execute `sql`; drivers that cannot
    /// guarantee that keep this default, which refuses.
    fn estimated_plan<'a>(
        &'a self,
        _sql: &'a str,
        _opts: &'a QueryOptions,
    ) -> BoxFuture<'a, DbResult<Vec<Vec<DbValue>>>> {
        Box::pin(async {
            Err(DbError::Unsupported(
                "this driver cannot produce an estimated plan".into(),
            ))
        })
    }
    /// Run a statement and return the number of rows affected.
    fn execute<'a>(&'a self, sql: &'a str, params: &'a [DbValue]) -> BoxFuture<'a, DbResult<u64>>;
    /// Describe databases, schemas, tables, views, columns and indexes.
    fn schema<'a>(&'a self) -> BoxFuture<'a, DbResult<SchemaInfo>>;
    /// Cancel whatever statement is currently running (best effort, callable from any task).
    fn cancel<'a>(&'a self) -> BoxFuture<'a, DbResult<()>>;
    /// Cheap liveness check.
    fn ping<'a>(&'a self) -> BoxFuture<'a, DbResult<()>>;
    /// Close the connection and release resources.
    fn close<'a>(&'a self) -> BoxFuture<'a, DbResult<()>>;
}

/// Table or view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableKind {
    /// Base table.
    Table,
    /// View (including materialized views where the server reports them).
    View,
}

/// A table column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnInfo {
    /// Column name.
    pub name: String,
    /// Declared type.
    pub data_type: String,
    /// Whether NULL is allowed.
    pub nullable: bool,
    /// Part of the primary key.
    pub primary_key: bool,
    /// Default expression, if any.
    pub default: Option<String>,
}

/// An index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexInfo {
    /// Index name.
    pub name: String,
    /// Indexed columns in order.
    pub columns: Vec<String>,
    /// Unique index.
    pub unique: bool,
    /// Backs the primary key.
    pub primary: bool,
}

/// A table or view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableInfo {
    /// Table name.
    pub name: String,
    /// Table or view.
    pub kind: TableKind,
    /// Columns in ordinal order.
    pub columns: Vec<ColumnInfo>,
    /// Indexes.
    pub indexes: Vec<IndexInfo>,
}

/// A schema (namespace) and its tables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaNode {
    /// Schema name (`main` for SQLite, the database for MySQL).
    pub name: String,
    /// Tables and views.
    pub tables: Vec<TableInfo>,
}

/// Introspection result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaInfo {
    /// Databases visible on the server (just the current one when the server cannot list).
    pub databases: Vec<String>,
    /// Schemas of the current database.
    pub schemas: Vec<SchemaNode>,
}

/// Fully collected result of a statement.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueryResult {
    /// Columns.
    pub columns: Vec<Column>,
    /// Rows (at most `max_rows`).
    pub rows: Vec<Vec<DbValue>>,
    /// More rows existed than `max_rows`.
    pub truncated: bool,
    /// Wall time in milliseconds.
    pub elapsed_ms: u64,
}
