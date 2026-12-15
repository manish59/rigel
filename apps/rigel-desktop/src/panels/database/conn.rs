//! The async side of the Database window: opening guarded connections and
//! streaming statements in batches. No gpui; always called on the shared tokio
//! runtime, never on the UI thread.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rigel_db::{
    Column, ConfirmHook, ConnectionConfig, Database, DbError, DbResult, DbValue, Dialect, Registry,
    ResolveContext, WritePolicy, classify,
};
use rigel_script::VariableScopes;
use rigel_secrets::SecretKey;

use super::model;
use tokio::sync::mpsc::UnboundedSender;

/// Rows per message to the UI.
const BATCH: usize = 1000;
/// Send a partial batch at least this often so slow queries still show rows.
const FLUSH_EVERY: Duration = Duration::from_millis(120);

/// What the window knows about the open collection and environment.
#[derive(Clone, Debug, Default)]
pub struct DbContext {
    /// Collection root (contains `databases/`).
    pub root: PathBuf,
    /// Variables of the active environment (secret variables filled in).
    pub scopes: VariableScopes,
    /// Active environment name.
    pub env_name: Option<String>,
    /// The active environment is production (same rule as the send guard and the CLI).
    pub production: bool,
    /// The workspace is fully trusted (or there is no workspace). Nothing connects otherwise:
    /// a connection file can name any host, SSH bastion or secret.
    pub trusted: bool,
}

/// Shown when an untrusted collection tries to connect.
pub const UNTRUSTED: &str = "This project isn't trusted, so it can't connect to databases. \
Trust it to continue (or run `rigel trust <dir>` for the CLI).";

/// All built-in drivers plus MongoDB, Redis and DynamoDB.
pub fn registry() -> &'static Registry {
    static R: OnceLock<Registry> = OnceLock::new();
    R.get_or_init(|| {
        let mut r = Registry::with_builtin();
        rigel_db_nosql::register(&mut r);
        r
    })
}

/// True when `root` is the throwaway collection `--demo` writes for this process
/// (`<temp>/rigel-demo-<pid>`, see `crate::demo`). Screenshot scenarios run only there,
/// so `RIGEL_DB_DEMO` can never drive a real collection.
pub fn is_demo_root(root: &Path) -> bool {
    let demo = std::env::temp_dir().join(format!("rigel-demo-{}", std::process::id()));
    let canon =
        |p: &Path| rigel_model::portable::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    root == demo || canon(root) == canon(&demo)
}

/// Keychain scope of a collection: its project id (tests).
#[cfg(test)]
pub(crate) fn secret_scope(root: &Path) -> String {
    crate::panels::env::secrets::scope_id(root)
}

/// Store typed connection secrets in the keychain (blocking): `(environment, name, value)`,
/// `None` for collection-level. On failure nothing stays half-written.
pub fn store_secrets(
    root: &Path,
    secrets: &[(Option<String>, String, String)],
) -> Result<(), String> {
    let (store, scope) = crate::panels::env::secrets::store_for(root);
    for (i, (env, name, value)) in secrets.iter().enumerate() {
        if let Err(e) = store.set(&SecretKey::new(&scope, env.as_deref(), name), value) {
            forget_secrets(root, &secrets[..i]);
            return Err(format!("Cannot save the secret: {e}"));
        }
    }
    Ok(())
}

/// Remove keychain entries written by [`store_secrets`] (a save that failed later).
pub fn forget_secrets(root: &Path, secrets: &[(Option<String>, String, String)]) {
    let (store, scope) = crate::panels::env::secrets::store_for(root);
    for (env, n, _) in secrets {
        let _ = store.delete(&SecretKey::new(&scope, env.as_deref(), n));
    }
}

/// The collection's environments (blocking): names, production flag and plain variables.
pub fn load_envs(root: &Path) -> Vec<model::EnvInfo> {
    let Some(dir) = crate::project_ui::env_dir(root) else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<model::EnvInfo> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .filter_map(|p| rigel_model::fs::load_environment(&p).ok())
        .map(|e| {
            let red = e
                .color
                .as_deref()
                .and_then(crate::panels::env::color::EnvColor::parse)
                == Some(crate::panels::env::color::EnvColor::Red);
            model::EnvInfo {
                production: rigel_model::env::is_production(&e.name, red),
                vars: e
                    .variables
                    .iter()
                    .filter(|v| !v.secret)
                    .map(|v| (v.key.clone(), v.value.clone()))
                    .collect(),
                name: e.name,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Write per-environment values into each environment's file (blocking), through the same
/// save path as the environment editor. Other variables are kept as they are.
pub fn write_env_values(
    root: &Path,
    env_vars: &[(String, Vec<(String, String)>)],
) -> Result<(), String> {
    let dir = rigel_model::project::context_for(root)
        .map_err(|e| e.to_string())?
        .env_dir;
    let envs: Vec<rigel_model::Environment> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .filter_map(|p| rigel_model::fs::load_environment(&p).ok())
        .collect();
    for (name, vars) in env_vars {
        let Some(mut env) = envs.iter().find(|e| e.name == *name).cloned() else {
            return Err(format!("No environment named {name}"));
        };
        for (k, v) in vars {
            match env.variables.iter_mut().find(|x| x.key == *k) {
                Some(x) => {
                    x.value = v.clone();
                    x.enabled = true;
                }
                None => env.variables.push(rigel_model::Variable {
                    key: k.clone(),
                    value: v.clone(),
                    ..rigel_model::Variable::default()
                }),
            }
        }
        rigel_model::fs::save_environment(root, &env)
            .map_err(|e| format!("Cannot save environment {name}: {e}"))?;
    }
    Ok(())
}

/// Secret variables (user, password, URL) with no value for the active environment
/// (blocking: reads the keychain). Empty when the connection can resolve its credentials.
pub fn missing_credentials(ctx: &DbContext, config: &ConnectionConfig) -> Vec<String> {
    let (keychain, scope) = crate::panels::env::secrets::store_for(&ctx.root);
    let rc = ResolveContext {
        vars: &ctx.scopes,
        store: Some(keychain.as_ref()),
        scope: &scope,
        environment: ctx.env_name.as_deref(),
    };
    config.missing_secrets(&rc)
}

/// A copy of `ctx` that also knows `secrets` (typed in the form, not saved yet), in memory only.
pub fn with_unsaved_secrets(ctx: &DbContext, secrets: &[(String, String)]) -> DbContext {
    let mut c = ctx.clone();
    for (n, v) in secrets {
        c.scopes.local.insert(n.clone(), v.clone());
    }
    c
}

/// Resolve `{{vars}}` and secret references. Blocking when a secret comes from the keychain.
/// A `{{variable}}` with no value in the active environment is reported by name.
pub fn resolve(
    ctx: &DbContext,
    config: &ConnectionConfig,
    allow_writes: bool,
) -> DbResult<rigel_db::ConnectionSpec> {
    // Not set up in this environment: say so (never another environment's values).
    if config.availability(ctx.env_name.as_deref()) != rigel_db::config::Availability::Ready {
        return config.resolve(&ResolveContext {
            vars: &ctx.scopes,
            store: None,
            scope: "",
            environment: ctx.env_name.as_deref(),
        });
    }
    if let Some(v) = model::config_vars(config)
        .into_iter()
        .find(|v| ctx.scopes.resolve(v).is_none())
    {
        return Err(DbError::Config(model::missing_var_message(
            &v,
            ctx.env_name.as_deref(),
        )));
    }
    let (keychain, scope) = crate::panels::env::secrets::store_for(&ctx.root);
    let rc = ResolveContext {
        vars: &ctx.scopes,
        store: Some(keychain.as_ref()),
        scope: &scope,
        environment: ctx.env_name.as_deref(),
    };
    let mut spec = config.resolve(&rc)?;
    // An optional setting left empty (a variable that is empty here) means "not set".
    for o in [&mut spec.host, &mut spec.database, &mut spec.user] {
        if o.as_deref().is_some_and(|s| s.trim().is_empty()) {
            *o = None;
        }
    }
    spec.options.retain(|_, v| !v.trim().is_empty());
    spec.allow_writes = allow_writes;
    Ok(spec)
}
/// Open a guarded connection. `confirmed` is set by the UI after the typed
/// confirmation and answers the production hook, so the library guard is a
/// second line behind the UI's.
pub async fn open(
    ctx: &DbContext,
    config: &ConnectionConfig,
    allow_writes: bool,
    production: bool,
    confirmed: Arc<AtomicBool>,
) -> DbResult<Database> {
    // The last line behind every UI check: nothing opens from an untrusted collection.
    if !ctx.trusted {
        return Err(DbError::Config(UNTRUSTED.into()));
    }
    let (ctx2, cfg2) = (ctx.clone(), config.clone());
    let spec = tokio::task::spawn_blocking(move || resolve(&ctx2, &cfg2, allow_writes))
        .await
        .map_err(|e| DbError::Io(e.to_string()))??;
    // The policy's host rules, as for a send: every host the connection reaches
    // (RIGEL-AUDIT-080).
    let addrs = rigel_hubs::db::connection_addresses(&spec).map_err(DbError::Config)?;
    crate::panels::safety::connect::check_in(&ctx.root, ctx.trusted, &spec.kind, &addrs)
        .map_err(DbError::Config)?;
    if spec.skips_tls_verification() {
        // Certificate checks off: `forbid_insecure_tls` applies (RIGEL-AUDIT-099).
        crate::panels::safety::connect::check_insecure_in(
            &ctx.root,
            ctx.trusted,
            &spec.kind,
            &addrs,
        )
        .map_err(DbError::Config)?;
    }
    // The address rules judge what the driver dials (RIGEL-AUDIT-081): this window applies
    // no `[hosts]` aliases, so the hosts as configured, resolved. Through an SSH tunnel only
    // the tunnel's host is dialed here.
    let dialed = match &spec.ssh {
        Some(ssh) => vec![(ssh.host.clone(), ssh.port)],
        None => addrs.clone(),
    };
    crate::panels::safety::connect::check_dialed_in(
        &ctx.root,
        ctx.trusted,
        &spec.kind,
        &addrs,
        dialed,
        &Default::default(),
    )
    .await
    .map_err(DbError::Config)?;
    let hook: ConfirmHook = Arc::new(move |_| confirmed.load(Ordering::SeqCst));
    let policy = WritePolicy {
        allow_writes,
        env_is_production: production,
        confirm: Some(hook),
    };
    Database::open(registry(), &spec, policy).await
}

/// Connect, ping and close: the "Test connection" button.
pub async fn test(ctx: &DbContext, config: &ConnectionConfig) -> DbResult<u64> {
    let t = Instant::now();
    let db = open(ctx, config, false, false, Arc::new(AtomicBool::new(false))).await?;
    let r = db.ping().await;
    let _ = db.close().await;
    r.map(|_| t.elapsed().as_millis() as u64)
}

/// Progress of a run, sent to the UI as it happens.
#[derive(Debug)]
pub enum Msg {
    /// Statement `index` (0-based) of `total` begins.
    Start {
        /// Position in the script.
        index: usize,
        /// Statements in the script.
        total: usize,
    },
    /// Columns of a row-returning statement; the grid starts over.
    Columns(Vec<Column>),
    /// A batch of rows.
    Rows(Vec<Vec<DbValue>>),
    /// Rows finished.
    Done {
        /// The row cap cut the result short.
        truncated: bool,
        /// Statement time.
        ms: u64,
    },
    /// A write finished.
    Affected {
        /// Rows affected.
        rows: u64,
        /// Statement time.
        ms: u64,
    },
    /// The run stopped on an error.
    Error(String),
}

/// Run `stmts` in order, each with its bound parameter values, streaming messages. Stops
/// at the first error. `max_rows` overrides the connection's cap (used by "load more").
pub async fn run_statements(
    db: Arc<Database>,
    kind: String,
    stmts: Vec<(String, Vec<DbValue>)>,
    max_rows: Option<usize>,
    tx: UnboundedSender<Msg>,
) {
    let dialect = Dialect::for_kind(&kind);
    let total = stmts.len();
    for (index, (sql, params)) in stmts.iter().enumerate() {
        let _ = tx.send(Msg::Start { index, total });
        let t = Instant::now();
        if classify(sql, dialect).is_write() {
            match db.execute(sql, params).await {
                Ok(rows) => {
                    let _ = tx.send(Msg::Affected {
                        rows,
                        ms: t.elapsed().as_millis() as u64,
                    });
                    continue;
                }
                Err(e) => {
                    let _ = tx.send(Msg::Error(e.to_string()));
                    return;
                }
            }
        }
        let mut opts = db.defaults();
        if let Some(m) = max_rows {
            opts.max_rows = m;
        }
        let mut stream = match db.stream(sql, params, Some(opts)).await {
            Ok(s) => s,
            Err(e) => {
                let _ = tx.send(Msg::Error(e.to_string()));
                return;
            }
        };
        let _ = tx.send(Msg::Columns(stream.columns().to_vec()));
        let mut batch: Vec<Vec<DbValue>> = Vec::with_capacity(BATCH);
        let mut last = Instant::now();
        loop {
            match stream.next().await {
                Ok(Some(row)) => {
                    batch.push(row);
                    if batch.len() >= BATCH || last.elapsed() >= FLUSH_EVERY {
                        let _ = tx.send(Msg::Rows(std::mem::take(&mut batch)));
                        last = Instant::now();
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    if !batch.is_empty() {
                        let _ = tx.send(Msg::Rows(batch));
                    }
                    let _ = tx.send(Msg::Error(e.to_string()));
                    return;
                }
            }
        }
        if !batch.is_empty() {
            let _ = tx.send(Msg::Rows(batch));
        }
        let _ = tx.send(Msg::Done {
            truncated: stream.truncated(),
            ms: t.elapsed().as_millis() as u64,
        });
    }
}

#[cfg(test)]
mod address_rule_tests {
    use super::*;

    /// RIGEL-AUDIT-081: the Database window checks the address the driver dials. It applies
    /// no `[hosts]` aliases, so that is the host as configured, resolved: `localhost`
    /// passes a `deny_cidrs` rule by name but resolves to loopback. A literal IP was already
    /// refused by name. Port 1 on this machine: nothing outside it is dialed.
    #[tokio::test(flavor = "multi_thread")]
    async fn dialed_addresses_follow_the_address_rules() {
        use crate::panels::safety::connect::tests::{DENY_LOCAL_CIDRS, address_rules};
        let d = address_rules(DENY_LOCAL_CIDRS);
        let ctx = DbContext {
            root: d.path().to_owned(),
            trusted: true,
            ..DbContext::default()
        };
        for host in ["localhost", "127.0.0.1"] {
            let cfg = ConnectionConfig::from_toml(&format!(
                "kind = \"postgres\"\nhost = \"{host}\"\nport = 1\nuser = \"u\"\ndatabase = \"d\"\n"
            ))
            .unwrap();
            let e = match open(&ctx, &cfg, false, false, Arc::new(AtomicBool::new(false))).await {
                Err(e) => e.to_string(),
                Ok(_) => panic!("{host}: connected"),
            };
            assert!(e.contains("refused by policy"), "{host}: {e}");
        }
    }

    /// RIGEL-AUDIT-099: `tls.verify = "none"` or `"ca"` is refused by `forbid_insecure_tls`
    /// before the driver connects; full verification is not refused by that rule.
    #[tokio::test(flavor = "multi_thread")]
    async fn connections_without_full_certificate_checks_follow_forbid_insecure_tls() {
        use crate::panels::safety::connect::tests::address_rules;
        let d = address_rules("forbid_insecure_tls = true\n");
        let ctx = DbContext {
            root: d.path().to_owned(),
            trusted: true,
            ..DbContext::default()
        };
        for (verify, refused) in [("none", true), ("ca", true), ("full", false)] {
            let cfg = ConnectionConfig::from_toml(&format!(
                "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = 1\nuser = \"u\"\n\
                 database = \"d\"\n[tls]\nverify = \"{verify}\"\n"
            ))
            .unwrap();
            let e = match open(&ctx, &cfg, false, false, Arc::new(AtomicBool::new(false))).await {
                Err(e) => e.to_string(),
                Ok(_) => panic!("{verify}: connected"),
            };
            assert_eq!(
                e.contains("verify_tls = false is forbidden"),
                refused,
                "{verify}: {e}"
            );
        }
    }
}
