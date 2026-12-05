//! `pm.db`: databases from the collection's `databases/` folder for scripts.
//!
//! One pooled connection per name for the whole run, closed at the end. Writes follow
//! `rigel-db`'s rules: a connection is read-only unless its file sets `allow_writes`, and a
//! write in a production environment is refused unless the run has `--allow-prod-writes`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rigel_db::{
    ConfirmHook, ConnectionConfig, Database, DbValue, QueryOptions, QueryResult, Registry,
    ResolveContext, WritePolicy, load_connection,
};
use rigel_db_nosql::Query;
use rigel_script::{DbService, VariableScopes};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::Mutex;

/// Flags that govern `pm.db` writes.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct E2eArgs {
    /// Treat this run as production for `pm.db` writes (also inferred from an environment
    /// whose name contains `prod`).
    #[arg(long)]
    pub production: bool,
    /// Let `pm.db` write to connections with `allow_writes` even in a production run.
    #[arg(long = "allow-prod-writes")]
    pub allow_prod_writes: bool,
    /// Let items and `pm.messages.publish` publish in a production run (an environment that
    /// is production by the shared rule: red, or named `prod`, not `preprod`/`non-prod`).
    #[arg(long = "allow-prod-publish")]
    pub allow_prod_publish: bool,
    /// Send a W3C `traceparent` and an `x-rigel-run-id` header with every request, so
    /// `pm.logs` / `pm.traces` can find what the app emitted for it.
    #[arg(long)]
    pub correlate: bool,
}

/// Whether `env` looks like a production environment.
pub fn env_is_production(env: Option<&str>) -> bool {
    env.is_some_and(|e| e.to_ascii_lowercase().contains("prod"))
}

struct Open {
    db: Database,
    kind: String,
}

/// Open connections and the policy they run under.
pub struct DbHub {
    root: PathBuf,
    vars: VariableScopes,
    env_name: Option<String>,
    registry: Registry,
    production: bool,
    allow_prod_writes: bool,
    handle: Handle,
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
    /// A hub over `<root>/databases/`. `vars` fill `{{placeholders}}` in connection files.
    /// Must be created inside a tokio runtime (scripts call back into it).
    pub fn new(
        root: PathBuf,
        vars: VariableScopes,
        env_name: Option<String>,
        production: bool,
        allow_prod_writes: bool,
    ) -> Arc<Self> {
        let mut registry = Registry::with_builtin();
        rigel_db_nosql::register(&mut registry);
        Arc::new(Self {
            root,
            vars,
            env_name,
            registry,
            production,
            allow_prod_writes,
            handle: Handle::current(),
            conns: Mutex::default(),
        })
    }

    async fn open(&self, name: &str) -> Result<Arc<Open>, String> {
        let mut conns = self.conns.lock().await;
        if let Some(c) = conns.get(name) {
            return Ok(c.clone());
        }
        let config: ConnectionConfig = load_connection(&self.root, name)
            .map_err(|e| format!("no database connection `{name}` in databases/ ({e})"))?;
        let scope = rigel_secrets::scope_for_root(&self.root);
        let keychain = rigel_secrets::KeychainStore::new();
        let ctx = ResolveContext {
            vars: &self.vars,
            store: Some(&keychain),
            scope: &scope,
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
        });
        conns.insert(name.to_owned(), open.clone());
        Ok(open)
    }

    /// Close every connection the run opened.
    pub async fn close_all(&self) {
        let conns: Vec<Arc<Open>> = self.conns.lock().await.drain().map(|(_, c)| c).collect();
        for c in conns {
            let _ = c.db.close().await;
        }
    }

    pub(crate) async fn run(&self, arg: Value, remaining: Duration) -> Result<Value, String> {
        let text = |k: &str| arg.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let conn = text("conn");
        if conn.is_empty() {
            return Err("pm.db: connection name is required".into());
        }
        let open = self.open(&conn).await?;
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

/// What [`build_hubs`] needs to know about the run.
pub struct HubInputs<'a> {
    /// Collection directory.
    pub dir: &'a std::path::Path,
    /// The loaded collection (its variables fill connection placeholders).
    pub collection: &'a rigel_model::Collection,
    /// The selected environment.
    pub environment: Option<&'a rigel_model::Environment>,
    /// `--var` style overrides.
    pub overrides: &'a rigel_script::VarMap,
    /// Collection-level overrides (secrets from the process environment).
    pub collection_overrides: &'a rigel_script::VarMap,
    /// Global variables.
    pub globals: &'a rigel_script::VarMap,
    /// Production / write flags.
    pub e2e: &'a E2eArgs,
    /// Policy guard publishes are checked against.
    pub guard: Option<Arc<dyn rigel_engine::single::SendGuard>>,
}

/// Variable scopes that fill `{{placeholders}}` in connection files.
fn scopes_of(i: &HubInputs<'_>) -> VariableScopes {
    let mut v = VariableScopes::default();
    for var in i.collection.meta.variables.iter().filter(|x| x.enabled) {
        v.collection.insert(var.key.clone(), var.value.clone());
    }
    v.collection.extend(i.collection_overrides.clone());
    if let Some(e) = i.environment {
        for var in e.variables.iter().filter(|x| x.enabled) {
            v.environment.insert(var.key.clone(), var.value.clone());
        }
    }
    v.environment.extend(i.overrides.clone());
    v.globals.extend(i.globals.clone());
    v
}

/// The `pm.storage`, `pm.logs`, `pm.traces` and `pm.browser` backend, when the collection has
/// `storage/`, `observability/` or a `browser.toml`. Call inside a tokio runtime.
pub fn build_integrations(
    i: &HubInputs<'_>,
    run_id: &str,
) -> Option<Arc<rigel_integrations::Integrations>> {
    let root = std::fs::canonicalize(i.dir).unwrap_or_else(|_| i.dir.to_path_buf());
    if !rigel_integrations::Integrations::configured(&root) {
        return None;
    }
    let env_name = i.environment.map(|e| e.name.clone());
    let production = i.e2e.production || env_is_production(env_name.as_deref());
    let store: Arc<dyn rigel_secrets::SecretStore> = Arc::new(rigel_secrets::KeychainStore::new());
    Some(rigel_integrations::Integrations::new(
        rigel_integrations::config::Context {
            scope: rigel_secrets::scope_for_root(&root),
            artifacts_dir: root.join(".rigel").join("artifacts"),
            root,
            vars: scopes_of(i),
            environment: env_name,
            store: Some(store),
            production,
            allow_prod_writes: i.e2e.allow_prod_writes,
            run_id: run_id.to_owned(),
            guard: i.guard.clone(),
        },
    ))
}

/// The `pm.db` backend (when the collection has a `databases/` folder) and the
/// `pm.messages` backend (always: items may carry their own connection). Call inside a tokio runtime.
pub fn build_hubs(
    i: &HubInputs<'_>,
) -> (
    Option<Arc<DbHub>>,
    Option<Arc<crate::e2e_messages::MessageHub>>,
) {
    let v = scopes_of(i);
    let env_name = i.environment.map(|e| e.name.clone());
    let production = i.e2e.production || env_is_production(env_name.as_deref());
    let root = std::fs::canonicalize(i.dir).unwrap_or_else(|_| i.dir.to_path_buf());
    let db = root
        .join(rigel_db::config::DATABASES_DIR)
        .is_dir()
        .then(|| {
            DbHub::new(
                root.clone(),
                v,
                env_name.clone(),
                production,
                i.e2e.allow_prod_writes,
            )
        });
    // Always available: items can carry their own connection (address, brokers, ...)
    // without a `messaging/` profile; connections open lazily on first use.
    let msg = {
        let h = crate::e2e_messages::MessageHub::new(root.clone());
        if let Some(g) = &i.guard {
            h.set_guard(g.clone());
        }
        let store: Arc<dyn rigel_secrets::SecretStore> =
            Arc::new(rigel_secrets::KeychainStore::new());
        h.set_context(crate::e2e_messages::HubContext {
            vars: scopes_of(i),
            env_name: env_name.clone(),
            scope: rigel_secrets::scope_for_root(&root),
            store: Some(store),
            // The rule shared with the desktop (`rigel_model::env`).
            production: i.e2e.production
                || i.environment
                    .is_some_and(rigel_model::env::is_production_env),
            allow_prod_publish: i.e2e.allow_prod_publish,
        });
        Some(h)
    };
    (db, msg)
}
