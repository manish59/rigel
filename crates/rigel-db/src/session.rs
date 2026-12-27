//! [`Database`]: a connection plus the safety policy every caller gets for free
//! (read-only by default, production confirmation, timeout, row cap, cancellation).

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::classify::{Dialect, SqlClass, classify};
use crate::config::ConnectionSpec;
use crate::core::{
    Column, DbConnection, DbError, DbResult, DbValue, QueryOptions, QueryResult, RowStream,
    SchemaInfo,
};
use crate::registry::Registry;

/// Context handed to the production-write confirmation hook.
#[derive(Debug, Clone)]
pub struct WriteRequest {
    /// The statement about to run.
    pub sql: String,
    /// Why it was classified as a write.
    pub reason: String,
}

/// Hook asked before a write runs against a production environment. Return `true` to proceed.
pub type ConfirmHook = Arc<dyn Fn(&WriteRequest) -> bool + Send + Sync>;

/// Decide whether a write may proceed in an environment.
///
/// Outside production this is always `true`. In production the hook must exist and approve;
/// with no hook (e.g. a non-interactive run) the write is denied.
pub fn confirm_write(
    env_is_production: bool,
    hook: Option<&ConfirmHook>,
    request: &WriteRequest,
) -> bool {
    if !env_is_production {
        return true;
    }
    hook.is_some_and(|h| h(request))
}

/// Write policy for one [`Database`].
#[derive(Clone, Default)]
pub struct WritePolicy {
    /// Mirrors `allow_writes` on the connection.
    pub allow_writes: bool,
    /// The active environment is marked production.
    pub env_is_production: bool,
    /// Confirmation hook for production writes.
    pub confirm: Option<ConfirmHook>,
}

/// A guarded, open database connection.
pub struct Database {
    conn: Arc<dyn DbConnection>,
    dialect: Dialect,
    policy: WritePolicy,
    defaults: QueryOptions,
}

/// Longest a connect may take: a host that does not answer fails at once instead of
/// waiting for the operating system's TCP timeout (minutes).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

impl Database {
    /// Connect using the registry and wrap the connection in the policy from `spec`.
    /// Gives up after [`CONNECT_TIMEOUT`] (the spec's timeout is per query, not per connect).
    pub async fn open(
        registry: &Registry,
        spec: &ConnectionSpec,
        policy: WritePolicy,
    ) -> DbResult<Self> {
        let limit = CONNECT_TIMEOUT;
        let conn = tokio::time::timeout(limit, registry.connect(spec))
            .await
            .map_err(|_| {
                DbError::Connect(format!(
                    "timed out after {} s connecting to the {} server",
                    limit.as_secs().max(1),
                    spec.kind
                ))
            })??;
        Ok(Self::new(Arc::from(conn), spec, policy))
    }

    /// Wrap an existing connection (tests, plugins).
    pub fn new(
        conn: Arc<dyn DbConnection>,
        spec: &ConnectionSpec,
        mut policy: WritePolicy,
    ) -> Self {
        policy.allow_writes = spec.allow_writes;
        Self {
            conn,
            dialect: Dialect::for_kind(&spec.kind),
            policy,
            defaults: QueryOptions {
                timeout: Duration::from_millis(spec.timeout_ms),
                max_rows: spec.max_rows,
            },
        }
    }

    /// Default limits from the connection definition.
    pub fn defaults(&self) -> QueryOptions {
        self.defaults
    }

    /// The SQL dialect of this connection.
    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    /// The raw connection (bypasses the write guard; for schema browsing and plugins).
    pub fn raw(&self) -> &Arc<dyn DbConnection> {
        &self.conn
    }

    fn check_write(&self, sql: &str) -> DbResult<()> {
        if let SqlClass::Write(reason) = classify(sql, self.dialect) {
            if !self.policy.allow_writes {
                return Err(DbError::WriteRefused(reason));
            }
            let req = WriteRequest {
                sql: sql.to_owned(),
                reason: reason.clone(),
            };
            if !confirm_write(
                self.policy.env_is_production,
                self.policy.confirm.as_ref(),
                &req,
            ) {
                return Err(DbError::ConfirmationRequired(reason));
            }
        }
        Ok(())
    }

    /// Start a guarded, streaming query. Rows stop at `max_rows` and the timeout covers
    /// the whole stream; on either, the server-side statement is cancelled.
    pub async fn stream(
        &self,
        sql: &str,
        params: &[DbValue],
        opts: Option<QueryOptions>,
    ) -> DbResult<GuardedStream> {
        self.check_write(sql)?;
        let opts = opts.unwrap_or(self.defaults);
        let deadline = tokio::time::Instant::now() + opts.timeout;
        let started = Instant::now();
        let inner =
            match tokio::time::timeout_at(deadline, self.conn.query(sql, params, &opts)).await {
                Ok(r) => r?,
                Err(_) => {
                    let _ = self.conn.cancel().await;
                    return Err(DbError::Timeout(opts.timeout.as_millis() as u64));
                }
            };
        Ok(GuardedStream {
            inner: Some(inner),
            conn: self.conn.clone(),
            deadline,
            timeout_ms: opts.timeout.as_millis() as u64,
            remaining: opts.max_rows,
            truncated: false,
            started,
        })
    }

    /// Run a query and collect up to `max_rows` rows.
    pub async fn query(
        &self,
        sql: &str,
        params: &[DbValue],
        opts: Option<QueryOptions>,
    ) -> DbResult<QueryResult> {
        let mut s = self.stream(sql, params, opts).await?;
        let columns = s.columns().to_vec();
        let mut rows = Vec::new();
        while let Some(r) = s.next().await? {
            rows.push(r);
        }
        Ok(QueryResult {
            columns,
            rows,
            truncated: s.truncated(),
            elapsed_ms: s.started.elapsed().as_millis() as u64,
        })
    }

    /// Run a write statement; returns rows affected. Subject to the same guard and timeout.
    pub async fn execute(&self, sql: &str, params: &[DbValue]) -> DbResult<u64> {
        self.check_write(sql)?;
        match tokio::time::timeout(self.defaults.timeout, self.conn.execute(sql, params)).await {
            Ok(r) => r,
            Err(_) => {
                let _ = self.conn.cancel().await;
                Err(DbError::Timeout(self.defaults.timeout.as_millis() as u64))
            }
        }
    }

    /// Introspect the database.
    pub async fn schema(&self) -> DbResult<SchemaInfo> {
        match tokio::time::timeout(self.defaults.timeout, self.conn.schema()).await {
            Ok(r) => r,
            Err(_) => {
                let _ = self.conn.cancel().await;
                Err(DbError::Timeout(self.defaults.timeout.as_millis() as u64))
            }
        }
    }

    /// Cancel the running statement.
    pub async fn cancel(&self) -> DbResult<()> {
        self.conn.cancel().await
    }

    /// Liveness check.
    pub async fn ping(&self) -> DbResult<()> {
        self.conn.ping().await
    }

    /// Close the connection.
    pub async fn close(&self) -> DbResult<()> {
        self.conn.close().await
    }
}

/// A row stream with the row cap, deadline and cancellation applied.
pub struct GuardedStream {
    inner: Option<Box<dyn RowStream>>,
    conn: Arc<dyn DbConnection>,
    deadline: tokio::time::Instant,
    timeout_ms: u64,
    remaining: usize,
    truncated: bool,
    started: Instant,
}

impl GuardedStream {
    /// Result columns.
    pub fn columns(&self) -> &[Column] {
        self.inner.as_ref().map_or(&[], |s| s.columns())
    }

    /// More rows were available than the cap allowed. Valid once `next` returned `None`.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Next row, `None` at the end or at the cap.
    pub async fn next(&mut self) -> DbResult<Option<Vec<DbValue>>> {
        let Some(inner) = self.inner.as_mut() else {
            return Ok(None);
        };
        let r = tokio::time::timeout_at(self.deadline, inner.next()).await;
        match r {
            Err(_) => {
                self.inner = None;
                let _ = self.conn.cancel().await;
                Err(DbError::Timeout(self.timeout_ms))
            }
            Ok(Err(e)) => {
                self.inner = None;
                Err(e)
            }
            Ok(Ok(None)) => {
                self.inner = None;
                Ok(None)
            }
            Ok(Ok(Some(row))) => {
                if self.remaining == 0 {
                    self.truncated = true;
                    self.inner = None; // drop the stream, then stop the statement
                    let _ = self.conn.cancel().await;
                    Ok(None)
                } else {
                    self.remaining -= 1;
                    Ok(Some(row))
                }
            }
        }
    }
}
