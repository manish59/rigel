//! SQLite driver (in-process, via sqlx).
//!
//! Read-only by default: the file is opened with `SQLITE_OPEN_READONLY` unless
//! `allow_writes`. Cancellation calls `sqlite3_interrupt` on the connection handle.

use std::str::FromStr;
use std::sync::{Arc, Mutex};

use sqlx::query::Query;
use sqlx::sqlite::{SqliteArguments, SqliteConnectOptions, SqliteRow};
use sqlx::{Column as _, Connection, Row, Sqlite, SqliteConnection, TypeInfo, ValueRef};

use crate::classify::Dialect;
use crate::config::ConnectionSpec;
use crate::core::{
    BoxFuture, DbConnection, DbDriver, DbError, DbResult, DbValue, QueryOptions, RowStream,
    SchemaInfo,
};
use crate::sqlx_common::{CancelFn, sqlx_conn};

/// The SQLite driver.
pub struct SqliteDriver;

type Q<'q> = Query<'q, Sqlite, SqliteArguments>;

/// Bind one parameter (SQLite is dynamically typed; the declared type is not needed).
fn bind<'q>(q: Q<'q>, v: &DbValue, _ty: Option<&sqlx::sqlite::SqliteTypeInfo>) -> DbResult<Q<'q>> {
    Ok(match v {
        DbValue::Null => q.bind(None::<i64>),
        DbValue::Bool(b) => q.bind(*b),
        DbValue::Int(i) => q.bind(*i),
        DbValue::UInt(u) => {
            q.bind(i64::try_from(*u).map_err(|_| {
                DbError::Unsupported("integer exceeds SQLite's 64-bit range".into())
            })?)
        }
        DbValue::Float(f) => q.bind(*f),
        DbValue::Bytes(b) => q.bind(b.clone()),
        DbValue::Json(j) => q.bind(j.to_string()),
        DbValue::Array(_) => return Err(DbError::Unsupported("array parameters in SQLite".into())),
        DbValue::Decimal(s)
        | DbValue::Text(s)
        | DbValue::Date(s)
        | DbValue::Time(s)
        | DbValue::Timestamp(s)
        | DbValue::Uuid(s) => q.bind(s.clone()),
    })
}

fn decode(row: &SqliteRow) -> Vec<DbValue> {
    (0..row.len()).map(|i| decode_cell(row, i)).collect()
}

fn decode_cell(row: &SqliteRow, i: usize) -> DbValue {
    let Ok(raw) = row.try_get_raw(i) else {
        return DbValue::Null;
    };
    if raw.is_null() {
        return DbValue::Null;
    }
    // The declared column type (BOOLEAN, DATE, ...) wins over the value's storage class.
    let mut name = row.columns()[i].type_info().name().to_ascii_uppercase();
    if name == "NULL" {
        name = raw.type_info().name().to_ascii_uppercase();
    }
    drop(raw);
    if name.contains("BOOL")
        && let Ok(b) = row.try_get::<bool, _>(i)
    {
        return DbValue::Bool(b);
    }
    if matches!(name.as_str(), "DATE" | "DATETIME" | "TIMESTAMP" | "TIME")
        && let Ok(s) = row.try_get_unchecked::<String, _>(i)
    {
        return match name.as_str() {
            "DATE" => DbValue::Date(s),
            "TIME" => DbValue::Time(s),
            _ => DbValue::Timestamp(s),
        };
    }
    if let Ok(v) = row.try_get::<i64, _>(i) {
        return DbValue::Int(v);
    }
    if let Ok(v) = row.try_get::<f64, _>(i) {
        return DbValue::Float(v);
    }
    if let Ok(v) = row.try_get::<String, _>(i) {
        return DbValue::Text(v);
    }
    if let Ok(v) = row.try_get::<Vec<u8>, _>(i) {
        return DbValue::Bytes(v);
    }
    DbValue::Null
}

sqlx_conn! {
    conn = SqliteConnection,
    query = Q<'_>,
    affected = |r: &sqlx::sqlite::SqliteQueryResult| r.rows_affected()
}

struct Conn {
    inner: SqlxConn,
    /// Raw `sqlite3*` as an address; `None` once closed. Guarded so `interrupt` never races `close`.
    handle: Arc<Mutex<Option<usize>>>,
}

impl DbDriver for SqliteDriver {
    fn kind(&self) -> &'static str {
        "sqlite"
    }

    fn connect<'a>(
        &'a self,
        spec: &'a ConnectionSpec,
    ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>> {
        Box::pin(async move {
            let path = spec
                .database
                .as_deref()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    DbError::Config("sqlite needs `database` (a file path or :memory:)".into())
                })?;
            let memory = path == ":memory:";
            let mut opts = if memory {
                SqliteConnectOptions::from_str("sqlite::memory:")
                    .map_err(|e| DbError::Config(e.to_string()))?
            } else {
                SqliteConnectOptions::new().filename(path)
            };
            if !memory {
                opts = opts
                    .read_only(!spec.allow_writes)
                    .create_if_missing(spec.allow_writes);
            }
            let mut conn = SqliteConnection::connect_with(&opts)
                .await
                .map_err(|e| DbError::Connect(e.to_string()))?;
            let raw = conn
                .lock_handle()
                .await
                .map_err(|e| DbError::Connect(e.to_string()))?
                .as_raw_handle()
                .as_ptr() as usize;
            let handle = Arc::new(Mutex::new(Some(raw)));
            let h = handle.clone();
            let cancel: CancelFn = Arc::new(move || {
                let h = h.clone();
                Box::pin(async move {
                    if let Ok(g) = h.lock()
                        && let Some(p) = *g
                    {
                        // SAFETY: the pointer is a live sqlite3 handle (cleared under this
                        // same lock before the connection closes) and sqlite3_interrupt
                        // is documented as safe to call from any thread.
                        unsafe {
                            libsqlite3_sys::sqlite3_interrupt(p as *mut libsqlite3_sys::sqlite3)
                        };
                    }
                    Ok(())
                })
            });
            Ok(Box::new(Conn {
                inner: SqlxConn::new(conn, cancel),
                handle,
            }) as Box<dyn DbConnection>)
        })
    }
}

impl DbConnection for Conn {
    fn query<'a>(
        &'a self,
        sql: &'a str,
        params: &'a [DbValue],
        _opts: &'a QueryOptions,
    ) -> BoxFuture<'a, DbResult<Box<dyn RowStream>>> {
        Box::pin(self.inner.start(sql, params))
    }
    fn execute<'a>(&'a self, sql: &'a str, params: &'a [DbValue]) -> BoxFuture<'a, DbResult<u64>> {
        Box::pin(self.inner.run_execute(sql, params))
    }
    fn schema<'a>(&'a self) -> BoxFuture<'a, DbResult<SchemaInfo>> {
        Box::pin(async move {
            let q = crate::schema::queries(Dialect::Sqlite)
                .ok_or_else(|| DbError::Unsupported("schema".into()))?;
            let dbs = self.inner.rows(q.databases).await?;
            let cols = self.inner.rows(q.columns).await?;
            let idx = self.inner.rows(q.indexes).await?;
            Ok(crate::schema::build(&dbs, &cols, &idx))
        })
    }
    fn cancel<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        (self.inner.cancel)()
    }
    fn ping<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(async move { self.inner.run_execute("SELECT 1", &[]).await.map(|_| ()) })
    }
    fn close<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(async move {
            if let Ok(mut g) = self.handle.lock() {
                *g = None;
            }
            self.inner.close_conn().await
        })
    }
}
