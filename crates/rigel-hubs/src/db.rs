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

struct Open {
    db: Database,
    kind: String,
    /// Fingerprint of the aliases the connection was opened under.
    aliases: String,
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
    conns: Mutex<HashMap<String, Arc<Open>>>,
    aliases: std::sync::RwLock<rigel_model::hosts::HostAliases>,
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
        let (connections, scope) = crate::project_of(&root);
        Arc::new(Self {
            root: connections,
            scope,
            vars,
            env_name,
            registry,
            production,
            allow_prod_writes,
            handle: Handle::current(),
            store,
            conns: Mutex::default(),
            aliases: Default::default(),
        })
    }

    /// Reach connections whose host is aliased in the environment's `[hosts]` at the mapped
    /// address. Part of the connection's identity: a connection opened under other aliases is
    /// never reused (see [`rigel_model::hosts::HostAliases::fingerprint`]).
    pub fn set_host_aliases(&self, aliases: rigel_model::hosts::HostAliases) {
        *self.aliases.write().unwrap_or_else(|e| e.into_inner()) = aliases;
    }

    async fn open(&self, name: &str) -> Result<Arc<Open>, String> {
        let mut conns = self.conns.lock().await;
        let aliases = self
            .aliases
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let key = aliases.fingerprint();
        if let Some(c) = conns.get(name) {
            if c.aliases == key {
                return Ok(c.clone());
            }
            // Opened under other aliases: close it and connect again.
            if let Some(old) = conns.remove(name) {
                let _ = old.db.close().await;
            }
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
        let mut spec = config
            .resolve(&ctx)
            .map_err(|e| format!("database connection `{name}`: {e}"))?;
        apply_spec_aliases(&mut spec, &aliases);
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
            aliases: key,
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

    /// Run one `pm.db` call (`conn`, `sql` or `query`, `params`, ...) within `remaining`.
    pub async fn run(&self, arg: Value, remaining: Duration) -> Result<Value, String> {
        self.run_inner(arg, remaining).await.map_err(explain_hosts)
    }

    async fn run_inner(&self, arg: Value, remaining: Duration) -> Result<Value, String> {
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
            "redis" => {
                if open.kind != "redis" {
                    return Err(format!(
                        "pm.redis needs a redis connection, but `{conn}` is {}",
                        open.kind
                    ));
                }
                let q = redis_query(&text("cmd"), arg.get("args"), defaults.max_rows)?;
                // `statement` marks writes, so the connection's read-only rule (ADR 0027:
                // production refuses writes unless its own section allows them) applies.
                let sql = rigel_db_nosql::statement(&open.kind, &q).map_err(|e| e.to_string())?;
                let res = open
                    .db
                    .query(&sql, &[], Some(opts))
                    .await
                    .map_err(|e| e.to_string())?;
                let rows: Vec<Value> = rows_json(&res).into_iter().map(unwrap_value).collect();
                if arg.get("shape").and_then(Value::as_str) == Some("many") {
                    return Ok(Value::Array(rows));
                }
                Ok(rows.into_iter().next().unwrap_or(Value::Null))
            }
            other => Err(format!("pm.db: unknown operation `{other}`")),
        }
    }
}

/// Replace a driver's name-lookup failure with the plain "can't find that host" message.
fn explain_hosts(e: String) -> String {
    // Only the MongoDB driver's topology errors carry this shape.
    if !e.contains("Topology") && !e.contains("Server selection") && !e.contains("Servers:") {
        return e;
    }
    match rigel_model::hosts::UnresolvableHost::from_mongo_text(&e) {
        Some(u) => u.to_string(),
        None => e,
    }
}

/// Point a connection at the aliased address of its host. TLS connections keep their host
/// name (it is also the certificate name). A MongoDB host is reached with
/// `directConnection=true`, so the driver does not go on to the member names the replica set
/// announces.
pub(crate) fn apply_spec_aliases(
    spec: &mut rigel_db::config::ConnectionSpec,
    a: &rigel_model::hosts::HostAliases,
) {
    if a.is_empty() || spec.tls.is_some() || spec.ssh.is_some() {
        return;
    }
    let mongo = matches!(spec.kind.as_str(), "mongodb" | "mongo");
    if let Some(raw) = spec.url.clone() {
        let Ok(mut u) = url::Url::parse(&raw) else {
            return;
        };
        if matches!(u.scheme(), "rediss" | "mongodb+srv") {
            return;
        }
        // A seed list (`a:1,b:1`) is left alone: only a single host can be aliased.
        if let Some(ip) = u.host_str().and_then(|h| a.lookup(h))
            && u.set_ip_host(ip).is_ok()
        {
            if mongo {
                u.query_pairs_mut().append_pair("directConnection", "true");
            }
            spec.url = Some(u.to_string());
        }
    } else if let Some(ip) = spec.host.as_deref().and_then(|h| a.lookup(h)) {
        spec.host = Some(ip.to_string());
        if mongo {
            // The driver builds `mongodb://host:port` itself; hand it the full string.
            let port = spec.port.unwrap_or(27017);
            let host = match ip {
                std::net::IpAddr::V6(v) => format!("[{v}]"),
                v => v.to_string(),
            };
            spec.url = Some(format!("mongodb://{host}:{port}/?directConnection=true"));
        }
    }
}

/// A Redis command (`cmd`, then its arguments as scalars) as a store query: the first
/// argument is the key (target), the rest are the arguments.
fn redis_query(cmd: &str, args: Option<&Value>, max_rows: usize) -> Result<Query, String> {
    // Only what the pm.redis helpers send; anything else goes through the Redis console.
    const ALLOWED: &[&str] = &["get", "set", "del", "exists", "ttl", "hgetall", "xrange"];
    let cmd = cmd.trim().to_ascii_lowercase();
    if !ALLOWED.contains(&cmd.as_str()) {
        return Err(format!(
            "pm.redis: `{cmd}` is not available (get, set, del, exists, ttl, hgetall, xrange)"
        ));
    }
    let mut all: Vec<Value> = match args {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err("pm.redis: arguments must be an array".into()),
    };
    if cmd == "xrange"
        && !all
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("COUNT")))
    {
        // Bound the reply at the row cap (plus one, so truncation is visible).
        all.push(json!("COUNT"));
        all.push(json!(max_rows + 1));
    }
    let mut it = all.into_iter();
    let target = it.next().map(|v| match v {
        Value::String(s) => s,
        other => other.to_string(),
    });
    let rest: Vec<Value> = it.collect();
    let q = Query::new(&cmd, target.as_deref());
    Ok(if rest.is_empty() {
        q
    } else {
        q.with_args(Value::Array(rest))
    })
}

/// A scalar reply arrives as `{"value": x}`; a hash reply is the object itself.
fn unwrap_value(row: Value) -> Value {
    match row {
        Value::Object(mut m) if m.len() == 1 && m.contains_key("value") => {
            m.remove("value").unwrap_or(Value::Null)
        }
        other => other,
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

    fn aliases() -> rigel_model::hosts::HostAliases {
        let mut t = std::collections::BTreeMap::new();
        t.insert("mongo1".to_owned(), "127.0.0.1".parse().unwrap());
        rigel_model::hosts::HostAliases::new(&t)
    }

    #[test]
    fn an_aliased_mongo_host_connects_directly() {
        let mut spec = rigel_db::config::ConnectionSpec::new("mongodb");
        spec.host = Some("mongo1".into());
        spec.port = Some(27018);
        apply_spec_aliases(&mut spec, &aliases());
        assert_eq!(spec.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(
            spec.url.as_deref(),
            Some("mongodb://127.0.0.1:27018/?directConnection=true")
        );
        let mut u = rigel_db::config::ConnectionSpec::new("mongodb");
        u.url = Some("mongodb://app:pw@mongo1:27017/shop".into());
        apply_spec_aliases(&mut u, &aliases());
        assert_eq!(
            u.url.as_deref(),
            Some("mongodb://app:pw@127.0.0.1:27017/shop?directConnection=true")
        );
        let mut other = rigel_db::config::ConnectionSpec::new("mongodb");
        other.host = Some("elsewhere".into());
        apply_spec_aliases(&mut other, &aliases());
        assert_eq!(other.host.as_deref(), Some("elsewhere"));
    }

    #[test]
    fn redis_commands_become_store_queries() {
        let q = redis_query("HGETALL", Some(&json!(["k"])), 10).unwrap();
        assert_eq!((q.op.as_str(), q.target.as_deref()), ("hgetall", Some("k")));
        let q = redis_query("set", Some(&json!(["k", "v", "EX", 5])), 10).unwrap();
        assert_eq!(q.args, json!(["v", "EX", 5]));
        assert!(redis_query("GET;DROP", None, 10).is_err());
        assert!(redis_query("flushdb", None, 10).is_err());
        assert!(redis_query("eval", Some(&json!(["x"])), 10).is_err());
        let x = redis_query("xrange", Some(&json!(["s", "-", "+"])), 10).unwrap();
        assert_eq!(x.args, json!(["-", "+", "COUNT", 11]));
        let c = redis_query("xrange", Some(&json!(["s", "-", "+", "COUNT", 2])), 10).unwrap();
        assert_eq!(c.args, json!(["-", "+", "COUNT", 2]));
        assert_eq!(unwrap_value(json!({"value": 3})), json!(3));
        assert_eq!(unwrap_value(json!({"a": 1})), json!({"a": 1}));
    }

    #[test]
    fn mongo_name_failures_become_the_plain_message() {
        let e = explain_hosts(
            "Server selection timeout: Servers: [ { Address: mongo2:27017, Type: Unknown, Error: failed to lookup address information } ]".into(),
        );
        assert_eq!(
            e,
            "The replica set member says it is at mongo2:27017, which this computer can't find."
        );
    }
}
