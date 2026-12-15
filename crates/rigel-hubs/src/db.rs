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
    /// Project and environment the connection belongs to (see [`crate::pool_scope`]).
    scope: String,
    /// Fingerprint of the aliases the connection was opened under.
    aliases: String,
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
/// Most idle connections kept per key (one connection name under one set of resolved
/// settings): 4; and in the whole pool: 16.
const POOL_PER_KEY: usize = 4;
const POOL_TOTAL: usize = 16;
/// Longest a close may take before the connection is abandoned.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// A pooled connection and when it went idle.
type IdleConn = (Arc<Open>, Instant);

/// Kinds a finished run may leave in the pool. Postgres is reset to a clean session
/// (`reset`); MySQL/MariaDB cannot be fully reset (`FOREIGN_KEY_CHECKS`, user variables and
/// named locks survive a rollback), so one that ran anything touching session state is
/// dropped (`changes_session`) and the rest only needs its transaction rolled back.
/// MongoDB, DynamoDB and Redis connections hold no session a script can reach: their calls
/// are stateless, and a raw statement (the only way to change state) marks the connection
/// dirty. SQLite is cheap to open (and a stale transaction would keep its file locked) and
/// SQL Server keeps temp tables (`#t`) and session options that cannot be detected
/// reliably: those are closed after a run.
fn poolable(kind: &str) -> bool {
    matches!(
        kind,
        "postgres" | "mysql" | "mariadb" | "mongodb" | "dynamodb" | "redis"
    )
}

/// Kinds reached through `rigel-db-nosql`.
fn is_nosql(kind: &str) -> bool {
    matches!(kind, "mongodb" | "dynamodb" | "redis")
}

fn is_mysql(kind: &str) -> bool {
    matches!(kind, "mysql" | "mariadb")
}

/// `sql` without `-- line` and `/* block */` comments. Comment markers inside `'…'` and
/// `"…"` literals and Postgres `$tag$…$tag$` bodies are text, not comments, and are kept.
fn strip_comments(sql: &str) -> String {
    let cs: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        let next = cs.get(i + 1).copied();
        match (c, next) {
            ('-', Some('-')) => {
                while i < cs.len() && cs[i] != '\n' {
                    i += 1;
                }
                // The newline itself is copied by the next turn.
            }
            ('/', Some('*')) => {
                i += 2;
                while i < cs.len() && !(cs[i] == '*' && cs.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i = (i + 2).min(cs.len());
                out.push(' ');
            }
            ('\'' | '"', _) => {
                // A doubled quote inside is two adjacent literals: the same result.
                // `E'…'` (Postgres escape string): a backslash skips the next character.
                let escapes = c == '\''
                    && i > 0
                    && matches!(cs[i - 1], 'E' | 'e')
                    && (i == 1 || !(cs[i - 2].is_alphanumeric() || cs[i - 2] == '_'));
                out.push(c);
                i += 1;
                while i < cs.len() {
                    let ch = cs[i];
                    out.push(ch);
                    i += 1;
                    if escapes && ch == '\\' && i < cs.len() {
                        out.push(cs[i]);
                        i += 1;
                    } else if ch == c {
                        break;
                    }
                }
            }
            ('$', _) if i == 0 || !(cs[i - 1].is_alphanumeric() || cs[i - 1] == '_') => {
                match dollar_tag(&cs[i..]) {
                    Some(tag) => {
                        let end = find_tag(&cs, i + tag.len(), &tag).unwrap_or(cs.len());
                        out.extend(&cs[i..end]);
                        i = end;
                    }
                    None => {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// The `$tag$` (or `$$`) a dollar-quoted string opens with, at the start of `cs`.
fn dollar_tag(cs: &[char]) -> Option<Vec<char>> {
    let rest = cs.get(1..)?;
    let n = rest
        .iter()
        .take_while(|c| c.is_alphanumeric() || **c == '_')
        .count();
    let valid = n == 0 || !rest[0].is_ascii_digit();
    (valid && rest.get(n) == Some(&'$')).then(|| cs[..n + 2].to_vec())
}

/// Index just past the next `tag` in `cs` at or after `from`.
fn find_tag(cs: &[char], from: usize, tag: &[char]) -> Option<usize> {
    (from..cs.len().saturating_sub(tag.len() - 1))
        .find(|&k| cs[k..k + tag.len()] == *tag)
        .map(|k| k + tag.len())
}

/// Whether `word` appears in `text` as a whole word.
fn has_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|w| w == word)
}

/// Whether a MySQL/MariaDB connection that ran `sql` is still safe to hand to another run.
/// An allow-list, so anything not understood closes the connection:
///
/// - every statement starts with a plain read or write keyword (`select`, `insert`,
///   `update`, `delete`, `replace`, `with`, `show`, `describe`/`desc`, `explain`, `values`,
///   `table`);
/// - no user variable (`@x`, outside quotes; `@@system` reads are fine) and no named-lock
///   function;
/// - no executable comment (`/*! ... */`, `/*M! ... */`: the server runs their content),
///   checked on the raw text before comments are removed;
/// - comments (`/* */`, `#`, `-- `) are skipped, quotes are honoured (backslash escapes and
///   doubled quotes), and an unterminated quote or comment is refused.
///
/// What cannot be seen from the text stays undetected: a stored function or trigger that
/// sets session state or takes a lock.
fn mysql_reusable(sql: &str) -> bool {
    if sql.contains("/*!") || sql.contains("/*M!") {
        return false;
    }
    let cs: Vec<char> = sql.chars().collect();
    let mut i = 0;
    // The statement being read, with literals blanked.
    let mut st = String::new();
    let mut ok = true;
    let finish = |st: &mut String| {
        let t = st
            .trim()
            .trim_start_matches('(')
            .trim_start()
            .to_ascii_lowercase();
        let first: String = t
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let allowed = first.is_empty()
            || matches!(
                first.as_str(),
                "select"
                    | "insert"
                    | "update"
                    | "delete"
                    | "replace"
                    | "with"
                    | "show"
                    | "describe"
                    | "desc"
                    | "explain"
                    | "values"
                    | "table"
            );
        let locks = has_word(&t, "get_lock")
            || has_word(&t, "release_lock")
            || has_word(&t, "release_all_locks");
        let b = t.as_bytes();
        let user_var = b.iter().enumerate().any(|(k, c)| {
            *c == b'@' && b.get(k + 1) != Some(&b'@') && (k == 0 || b[k - 1] != b'@')
        });
        st.clear();
        allowed && !locks && !user_var
    };
    while i < cs.len() {
        let c = cs[i];
        let next = cs.get(i + 1).copied();
        match (c, next) {
            ('#', _) => {
                while i < cs.len() && cs[i] != '\n' {
                    i += 1;
                }
            }
            ('-', Some('-'))
                if cs
                    .get(i + 2)
                    .is_none_or(|x| x.is_whitespace() || x.is_control()) =>
            {
                while i < cs.len() && cs[i] != '\n' {
                    i += 1;
                }
            }
            ('/', Some('*')) => {
                i += 2;
                while i < cs.len() && !(cs[i] == '*' && cs.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                if i >= cs.len() {
                    return false;
                }
                i += 2;
                st.push(' ');
            }
            ('\'' | '"' | '`', _) => {
                st.push(c);
                i += 1;
                let mut closed = false;
                while i < cs.len() {
                    let ch = cs[i];
                    i += 1;
                    if ch == '\\' && c != '`' {
                        i += 1;
                    } else if ch == c {
                        if cs.get(i) == Some(&c) {
                            i += 1;
                        } else {
                            closed = true;
                            break;
                        }
                    }
                }
                if !closed {
                    return false;
                }
                st.push(c);
            }
            (';', _) => {
                ok &= finish(&mut st);
                i += 1;
            }
            _ => {
                st.push(c);
                i += 1;
            }
        }
    }
    ok &= finish(&mut st);
    ok
}

/// Whether `sql` may change the session (transactions, SET, temp objects, ...): a
/// connection that ran one is dropped, not reused. MySQL is judged by an allow-list
/// ([`mysql_reusable`]); the other kinds by the statements they must not run.
fn changes_session(sql: &str, kind: &str) -> bool {
    if is_mysql(kind) {
        return !mysql_reusable(sql);
    }
    let sql = strip_comments(sql);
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
            || has_word(&st, "temp")
            || has_word(&st, "temporary")
            || st.contains("advisory")
    })
}

/// Idle database connections shared by the runs of one process (the desktop keeps one for
/// its session). A run leases a connection exclusively and hands it back, reset, when it
/// ends; a run that is cancelled drops its connections instead.
#[derive(Default)]
pub struct DbPool {
    idle: std::sync::Mutex<HashMap<PoolKey, Vec<IdleConn>>>,
    opened: std::sync::atomic::AtomicU64,
    reused: std::sync::atomic::AtomicU64,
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

    /// Put a reset connection back. Returns what must be closed: the connection itself when
    /// the pool is full, expired ones, and the oldest when the whole pool is over its cap.
    fn put(&self, open: Arc<Open>) -> Vec<Arc<Open>> {
        let Ok(mut m) = self.idle.lock() else {
            return vec![open];
        };
        let mut out = Vec::new();
        let now = Instant::now();
        m.retain(|_, v| {
            v.retain(|(o, at)| {
                let keep = now.duration_since(*at) < POOL_IDLE;
                if !keep {
                    out.push(o.clone());
                }
                keep
            });
            !v.is_empty()
        });
        if m.get(&open.key).is_some_and(|v| v.len() >= POOL_PER_KEY) {
            out.push(open);
            return out;
        }
        if let Ok(mut t) = open.last_used.lock() {
            *t = now;
        }
        m.entry(open.key.clone()).or_default().push((open, now));
        while m.values().map(Vec::len).sum::<usize>() > POOL_TOTAL {
            let oldest = m
                .iter()
                .filter_map(|(k, v)| v.first().map(|(_, at)| (k.clone(), *at)))
                .min_by_key(|(_, at)| *at);
            let Some((k, _)) = oldest else { break };
            if let Some(v) = m.get_mut(&k)
                && !v.is_empty()
            {
                out.push(v.remove(0).0);
                if v.is_empty() {
                    m.remove(&k);
                }
            }
        }
        out
    }

    /// Close every idle connection (the project closed). Connections leased to a run are
    /// not touched: they are that run's until it ends.
    pub async fn close_idle(&self) {
        let all: Vec<Arc<Open>> = self
            .idle
            .lock()
            .map(|mut m| m.drain().flat_map(|(_, v)| v).map(|(o, _)| o).collect())
            .unwrap_or_default();
        // Together and under one deadline: a hung server cannot block shutdown.
        let mut set = tokio::task::JoinSet::new();
        for o in all {
            set.spawn(async move { o.db.close().await });
        }
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, async {
            while set.join_next().await.is_some() {}
        })
        .await;
    }

    /// Close every idle connection whose project or environment is not `scope` (a project or
    /// environment switch). Leased connections are not touched.
    /// Idle connections past their limit are closed too.
    pub async fn evict_other_than(&self, scope: &str) {
        self.evict_where(|o, at| o.scope == scope && at.elapsed() < POOL_IDLE)
            .await;
    }

    /// Close the idle connections past their idle limit (the desktop calls this on a timer,
    /// so nothing stays open long after the last run).
    pub async fn sweep(&self) {
        self.evict_where(|_, at| at.elapsed() < POOL_IDLE).await;
    }

    /// Close every idle connection `keep` refuses.
    async fn evict_where(&self, keep: impl Fn(&Open, Instant) -> bool) {
        let gone: Vec<Arc<Open>> = self
            .idle
            .lock()
            .map(|mut m| {
                let mut gone = Vec::new();
                m.retain(|_, v| {
                    let (keep, out): (Vec<_>, Vec<_>) = std::mem::take(v)
                        .into_iter()
                        .partition(|(o, at)| keep(o, *at));
                    gone.extend(out.into_iter().map(|(o, _)| o));
                    *v = keep;
                    !v.is_empty()
                });
                gone
            })
            .unwrap_or_default();
        let mut set = tokio::task::JoinSet::new();
        for o in gone {
            set.spawn(async move { o.db.close().await });
        }
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, async {
            while set.join_next().await.is_some() {}
        })
        .await;
    }

    /// Make every idle connection look `by` older (tests of the idle limit).
    #[cfg(test)]
    fn age_all(&self, by: Duration) {
        if let Ok(mut m) = self.idle.lock() {
            for v in m.values_mut() {
                for (_, at) in v.iter_mut() {
                    *at = at.checked_sub(by).unwrap_or(*at);
                }
            }
        }
    }

    /// How many times a call had to open a connection.
    pub fn opened(&self) -> u64 {
        self.opened.load(Ordering::Relaxed)
    }

    /// How many times a call took a connection an earlier run left.
    pub fn reused(&self) -> u64 {
        self.reused.load(Ordering::Relaxed)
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

/// What identifies a connection: a hash of its resolved settings, so a changed host or
/// password means a different connection. It takes the already resolved `spec` (variables
/// and secrets read once, by `resolve`). Only a hash is kept: the values themselves are
/// never stored or logged.
fn fingerprint_of(spec: &rigel_db::ConnectionSpec, extra: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    // `Debug` redacts the secrets and leaves out the limits: hash those by hand.
    format!("{spec:?}").hash(&mut h);
    spec.password.hash(&mut h);
    spec.url.hash(&mut h);
    spec.timeout_ms.hash(&mut h);
    spec.max_rows.hash(&mut h);
    extra.hash(&mut h);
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
    /// The run ended or was cancelled: nothing may lease a connection any more.
    closed: AtomicBool,
    conns: Mutex<HashMap<String, Arc<Open>>>,
    aliases: std::sync::RwLock<rigel_model::hosts::HostAliases>,
    /// Policy guard asked before a write (`("DB-WRITE", connection name)`).
    guard: std::sync::OnceLock<Arc<dyn rigel_engine::single::SendGuard>>,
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
            rigel_secrets::default_store(),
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
            closed: AtomicBool::new(false),
            env_name,
            registry,
            production,
            allow_prod_writes,
            handle: Handle::current(),
            store,
            recheck_after,
            conns: Mutex::default(),
            aliases: Default::default(),
            guard: std::sync::OnceLock::new(),
        })
    }

    /// Ask `guard` before every write: it is called with `("DB-WRITE", <connection name>)`
    /// and a refusal stops the statement.
    pub fn set_guard(&self, guard: Arc<dyn rigel_engine::single::SendGuard>) {
        let _ = self.guard.set(guard);
    }

    fn guard_write(&self, conn: &str) -> Result<(), String> {
        match self.guard.get() {
            Some(g) => g
                .check_op("db-write", conn)
                .map_err(|e| format!("database write on `{conn}` refused by policy: {e}")),
            None => Ok(()),
        }
    }

    /// Reach connections whose host is aliased in the environment's `[hosts]` at the mapped
    /// address. Part of the connection's identity: a connection opened under other aliases is
    /// never reused (see [`rigel_model::hosts::HostAliases::fingerprint`]).
    pub fn set_host_aliases(&self, aliases: rigel_model::hosts::HostAliases) {
        *self.aliases.write().unwrap_or_else(|e| e.into_inner()) = aliases;
    }

    /// Share `pool` between runs: this hub then leases its connections from it and hands
    /// them back when it is closed. Set once, before the hub is used.
    pub fn use_pool(&self, pool: Arc<DbPool>) {
        let _ = self.pool.set(pool);
    }

    async fn open(&self, name: &str) -> Result<Arc<Open>, String> {
        let mut conns = self.conns.lock().await;
        let aliases = self
            .aliases
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let alias_fp = aliases.fingerprint();
        if self.closed.load(Ordering::SeqCst) {
            return Err("this run has ended; the database connection is closed".into());
        }
        if let Some(c) = conns.get(name) {
            if c.aliases == alias_fp {
                crate::timing::note(Duration::ZERO, true);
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
        // Production keeps the connection's own setting; a write there still asks first.
        // Resolve first: a missing or deleted secret fails here, so a pooled connection
        // can never outlive the credentials it was opened with.
        let mut spec = config
            .resolve(&ctx)
            .map_err(|e| format!("database connection `{name}`: {e}"))?;
        // The policy sees every host the connection reaches, as configured (before
        // `[hosts]` aliases), before credentials go there: what the file names, and what
        // the driver will actually dial from it (RIGEL-AUDIT-077).
        let addrs = connection_addresses(&spec)
            .map_err(|e| format!("database connection `{name}`: {e}"))?;
        crate::endpoints::check_connect(self.guard.get().map(|g| g.as_ref()), name, &addrs)?;
        if spec.skips_tls_verification() {
            // Certificate checks off: `forbid_insecure_tls` applies (RIGEL-AUDIT-099).
            crate::endpoints::check_insecure_tls(
                self.guard.get().map(|g| g.as_ref()),
                name,
                &addrs,
            )?;
        }
        apply_spec_aliases(&mut spec, &aliases);
        // The address rules judge what the driver will dial: after aliases, resolved
        // (RIGEL-AUDIT-081). Through an SSH tunnel only the tunnel's host is dialed here.
        let dialed = || match &spec.ssh {
            Some(ssh) => Ok(vec![(ssh.host.clone(), ssh.port)]),
            None => connection_addresses(&spec),
        };
        crate::endpoints::check_dialed(
            self.guard.get().map(|g| g.as_ref()),
            name,
            &addrs,
            dialed,
            &aliases,
        )
        .await?;
        // The key: the project, the environment and rules, and a hash of the effective
        // settings with the values of what they name.
        let plain = format!(
            "{}|{name}|{:?}|{}|{}|{alias_fp}",
            self.root.display(),
            self.env_name,
            self.production,
            self.allow_prod_writes
        );
        let key: PoolKey = (plain.clone(), fingerprint_of(&spec, &plain));
        if let Some(pool) = self.pool.get() {
            loop {
                let (got, stale) = pool.take(&key);
                for o in stale {
                    let _ = tokio::time::timeout(CLOSE_TIMEOUT, o.db.close()).await;
                }
                let Some(c) = got else { break };
                if self.alive(&c).await {
                    pool.reused.fetch_add(1, Ordering::Relaxed);
                    crate::timing::note(Duration::ZERO, true);
                    conns.insert(name.to_owned(), c.clone());
                    return Ok(c);
                }
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, c.db.close()).await;
            }
        }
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
        let started = Instant::now();
        let db = Database::open(&self.registry, &spec, policy)
            .await
            .map_err(|e| e.to_string())?;
        crate::timing::note(started.elapsed(), false);
        if let Some(pool) = self.pool.get() {
            pool.opened.fetch_add(1, Ordering::Relaxed);
        }
        let open = Arc::new(Open {
            db,
            kind: canonical_kind(&spec.kind),
            scope: crate::pool_scope(&self.root, self.env_name.as_deref()),
            key,
            aliases: alias_fp,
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
        let mut to_close = Vec::new();
        match self.pool.get() {
            Some(pool) if reusable => to_close = pool.put(c),
            _ => to_close.push(c),
        }
        for o in to_close {
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, o.db.close()).await;
        }
    }

    /// Roll back whatever is open and clear session state (Postgres); `false` when that
    /// failed. No `DISCARD ALL`/`DEALLOCATE`: sqlx keeps prepared statements cached per
    /// connection and would fail on the next run with "prepared statement does not exist".
    /// The read-only startup setting survives `RESET ALL`.
    async fn reset(c: &Open) -> bool {
        if is_nosql(&c.kind) {
            // Nothing to clean: calls on these connections hold no session state.
            return true;
        }
        if is_mysql(&c.kind) {
            // What a script may have left is caught by `changes_session`; end any
            // transaction the driver still holds.
            return tokio::time::timeout(PING_TIMEOUT, c.db.raw().execute("ROLLBACK", &[]))
                .await
                .is_ok_and(|r| r.is_ok());
        }
        const STEPS: [&str; 8] = [
            "ROLLBACK",
            "CLOSE ALL",
            "SET SESSION AUTHORIZATION DEFAULT",
            "RESET ALL",
            "UNLISTEN *",
            "SELECT pg_advisory_unlock_all()",
            "DISCARD TEMP",
            "DISCARD SEQUENCES",
        ];
        for sql in STEPS {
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
        self.closed.store(true, Ordering::SeqCst);
        let conns: Vec<Arc<Open>> = self.conns.lock().await.drain().map(|(_, c)| c).collect();
        for c in conns {
            self.release(c).await;
        }
    }

    /// The run was cancelled: stop what is running and drop every connection (none goes
    /// back to the pool, so the next run does not wait behind this one's query).
    pub async fn discard_all(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let conns: Vec<Arc<Open>> = self.conns.lock().await.drain().map(|(_, c)| c).collect();
        for c in conns {
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, c.db.cancel()).await;
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, c.db.close()).await;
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
            // Connected and logged in (opening did that); one round trip proves the session
            // answers. No statement runs. MCP `test_connection` uses it.
            "ping" => {
                tokio::time::timeout(timeout, open.db.ping())
                    .await
                    .map_err(|_| format!("ping timed out after {} ms", timeout.as_millis()))?
                    .map_err(|e| e.to_string())?;
                Ok(json!({"ok": true, "kind": open.kind}))
            }
            "query" | "one" | "exec" => {
                let sql = text("sql");
                if op == "exec"
                    || rigel_db::classify(&sql, rigel_db::Dialect::for_kind(&open.kind)).is_write()
                {
                    self.guard_write(&conn)?;
                }
                if changes_session(&sql, &open.kind) || is_nosql(&open.kind) {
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
                if sql.trim_start().to_ascii_uppercase().starts_with("UPDATE") {
                    self.guard_write(&conn)?;
                }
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
                // `statement` marks writes, so the connection's read-only rule (production
                // refuses writes unless the connection allows them) applies.
                let sql = rigel_db_nosql::statement(&open.kind, &q).map_err(|e| e.to_string())?;
                if sql.trim_start().to_ascii_uppercase().starts_with("UPDATE") {
                    self.guard_write(&conn)?;
                }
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
    if cmd == "xrange" {
        // key, start, end, then an optional `COUNT n` (the option position only). The reply
        // is bounded at the row cap plus one, so truncation is visible, whatever was asked.
        let cap = max_rows.saturating_add(1) as u64;
        let asked = match (all.get(3), all.get(4)) {
            (Some(Value::String(k)), Some(n)) if k.eq_ignore_ascii_case("COUNT") => n
                .as_u64()
                .or_else(|| n.as_str().and_then(|s| s.trim().parse().ok())),
            _ => None,
        };
        all.truncate(3);
        all.push(json!("COUNT"));
        all.push(json!(asked.map_or(cap, |n| n.clamp(1, cap))));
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
        let (out, note) = self
            .handle
            .block_on(crate::timing::scoped(self.run(arg, timeout)));
        rigel_script::call_info::set(note);
        out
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

/// Every `host:port` a resolved database connection reaches: what it names (see
/// [`crate::endpoints::addresses`]) and what the built-in driver will dial from it
/// (RIGEL-AUDIT-077). Check these before opening it.
pub fn connection_addresses(
    spec: &rigel_db::config::ConnectionSpec,
) -> Result<Vec<(String, u16)>, String> {
    let mut addrs = spec_addresses(spec);
    match rigel_db::registry::driver_targets(spec) {
        Some(Ok(dialed)) => {
            for a in dialed {
                if !addrs.contains(&a) {
                    addrs.push(a);
                }
            }
        }
        Some(Err(e)) => return Err(e.to_string()),
        None => {}
    }
    Ok(addrs)
}

/// The hosts a resolved connection reaches (see [`crate::endpoints::addresses`]).
fn spec_addresses(spec: &rigel_db::config::ConnectionSpec) -> Vec<(String, u16)> {
    let mut t = toml::Table::new();
    if let Some(u) = &spec.url {
        t.insert("url".into(), u.clone().into());
    }
    if let Some(h) = &spec.host {
        t.insert("host".into(), h.clone().into());
    }
    if let Some(p) = spec.port {
        t.insert("port".into(), i64::from(p).into());
    }
    if let Some(e) = spec.options.get("endpoint") {
        let mut o = toml::Table::new();
        o.insert("endpoint".into(), e.clone().into());
        t.insert("options".into(), o.into());
    }
    if let Some(ssh) = &spec.ssh {
        let mut s = toml::Table::new();
        s.insert("host".into(), ssh.host.clone().into());
        s.insert("port".into(), i64::from(ssh.port).into());
        t.insert("ssh".into(), s.into());
    }
    crate::endpoints::addresses(&spec.kind, &t)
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
        kind: &'static str,
        connects: Arc<AtomicUsize>,
        alive: Arc<AtomicBool>,
        log: Arc<std::sync::Mutex<Vec<String>>>,
        hang_close: Arc<AtomicBool>,
    }

    struct FakeConn {
        hang_close: Arc<AtomicBool>,
        alive: Arc<AtomicBool>,
        log: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl DbDriver for Fake {
        fn kind(&self) -> &'static str {
            self.kind
        }
        fn connect<'a>(
            &'a self,
            _: &'a ConnectionSpec,
        ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            let (alive, log) = (self.alive.clone(), self.log.clone());
            let hang_close = self.hang_close.clone();
            Box::pin(async move {
                Ok(Box::new(FakeConn {
                    alive,
                    log,
                    hang_close,
                }) as Box<dyn DbConnection>)
            })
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
            let hang = self.hang_close.load(Ordering::SeqCst);
            Box::pin(async move {
                if hang {
                    std::future::pending::<()>().await;
                }
                Ok(())
            })
        }
    }

    struct Rig {
        dir: tempfile::TempDir,
        pool: Arc<DbPool>,
        connects: Arc<AtomicUsize>,
        alive: Arc<AtomicBool>,
        hang_close: Arc<AtomicBool>,
        log: Arc<std::sync::Mutex<Vec<String>>>,
        registry: Registry,
    }

    impl Rig {
        fn new(file: &str) -> Self {
            Self::of("postgres", file)
        }

        /// A rig whose fake driver is of `kind`.
        fn of(kind: &'static str, file: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("connections/databases")).unwrap();
            std::fs::write(dir.path().join("connections/databases/d.toml"), file).unwrap();
            let connects = Arc::new(AtomicUsize::new(0));
            let alive = Arc::new(AtomicBool::new(true));
            let log = Arc::new(std::sync::Mutex::new(Vec::new()));
            let hang_close = Arc::new(AtomicBool::new(false));
            let mut registry = Registry::new();
            registry.register(Arc::new(Fake {
                kind,
                connects: connects.clone(),
                alive: alive.clone(),
                log: log.clone(),
                hang_close: hang_close.clone(),
            }));
            Rig {
                dir,
                pool: DbPool::new(),
                connects,
                alive,
                hang_close,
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

    /// RIGEL-AUDIT-081: the address rules see the address the driver really dials: a
    /// `[hosts]` alias, a DNS answer (`localhost`, from the hosts file) and a literal IP. The
    /// refusal comes before the driver connects. Without an address rule nothing is looked
    /// up, so a name that does not resolve still connects.
    #[tokio::test(flavor = "multi_thread")]
    async fn dialed_addresses_go_through_the_address_rules() {
        let mut hosts = std::collections::BTreeMap::new();
        hosts.insert("db.example".to_owned(), "10.0.0.5".parse().unwrap());
        let aliases = rigel_model::hosts::HostAliases::new(&hosts);
        for (host, target) in [
            ("db.example", "db.example:5432"),
            ("localhost", "localhost:5432"),
            ("10.0.0.6", "10.0.0.6:5432"),
        ] {
            let rig = Rig::new(&format!("kind = \"postgres\"\nhost = \"{host}\"\n"));
            let hub = rig.hub(None, Default::default());
            hub.set_host_aliases(aliases.clone());
            hub.set_guard(Arc::new(crate::messages::connection_tests::NoPrivate));
            let e = hub.open("d").await.err().unwrap();
            assert!(
                e.contains("connection `d`") && e.contains(target) && e.contains("non-public"),
                "{host}: {e}"
            );
            assert_eq!(rig.connects(), 0, "{host}: refused before connecting");
        }
        let rig = Rig::new("kind = \"postgres\"\nhost = \"nothing.invalid\"\n");
        let hub = rig.hub(None, Default::default());
        hub.set_guard(Arc::new(crate::messages::connection_tests::DenyHost(
            "elsewhere",
        )));
        hub.open("d").await.unwrap();
        assert_eq!(rig.connects(), 1);
    }

    /// RIGEL-AUDIT-099: a connection with `tls.verify = "none"` or `"ca"` asks the guard's
    /// `forbid_insecure_tls` before connecting; full verification does not.
    #[tokio::test(flavor = "multi_thread")]
    async fn connections_without_full_certificate_checks_ask_the_guard() {
        for (verify, refused) in [("none", true), ("ca", true), ("full", false)] {
            let rig = Rig::new(&format!(
                "kind = \"postgres\"\nhost = \"db.example\"\n[tls]\nverify = \"{verify}\"\n"
            ));
            let hub = rig.hub(None, Default::default());
            hub.set_guard(Arc::new(crate::messages::connection_tests::NoInsecureTls));
            match hub.open("d").await {
                Err(e) => {
                    assert!(refused && e.contains("verify_tls = false"), "{verify}: {e}");
                    assert_eq!(rig.connects(), 0, "{verify}: refused before connecting");
                }
                Ok(_) => assert!(!refused, "{verify}: connected"),
            }
        }
    }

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
        assert_eq!(log.first().map(String::as_str), Some("ROLLBACK"));
        assert!(log.iter().any(|q| q == "RESET ALL"));
        assert!(
            !log.iter()
                .any(|q| q.contains("DISCARD ALL") || q.contains("DEALLOCATE")),
            "{log:?}"
        );
        assert_eq!(rig.pool.idle_count(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_second_run_reuses_the_same_connection() {
        let rig = Rig::new(FILE);
        let a = rig.hub(None, Default::default());
        let first = a.open("d").await.unwrap();
        assert_eq!(rig.pool.idle_count(), 0, "leased, not idle");
        a.close_all().await;
        assert_eq!(rig.pool.idle_count(), 1);
        let b = rig.hub(None, Default::default());
        let second = b.open("d").await.unwrap();
        assert!(Arc::ptr_eq(&first, &second), "the same connection");
        assert_eq!(rig.connects(), 1);
        assert_eq!(rig.pool.idle_count(), 0, "leased again");
        b.close_all().await;
        assert_eq!(rig.pool.idle_count(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn close_idle_gives_up_on_a_hung_server() {
        let rig = Rig::new(FILE);
        let a = rig.hub(None, Default::default());
        a.open("d").await.unwrap();
        a.close_all().await;
        rig.hang_close.store(true, Ordering::SeqCst);
        let t = Instant::now();
        rig.pool.close_idle().await;
        assert!(t.elapsed() < CLOSE_TIMEOUT + Duration::from_secs(3));
        assert_eq!(rig.pool.idle_count(), 0);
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
    async fn variables_decide_which_connection_is_reused() {
        let rig = Rig::new("kind = \"postgres\"\nhost = \"{{h}}\"\n");
        let mut v1 = VariableScopes::default();
        v1.environment.insert("h".into(), "one".into());
        let a = rig.hub(Some("dev"), v1.clone());
        a.open("d").await.unwrap();
        a.close_all().await;
        // Same environment and values: reused.
        rig.hub(Some("dev"), v1.clone()).open("d").await.unwrap();
        assert_eq!(rig.connects(), 1);
        // Another environment whose variable has another value: a new connection.
        let mut v3 = VariableScopes::default();
        v3.environment.insert("h".into(), "other".into());
        rig.hub(Some("staging"), v3).open("d").await.unwrap();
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

    /// A rig whose connection file is `kind` with writes allowed (so `exec` runs).
    fn rig_of(kind: &'static str) -> Rig {
        Rig::of(
            kind,
            &format!("kind = \"{kind}\"\nhost = \"h\"\nallow_writes = true\n"),
        )
    }

    async fn exec(hub: &DbHub, sql: &str) {
        hub.run(
            json!({"conn": "d", "op": "exec", "sql": sql}),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn mysql_is_reused_after_a_rollback() {
        let rig = rig_of("mysql");
        let a = rig.hub(None, Default::default());
        exec(&a, "insert into t values ('a@b.com', @@version)").await;
        a.close_all().await;
        assert_eq!(rig.pool.idle_count(), 1);
        assert!(rig.log.lock().unwrap().iter().any(|q| q == "ROLLBACK"));
        rig.hub(None, Default::default()).open("d").await.unwrap();
        assert_eq!(rig.connects(), 1);
        assert_eq!((rig.pool.opened(), rig.pool.reused()), (1, 1));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_mysql_connection_with_user_variables_or_locks_is_dropped() {
        for sql in [
            "select @a := 1",
            "select 1 into @x",
            "select get_lock('k', 1)",
            "set foreign_key_checks = 0",
            "start transaction",
        ] {
            let rig = rig_of("mysql");
            let a = rig.hub(None, Default::default());
            exec(&a, sql).await;
            a.close_all().await;
            assert_eq!(rig.pool.idle_count(), 0, "{sql}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn document_and_key_value_stores_are_reused_unless_a_raw_statement_ran() {
        for kind in ["mongodb", "dynamodb", "redis"] {
            let rig = rig_of(kind);
            let a = rig.hub(None, Default::default());
            a.open("d").await.unwrap();
            a.close_all().await;
            assert_eq!(rig.pool.idle_count(), 1, "{kind}");
            let b = rig.hub(None, Default::default());
            b.open("d").await.unwrap();
            assert_eq!(rig.connects(), 1, "{kind}");
            exec(&b, "anything").await;
            b.close_all().await;
            assert_eq!(
                rig.pool.idle_count(),
                0,
                "{kind}: a raw statement may change state"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sqlite_and_sql_server_are_closed_after_a_run() {
        for kind in ["sqlite", "mssql"] {
            let rig = rig_of(kind);
            let a = rig.hub(None, Default::default());
            a.open("d").await.unwrap();
            a.close_all().await;
            assert_eq!(rig.pool.idle_count(), 0, "{kind}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_switch_closes_other_projects_and_environments_only() {
        let rig = Rig::new(FILE);
        for env in ["dev", "staging"] {
            let h = rig.hub(Some(env), Default::default());
            h.open("d").await.unwrap();
            h.close_all().await;
        }
        assert_eq!(rig.pool.idle_count(), 2);
        let scope = crate::pool_scope(&rig.dir.path().join("connections"), Some("dev"));
        rig.pool.evict_other_than(&scope).await;
        assert_eq!(rig.pool.idle_count(), 1);
        rig.hub(Some("dev"), Default::default())
            .open("d")
            .await
            .unwrap();
        assert_eq!(rig.connects(), 2, "dev survived the switch");
        rig.hub(Some("staging"), Default::default())
            .open("d")
            .await
            .unwrap();
        assert_eq!(rig.connects(), 3, "staging was closed");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn idle_connections_expire_and_the_pool_is_capped() {
        let rig = Rig::new("kind = \"postgres\"\nhost = \"{{h}}\"\n");
        for i in 0..(POOL_TOTAL + 6) {
            let mut v = VariableScopes::default();
            v.environment.insert("h".into(), format!("host{i}"));
            let h = rig.hub(None, v);
            h.open("d").await.unwrap();
            h.close_all().await;
        }
        assert!(rig.pool.idle_count() <= POOL_TOTAL);
        rig.pool.age_all(POOL_IDLE + Duration::from_secs(1));
        let mut v = VariableScopes::default();
        v.environment.insert("h".into(), "host0".into());
        let before = rig.connects();
        rig.hub(None, v).open("d").await.unwrap();
        assert_eq!(
            rig.connects(),
            before + 1,
            "an expired connection is not used"
        );
        assert_eq!(rig.pool.idle_count(), 0, "and the expired ones were closed");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_sweep_closes_expired_connections_only() {
        let rig = Rig::new(FILE);
        let h = rig.hub(None, Default::default());
        h.open("d").await.unwrap();
        h.close_all().await;
        rig.pool.sweep().await;
        assert_eq!(rig.pool.idle_count(), 1);
        rig.pool.age_all(POOL_IDLE + Duration::from_secs(1));
        rig.pool.sweep().await;
        assert_eq!(rig.pool.idle_count(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn production_rules_and_credentials_are_part_of_the_key() {
        let rig = Rig::new("kind = \"postgres\"\nhost = \"h\"\npassword_var = \"pw\"\n");
        let hub_with = |pw: &str, prod: bool| {
            let mut v = VariableScopes::default();
            v.environment.insert("pw".into(), pw.into());
            let hub = DbHub::build(
                rig.dir.path().to_path_buf(),
                v,
                None,
                prod,
                false,
                Arc::new(rigel_secrets::MemoryStore::new()),
                rig.registry.clone(),
                Duration::ZERO,
            );
            hub.use_pool(rig.pool.clone());
            hub
        };
        let a = hub_with("one", false);
        a.open("d").await.unwrap();
        a.close_all().await;
        // A production run never takes the non-production run's (writable) connection.
        let p = hub_with("one", true);
        p.open("d").await.unwrap();
        assert_eq!(rig.connects(), 2);
        p.close_all().await;
        // Another password is another connection.
        hub_with("two", false).open("d").await.unwrap();
        assert_eq!(rig.connects(), 3);
        // The same settings are reused.
        hub_with("one", false).open("d").await.unwrap();
        assert_eq!(rig.connects(), 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_reports_whether_it_connected_or_reused() {
        let rig = Rig::new(FILE);
        let call = |hub: Arc<DbHub>| async move {
            let (r, note) = crate::timing::scoped(
                hub.run(json!({"conn": "d", "op": "ping"}), Duration::from_secs(5)),
            )
            .await;
            r.unwrap();
            let n = note.unwrap();
            hub.close_all().await;
            n
        };
        let first = call(rig.hub(None, Default::default())).await;
        assert!(!first.reused);
        let second = call(rig.hub(None, Default::default())).await;
        assert!(second.reused);
        assert_eq!(second.took, Duration::ZERO);
    }

    #[test]
    fn mysql_session_detection_ignores_literals_and_system_variables() {
        assert!(!changes_session(
            "select 'a@b.com', \"x@y\", @@version",
            "mysql"
        ));
        assert!(changes_session("select @n := 1", "mariadb"));
        assert!(changes_session("select 1 into @n", "mysql"));
        assert!(!changes_session("select 'it''s @x'", "mysql"));
        for ok in [
            "select 1",
            "insert into t values (1, 'x') on duplicate key update a = 2",
            "  /* hi */ select 1 -- tail",
            "select 1 # note\n; select 2",
            "(select 1) union (select 2)",
            "with c as (select 1) select * from c",
            "update t set a = 1 where b = 'x;y'",
        ] {
            assert!(!changes_session(ok, "mysql"), "{ok}");
        }
        for bad in [
            "/*!40014 SET FOREIGN_KEY_CHECKS=0 */;",
            "/*!40000 SET autocommit=0 */",
            "/*M!100000 set @a=1 */ select 1",
            "select /*! @x:=1 */ 1",
            "FLUSH TABLES WITH READ LOCK",
            "HANDLER t OPEN",
            "select 1 # don't\n; select @x:=1",
            "select 1 -- a\n; handler t open",
            "select 'unterminated",
            "select 1 /* open",
            "select get_lock('a', 1)",
            "kill 4",
            "create temporary table t (a int)",
            "select 1; set sql_mode = ''",
        ] {
            assert!(changes_session(bad, "mysql"), "{bad}");
        }
        // Postgres operators that contain an `@` are not session changes.
        assert!(!changes_session("select a @> b from t", "postgres"));
    }

    #[test]
    fn session_statements_are_recognized() {
        for sql in [
            "BEGIN",
            "  set search_path = x",
            "select 1; savepoint a",
            "SELECT set_config('a','b',false)",
            "create temp table t(a int)",
            "CREATE TEMP\nTABLE t(a int)",
            "-- note\nBEGIN",
            "/* hi */ set x = 1",
        ] {
            assert!(changes_session(sql, "postgres"), "{sql}");
        }
        for sql in [
            "select * from users",
            "insert into t values (1)",
            "update t set a = 1",
            "select 1 -- set x\n",
            "select * from template_items",
        ] {
            assert!(!changes_session(sql, "postgres"), "{sql}");
        }
    }
}

#[cfg(test)]
mod vars_tests {
    use super::*;

    fn spec(host: &str, password: Option<&str>) -> rigel_db::ConnectionSpec {
        let mut s = rigel_db::ConnectionSpec::new("postgres");
        s.host = Some(host.to_owned());
        s.password = password.map(str::to_owned);
        s
    }

    #[test]
    fn fingerprint_follows_the_resolved_values() {
        let base = fingerprint_of(&spec("a", None), "");
        assert_eq!(fingerprint_of(&spec("a", None), ""), base);
        assert_ne!(fingerprint_of(&spec("b", None), ""), base, "host changed");
        assert_ne!(
            fingerprint_of(&spec("a", Some("s3")), ""),
            base,
            "secret set"
        );
        assert_ne!(
            fingerprint_of(&spec("a", Some("s4")), ""),
            fingerprint_of(&spec("a", Some("s3")), ""),
            "secret changed (Debug redacts it, the hash must not)"
        );
        assert_ne!(fingerprint_of(&spec("a", None), "x"), base, "extra");
        let mut slow = spec("a", None);
        slow.timeout_ms += 1;
        assert_ne!(fingerprint_of(&slow, ""), base, "limits");
    }

    #[test]
    fn comments_inside_literals_are_text() {
        assert_eq!(strip_comments("select 1 -- x\nfrom t"), "select 1 \nfrom t");
        assert_eq!(strip_comments("a /* b */ c"), "a   c");
        assert_eq!(strip_comments("select '-- not'"), "select '-- not'");
        assert_eq!(
            strip_comments("select 'it''s /* x */'"),
            "select 'it''s /* x */'"
        );
        assert_eq!(strip_comments("select \"a--b\" -- c"), "select \"a--b\" ");
        assert_eq!(
            strip_comments("do $$ begin /* keep */ end $$ -- gone"),
            "do $$ begin /* keep */ end $$ "
        );
        assert_eq!(
            strip_comments("select $fn$ -- keep $$ $fn$ /* gone */"),
            "select $fn$ -- keep $$ $fn$  "
        );
        // `$1` is a parameter, not a quote.
        assert_eq!(strip_comments("select $1 -- c"), "select $1 ");
        // An unterminated literal keeps the rest as text.
        assert_eq!(strip_comments("select 'a -- b"), "select 'a -- b");
    }

    #[test]
    fn a_comment_marker_in_a_string_does_not_hide_a_session_statement() {
        assert!(changes_session("select '--'; set x = 1", "postgres"));
        assert!(changes_session(
            "select '/*'; begin; select '*/'",
            "postgres"
        ));
        // A backslash escapes the quote in an E'' string, so the comment marker is inside it.
        assert!(changes_session(
            "select E'\\' -- ', 1; set role x",
            "postgres"
        ));
        assert_eq!(
            strip_comments("select E'\\' -- ' -- c"),
            "select E'\\' -- ' "
        );
        // Without the E prefix a backslash is an ordinary character.
        assert_eq!(strip_comments("select '\\' -- c"), "select '\\' ");
    }
}

/// Opt-in tests against a real Postgres: set `RIGEL_TEST_PG_URL` (as for `rigel-db`'s live
/// suite, see `scripts/test-services.sh`) and run with `--ignored`. They only read, and
/// create nothing that outlives them.
#[cfg(test)]
mod live_tests {
    use super::*;
    use rigel_db::DbValue;

    fn hub(dir: &std::path::Path, url: &str, pool: &Arc<DbPool>) -> Arc<DbHub> {
        let mut vars = VariableScopes::default();
        vars.environment.insert("PG_URL".into(), url.to_owned());
        let hub = DbHub::with_store(
            dir.to_path_buf(),
            vars,
            None,
            false,
            false,
            Arc::new(rigel_secrets::MemoryStore::new()),
        );
        hub.use_pool(pool.clone());
        hub
    }

    async fn pid(hub: &DbHub, conn: &str) -> i64 {
        let r = hub
            .run(
                json!({"conn": conn, "op": "one", "sql": "SELECT pg_backend_pid()::int8 AS pid"}),
                Duration::from_secs(10),
            )
            .await
            .unwrap();
        r["pid"].as_i64().unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs RIGEL_TEST_PG_URL"]
    async fn postgres_pool_reuses_and_resets_cleanly() {
        let url = std::env::var("RIGEL_TEST_PG_URL").expect("set RIGEL_TEST_PG_URL");
        let dir = tempfile::tempdir().unwrap();
        let dbs = dir.path().join("connections/databases");
        std::fs::create_dir_all(&dbs).unwrap();
        std::fs::write(
            dbs.join("rw.toml"),
            "kind = \"postgres\"\nurl_var = \"PG_URL\"\nallow_writes = true\n",
        )
        .unwrap();
        std::fs::write(
            dbs.join("ro.toml"),
            "kind = \"postgres\"\nurl_var = \"PG_URL\"\n",
        )
        .unwrap();
        let pool = DbPool::new();

        // Run 1 caches a parameterized statement on the connection.
        let one = hub(dir.path(), &url, &pool);
        let q = json!({"conn": "rw", "op": "query", "sql": "SELECT $1::int8 AS a", "params": [7]});
        one.run(q, Duration::from_secs(10)).await.unwrap();
        let first = pid(&one, "rw").await;
        one.close_all().await;
        assert_eq!(pool.idle_count(), 1);

        // Run 2 gets the same connection; BEGIN, then the statement cached by run 1.
        let two = hub(dir.path(), &url, &pool);
        let open = two.open("rw").await.unwrap();
        assert_eq!(pid(&two, "rw").await, first, "the connection was reused");
        let raw = open.db.raw();
        raw.execute("BEGIN", &[]).await.unwrap();
        raw.execute("SELECT $1::int8 AS a", &[DbValue::Int(7)])
            .await
            .expect("a statement cached by the earlier run still works in a transaction");
        raw.execute("ROLLBACK", &[]).await.unwrap();
        two.close_all().await;

        // A read-only connection stays read-only after a reset.
        let three = hub(dir.path(), &url, &pool);
        pid(&three, "ro").await;
        three.close_all().await;
        let four = hub(dir.path(), &url, &pool);
        let ro = four.open("ro").await.unwrap();
        let made = ro
            .db
            .raw()
            .execute("CREATE TABLE rigel_pool_probe_ro (a int)", &[])
            .await;
        if made.is_ok() {
            let _ = ro
                .db
                .raw()
                .execute("DROP TABLE IF EXISTS rigel_pool_probe_ro", &[])
                .await;
        }
        assert!(made.is_err(), "read-only must hold after the reset");
        four.close_all().await;
        pool.close_idle().await;
    }
}

#[cfg(test)]
mod alias_tests {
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
        let big =
            redis_query("xrange", Some(&json!(["s", "-", "+", "count", 999999])), 10).unwrap();
        assert_eq!(big.args, json!(["-", "+", "COUNT", 11]));
        // A stream id or key named COUNT is not the option.
        let k = redis_query("xrange", Some(&json!(["COUNT", "-", "+"])), 10).unwrap();
        assert_eq!(
            (k.target.as_deref(), k.args),
            (Some("COUNT"), json!(["-", "+", "COUNT", 11]))
        );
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
