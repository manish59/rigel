//! `pm.db`: databases from the collection's `databases/` folder for scripts.
//!
//! One pooled connection per name for the whole run, closed at the end. Writes follow
//! `rigel-db`'s rules: a connection is read-only unless its file sets `allow_writes`, and a
//! write in a production environment is refused unless the run has `--allow-prod-writes`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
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

struct Open {
    db: Database,
    kind: String,
    /// Hash of the connection file as read; a changed file means a different connection.
    fingerprint: u64,
    /// When the connection last served a call (a long-idle one is pinged before reuse).
    last_used: std::sync::Mutex<Instant>,
}

/// A connection idle this long is pinged before a call reuses it.
const RECHECK_AFTER: Duration = Duration::from_secs(5);
/// Longest a liveness check may take before the connection counts as dead.
const PING_TIMEOUT: Duration = Duration::from_secs(5);

/// What identifies a connection: its file and the values of the variables it names
/// (`{{placeholders}}` and the `*_var` secrets), so a changed host or password in the
/// environment means a different connection. Only a hash is kept.
fn fingerprint_of(config: &ConnectionConfig, vars: &VariableScopes) -> u64 {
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
    vars: std::sync::RwLock<VariableScopes>,
    env_name: Option<String>,
    registry: Registry,
    production: bool,
    allow_prod_writes: bool,
    handle: Handle,
    store: Arc<dyn rigel_secrets::SecretStore>,
    recheck_after: Duration,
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
            vars: std::sync::RwLock::new(vars),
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

    async fn open(&self, name: &str) -> Result<Arc<Open>, String> {
        let mut conns = self.conns.lock().await;
        let config: ConnectionConfig = load_connection(&self.root, name)
            .map_err(|e| format!("no database connection `{name}` in databases/ ({e})"))?;
        let fingerprint = {
            let vars = self.vars.read().map(|v| v.clone()).unwrap_or_default();
            fingerprint_of(&config, &vars)
        };
        // A hub that lives longer than one run (the desktop keeps one per project and
        // environment) reuses a connection while its file is unchanged and it answers.
        if let Some(c) = conns.get(name).cloned() {
            if c.fingerprint == fingerprint && self.alive(&c).await {
                return Ok(c);
            }
            conns.remove(name);
            let _ = c.db.close().await;
        }
        let vars = self.vars.read().map(|v| v.clone()).unwrap_or_default();
        let ctx = ResolveContext {
            vars: &vars,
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
            fingerprint,
            last_used: std::sync::Mutex::new(Instant::now()),
        });
        conns.insert(name.to_owned(), open.clone());
        Ok(open)
    }

    /// Replace the variable values connection files resolve against (a hub kept across
    /// runs gets the current ones); a connection whose values changed reopens on its next use.
    pub fn set_vars(&self, vars: VariableScopes) {
        if let Ok(mut v) = self.vars.write() {
            *v = vars;
        }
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

    /// Close every connection the run opened.
    pub async fn close_all(&self) {
        let conns: Vec<Arc<Open>> = self.conns.lock().await.drain().map(|(_, c)| c).collect();
        for c in conns {
            let _ = c.db.close().await;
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// A driver that counts connects; its connections answer pings while `alive` is set.
    struct Fake {
        connects: Arc<AtomicUsize>,
        alive: Arc<AtomicBool>,
    }

    struct FakeConn {
        alive: Arc<AtomicBool>,
    }

    impl DbDriver for Fake {
        fn kind(&self) -> &'static str {
            "fake"
        }
        fn connect<'a>(
            &'a self,
            _: &'a ConnectionSpec,
        ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            let alive = self.alive.clone();
            Box::pin(async move { Ok(Box::new(FakeConn { alive }) as Box<dyn DbConnection>) })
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
        fn execute<'a>(&'a self, _: &'a str, _: &'a [DbValue]) -> BoxFuture<'a, DbResult<u64>> {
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

    fn hub(dir: &std::path::Path) -> (Arc<DbHub>, Arc<AtomicUsize>, Arc<AtomicBool>) {
        std::fs::create_dir_all(dir.join("connections/databases")).unwrap();
        std::fs::write(
            dir.join("connections/databases/d.toml"),
            "kind = \"fake\"\nhost = \"h\"\n",
        )
        .unwrap();
        let connects = Arc::new(AtomicUsize::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let mut registry = Registry::new();
        registry.register(Arc::new(Fake {
            connects: connects.clone(),
            alive: alive.clone(),
        }));
        let hub = DbHub::build(
            dir.to_path_buf(),
            VariableScopes::default(),
            None,
            false,
            false,
            Arc::new(rigel_secrets::KeychainStore::new()),
            registry,
            // Every reuse is checked with a ping.
            Duration::ZERO,
        );
        (hub, connects, alive)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_call_reuses_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, connects, _) = hub(dir.path());
        hub.open("d").await.unwrap();
        hub.open("d").await.unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_ping_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, connects, alive) = hub(dir.path());
        hub.open("d").await.unwrap();
        alive.store(false, Ordering::SeqCst);
        // The old connection is dead: the call reconnects (to a dead one here, but opened).
        hub.open("d").await.unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_changed_connection_file_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, connects, _) = hub(dir.path());
        hub.open("d").await.unwrap();
        std::fs::write(
            dir.path().join("connections/databases/d.toml"),
            "kind = \"fake\"\nhost = \"other\"\n",
        )
        .unwrap();
        hub.open("d").await.unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 2);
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
        let base = fingerprint_of(&c, &v);
        v.environment.insert("other".into(), "y".into());
        assert_eq!(fingerprint_of(&c, &v), base, "unrelated variables");
        v.environment.insert("db_host".into(), "b".into());
        assert_ne!(fingerprint_of(&c, &v), base, "host changed");
        v.environment.insert("db_host".into(), "a".into());
        v.environment.insert("DB_PW".into(), "s3".into());
        assert_ne!(fingerprint_of(&c, &v), base, "secret changed");
    }
}
