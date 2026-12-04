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
}

/// Production rule shared with `pm.db` and the runner: a red environment, or a
/// name containing `prod` (but not `preprod` / `non-prod`).
pub fn is_production(name: &str, red: bool) -> bool {
    let n = name.to_lowercase();
    red || (n.contains("prod")
        && !["preprod", "pre-prod", "non-prod", "nonprod"]
            .iter()
            .any(|x| n.contains(x)))
}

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
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    root == demo || canon(root) == canon(&demo)
}

/// Keychain scope of a collection (the canonical root, so resolving and saving agree).
fn secret_scope(root: &Path) -> String {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    rigel_secrets::scope_for_root(&root)
}

/// Store typed connection secrets as collection-level keychain entries (blocking).
/// On failure nothing stays half-written: entries already stored are removed.
pub fn store_secrets(root: &Path, secrets: &[(String, String)]) -> Result<(), String> {
    let store = crate::panels::env::secrets::default_store();
    let scope = secret_scope(root);
    for (i, (name, value)) in secrets.iter().enumerate() {
        if let Err(e) = store.set(&SecretKey::new(&scope, None, name), value) {
            for (n, _) in &secrets[..i] {
                let _ = store.delete(&SecretKey::new(&scope, None, n));
            }
            return Err(format!("Cannot save the secret in the keychain: {e}"));
        }
    }
    Ok(())
}

/// Remove keychain entries written by [`store_secrets`] (a save that failed later).
pub fn forget_secrets(root: &Path, names: &[String]) {
    let store = crate::panels::env::secrets::default_store();
    let scope = secret_scope(root);
    for n in names {
        let _ = store.delete(&SecretKey::new(&scope, None, n));
    }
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
pub fn resolve(
    ctx: &DbContext,
    config: &ConnectionConfig,
    allow_writes: bool,
) -> DbResult<rigel_db::ConnectionSpec> {
    let scope = secret_scope(&ctx.root);
    let keychain = crate::panels::env::secrets::default_store();
    let rc = ResolveContext {
        vars: &ctx.scopes,
        store: Some(keychain.as_ref()),
        scope: &scope,
        environment: ctx.env_name.as_deref(),
    };
    let mut spec = config.resolve(&rc)?;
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
    let (ctx2, cfg2) = (ctx.clone(), config.clone());
    let spec = tokio::task::spawn_blocking(move || resolve(&ctx2, &cfg2, allow_writes))
        .await
        .map_err(|e| DbError::Io(e.to_string()))??;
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

/// Run `stmts` in order, streaming messages. Stops at the first error.
/// `max_rows` overrides the connection's cap (used by "load more").
pub async fn run_statements(
    db: Arc<Database>,
    kind: String,
    stmts: Vec<String>,
    max_rows: Option<usize>,
    tx: UnboundedSender<Msg>,
) {
    let dialect = Dialect::for_kind(&kind);
    let total = stmts.len();
    for (index, sql) in stmts.iter().enumerate() {
        let _ = tx.send(Msg::Start { index, total });
        let t = Instant::now();
        if classify(sql, dialect).is_write() {
            match db.execute(sql, &[]).await {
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
        let mut stream = match db.stream(sql, &[], Some(opts)).await {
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
