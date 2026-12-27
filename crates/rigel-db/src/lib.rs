//! Database connections for Rigel.
//!
//! * [`core`]: the object-safe [`DbDriver`] / [`DbConnection`] contract (plugin-friendly).
//! * [`config`]: `databases/<name>.toml` connection files; secrets only by reference.
//! * [`session::Database`]: a connection wrapped with read-only-by-default writes,
//!   production confirmation, timeout, row cap and cancellation.
//! * [`classify`]: the conservative SQL write classifier.
//! * Drivers: [`postgres`], [`mysql`], [`sqlite`], [`mssql`]; add more with
//!   [`Registry::register`] (lane N2 adds MongoDB, Redis, DynamoDB this way).
//! * [`tunnel`]: SSH tunnels via the system `ssh` client.

pub mod classify;
pub mod config;
pub mod core;
pub mod diff;
pub mod explain;
pub mod find;
pub mod mssql;
pub mod mysql;
pub mod postgres;
pub mod registry;
pub mod schema;
pub mod script;
pub mod session;
pub mod split;
pub mod sqlite;
pub mod tunnel;

mod sqlx_common;

#[cfg(all(test, feature = "live-db"))]
mod live_tests;

pub use classify::{Dialect, SqlClass, classify};
pub use config::{
    ConnectionConfig, ConnectionSpec, ResolveContext, list_connections, load_connection,
    save_connection,
};
pub use core::{
    Column, DbConnection, DbDriver, DbError, DbResult, DbValue, QueryOptions, QueryResult,
    RowStream, SchemaInfo,
};
pub use diff::{CellChange, ChangedRow, ResultDiff, diff_results};
pub use explain::{PlanFormat, QueryPlan, explain};
pub use find::{FindHit, FindOptions, FindReport, MatchMode, find_value};
pub use registry::Registry;
pub use script::{OnError, ScriptOptions, StatementOutcome, StatementStatus, run_script};
pub use session::{ConfirmHook, Database, WritePolicy, WriteRequest, confirm_write};
pub use split::{ScriptStatement, split_script, split_statements};
