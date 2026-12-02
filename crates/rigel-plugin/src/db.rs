//! A WASM plugin as a `rigel-db` driver.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rigel_db::core::{
    BoxFuture, Column, DbConnection, DbDriver, DbError, DbResult, DbValue, QueryOptions, RowStream,
    SchemaInfo,
};
use rigel_db::{ConnectionSpec, Registry};

use crate::error::PluginError;
use crate::loaded::LoadedPlugin;
use crate::manifest::Kind;
use crate::runtime::{DbBindings, Instance, Prepared, guest, instantiate_db};

/// Rows fetched from the plugin per call.
const BATCH: u32 = 256;

/// `DbDriver` backed by a plugin.
pub struct WasmDbDriver {
    plugin: Arc<LoadedPlugin>,
    kind: &'static str,
}

impl WasmDbDriver {
    /// Wrap a loaded database plugin. Asks the plugin for its `kind` once.
    pub fn new(plugin: Arc<LoadedPlugin>) -> Result<Self, PluginError> {
        if plugin.kind != Kind::Database {
            return Err(PluginError::WrongKind {
                id: plugin.id().into(),
                kind: "database",
            });
        }
        let mut inst = open(&plugin)?;
        let kind = inst.call(|b, s| b.rigel_plugin_db_driver().call_kind(s))?;
        // Registered once per process; the leak is a few bytes per plugin.
        let kind: &'static str = Box::leak(kind.into_boxed_str());
        Ok(Self { plugin, kind })
    }

    /// Register this driver in `registry` under the plugin's `kind`.
    pub fn register(self, registry: &mut Registry) {
        registry.register(Arc::new(self));
    }
}

fn open(plugin: &LoadedPlugin) -> Result<Instance<DbBindings>, PluginError> {
    let Prepared::Db(pre) = &plugin.prepared else {
        return Err(PluginError::WrongKind {
            id: plugin.id().into(),
            kind: "database",
        });
    };
    instantiate_db(
        pre,
        plugin.id(),
        &plugin.caps,
        plugin.limits,
        plugin.secrets.clone(),
    )
}

struct Inner {
    inst: Mutex<Instance<DbBindings>>,
    handle: u32,
    busy: AtomicBool,
    cancel: Arc<AtomicBool>,
    id: String,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Instance<DbBindings>> {
        self.inst.lock().unwrap_or_else(|e| e.into_inner())
    }
}

async fn blocking<T: Send + 'static>(
    inner: &Arc<Inner>,
    f: impl FnOnce(&mut Instance<DbBindings>, u32) -> Result<T, PluginError> + Send + 'static,
) -> DbResult<T> {
    let inner = inner.clone();
    tokio::task::spawn_blocking(move || {
        let mut g = inner.lock();
        inner.busy.store(true, Ordering::Relaxed);
        let r = f(&mut g, inner.handle);
        inner.busy.store(false, Ordering::Relaxed);
        r
    })
    .await
    .map_err(|e| DbError::Query(format!("plugin task failed: {e}")))?
    .map_err(to_db)
}

fn to_db(e: PluginError) -> DbError {
    match &e {
        PluginError::Trap { message, .. } if message.contains("cancelled") => DbError::Cancelled,
        PluginError::Guest { message, .. } => DbError::Query(message.clone()),
        _ => DbError::Query(e.to_string()),
    }
}

impl DbDriver for WasmDbDriver {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn connect<'a>(
        &'a self,
        spec: &'a ConnectionSpec,
    ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>> {
        Box::pin(async move {
            let spec_json = spec_json(spec);
            let plugin = self.plugin.clone();
            let (inst, handle) = tokio::task::spawn_blocking(move || {
                let mut inst = open(&plugin)?;
                let id = plugin.id().to_owned();
                let h = inst.call(|b, s| b.rigel_plugin_db_driver().call_connect(s, &spec_json))?;
                Ok::<_, PluginError>((inst, guest(&id, h)?))
            })
            .await
            .map_err(|e| DbError::Connect(format!("plugin task failed: {e}")))?
            .map_err(|e| match e {
                PluginError::Guest { message, .. } => DbError::Connect(message),
                other => DbError::Connect(other.to_string()),
            })?;
            let cancel = inst.cancel.clone();
            Ok(Box::new(Conn {
                inner: Arc::new(Inner {
                    id: self.plugin.id().to_owned(),
                    inst: Mutex::new(inst),
                    handle,
                    busy: AtomicBool::new(false),
                    cancel,
                }),
            }) as Box<dyn DbConnection>)
        })
    }
}

/// The resolved spec as JSON for the plugin (TLS and SSH settings are not forwarded).
fn spec_json(s: &ConnectionSpec) -> String {
    serde_json::json!({
        "kind": s.kind,
        "host": s.host,
        "port": s.port,
        "database": s.database,
        "user": s.user,
        "password": s.password,
        "url": s.url,
        "options": s.options,
        "allow_writes": s.allow_writes,
        "timeout_ms": s.timeout_ms,
        "max_rows": s.max_rows,
    })
    .to_string()
}

struct Conn {
    inner: Arc<Inner>,
}

fn params_json(params: &[DbValue]) -> String {
    serde_json::to_string(params).unwrap_or_else(|_| "[]".into())
}

impl DbConnection for Conn {
    fn query<'a>(
        &'a self,
        sql: &'a str,
        params: &'a [DbValue],
        opts: &'a QueryOptions,
    ) -> BoxFuture<'a, DbResult<Box<dyn RowStream>>> {
        Box::pin(async move {
            let (sql, p) = (sql.to_owned(), params_json(params));
            let max = u32::try_from(opts.max_rows.saturating_add(1)).unwrap_or(u32::MAX);
            let timeout = opts.timeout;
            let id = self.inner.id.clone();
            let (cursor, columns) = blocking(&self.inner, move |inst, h| {
                inst.limits.wall = inst.limits.wall.min(timeout);
                let c =
                    inst.call(|b, s| b.rigel_plugin_db_driver().call_query(s, h, &sql, &p, max))?;
                let c = guest(&id, c)?;
                let cols = inst.call(|b, s| b.rigel_plugin_db_driver().call_columns(s, c))?;
                let cols = guest(&id, cols)?;
                let cols: Vec<Column> =
                    serde_json::from_str(&cols).map_err(|e| PluginError::Guest {
                        id: id.clone(),
                        message: format!("bad columns JSON: {e}"),
                    })?;
                Ok((c, cols))
            })
            .await
            .map_err(|e| match e {
                DbError::Query(m) if m.contains("wall-clock") => {
                    DbError::Timeout(timeout.as_millis() as u64)
                }
                o => o,
            })?;
            Ok(Box::new(Rows {
                inner: self.inner.clone(),
                cursor,
                columns,
                buf: VecDeque::new(),
                done: false,
            }) as Box<dyn RowStream>)
        })
    }

    fn execute<'a>(&'a self, sql: &'a str, params: &'a [DbValue]) -> BoxFuture<'a, DbResult<u64>> {
        Box::pin(async move {
            let (sql, p) = (sql.to_owned(), params_json(params));
            let id = self.inner.id.clone();
            blocking(&self.inner, move |inst, h| {
                let r =
                    inst.call(|b, s| b.rigel_plugin_db_driver().call_execute(s, h, &sql, &p))?;
                guest(&id, r)
            })
            .await
        })
    }

    fn schema<'a>(&'a self) -> BoxFuture<'a, DbResult<SchemaInfo>> {
        Box::pin(async move {
            let id = self.inner.id.clone();
            blocking(&self.inner, move |inst, h| {
                let r = inst.call(|b, s| b.rigel_plugin_db_driver().call_schema(s, h))?;
                let text = guest(&id, r)?;
                serde_json::from_str(&text).map_err(|e| PluginError::Guest {
                    id: id.clone(),
                    message: format!("bad schema JSON: {e}"),
                })
            })
            .await
        })
    }

    fn cancel<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(async move {
            if self.inner.busy.load(Ordering::Relaxed) {
                // A statement is running: interrupt the guest at the next epoch tick.
                self.inner.cancel.store(true, Ordering::Relaxed);
                return Ok(());
            }
            let id = self.inner.id.clone();
            blocking(&self.inner, move |inst, h| {
                let r = inst.call(|b, s| b.rigel_plugin_db_driver().call_cancel(s, h))?;
                guest(&id, r)
            })
            .await
        })
    }

    fn ping<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(async move {
            let id = self.inner.id.clone();
            blocking(&self.inner, move |inst, h| {
                let r = inst.call(|b, s| b.rigel_plugin_db_driver().call_ping(s, h))?;
                guest(&id, r)
            })
            .await
        })
    }

    fn close<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(async move {
            let id = self.inner.id.clone();
            blocking(&self.inner, move |inst, h| {
                let r = inst.call(|b, s| b.rigel_plugin_db_driver().call_close(s, h))?;
                guest(&id, r)
            })
            .await
        })
    }
}

struct Rows {
    inner: Arc<Inner>,
    cursor: u32,
    columns: Vec<Column>,
    buf: VecDeque<Vec<DbValue>>,
    done: bool,
}

impl RowStream for Rows {
    fn columns(&self) -> &[Column] {
        &self.columns
    }

    fn next(&mut self) -> BoxFuture<'_, DbResult<Option<Vec<DbValue>>>> {
        Box::pin(async move {
            if let Some(r) = self.buf.pop_front() {
                return Ok(Some(r));
            }
            if self.done {
                return Ok(None);
            }
            let cursor = self.cursor;
            let id = self.inner.id.clone();
            let rows: Vec<Vec<DbValue>> = blocking(&self.inner, move |inst, _| {
                let r =
                    inst.call(|b, s| b.rigel_plugin_db_driver().call_next_batch(s, cursor, BATCH))?;
                let text = guest(&id, r)?;
                serde_json::from_str(&text).map_err(|e| PluginError::Guest {
                    id: id.clone(),
                    message: format!("bad rows JSON: {e}"),
                })
            })
            .await?;
            if rows.is_empty() {
                self.done = true;
                return Ok(None);
            }
            self.buf.extend(rows);
            Ok(self.buf.pop_front())
        })
    }
}
