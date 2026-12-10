//! `pm.db`: databases from the collection's `databases/` folder for scripts.
//!
//! One pooled connection per name for the whole run, closed at the end. Writes follow
//! `rigel-db`'s rules: a connection is read-only unless its file sets `allow_writes`, and a
//! write in a production environment is refused unless the run has `--allow-prod-writes`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rigel_db::{
    ConfirmHook, ConnectionConfig, Database, DbValue, QueryOptions, QueryResult, Registry,
    ResolveContext, WritePolicy, load_connection,
};
use rigel_db_nosql::Query;
use rigel_script::{DbService, VariableScopes};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::Mutex;

/// What identifies a pooled connection: project, name and a hash of its effective settings.
type PoolKey = (String, u64);

struct Open {
    db: Database,
    kind: String,
    key: PoolKey,
    /// A script ran a statement that changes session state (BEGIN, SET, ...): not reusable.
    dirty: AtomicBool,
    /// When the connection last served a call (a long-idle one is pinged before reuse).
    last_used: std::sync::Mutex<Instant>,
}

/// A connection idle this long is pinged before a call reuses it.
const RECHECK_AFTER: Duration = Duration::from_secs(5);
/// Longest a liveness check or a reset may take before the connection is dropped.
const PING_TIMEOUT: Duration = Duration::from_secs(5);
/// Idle pooled connections older than this are closed.
const POOL_IDLE: Duration = Duration::from_secs(600);
/// Most idle connections kept per connection.
const POOL_PER_KEY: usize = 4;

/// A pooled connection and when it went idle.
type IdleConn = (Arc<Open>, Instant);

/// Kinds whose session can be reset to a clean state (the others are closed after a run).
fn poolable(kind: &str) -> bool {
    matches!(kind, "postgres" | "mysql" | "sqlite")
}

/// Whether `sql` may change the session (transactions, SET, temp objects, ...): a
/// connection that ran one is dropped, not reused.
fn changes_session(sql: &str) -> bool {
    sql.split(';').any(|st| {
        let st = st.trim_start().to_ascii_lowercase();
        let first = st.split_whitespace().next().unwrap_or("");
        matches!(
            first,
            "begin"
                | "start"
                | "set"
                | "savepoint"
                | "release"
                | "lock"
                | "prepare"
                | "declare"
                | "listen"
                | "unlisten"
                | "use"
                | "reset"
                | "discard"
                | "deallocate"
                | "do"
                | "call"
                | "pragma"
                | "attach"
                | "detach"
        ) || st.contains("set_config")
            || st.contains("temp ")
            || st.contains("temporary")
            || st.contains("advisory")
    })
}

/// Idle database connections shared by the runs of one process (the desktop keeps one for
/// its session). A run leases a connection exclusively and hands it back, reset, when it
/// ends; a run that is cancelled drops its connections instead.
#[derive(Default)]
pub struct DbPool {
    idle: std::sync::Mutex<HashMap<PoolKey, Vec<IdleConn>>>,
}

impl DbPool {
    /// An empty pool.
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Take an idle connection for `key` (it is then this caller's alone).
    fn take(&self, key: &PoolKey) -> (Option<Arc<Open>>, Vec<Arc<Open>>) {
        let mut stale = Vec::new();
        let mut got = None;
        if let Ok(mut m) = self.idle.lock() {
            let now = Instant::now();
            m.retain(|_, v| {
                v.retain(|(o, at)| {
                    let keep = now.duration_since(*at) < POOL_IDLE;
                    if !keep {
                        stale.push(o.clone());
                    }
                    keep
                });
                !v.is_empty()
            });
            if let Some(v) = m.get_mut(key) {
                got = v.pop().map(|(o, _)| o);
            }
        }
        (got, stale)
    }

    /// Put a reset connection back; returns it when the pool is full.
    fn put(&self, open: Arc<Open>) -> Option<Arc<Open>> {
        let Ok(mut m) = self.idle.lock() else {
            return Some(open);
        };
        let v = m.entry(open.key.clone()).or_default();
        if v.len() >= POOL_PER_KEY {
            return Some(open);
        }
        if let Ok(mut t) = open.last_used.lock() {
            *t = Instant::now();
        }
        v.push((open, Instant::now()));
        None
    }

    /// Close every idle connection (the project closed). Connections leased to a run are
    /// not touched: they are that run's until it ends.
    pub async fn close_idle(&self) {
        let all: Vec<Arc<Open>> = self
            .idle
            .lock()
            .map(|mut m| m.drain().flat_map(|(_, v)| v).map(|(o, _)| o).collect())
            .unwrap_or_default();
        for o in all {
            let _ = o.db.close().await;
        }
    }

    /// How many idle connections are held.
    pub fn idle_count(&self) -> usize {
        self.idle
            .lock()
            .map_or(0, |m| m.values().map(Vec::len).sum())
    }
}

impl std::fmt::Debug for DbPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DbPool({} idle)", self.idle_count())
    }
}

/// What identifies a connection: its effective settings for the run's environment and the
/// values of the variables it names (`{{placeholders}}` and the `*_var` secrets), so a
/// changed host or password means a different connection. Only a hash is kept.
fn fingerprint_of(config: &ConnectionConfig, vars: &VariableScopes, extra: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let text = format!("{config:?}");
    let mut names: Vec<&str> = Vec::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("{{") {
        rest = &rest[i + 2..];
        if let Some(j) = rest.find("}}") {
            names.push(rest[..j].trim());
            rest = &rest[j + 2..];
        }
    }
    for n in [&config.user_var, &config.password_var, &config.url_var]
        .into_iter()
        .flatten()
    {
        names.push(n.as_str());
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    extra.hash(&mut h);
    for n in names {
        n.hash(&mut h);
        vars.resolve(n).hash(&mut h);
    }
    h.finish()
}

/// Open connections and the policy they run under.
pub struct DbHub {
    /// Folder holding `databases/` (the collection's, or its project's `connections/`).
    root: PathBuf,
    /// Keychain scope for named secrets (the project id, or the collection's path scope).
    scope: String,
    vars: VariableScopes,
    env_name: Option<String>,
    registry: Registry,
    production: bool,
    allow_prod_writes: bool,
    handle: Handle,
    store: Arc<dyn rigel_secrets::SecretStore>,
    recheck_after: Duration,
    /// Where finished runs leave their connections (none: they are closed).
    pool: std::sync::OnceLock<Arc<DbPool>>,
    conns: Mutex<HashMap<String, Arc<Open>>>,
}

impl std::fmt::Debug for DbHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbHub")
            .field("root", &self.root)
            .field("production", &self.production)
            .finish()
    }
}

impl DbHub {
    /// A hub over the `databases/` of the collection at `root` (its own folder, or its
    /// project's `connections/databases/`; ADR 0030). `vars` fill `{{placeholders}}` in connection files.
    /// Must be created inside a tokio runtime (scripts call back into it).
    pub fn new(
        root: PathBuf,
        vars: VariableScopes,
        env_name: Option<String>,
        production: bool,
        allow_prod_writes: bool,
    ) -> Arc<Self> {
        Self::with_store(
            root,
            vars,
            env_name,
            production,
            allow_prod_writes,
            Arc::new(rigel_secrets::KeychainStore::new()),
        )
    }

    /// [`DbHub::new`] reading named secrets from `store` (the desktop's store; tests).
    pub fn with_store(
        root: PathBuf,
        vars: VariableScopes,
        env_name: Option<String>,
        production: bool,
        allow_prod_writes: bool,
        store: Arc<dyn rigel_secrets::SecretStore>,
    ) -> Arc<Self> {
        let mut registry = Registry::with_builtin();
        rigel_db_nosql::register(&mut registry);
        Self::build(
            root,
            vars,
            env_name,
            production,
            allow_prod_writes,
            store,
            registry,
            RECHECK_AFTER,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        root: PathBuf,
        vars: VariableScopes,
        env_name: Option<String>,
        production: bool,
        allow_prod_writes: bool,
        store: Arc<dyn rigel_secrets::SecretStore>,
        registry: Registry,
        recheck_after: Duration,
    ) -> Arc<Self> {
        let (connections, scope) = crate::project_of(&root);
        Arc::new(Self {
            root: connections,
            scope,
            vars,
            pool: std::sync::OnceLock::new(),
            env_name,
            registry,
            production,
            allow_prod_writes,
            handle: Handle::current(),
            store,
            recheck_after,
            conns: Mutex::default(),
        })
    }

    /// Share `pool` between runs: this hub then leases its connections from it and hands
    /// them back when it is closed. Set once, before the hub is used.
    pub fn use_pool(&self, pool: Arc<DbPool>) {
        let _ = self.pool.set(pool);
    }

    async fn open(&self, name: &str) -> Result<Arc<Open>, String> {
        let mut conns = self.conns.lock().await;
        if let Some(c) = conns.get(name) {
            return Ok(c.clone());
        }
        let config: ConnectionConfig = load_connection(&self.root, name)
            .map_err(|e| format!("no database connection `{name}` in databases/ ({e})"))?;
        let ctx = ResolveContext {
            vars: &self.vars,
            store: Some(self.store.as_ref()),
            scope: &self.scope,
            environment: self.env_name.as_deref(),
        };
        if let Some(why) = config.environment_problem(name, self.env_name.as_deref()) {
            return Err(why);
        }
        // Production: read-only unless the environment's own values allow writes (ADR 0027).
        let config = config
            .effective(self.env_name.as_deref(), self.production)
            .map_err(|e| format!("database connection `{name}`: {e}"))?;
        // The key: the project, the effective settings (per-environment values included)
        // and the rules the connection runs under.
        let extra = format!(
            "{}|{}|{:?}|{}|{}",
            self.root.display(),
            self.scope,
            self.env_name,
            self.production,
            self.allow_prod_writes
        );
        let key: PoolKey = (
            format!("{}|{name}", self.root.display()),
            fingerprint_of(&config, &self.vars, &extra),
        );
        if let Some(pool) = self.pool.get() {
            loop {
                let (got, stale) = pool.take(&key);
                for o in stale {
                    let _ = o.db.close().await;
                }
                let Some(c) = got else { break };
                if self.alive(&c).await {
                    conns.insert(name.to_owned(), c.clone());
                    return Ok(c);
                }
                let _ = c.db.close().await;
            }
        }
        let spec = config
            .resolve(&ctx)
            .map_err(|e| format!("database connection `{name}`: {e}"))?;
        // Production writes need `--allow-prod-writes`; the hook approves silently then.
        let allow = self.allow_prod_writes;
        let confirm: Option<ConfirmHook> = allow.then(|| {
            let h: ConfirmHook = Arc::new(|_| true);
            h
        });
        let policy = WritePolicy {
            allow_writes: spec.allow_writes,
            env_is_production: self.production,
            confirm,
        };
        let db = Database::open(&self.registry, &spec, policy)
            .await
            .map_err(|e| e.to_string())?;
        let open = Arc::new(Open {
            db,
            kind: canonical_kind(&spec.kind),
            key,
            dirty: AtomicBool::new(false),
            last_used: std::sync::Mutex::new(Instant::now()),
        });
        conns.insert(name.to_owned(), open.clone());
        Ok(open)
    }

    /// Whether `c` can serve a call: used recently, or it answers a ping.
    async fn alive(&self, c: &Open) -> bool {
        let idle = c.last_used.lock().map_or(Duration::MAX, |t| t.elapsed());
        let ok = idle < self.recheck_after
            || tokio::time::timeout(PING_TIMEOUT, c.db.ping())
                .await
                .is_ok_and(|r| r.is_ok());
        if ok && let Ok(mut t) = c.last_used.lock() {
            *t = Instant::now();
        }
        ok
    }

    /// Hand `c` back to the pool, reset; close it when it cannot be reused.
    async fn release(&self, c: Arc<Open>) {
        let reusable = self.pool.get().is_some()
            && poolable(&c.kind)
            && !c.dirty.load(Ordering::Relaxed)
            && Self::reset(&c).await;
        if reusable
            && let Some(pool) = self.pool.get()
            && let Some(back) = pool.put(c.clone())
        {
            let _ = back.db.close().await;
        } else if !reusable {
            let _ = c.db.close().await;
        }
    }

    /// Roll back whatever is open and clear session state; `false` when that failed.
    async fn reset(c: &Open) -> bool {
        let steps: &[&str] = match c.kind.as_str() {
            "postgres" => &["ROLLBACK", "DISCARD ALL"],
            "mysql" => &["ROLLBACK"],
            _ => &[],
        };
        for sql in steps {
            let ok = tokio::time::timeout(PING_TIMEOUT, c.db.raw().execute(sql, &[]))
                .await
                .is_ok_and(|r| r.is_ok());
            if !ok {
                return false;
            }
        }
        true
    }

    /// The run ended normally: hand every connection back to the pool (or close it).
    pub async fn close_all(&self) {
        let conns: Vec<Arc<Open>> = self.conns.lock().await.drain().map(|(_, c)| c).collect();
        for c in conns {
            self.release(c).await;
        }
    }

    /// The run was cancelled: stop what is running and drop every connection (none goes
    /// back to the pool, so the next run does not wait behind this one's query).
    pub async fn discard_all(&self) {
        let conns: Vec<Arc<Open>> = self.conns.lock().await.drain().map(|(_, c)| c).collect();
        for c in conns {
            let _ = tokio::time::timeout(Duration::from_secs(2), c.db.cancel()).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), c.db.close()).await;
        }
    }

    /// Run one `pm.db` call (`conn`, `sql` or `query`, `params`, ...) within `remaining`.
    pub async fn run(&self, arg: Value, remaining: Duration) -> Result<Value, String> {
        let text = |k: &str| arg.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let conn = text("conn");
        if conn.is_empty() {
            return Err("pm.db: connection name is required".into());
        }
        // Connecting counts against the item's time too.
        let open = tokio::time::timeout(remaining, self.open(&conn))
            .await
            .map_err(|_| {
                format!(
                    "connecting to `{conn}` timed out after {} ms",
                    remaining.as_millis()
                )
            })??;
        let defaults = open.db.defaults();
        let timeout = arg
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .map_or(defaults.timeout, Duration::from_millis)
            .min(remaining);
        let opts = QueryOptions {
            timeout,
            max_rows: defaults.max_rows,
        };
        let op = text("op");
        match op.as_str() {
            "query" | "one" | "exec" => {
                let sql = text("sql");
                if changes_session(&sql) {
                    open.dirty.store(true, Ordering::Relaxed);
                }
                let params = to_params(arg.get("params"))?;
                if op == "exec" {
                    // `execute` has no per-call timeout; bound it by the script's time.
                    let n = tokio::time::timeout(timeout, open.db.execute(&sql, &params))
                        .await
                        .map_err(|_| format!("query timed out after {} ms", timeout.as_millis()))?
                        .map_err(|e| e.to_string())?;
                    return Ok(json!(n));
                }
                let res = open
                    .db
                    .query(&sql, &params, Some(opts))
                    .await
                    .map_err(|e| e.to_string())?;
                let rows = rows_json(&res);
                if op == "one" {
                    return match rows.len() {
                        1 => Ok(rows.into_iter().next().unwrap_or(Value::Null)),
                        0 => Err("pm.db.one: no rows returned".into()),
                        n => Err(format!("pm.db.one: expected one row, got {n}")),
                    };
                }
                Ok(Value::Array(rows))
            }
            "nosql" => {
                let q = nosql_query(
                    &open.kind,
                    &text("nosql_op"),
                    &text("target"),
                    arg.get("args").cloned().unwrap_or(Value::Null),
                )?;
                let sql = rigel_db_nosql::statement(&open.kind, &q).map_err(|e| e.to_string())?;
                let res = open
                    .db
                    .query(&sql, &[], Some(opts))
                    .await
                    .map_err(|e| e.to_string())?;
                let rows = rows_json(&res);
                if text("nosql_op") == "get" {
                    return Ok(rows.into_iter().next().unwrap_or(Value::Null));
                }
                Ok(Value::Array(rows))
            }
            other => Err(format!("pm.db: unknown operation `{other}`")),
        }
    }
}

impl DbService for DbHub {
    fn call(&self, arg: Value, timeout: Duration) -> Result<Value, String> {
        self.handle.block_on(self.run(arg, timeout))
    }
}

fn canonical_kind(kind: &str) -> String {
    match kind {
        "mongo" => "mongodb",
        "dynamo" => "dynamodb",
        other => other,
    }
    .to_owned()
}

/// Map `find` / `aggregate` / `get` onto the store's own operations.
fn nosql_query(kind: &str, op: &str, target: &str, args: Value) -> Result<Query, String> {
    let target = (!target.is_empty()).then_some(target);
    let key = args.get("key").cloned().unwrap_or(Value::Null);
    let q = match (kind, op) {
        ("mongodb", "find") => Query::new("find", target).with_args(args),
        ("mongodb", "aggregate") => Query::new("aggregate", target).with_args(args),
        ("mongodb", "get") => {
            // A scalar key means `_id`; an object is used as the filter itself.
            let filter = if key.is_object() {
                key
            } else {
                json!({"_id": key})
            };
            Query::new("find", target).with_args(json!({"filter": filter, "limit": 1}))
        }
        ("dynamodb", "find") => {
            let mut a = args.get("filter").cloned().unwrap_or_else(|| json!({}));
            if let (Some(m), Some(rest)) = (a.as_object_mut(), args.as_object()) {
                for (k, v) in rest.iter().filter(|(k, _)| k.as_str() != "filter") {
                    m.insert(k.clone(), v.clone());
                }
            }
            let has_key = a.to_string().to_ascii_lowercase().contains("key_condition");
            Query::new(if has_key { "query" } else { "scan" }, target).with_args(a)
        }
        ("dynamodb", "get") => Query::new("get_item", target).with_args(json!({ "key": key })),
        ("redis", "get") => Query::new("get", target),
        (k, o) => {
            return Err(format!(
                "pm.db.{o} is not supported on `{k}` connections (use query/find/get as the store allows)"
            ));
        }
    };
    Ok(q)
}

fn to_params(v: Option<&Value>) -> Result<Vec<DbValue>, String> {
    match v {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(a)) => Ok(a.iter().map(to_param).collect()),
        Some(_) => Err("pm.db: params must be an array".into()),
    }
}

fn to_param(v: &Value) -> DbValue {
    match v {
        Value::Null => DbValue::Null,
        Value::Bool(b) => DbValue::Bool(*b),
        Value::Number(n) => n
            .as_i64()
            .map(DbValue::Int)
            .or_else(|| n.as_f64().map(DbValue::Float))
            .unwrap_or(DbValue::Null),
        Value::String(s) => DbValue::Text(s.clone()),
        other => DbValue::Json(other.clone()),
    }
}

fn rows_json(r: &QueryResult) -> Vec<Value> {
    r.rows
        .iter()
        .map(|row| {
            let mut m = serde_json::Map::new();
            for (c, v) in r.columns.iter().zip(row) {
                m.insert(c.name.clone(), v.to_json());
            }
            Value::Object(m)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_db::ConnectionSpec;
    use rigel_db::core::{
        BoxFuture, DbConnection, DbDriver, DbError, DbResult, RowStream, SchemaInfo,
    };
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    /// A "postgres" driver that counts connects and records every statement run on the
    /// raw connection; its connections answer pings while `alive` is set.
    struct Fake {
        connects: Arc<AtomicUsize>,
        alive: Arc<AtomicBool>,
        log: Arc<std::sync::Mutex<Vec<String>>>,
    }

    struct FakeConn {
        alive: Arc<AtomicBool>,
        log: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl DbDriver for Fake {
        fn kind(&self) -> &'static str {
            "postgres"
        }
        fn connect<'a>(
            &'a self,
            _: &'a ConnectionSpec,
        ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            let (alive, log) = (self.alive.clone(), self.log.clone());
            Box::pin(async move { Ok(Box::new(FakeConn { alive, log }) as Box<dyn DbConnection>) })
        }
    }

    impl DbConnection for FakeConn {
        fn query<'a>(
            &'a self,
            _: &'a str,
            _: &'a [DbValue],
            _: &'a QueryOptions,
        ) -> BoxFuture<'a, DbResult<Box<dyn RowStream>>> {
            Box::pin(async { Err(DbError::Query("not used".into())) })
        }
        fn execute<'a>(&'a self, sql: &'a str, _: &'a [DbValue]) -> BoxFuture<'a, DbResult<u64>> {
            if let Ok(mut l) = self.log.lock() {
                l.push(sql.to_owned());
            }
            Box::pin(async { Ok(0) })
        }
        fn schema<'a>(&'a self) -> BoxFuture<'a, DbResult<SchemaInfo>> {
            Box::pin(async { Err(DbError::Query("not used".into())) })
        }
        fn cancel<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
            Box::pin(async { Ok(()) })
        }
        fn ping<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
            let ok = self.alive.load(Ordering::SeqCst);
            Box::pin(async move {
                if ok {
                    Ok(())
                } else {
                    Err(DbError::Connect("gone".into()))
                }
            })
        }
        fn close<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    struct Rig {
        dir: tempfile::TempDir,
        pool: Arc<DbPool>,
        connects: Arc<AtomicUsize>,
        alive: Arc<AtomicBool>,
        log: Arc<std::sync::Mutex<Vec<String>>>,
        registry: Registry,
    }

    impl Rig {
        fn new(file: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("connections/databases")).unwrap();
            std::fs::write(dir.path().join("connections/databases/d.toml"), file).unwrap();
            let connects = Arc::new(AtomicUsize::new(0));
            let alive = Arc::new(AtomicBool::new(true));
            let log = Arc::new(std::sync::Mutex::new(Vec::new()));
            let mut registry = Registry::new();
            registry.register(Arc::new(Fake {
                connects: connects.clone(),
                alive: alive.clone(),
                log: log.clone(),
            }));
            Rig {
                dir,
                pool: DbPool::new(),
                connects,
                alive,
                log,
                registry,
            }
        }

        /// A run's hub over the shared pool.
        fn hub(&self, env: Option<&str>, vars: VariableScopes) -> Arc<DbHub> {
            let hub = DbHub::build(
                self.dir.path().to_path_buf(),
                vars,
                env.map(str::to_owned),
                false,
                false,
                Arc::new(rigel_secrets::MemoryStore::new()),
                self.registry.clone(),
                // Every reuse is checked with a ping.
                Duration::ZERO,
            );
            hub.use_pool(self.pool.clone());
            hub
        }

        fn connects(&self) -> usize {
            self.connects.load(Ordering::SeqCst)
        }
    }

    const FILE: &str = "kind = \"postgres\"\nhost = \"h\"\n";

    #[tokio::test(flavor = "multi_thread")]
    async fn two_concurrent_runs_get_different_connections() {
        let rig = Rig::new(FILE);
        let (a, b) = (
            rig.hub(None, Default::default()),
            rig.hub(None, Default::default()),
        );
        let ca = a.open("d").await.unwrap();
        let cb = b.open("d").await.unwrap();
        assert!(
            !Arc::ptr_eq(&ca, &cb),
            "a leased connection is never shared"
        );
        assert_eq!(rig.connects(), 2);
        a.close_all().await;
        b.close_all().await;
        assert_eq!(rig.pool.idle_count(), 2);
        // A later run reuses one of them.
        let c = rig.hub(None, Default::default());
        c.open("d").await.unwrap();
        assert_eq!(rig.connects(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_connection_is_reset_when_it_goes_back() {
        let rig = Rig::new(FILE);
        let a = rig.hub(None, Default::default());
        a.open("d").await.unwrap();
        a.close_all().await;
        let log = rig.log.lock().unwrap().clone();
        assert_eq!(log, ["ROLLBACK", "DISCARD ALL"]);
        assert_eq!(rig.pool.idle_count(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_connection_that_changed_the_session_is_dropped() {
        let rig = Rig::new("kind = \"postgres\"\nhost = \"h\"\nallow_writes = true\n");
        let a = rig.hub(None, Default::default());
        a.run(
            json!({"conn": "d", "op": "exec", "sql": "BEGIN"}),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        a.close_all().await;
        assert_eq!(rig.pool.idle_count(), 0);
        let b = rig.hub(None, Default::default());
        b.open("d").await.unwrap();
        assert_eq!(rig.connects(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_run_drops_its_connections() {
        let rig = Rig::new(FILE);
        let a = rig.hub(None, Default::default());
        a.open("d").await.unwrap();
        a.discard_all().await;
        assert_eq!(rig.pool.idle_count(), 0);
        let b = rig.hub(None, Default::default());
        b.open("d").await.unwrap();
        assert_eq!(rig.connects(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_dead_pooled_connection_is_replaced() {
        let rig = Rig::new(FILE);
        let a = rig.hub(None, Default::default());
        a.open("d").await.unwrap();
        a.close_all().await;
        rig.alive.store(false, Ordering::SeqCst);
        let b = rig.hub(None, Default::default());
        b.open("d").await.unwrap();
        assert_eq!(rig.connects(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn environments_and_variables_decide_which_connection_is_reused() {
        let rig =
            Rig::new("kind = \"postgres\"\nhost = \"{{h}}\"\n[env.staging]\nhost = \"other\"\n");
        let mut v1 = VariableScopes::default();
        v1.environment.insert("h".into(), "one".into());
        let a = rig.hub(Some("dev"), v1.clone());
        a.open("d").await.unwrap();
        a.close_all().await;
        // Same environment and values: reused.
        rig.hub(Some("dev"), v1.clone()).open("d").await.unwrap();
        assert_eq!(rig.connects(), 1);
        // Another environment's own host: a new connection.
        rig.hub(Some("staging"), v1.clone())
            .open("d")
            .await
            .unwrap();
        assert_eq!(rig.connects(), 2);
        // A run with an override of the variable: another connection, and the first
        // run's variables are untouched (no shared state).
        let mut v2 = VariableScopes::default();
        v2.environment.insert("h".into(), "two".into());
        let over = rig.hub(Some("dev"), v2);
        over.open("d").await.unwrap();
        assert_eq!(rig.connects(), 3);
        assert_eq!(v1.resolve("h"), Some("one"));
    }

    #[test]
    fn session_statements_are_recognized() {
        for sql in [
            "BEGIN",
            "  set search_path = x",
            "select 1; savepoint a",
            "SELECT set_config('a','b',false)",
            "create temp table t(a int)",
        ] {
            assert!(changes_session(sql), "{sql}");
        }
        for sql in [
            "select * from users",
            "insert into t values (1)",
            "update t set a = 1",
        ] {
            assert!(!changes_session(sql), "{sql}");
        }
    }
}

#[cfg(test)]
mod vars_tests {
    use super::*;

    #[test]
    fn fingerprint_follows_the_values_a_connection_names() {
        let c: ConnectionConfig = toml::from_str(
            "kind = \"postgres\"\nhost = \"{{db_host}}\"\npassword_var = \"DB_PW\"\n",
        )
        .unwrap();
        let mut v = VariableScopes::default();
        v.environment.insert("db_host".into(), "a".into());
        v.environment.insert("other".into(), "x".into());
        let base = fingerprint_of(&c, &v, "");
        v.environment.insert("other".into(), "y".into());
        assert_eq!(fingerprint_of(&c, &v, ""), base, "unrelated variables");
        v.environment.insert("db_host".into(), "b".into());
        assert_ne!(fingerprint_of(&c, &v, ""), base, "host changed");
        v.environment.insert("db_host".into(), "a".into());
        v.environment.insert("DB_PW".into(), "s3".into());
        assert_ne!(fingerprint_of(&c, &v, ""), base, "secret changed");
    }
}
