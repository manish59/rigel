//! Plumbing shared by the sqlx-based drivers (Postgres, MySQL, SQLite).
//!
//! A query runs in a spawned task that owns the connection lock and pushes decoded rows
//! through a bounded channel. The returned [`ChanStream`] is therefore `'static`, applies
//! back-pressure, and stops the task when dropped (the next `send` fails).

use tokio::sync::mpsc;

use crate::core::{BoxFuture, Column, DbError, DbResult, DbValue, RowStream};

/// Rows buffered between the driver task and the consumer.
pub(crate) const CHANNEL_ROWS: usize = 256;

/// Row stream fed by a driver task.
pub(crate) struct ChanStream {
    pub(crate) columns: Vec<Column>,
    pub(crate) rx: mpsc::Receiver<DbResult<Vec<DbValue>>>,
}

impl RowStream for ChanStream {
    fn columns(&self) -> &[Column] {
        &self.columns
    }
    fn next(&mut self) -> BoxFuture<'_, DbResult<Option<Vec<DbValue>>>> {
        Box::pin(async move {
            match self.rx.recv().await {
                None => Ok(None),
                Some(Ok(row)) => Ok(Some(row)),
                Some(Err(e)) => Err(e),
            }
        })
    }
}

pub(crate) fn query_err(e: sqlx::Error) -> DbError {
    DbError::Query(describe_sqlx(&e))
}

/// A user-facing message for a driver error. sqlx's Postgres `Display` appends the
/// server's *C source* line ("at line 1449"), which means nothing to the user; use the
/// message with the SQLSTATE, the position in the statement, detail and hint instead.
pub(crate) fn describe_sqlx(e: &sqlx::Error) -> String {
    let Some(db) = e.as_database_error() else {
        return e.to_string();
    };
    let mut out = db.message().to_owned();
    let mut extra = String::new();
    if let Some(pg) = db.try_downcast_ref::<sqlx::postgres::PgDatabaseError>() {
        if let sqlx::postgres::PgErrorPosition::Original(pos) = pg
            .position()
            .unwrap_or(sqlx::postgres::PgErrorPosition::Original(0))
            && pos > 0
        {
            out.push_str(&format!(" (at character {pos})"));
        }
        if let Some(d) = pg.detail() {
            extra.push_str(&format!("\ndetail: {d}"));
        }
        if let Some(h) = pg.hint() {
            extra.push_str(&format!("\nhint: {h}"));
        }
    }
    if let Some(code) = db.code() {
        out.push_str(&format!(" [{code}]"));
    }
    out.push_str(&extra);
    out
}

/// Drain a stream into memory (schema introspection helpers).
pub(crate) async fn collect(mut s: Box<dyn RowStream>) -> DbResult<Vec<Vec<DbValue>>> {
    let mut rows = Vec::new();
    while let Some(r) = s.next().await? {
        rows.push(r);
    }
    Ok(rows)
}

/// Define the connection type for one sqlx backend.
///
/// Expects, in scope at the call site: `bind(query, &DbValue, Option<&TypeInfo>) ->
/// DbResult<query>` and `decode(&Row) -> Vec<DbValue>`. The type is the parameter type of the
/// prepared statement the query will reuse (Postgres infers it from the SQL; the statement is
/// cached by text, so the bound value must be encoded as that type, not its own).
macro_rules! sqlx_conn {
    (
        conn = $Conn:ty,
        query = $Query:ty,
        affected = $affected:expr
    ) => {
        /// An open connection; one statement at a time.
        pub(crate) struct SqlxConn {
            pub(crate) conn: ::std::sync::Arc<::tokio::sync::Mutex<Option<$Conn>>>,
            pub(crate) cancel: crate::sqlx_common::CancelFn,
        }

        impl SqlxConn {
            pub(crate) fn new(conn: $Conn, cancel: crate::sqlx_common::CancelFn) -> Self {
                Self {
                    conn: ::std::sync::Arc::new(::tokio::sync::Mutex::new(Some(conn))),
                    cancel,
                }
            }

            pub(crate) async fn start(
                &self,
                sql: &str,
                params: &[crate::core::DbValue],
            ) -> crate::core::DbResult<Box<dyn crate::core::RowStream>> {
                use ::sqlx::{
                    Column as _, Executor as _, SqlSafeStr as _, Statement as _, TypeInfo as _,
                };
                use ::tokio::sync::{mpsc, oneshot};
                let sql = sql.to_owned();
                let params = params.to_vec();
                let conn = self.conn.clone();
                let (tx, rx) = mpsc::channel(crate::sqlx_common::CHANNEL_ROWS);
                let (htx, hrx) =
                    oneshot::channel::<crate::core::DbResult<Vec<crate::core::Column>>>();
                ::tokio::spawn(async move {
                    let mut guard = conn.lock().await;
                    let Some(c) = guard.as_mut() else {
                        let _ =
                            htx.send(Err(crate::core::DbError::Query("connection closed".into())));
                        return;
                    };
                    let (cols, ptypes) = match (&mut *c)
                        .prepare(::sqlx::AssertSqlSafe(sql.clone()).into_sql_str())
                        .await
                    {
                        Ok(st) => (
                            st.columns()
                                .iter()
                                .map(|c| crate::core::Column {
                                    name: c.name().to_owned(),
                                    type_name: c.type_info().name().to_owned(),
                                })
                                .collect::<Vec<_>>(),
                            match st.parameters() {
                                Some(::sqlx::Either::Left(t)) => t.to_vec(),
                                _ => Vec::new(),
                            },
                        ),
                        Err(e) => {
                            let _ = htx.send(Err(crate::sqlx_common::query_err(e)));
                            return;
                        }
                    };
                    let mut q: $Query = ::sqlx::query(::sqlx::AssertSqlSafe(sql));
                    for (i, p) in params.iter().enumerate() {
                        q = match bind(q, p, ptypes.get(i)) {
                            Ok(q) => q,
                            Err(e) => {
                                let _ = htx.send(Err(e));
                                return;
                            }
                        };
                    }
                    if htx.send(Ok(cols)).is_err() {
                        return;
                    }
                    use ::futures_util::StreamExt as _;
                    let mut s = q.fetch(&mut *c);
                    while let Some(item) = s.next().await {
                        let msg = item
                            .map(|row| decode(&row))
                            .map_err(crate::sqlx_common::query_err);
                        let failed = msg.is_err();
                        if tx.send(msg).await.is_err() || failed {
                            break;
                        }
                    }
                });
                let columns = hrx
                    .await
                    .map_err(|_| crate::core::DbError::Query("query task ended".into()))??;
                Ok(Box::new(crate::sqlx_common::ChanStream { columns, rx }))
            }

            pub(crate) async fn run_execute(
                &self,
                sql: &str,
                params: &[crate::core::DbValue],
            ) -> crate::core::DbResult<u64> {
                use ::sqlx::{Executor as _, SqlSafeStr as _, Statement as _};
                let mut guard = self.conn.lock().await;
                let c = guard
                    .as_mut()
                    .ok_or_else(|| crate::core::DbError::Query("connection closed".into()))?;
                // Prepare first (a cache hit when the statement ran before) so parameters are
                // encoded as the types the cached statement declares.
                let ptypes = if params.is_empty() {
                    Vec::new()
                } else {
                    let st = (&mut *c)
                        .prepare(::sqlx::AssertSqlSafe(sql.to_owned()).into_sql_str())
                        .await
                        .map_err(crate::sqlx_common::query_err)?;
                    match st.parameters() {
                        Some(::sqlx::Either::Left(t)) => t.to_vec(),
                        _ => Vec::new(),
                    }
                };
                let mut q: $Query = ::sqlx::query(::sqlx::AssertSqlSafe(sql.to_owned()));
                for (i, p) in params.iter().enumerate() {
                    q = bind(q, p, ptypes.get(i))?;
                }
                let r = (&mut *c)
                    .execute(q)
                    .await
                    .map_err(crate::sqlx_common::query_err)?;
                let f: fn(&_) -> u64 = $affected;
                Ok(f(&r))
            }

            pub(crate) async fn rows(
                &self,
                sql: &str,
            ) -> crate::core::DbResult<Vec<Vec<crate::core::DbValue>>> {
                crate::sqlx_common::collect(self.start(sql, &[]).await?).await
            }

            pub(crate) async fn close_conn(&self) -> crate::core::DbResult<()> {
                use ::sqlx::Connection as _;
                let mut guard = self.conn.lock().await;
                if let Some(c) = guard.take() {
                    c.close().await.map_err(crate::sqlx_common::query_err)?;
                }
                Ok(())
            }
        }
    };
}
pub(crate) use sqlx_conn;

/// Cancels the statement running on a connection (server-side where the protocol allows).
pub(crate) type CancelFn =
    std::sync::Arc<dyn Fn() -> BoxFuture<'static, DbResult<()>> + Send + Sync>;
