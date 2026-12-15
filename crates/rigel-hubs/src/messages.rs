//! `pm.messages`: wait for a message on Kafka, SQS, Redis, MQTT, AMQP or NATS.
//!
//! A source is `kind:target` (`kafka:orders`, `sqs:https://...`, `redis:stream:events`,
//! `redis:channel:news`, `mqtt:orders/+`, `amqp:queue`, `nats:orders.>`). Connection
//! settings come from the named connection `messaging/<name>.toml` in the collection (the
//! item's `connection`, or `profile`; it defaults to the source kind, so the older
//! `messaging/amqp.toml` layout keeps working). See [`rigel_model::connection`] for the
//! format: `kind`, `environments` (the run's environment must be one of them), string values
//! with `{{variables}}`, and secrets named by `*_var` keys (variables, OS keychain,
//! `RIGEL_SECRET_<NAME>`), never written in the file. The older `*_env` keys still read the
//! named process variable. `mem:<name>` is an in-process source registered by the embedder
//! (tests).
//!
//! Each source is opened once per run and keeps buffering until the run ends, so call
//! `pm.messages.listen(source)` before the request that triggers the message.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rigel_engine::single::SendGuard;
use rigel_messaging::Received;
use rigel_queues::wait::BoxFuture;
use rigel_queues::{BatchSource, Message, MessageFilter, MessageSource, wait_for_message};
use rigel_script::MessageService;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, mpsc};

mod mail;

/// Directory of messaging profiles inside a collection.
pub const MESSAGING_DIR: &str = "messaging";

/// Profile keys that must never hold a literal secret.
const SECRET_KEYS: &[&str] = &[
    "password",
    "pass",
    "token",
    "secret",
    "secret_key",
    "access_key",
    "session_token",
    "creds",
    "nkey",
];

type SourceMap = HashMap<String, Box<dyn MessageSource>>;

/// The run's environment, variables and secrets, for connection files.
#[derive(Clone, Default)]
pub struct HubContext {
    /// Variables for `{{placeholders}}` and `*_var` secrets.
    pub vars: rigel_script::VariableScopes,
    /// Active environment name.
    pub env_name: Option<String>,
    /// Keychain scope (`rigel_secrets::scope_for_collection`).
    pub scope: String,
    /// OS keychain (or a test store).
    pub store: Option<Arc<dyn rigel_secrets::SecretStore>>,
    /// The run is production (`--production`, or the shared rule on the environment).
    pub production: bool,
    /// `--allow-prod-publish`: publishing in a production run is permitted.
    pub allow_prod_publish: bool,
    /// The environment's `[hosts]` aliases, applied to the addresses of connections.
    pub aliases: rigel_model::hosts::HostAliases,
}

impl std::fmt::Debug for HubContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubContext")
            .field("env_name", &self.env_name)
            .field("production", &self.production)
            .field("allow_prod_publish", &self.allow_prod_publish)
            .finish_non_exhaustive()
    }
}

impl HubContext {
    /// Look a named secret up (variables, keychain, `RIGEL_SECRET_<NAME>`).
    fn lookup(&self, name: &str) -> Option<String> {
        let vars = |n: &str| {
            self.vars
                .resolve(n)
                .map(|v| rigel_engine::vars::interpolate(v, &self.vars))
        };
        rigel_secrets::lookup_named(
            &vars,
            self.store.as_deref(),
            &self.scope,
            self.env_name.as_deref(),
            name,
        )
    }
}

/// A loaded connection: its listing (name, environments) and its settings.
pub(crate) struct Conn {
    pub info: rigel_model::connection::ConnectionInfo,
    pub table: toml::Table,
}

/// Opens and caches message sources for a run.
pub struct MessageHub {
    root: PathBuf,
    handle: Handle,
    open: Mutex<SourceMap>,
    memory: std::sync::Mutex<SourceMap>,
    sinks: std::sync::Mutex<HashMap<String, mpsc::Sender<Message>>>,
    guard: std::sync::OnceLock<Arc<dyn SendGuard>>,
    ctx: std::sync::OnceLock<HubContext>,
    warned: std::sync::Mutex<HashSet<String>>,
    /// Where publish clients wait between publishes.
    pool: std::sync::OnceLock<Arc<crate::clients::MessagePool>>,
    /// The pool belongs to the session, not to this hub: `close_all` leaves it open.
    pool_shared: AtomicBool,
}

impl std::fmt::Debug for MessageHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageHub")
            .field("root", &self.root)
            .finish()
    }
}

impl MessageHub {
    /// A hub reading profiles from the project's `connections/messaging/` of the collection
    /// at `root` (ADR 0030). Create inside a tokio runtime.
    pub fn new(root: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            root: crate::project_of(&root).0,
            handle: Handle::current(),
            open: Mutex::default(),
            memory: std::sync::Mutex::default(),
            sinks: std::sync::Mutex::default(),
            guard: std::sync::OnceLock::new(),
            ctx: std::sync::OnceLock::new(),
            warned: std::sync::Mutex::default(),
            pool: std::sync::OnceLock::new(),
            pool_shared: AtomicBool::new(false),
        })
    }

    /// Keep publish clients in `pool`, shared with the other runs of the session, instead of
    /// in a pool of this hub's own that closes with it. Set once, before the hub is used.
    pub fn use_pool(&self, pool: Arc<crate::clients::MessagePool>) {
        if self.pool.set(pool).is_ok() {
            self.pool_shared.store(true, Ordering::SeqCst);
        }
    }

    fn pool(&self) -> &Arc<crate::clients::MessagePool> {
        self.pool.get_or_init(crate::clients::MessagePool::new)
    }

    /// What names the project and environment this hub's clients belong to.
    fn pool_scope(&self) -> String {
        crate::pool_scope(&self.root, self.context().env_name.as_deref())
    }

    /// Set the run's environment, variables and secret store (once).
    pub fn set_context(&self, ctx: HubContext) {
        let _ = self.ctx.set(ctx);
    }

    fn context(&self) -> HubContext {
        self.ctx.get().cloned().unwrap_or_default()
    }

    /// Print each warning once per run.
    fn warn(&self, warnings: Vec<String>) {
        let mut seen = self.warned.lock().unwrap_or_else(|e| e.into_inner());
        for w in warnings {
            if seen.insert(w.clone()) {
                eprintln!("{w}");
            }
        }
    }

    /// The settings for a source of `kind` through connection `name` (empty: the kind),
    /// checked against the environment, with variables and named secrets filled in.
    async fn settings(&self, kind: &str, name: &str, arg: &Value) -> Result<(Conn, toml::Table)> {
        let ctx = self.context();
        let name = if name.is_empty() { kind } else { name };
        let (conn, warnings) =
            connection_for(&self.root, kind, name, arg, ctx.env_name.as_deref())?;
        self.warn(warnings);
        let mut t = conn.table.clone();
        interpolate_table(&mut t, &|s| rigel_engine::vars::interpolate(s, &ctx.vars));
        resolve_named_secrets(&mut t, &conn.info.name, ctx.env_name.as_deref(), &|n| {
            ctx.lookup(n)
        })?;
        // Hosts as configured (before `[hosts]` aliases) go through the policy first: what
        // the file names, and what the client will dial from it (a `url__inline`, a
        // `url_env`, a `host` next to a `url`, a Kafka `profile`), RIGEL-AUDIT-085/086.
        let mut addrs = crate::endpoints::addresses(kind, &t);
        let interp = |s: &str| rigel_engine::vars::interpolate(s, &ctx.vars);
        for a in dialed_addresses(kind, &t, &self.root, &interp, ctx.env_name.as_deref()) {
            if !addrs.contains(&a) {
                addrs.push(a);
            }
        }
        crate::endpoints::check_connect(
            self.guard.get().map(|g| g.as_ref()),
            &conn.info.name,
            &addrs,
        )
        .map_err(|e| anyhow!("{e}"))?;
        // Certificate checks off: `forbid_insecure_tls` (RIGEL-AUDIT-099). A setting that
        // cannot be read fails here, before anything connects.
        let skips_tls = match kind {
            "kafka" => {
                kafka_profile_with(&t, &self.root, &interp, ctx.env_name.as_deref())?.weakens_tls()
            }
            "redis" => redis_config(&t)?.skips_tls_verification(),
            // `insecure` matters only with TLS (`security` tls or starttls); a value that
            // can't be read counts as TLS, so the check fails closed.
            "smtp" => {
                t.get("insecure").and_then(toml::Value::as_bool) == Some(true)
                    && t.get("security")
                        .and_then(toml::Value::as_str)
                        .map_or(Some(rigel_messaging::smtp::Security::None), |s| {
                            rigel_messaging::smtp::Security::parse(s)
                        })
                        != Some(rigel_messaging::smtp::Security::None)
            }
            _ => false,
        };
        if skips_tls {
            crate::endpoints::check_insecure_tls(
                self.guard.get().map(|g| g.as_ref()),
                &conn.info.name,
                &addrs,
            )
            .map_err(|e| anyhow!("{e}"))?;
        }
        apply_aliases(kind, &mut t, &ctx.aliases);
        // The address rules judge what the client will dial: after aliases, resolved
        // (RIGEL-AUDIT-081). The mail sender applies its alias itself.
        let dialed = || {
            let mut out = crate::endpoints::addresses(kind, &t);
            for a in dialed_addresses(kind, &t, &self.root, &interp, ctx.env_name.as_deref()) {
                if !out.contains(&a) {
                    out.push(a);
                }
            }
            if kind == "smtp" {
                for (h, _) in &mut out {
                    if let Some(ip) = ctx.aliases.lookup(h) {
                        *h = ip.to_string();
                    }
                }
            }
            Ok(out)
        };
        crate::endpoints::check_dialed(
            self.guard.get().map(|g| g.as_ref()),
            &conn.info.name,
            &addrs,
            dialed,
            &ctx.aliases,
        )
        .await
        .map_err(|e| anyhow!("{e}"))?;
        Ok((conn, t))
    }

    /// Refuse a publish in a production run without `--allow-prod-publish`.
    fn check_production(&self, conn: &Conn) -> Result<()> {
        let ctx = self.context();
        // No environment picked: a connection that exists only in production ones counts.
        let tagged_prod = ctx.env_name.is_none() && conn.info.production_only();
        if (ctx.production || tagged_prod) && !ctx.allow_prod_publish {
            bail!(
                "publishing through `{}` in a production environment{} is refused: pass \
                 --allow-prod-publish to permit it",
                conn.info.name,
                ctx.env_name
                    .as_deref()
                    .map(|e| format!(" (`{e}`)"))
                    .unwrap_or_default()
            );
        }
        Ok(())
    }

    /// Check every publish's broker hosts against the run's policy.
    pub fn set_guard(&self, guard: Arc<dyn SendGuard>) {
        let _ = self.guard.set(guard);
    }

    /// Register an in-process publish target reachable as `mem:<name>` (embedders and tests).
    pub fn register_memory_sink(&self, name: &str, sink: mpsc::Sender<Message>) {
        self.sinks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_owned(), sink);
    }

    async fn publish(&self, arg: &Value, source: &str, profile: &str) -> Result<Value> {
        let (kind, target) = source
            .split_once(':')
            .filter(|(k, t)| !k.is_empty() && !t.is_empty())
            .with_context(|| {
                format!(
                    "source `{source}` must look like `kind:target` ({})",
                    crate::publish::KINDS
                )
            })?;
        let p = crate::publish::Publish::from_arg(arg);
        if kind == "mem" {
            let sink = self
                .sinks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(target)
                .cloned()
                .ok_or_else(|| anyhow!("no in-process sink `{target}`"))?;
            return crate::publish::to_sink(&sink, target, &p);
        }
        let (conn, table) = self.settings(kind, profile, arg).await?;
        self.check_production(&conn)?;
        let ctx = self.context();
        let interp = |s: &str| rigel_engine::vars::interpolate(s, &ctx.vars);
        let scope = self.pool_scope();
        crate::publish::publish(
            kind,
            target,
            &table,
            &self.root,
            &p,
            self.guard.get().map(|g| g.as_ref()),
            &interp,
            ctx.env_name.as_deref(),
            &crate::publish::Lease::new(self.pool(), &scope),
        )
        .await
        .map_err(|e| anyhow!("{source}: {e:#}"))
    }

    /// Register an in-process source reachable as `mem:<name>` (embedders and tests).
    pub fn register_memory(&self, name: &str, source: Box<dyn MessageSource>) {
        self.memory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_owned(), source);
    }

    /// Drop every open source (closes connections).
    pub async fn close_all(&self) {
        self.open.lock().await.clear();
        // A pool of the hub's own ends with it; a session's pool keeps its clients.
        if !self.pool_shared.load(Ordering::SeqCst)
            && let Some(p) = self.pool.get()
        {
            p.close_idle().await;
        }
    }

    async fn take(
        &self,
        key: &str,
        source: &str,
        profile: &str,
        from: &str,
        arg: &Value,
    ) -> Result<Box<dyn MessageSource>> {
        if let Some(s) = self.open.lock().await.remove(key) {
            return Ok(s);
        }
        let (kind, target) = source
            .split_once(':')
            .filter(|(k, t)| !k.is_empty() && !t.is_empty())
            .with_context(|| {
                format!("source `{source}` must look like `kind:target` (kafka, sqs, redis, mqtt, amqp, nats)")
            })?;
        if kind == "mem" {
            return self
                .memory
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(target)
                .ok_or_else(|| anyhow!("no in-process source `{target}`"));
        }
        let (conn, table) = self.settings(kind, profile, arg).await?;
        if kind == "redis" && s(&table, "group").is_some() {
            // Reading through a group moves its position and holds entries pending: a
            // production stream's group is not touched without the same explicit allowance
            // publishing needs.
            let ctx = self.context();
            let tagged_prod = ctx.env_name.is_none() && conn.info.production_only();
            if (ctx.production || tagged_prod) && !ctx.allow_prod_publish {
                bail!(
                    "reading `{}` through a consumer group in a production environment is \
                     refused: pass --allow-prod-publish to permit it (and use a group of your own, \
                     never the app's)",
                    conn.info.name
                );
            }
        }
        let ctx = self.context();
        let interp = |s: &str| rigel_engine::vars::interpolate(s, &ctx.vars);
        open_source(
            kind,
            target,
            &table,
            &self.root,
            from,
            &interp,
            ctx.env_name.as_deref(),
        )
        .await
    }

    /// Run one `pm.messages` call (`listen`, `waitFor`, `publish`, ...) within `remaining`.
    pub async fn run(&self, arg: Value, remaining: Duration) -> Result<Value> {
        if arg.get("op").and_then(Value::as_str) == Some("mail") {
            return self.send_mail(&arg, remaining).await;
        }
        let text = |k: &str| arg.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let source = text("source");
        if source.is_empty() {
            bail!("pm.messages: `source` is required");
        }
        // `connection` (the newer name) or `profile`.
        let profile = match text("connection") {
            c if c.is_empty() => text("profile"),
            c => c,
        };
        let from = text("from");
        let key = format!(
            "{source}\u{0}{profile}\u{0}{}",
            arg.get("inline").map(Value::to_string).unwrap_or_default()
        );
        let op = text("op");
        if op == "publish" {
            return self.publish(&arg, &source, &profile).await;
        }
        let listened_before = self.open.lock().await.contains_key(&key);
        let mut src = self.take(&key, &source, &profile, &from, &arg).await?;
        let out = match op.as_str() {
            "listen" => Ok(Value::Null),
            "wait" => {
                let filter = filter_from(arg.get("match"))?;
                let wait = arg
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .map_or(remaining, Duration::from_millis)
                    .min(remaining);
                match wait_for_message(src.as_mut(), &filter, wait).await {
                    Ok(m) => Ok(message_json(&m)),
                    Err(e) => Err(anyhow!("{source}: {e}")),
                }
            }
            "expect_none" => {
                let filter = filter_from(arg.get("match"))?;
                let window = arg
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .map_or(remaining, Duration::from_millis)
                    .min(remaining);
                expect_none(src.as_mut(), &source, &filter, window)
                    .await
                    .map(|mut v| {
                        // A source opened by this very call only sees what arrives after it.
                        v["listenedBefore"] = json!(listened_before);
                        v
                    })
            }
            other => Err(anyhow!("pm.messages: unknown operation `{other}`")),
        };
        // Keep the source (and anything it buffered) for the next call.
        self.open.lock().await.insert(key, src);
        out
    }
}

impl MessageService for MessageHub {
    fn call(&self, arg: Value, timeout: Duration) -> Result<Value, String> {
        let (out, note) = self
            .handle
            .block_on(crate::timing::scoped(self.run(arg, timeout)));
        rigel_script::call_info::set(note);
        out.map_err(|e| format!("{e:#}"))
    }
}

/// Passes (`{"absent": true}`) when no message matching `filter` arrives within `window`;
/// a match is an error naming it. A source that ends early counts as "nothing arrived".
pub(crate) async fn expect_none(
    src: &mut dyn MessageSource,
    source: &str,
    filter: &MessageFilter,
    window: Duration,
) -> Result<Value> {
    let started = std::time::Instant::now();
    match wait_for_message(src, filter, window).await {
        Ok(m) => Err(anyhow!(
            "{source}: expected no matching message, but one arrived{}",
            m.key
                .as_deref()
                .map(|k| format!(" (key {k})"))
                .unwrap_or_default()
        )),
        Err(rigel_queues::WaitError::Source(e)) => Err(anyhow!("{source}: {e:#}")),
        Err(rigel_queues::WaitError::Ended { .. }) => {
            // An ended source says nothing about the rest of the window.
            let left = window.saturating_sub(started.elapsed());
            tokio::time::sleep(left).await;
            Ok(json!({ "absent": true, "windowMs": window.as_millis() as u64, "ended": true }))
        }
        Err(_) => Ok(json!({ "absent": true, "windowMs": window.as_millis() as u64 })),
    }
}

fn filter_from(m: Option<&Value>) -> Result<MessageFilter> {
    let mut f = MessageFilter::any();
    let Some(m) = m.filter(|m| !m.is_null()) else {
        return Ok(f);
    };
    f.key = m.get("key").and_then(Value::as_str).map(str::to_owned);
    f.body_contains = m
        .get("bodyContains")
        .or_else(|| m.get("body_contains"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(j) = m.get("json") {
        let path = j
            .get("path")
            .and_then(Value::as_str)
            .context("match.json needs a `path`")?;
        f.json_path = Some((
            path.to_owned(),
            j.get("value").cloned().unwrap_or(Value::Null),
        ));
    }
    f.header = match m.get("header") {
        None | Some(Value::Null) => None,
        Some(Value::String(n)) => Some((n.clone(), None)),
        Some(h) => {
            let name = h
                .get("name")
                .and_then(Value::as_str)
                .context("match.header needs a `name`")?;
            if let Some(part) = h.get("contains").and_then(Value::as_str) {
                f.header_contains = Some((name.to_owned(), part.to_owned()));
            }
            let value = h.get("value").and_then(Value::as_str).map(str::to_owned);
            // `{name, contains}` alone must not also demand the header exists with any
            // value twice; the contains check already requires it.
            (value.is_some() || f.header_contains.is_none()).then(|| (name.to_owned(), value))
        }
    };
    let text = |names: [&str; 2]| names.iter().find_map(|n| m.get(*n).and_then(Value::as_str));
    if let Some(p) = text(["keyRegex", "key_regex"]) {
        f.key_regex = Some(rigel_queues::wait::compile_match_regex(
            "match.keyRegex",
            p,
        )?);
    }
    if let Some(p) = text(["bodyRegex", "body_regex"]) {
        f.body_regex = Some(rigel_queues::wait::compile_match_regex(
            "match.bodyRegex",
            p,
        )?);
    }
    Ok(f)
}

fn message_json(m: &Message) -> Value {
    let body = m.text().into_owned();
    let mut headers = serde_json::Map::new();
    for (k, v) in &m.headers {
        headers.insert(k.clone(), Value::String(v.clone()));
    }
    json!({
        "source": m.source,
        "id": m.id,
        "key": m.key,
        "body": body,
        "json": serde_json::from_str::<Value>(&body).ok(),
        "headers": headers,
    })
}

// ---------------------------------------------------------------- profiles

/// Read `messaging/<name>.toml` as a connection for a source of `kind`: a file without
/// `kind` takes the source's (the older layout), one with another kind is refused. Literal
/// secrets are refused; the warnings (a password in a URL, `*_env` keys) come back.
pub(crate) fn load_connection(root: &Path, kind: &str, name: &str) -> Result<(Conn, Vec<String>)> {
    use rigel_model::connection::{ConnectionInfo, Family, is_reference, valid_name};
    if !valid_name(name) {
        bail!("invalid messaging connection name `{name}`");
    }
    let path = root.join(MESSAGING_DIR).join(format!("{name}.toml"));
    let text = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "no messaging profile `{name}` (expected {}; secrets go in `*_var` entries naming a secret)",
            path.display()
        )
    })?;
    let table: toml::Table = text
        .parse()
        .with_context(|| format!("{}: invalid TOML", path.display()))?;
    for k in SECRET_KEYS {
        if table
            .get(*k)
            .is_some_and(|v| v.as_str().is_none_or(|s| !is_reference(s)))
        {
            bail!(
                "{}: `{k}` is not allowed: secrets are never stored in the collection. Use `{k}_var` naming a secret (a secret variable, the secrets store or RIGEL_SECRET_<NAME>)",
                path.display()
            );
        }
    }
    let file_kind = match table.get("kind") {
        None => kind.to_owned(),
        Some(v) => v
            .as_str()
            .map(|k| k.trim().to_ascii_lowercase())
            .with_context(|| format!("{}: `kind` must be a string", path.display()))?,
    };
    if file_kind != kind {
        bail!(
            "connection `{name}` ({}) is a `{file_kind}` connection; the source is `{kind}:`",
            path.display()
        );
    }
    let mut info = ConnectionInfo::from_table(name, Family::Messaging, path.clone(), &table)
        .map_err(|e| anyhow!("{}: {e}", path.display()))?;
    info.kind = file_kind;
    let mut warnings = rigel_model::connection::load_warnings(&info, &table);
    for k in table.keys().filter(|k| k.ends_with("_env")) {
        warnings.push(format!(
            "warning: {}: `{k}` reads a process variable by name; prefer `{}_var` (a secret \
             variable, the secrets store or RIGEL_SECRET_<NAME>)",
            info.path.display(),
            k.trim_end_matches("_env")
        ));
    }
    Ok((Conn { info, table }, warnings))
}

pub(crate) use rigel_model::connection::interpolate_table;

/// Fill the secrets `*_var` keys name: a top-level `password_var` becomes the in-memory
/// `password__inline` (what [`secret`] reads); a nested `[sasl] password_var` becomes
/// `password`. A missing secret is an error that says how to sign in.
pub(crate) fn resolve_named_secrets(
    t: &mut toml::Table,
    conn: &str,
    env: Option<&str>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    let missing = |var: &str| {
        anyhow!(
            "connection `{conn}`{}: secret `{var}` is not set. Sign in to {conn} in the desktop \
             app (stored in the OS keychain), add it as a secret variable of the environment, \
             or set RIGEL_SECRET_{var} (CI)",
            env.map(|e| format!(" ({e})")).unwrap_or_default()
        )
    };
    let named: Vec<(String, String)> = t
        .iter()
        .filter_map(|(k, v)| Some((k.strip_suffix("_var")?.to_owned(), v.as_str()?.to_owned())))
        .collect();
    for (base, var) in named {
        let v = lookup(&var).ok_or_else(|| missing(&var))?;
        // `user_var`, `url_var`: the plain key too (what `s()` reads).
        let plain = if base == "user" {
            "username".to_owned()
        } else {
            base.clone()
        };
        if !t.contains_key(&plain) {
            t.insert(plain, toml::Value::String(v.clone()));
        }
        t.insert(format!("{base}__inline"), toml::Value::String(v));
    }
    for sub in t.iter_mut().filter_map(|(_, v)| v.as_table_mut()) {
        let named: Vec<(String, String)> = sub
            .iter()
            .filter_map(|(k, v)| Some((k.strip_suffix("_var")?.to_owned(), v.as_str()?.to_owned())))
            .collect();
        for (base, var) in named {
            let v = lookup(&var).ok_or_else(|| missing(&var))?;
            sub.remove(&format!("{base}_var"));
            sub.insert(base, toml::Value::String(v));
        }
    }
    Ok(())
}

/// The connection settings saved on the item (`[kafka].brokers`, `[message].address`, ...),
/// as the engine passes them in the call's `inline` object.
fn inline_of(arg: &Value) -> Option<&serde_json::Map<String, Value>> {
    arg.get("inline").and_then(Value::as_object).filter(|m| {
        m.values()
            .any(|v| v.as_str().is_some_and(|s| !s.is_empty()) || v == &Value::Bool(true))
    })
}

/// The connection for `kind`: the messaging connection (when its file exists) with the
/// settings saved on the item laid over it, checked against the run's environment. An item
/// that names its own broker or address needs no connection file.
pub(crate) fn connection_for(
    root: &Path,
    kind: &str,
    name: &str,
    arg: &Value,
    env: Option<&str>,
) -> Result<(Conn, Vec<String>)> {
    let inline = inline_of(arg);
    let (mut conn, warnings) = match load_connection(root, kind, name) {
        Ok(c) => c,
        Err(_)
            if inline.is_some()
                && !root
                    .join(MESSAGING_DIR)
                    .join(format!("{name}.toml"))
                    .is_file() =>
        {
            (
                Conn {
                    info: rigel_model::connection::ConnectionInfo::new(
                        name,
                        rigel_model::connection::Family::Messaging,
                        kind,
                        vec![],
                        PathBuf::new(),
                    ),
                    table: toml::Table::new(),
                },
                vec![],
            )
        }
        Err(e) => return Err(e),
    };
    conn.info
        .check_environment(env)
        .map_err(|e| anyhow!("{e}"))?;
    if let Some(m) = inline {
        apply_inline(kind, m, &mut conn.table);
    }
    Ok((conn, warnings))
}

/// [`connection_for`] without an environment check, as a settings table (tests).
#[cfg(test)]
pub(crate) fn table_for(root: &Path, kind: &str, name: &str, arg: &Value) -> Result<toml::Table> {
    let (c, _) = connection_for(root, kind, name, arg, None)?;
    Ok(c.table)
}

/// Point the connection's address at the aliased IP when its host is aliased (the
/// environment's `[hosts]`). Only the address keys are rewritten; TLS connections keep their
/// host name, which is also the server name the certificate is checked against. A Kafka
/// broker list is rewritten for the bootstrap only (brokers announce their own addresses).
pub(crate) fn apply_aliases(kind: &str, t: &mut toml::Table, a: &rigel_model::hosts::HostAliases) {
    if a.is_empty() || t.get("tls").and_then(toml::Value::as_bool) == Some(true) {
        return;
    }
    let map_url = |t: &mut toml::Table, key: &str| {
        let Some(mut u) = s(t, key).and_then(|v| url::Url::parse(&v).ok()) else {
            return;
        };
        if matches!(u.scheme(), "rediss" | "amqps" | "mqtts" | "ssl") {
            return;
        }
        if let Some(ip) = u.host_str().and_then(|h| a.lookup(h))
            && u.set_ip_host(ip).is_ok()
        {
            t.insert(key.to_owned(), toml::Value::String(u.to_string()));
        }
    };
    match kind {
        "redis" | "amqp" => map_url(t, "url"),
        "kafka" => {
            if let Some((m, true)) = s(t, "brokers").map(|b| a.map_list(&b)) {
                t.insert("brokers".into(), toml::Value::String(m));
            }
        }
        // `smtp` aliases are applied by the mail sender: it connects to the IP and still
        // checks the certificate against the host name.
        "mqtt" => {
            if let Some(ip) = s(t, "host").and_then(|h| a.lookup(&h)) {
                t.insert("host".into(), toml::Value::String(ip.to_string()));
            }
        }
        "nats" => {
            if let Some(toml::Value::Array(list)) = t.get_mut("servers") {
                for v in list.iter_mut() {
                    if let Some(m) = v.as_str().and_then(|x| a.map_addr(x)) {
                        *v = toml::Value::String(m);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Lay the item's saved connection settings over `t` (non-empty values only).
pub(crate) fn apply_inline(kind: &str, m: &serde_json::Map<String, Value>, t: &mut toml::Table) {
    let text = |k: &str| {
        m.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let set = |t: &mut toml::Table, k: &str, v: &str| {
        t.insert(k.to_owned(), toml::Value::String(v.to_owned()));
    };
    if m.get("tls") == Some(&Value::Bool(true)) {
        t.insert("tls".into(), toml::Value::Boolean(true));
    }
    if kind == "redis" {
        for k in ["group", "consumer"] {
            if let Some(v) = text(k) {
                set(t, k, v);
            }
        }
    }
    match kind {
        "kafka" => {
            for (from, to) in [
                ("brokers", "brokers"),
                ("client_id", "client_id"),
                ("sasl_mechanism", "sasl_mechanism"),
                ("sasl_username", "sasl_username"),
                ("sasl_password", "sasl_password__inline"),
            ] {
                if let Some(v) = text(from) {
                    set(t, to, v);
                }
            }
        }
        _ => {
            let (address, user, secret) = (text("address"), text("user"), text("secret"));
            if let Some(a) = address {
                match kind {
                    "redis" | "amqp" => set(t, "url", a),
                    "mqtt" => match a.rsplit_once(':') {
                        Some((h, p)) if p.parse::<u16>().is_ok() => {
                            set(t, "host", h);
                            if let Ok(p) = p.parse::<i64>() {
                                t.insert("port".into(), toml::Value::Integer(p));
                            }
                        }
                        _ => set(t, "host", a),
                    },
                    "nats" => {
                        let servers = a
                            .split(',')
                            .map(|s| toml::Value::String(s.trim().to_owned()))
                            .collect();
                        t.insert("servers".into(), toml::Value::Array(servers));
                    }
                    "sqs" | "sns" => set(t, "endpoint", a),
                    _ => {}
                }
            }
            if let Some(u) = user {
                set(t, "username", u);
            }
            if let Some(x) = text("extra") {
                match kind {
                    "amqp" => set(t, "vhost", x),
                    "sqs" | "sns" => set(t, "region", x),
                    _ => {}
                }
            }
            if let Some(sec) = secret {
                let key = if kind == "nats" && user.is_none() {
                    "token__inline"
                } else {
                    "password__inline"
                };
                set(t, key, sec);
            }
        }
    }
}

/// The addresses an item's own `[kafka]` / `[message]` settings point at (`brokers`,
/// `address`), read as a run reads them; the MCP server counts them among the hosts a
/// project used at session start.
pub fn inline_addresses(kind: &str, inline: &serde_json::Map<String, Value>) -> Vec<(String, u16)> {
    let mut t = toml::Table::new();
    apply_inline(kind, inline, &mut t);
    crate::endpoints::addresses(kind, &t)
}

/// The `host:port` pairs the client for `kind` dials from settings `t`, read from the
/// same config builders the hub connects with. Empty when the config cannot be built: the
/// connection then fails the same way before reaching anything.
pub(crate) fn dialed_addresses(
    kind: &str,
    t: &toml::Table,
    root: &Path,
    interp: &dyn Fn(&str) -> String,
    env: Option<&str>,
) -> Vec<(String, u16)> {
    use crate::endpoints::addresses;
    let one = |key: &str, v: String| {
        let mut x = toml::Table::new();
        x.insert(key.to_owned(), toml::Value::String(v));
        addresses(kind, &x)
    };
    let hp = |h: &str, p: u16| one("address", format!("{}:{p}", crate::endpoints::bracket(h)));
    match kind {
        "mqtt" => mqtt_config(t)
            .map(|c| hp(&c.host, c.port))
            .unwrap_or_default(),
        "amqp" => amqp_config(t)
            .map(|c| hp(&c.host, c.port))
            .unwrap_or_default(),
        "nats" => nats_config(t)
            .map(|c| c.servers.into_iter().flat_map(|s| one("url", s)).collect())
            .unwrap_or_default(),
        "redis" => redis_config(t)
            .map(|c| one("url", c.url))
            .unwrap_or_default(),
        "kafka" => kafka_profile_with(t, root, interp, env)
            .map(|p| one("brokers", p.brokers))
            .unwrap_or_default(),
        "sqs" | "sns" | "pubsub" | "servicebus" => cloud_endpoint(kind, t)
            .map(|e| one("endpoint", e))
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The URL the cloud client for `kind` calls: the `endpoint` override, else the provider's
/// default (the region's AWS host, Pub/Sub's, or the Service Bus namespace named in the
/// connection string), so a policy can see a host the profile never writes out.
pub(crate) fn cloud_endpoint(kind: &str, t: &toml::Table) -> Option<String> {
    if let Some(e) = s(t, "endpoint") {
        return Some(e);
    }
    // The same region `aws` gives the client.
    let region = || {
        s(t, "region")
            .or_else(|| std::env::var("AWS_REGION").ok())
            .unwrap_or_else(|| "us-east-1".into())
    };
    match kind {
        "sqs" => Some(format!("https://sqs.{}.amazonaws.com/", region())),
        "sns" => Some(format!("https://sns.{}.amazonaws.com/", region())),
        "pubsub" => Some("https://pubsub.googleapis.com/".into()),
        "servicebus" => secret(t, "connection_string")
            .ok()
            .flatten()
            .and_then(|cs| {
                rigel_queues::servicebus::ServiceBusConfig::from_connection_string(&cs).ok()
            })
            .map(|c| c.endpoint),
        _ => None,
    }
}

pub(crate) fn s(t: &toml::Table, k: &str) -> Option<String> {
    t.get(k).and_then(toml::Value::as_str).map(str::to_owned)
}

pub(crate) fn secret(t: &toml::Table, k: &str) -> Result<Option<String>> {
    let Some(var) = s(t, &format!("{k}_env")) else {
        // A value saved on the item (usually a `{{variable}}`, already resolved).
        return Ok(s(t, &format!("{k}__inline")));
    };
    std::env::var(&var)
        .map(Some)
        .map_err(|_| anyhow!("environment variable `{var}` (for `{k}_env`) is not set"))
}

fn port(t: &toml::Table, default: u16) -> u16 {
    t.get("port")
        .and_then(toml::Value::as_integer)
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(default)
}

fn tls(t: &toml::Table) -> rigel_messaging::TlsOptions {
    rigel_messaging::TlsOptions {
        enabled: t.get("tls").and_then(toml::Value::as_bool).unwrap_or(false),
        ..Default::default()
    }
}

// ----------------------------------------------------------------- sources

async fn open_source(
    kind: &str,
    target: &str,
    t: &toml::Table,
    root: &Path,
    from: &str,
    interp: &dyn Fn(&str) -> String,
    env: Option<&str>,
) -> Result<Box<dyn MessageSource>> {
    match kind {
        "kafka" => kafka(target, t, root, from, interp, env).await,
        "sqs" => sqs(target, t),
        "redis" => redis(target, t).await,
        "mqtt" => mqtt(target, t).await,
        "amqp" => amqp(target, t).await,
        "nats" => nats(target, t).await,
        other => {
            bail!("unknown message source kind `{other}` (kafka, sqs, redis, mqtt, amqp, nats)")
        }
    }
}

/// A source over a `recv(wait)`-style client: polls in short slices, so dropping a wait
/// never loses a message.
struct PollSource {
    poll: Box<dyn FnMut() -> BoxFuture<'static, Result<Option<Message>>> + Send>,
    _keep: Box<dyn Any + Send>,
}

impl MessageSource for PollSource {
    fn next_message(&mut self) -> BoxFuture<'_, Result<Option<Message>>> {
        Box::pin(async move {
            loop {
                if let Some(m) = (self.poll)().await? {
                    return Ok(Some(m));
                }
            }
        })
    }
}

const SLICE: Duration = Duration::from_millis(200);

fn received(r: Received, source: &str) -> Message {
    let mut m = Message::new(source.to_owned(), r.payload);
    m.key = Some(r.destination);
    m.headers = r.headers;
    m
}

pub(crate) fn mqtt_config(t: &toml::Table) -> Result<rigel_messaging::mqtt::MqttConfig> {
    Ok(rigel_messaging::mqtt::MqttConfig {
        host: s(t, "host").unwrap_or_else(|| "localhost".into()),
        port: port(t, 1883),
        client_id: s(t, "client_id"),
        username: s(t, "username"),
        password: secret(t, "password")?,
        tls: tls(t),
        ..Default::default()
    })
}

async fn mqtt(topic: &str, t: &toml::Table) -> Result<Box<dyn MessageSource>> {
    let cfg = mqtt_config(t)?;
    let client = Arc::new(rigel_messaging::mqtt::MqttClient::connect(&cfg).await?);
    client.subscribe(topic, 1).await?;
    let (c, src) = (client.clone(), format!("mqtt:{topic}"));
    Ok(Box::new(PollSource {
        poll: Box::new(move || {
            let (c, src) = (c.clone(), src.clone());
            Box::pin(async move { Ok(c.recv(SLICE).await?.map(|r| received(r, &src))) })
        }),
        _keep: Box::new(client),
    }))
}

pub(crate) fn amqp_config(t: &toml::Table) -> Result<rigel_messaging::amqp::AmqpConfig> {
    let mut cfg = match secret(t, "url")?.or_else(|| s(t, "url")) {
        Some(url) => rigel_messaging::amqp::AmqpConfig::from_url(&url)?,
        None => rigel_messaging::amqp::AmqpConfig {
            host: s(t, "host").unwrap_or_else(|| "localhost".into()),
            port: port(t, 5672),
            vhost: s(t, "vhost").unwrap_or_else(|| "/".into()),
            username: s(t, "username").unwrap_or_else(|| "guest".into()),
            password: secret(t, "password")?,
            tls: tls(t),
            ..Default::default()
        },
    };
    // Fields saved on the item (or in the profile) win over the URL's userinfo.
    if let Some(u) = s(t, "username") {
        cfg.username = u;
    }
    if let Some(v) = s(t, "vhost") {
        cfg.vhost = v;
    }
    if let Some(p) = secret(t, "password")? {
        cfg.password = Some(p);
    }
    Ok(cfg)
}

async fn amqp(queue: &str, t: &toml::Table) -> Result<Box<dyn MessageSource>> {
    let cfg = amqp_config(t)?;
    let client = Arc::new(rigel_messaging::amqp::AmqpClient::connect(&cfg).await?);
    let declare = t
        .get("declare")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false)
        .then_some(rigel_messaging::amqp::QueueDeclare {
            durable: false,
            exclusive: false,
            auto_delete: true,
        });
    let sub = Arc::new(
        client
            .consume(&rigel_messaging::amqp::AmqpConsume {
                queue: queue.to_owned(),
                declare,
                no_ack: true,
                ..Default::default()
            })
            .await?,
    );
    let (c, src) = (sub.clone(), format!("amqp:{queue}"));
    Ok(Box::new(PollSource {
        poll: Box::new(move || {
            let (c, src) = (c.clone(), src.clone());
            Box::pin(async move { Ok(c.recv(SLICE).await?.map(|r| received(r, &src))) })
        }),
        _keep: Box::new((client, sub)),
    }))
}

pub(crate) fn nats_config(t: &toml::Table) -> Result<rigel_messaging::nats::NatsConfig> {
    use rigel_messaging::nats::{NatsAuth, NatsConfig};
    let servers = match t.get("servers").and_then(toml::Value::as_array) {
        Some(a) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        None => vec![s(t, "url").unwrap_or_else(|| "127.0.0.1:4222".into())],
    };
    let auth = match (
        secret(t, "token")?,
        s(t, "username"),
        secret(t, "password")?,
    ) {
        (Some(tok), _, _) => NatsAuth::Token(tok),
        (None, Some(user), Some(password)) => NatsAuth::UserPass { user, password },
        _ => NatsAuth::None,
    };
    Ok(NatsConfig {
        servers,
        auth,
        tls: tls(t),
        ..Default::default()
    })
}

async fn nats(subject: &str, t: &toml::Table) -> Result<Box<dyn MessageSource>> {
    let cfg = nats_config(t)?;
    let client = Arc::new(rigel_messaging::nats::NatsClient::connect(&cfg).await?);
    let sub = Arc::new(client.subscribe(subject, None).await?);
    let (c, src) = (sub.clone(), format!("nats:{subject}"));
    Ok(Box::new(PollSource {
        poll: Box::new(move || {
            let (c, src) = (c.clone(), src.clone());
            Box::pin(async move { Ok(c.recv(SLICE).await?.map(|r| received(r, &src))) })
        }),
        _keep: Box::new((client, sub)),
    }))
}

pub(crate) fn redis_config(t: &toml::Table) -> Result<rigel_queues::redis_client::RedisConfig> {
    use rigel_queues::redis_client::RedisConfig;
    Ok(RedisConfig {
        url: secret(t, "url")?
            .or_else(|| s(t, "url"))
            .unwrap_or_else(|| "redis://127.0.0.1:6379".into()),
        username: s(t, "username"),
        password: secret(t, "password")?,
        ..Default::default()
    })
}

async fn redis(target: &str, t: &toml::Table) -> Result<Box<dyn MessageSource>> {
    use rigel_queues::redis_client::RedisClient;
    let cfg = redis_config(t)?;
    let client = RedisClient::connect(&cfg).await?;
    let (mode, name) = match target.split_once(':') {
        Some(("stream", n)) => ("stream", n),
        Some(("channel", n)) => ("channel", n),
        _ => ("stream", target),
    };
    if mode == "channel" {
        let sub = client.subscribe(&[name.to_owned()], &[], 1000).await?;
        return Ok(Box::new(sub));
    }
    let group = match (s(t, "group"), s(t, "consumer")) {
        (Some(g), Some(c)) => {
            // Create the group (and the stream) when missing; an existing one is kept.
            client.xgroup_create(name, &g, "$", true).await?;
            Some((g, c))
        }
        (None, None) => None,
        _ => bail!("a Redis consumer group needs both `group` and `consumer`"),
    };
    let reader = client
        .stream_reader(
            name,
            None,
            group.as_ref().map(|(g, c)| (g.as_str(), c.as_str())),
        )
        .await?;
    // A test's group is its own: it sees only new entries (never yesterday's backlog) and
    // every entry read is acknowledged, so nothing piles up in the pending list.
    let reader = reader.new_only();
    Ok(Box::new(BatchSource::new(
        reader,
        Duration::from_millis(500),
    )))
}

pub(crate) fn aws(t: &toml::Table) -> Result<(rigel_queues::aws::AwsCredentials, String)> {
    use rigel_queues::aws::AwsCredentials;
    let creds = match (secret(t, "access_key_id")?, secret(t, "secret_access_key")?) {
        (Some(access_key), Some(secret_key)) => AwsCredentials {
            access_key,
            secret_key,
            session_token: secret(t, "session_token")?,
        },
        _ => AwsCredentials::from_env()?,
    };
    let region = s(t, "region")
        .or_else(|| std::env::var("AWS_REGION").ok())
        .unwrap_or_else(|| "us-east-1".into());
    Ok((creds, region))
}

pub(crate) fn sqs_client(t: &toml::Table) -> Result<rigel_queues::sqs::SqsClient> {
    let (creds, region) = aws(t)?;
    let mut client = rigel_queues::sqs::SqsClient::new(creds, &region)?;
    if let Some(e) = s(t, "endpoint") {
        client = client.endpoint(e);
    }
    Ok(client)
}

fn sqs(queue_url: &str, t: &toml::Table) -> Result<Box<dyn MessageSource>> {
    let client = sqs_client(t)?;
    Ok(Box::new(BatchSource::new(
        client.consumer(queue_url),
        Duration::from_secs(1),
    )))
}

/// Streams a Kafka consume into a channel.
struct KafkaSource {
    rx: mpsc::Receiver<Message>,
    task: tokio::task::JoinHandle<()>,
}

impl MessageSource for KafkaSource {
    fn next_message(&mut self) -> BoxFuture<'_, Result<Option<Message>>> {
        Box::pin(async move { Ok(self.rx.recv().await) })
    }
}

impl Drop for KafkaSource {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A Kafka profile with its `{{variables}}` left as written (tests).
#[cfg(test)]
pub(crate) fn kafka_profile(
    t: &toml::Table,
    root: &Path,
) -> Result<rigel_stream::config::KafkaProfile> {
    kafka_profile_with(t, root, &|s| s.to_owned(), None)
}

/// The Kafka profile of a settings table. A named `profile` file is read with `interp`
/// filling its `{{variables}}`, like every other connection (ADR 0038).
pub(crate) fn kafka_profile_with(
    t: &toml::Table,
    root: &Path,
    interp: &dyn Fn(&str) -> String,
    env: Option<&str>,
) -> Result<rigel_stream::config::KafkaProfile> {
    use rigel_stream::config::KafkaProfile;
    let mut p = match s(t, "profile") {
        Some(name) => {
            let (p, warning) = KafkaProfile::resolve_noting_in(&name, root, env, interp)?;
            warn_once(warning);
            p
        }
        None => {
            if s(t, "brokers").is_none() {
                bail!("kafka needs `brokers` on the item, or a connection (messaging/kafka.toml)");
            }
            KafkaProfile::from_table(t)?
        }
    };
    if let Some(b) = s(t, "brokers") {
        p.brokers = b;
    }
    if let Some(c) = s(t, "client_id") {
        p.client_id = Some(c);
    }
    if t.get("tls").and_then(toml::Value::as_bool) == Some(true) {
        p.tls.get_or_insert_with(Default::default).enabled = true;
    }
    if let Some(m) = s(t, "sasl_mechanism") {
        let sasl = p.sasl.get_or_insert_with(Default::default);
        sasl.mechanism = Some(m.parse()?);
        if let Some(u) = s(t, "sasl_username") {
            sasl.username = Some(u);
        }
        if let Some(pw) = secret(t, "sasl_password")? {
            if sasl.mechanism == Some(rigel_stream::config::SaslMechanism::OAuthBearer) {
                sasl.oauth_token = Some(pw);
            } else {
                sasl.password = Some(pw);
            }
        }
    }
    Ok(p)
}

/// Print a warning once per process (the Kafka profile is read on every publish).
fn warn_once(w: Option<String>) {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<HashSet<String>>> =
        std::sync::OnceLock::new();
    if let Some(w) = w
        && SEEN
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(w.clone())
    {
        eprintln!("{w}");
    }
}

async fn kafka(
    topic: &str,
    t: &toml::Table,
    root: &Path,
    from: &str,
    interp: &dyn Fn(&str) -> String,
    env: Option<&str>,
) -> Result<Box<dyn MessageSource>> {
    use rigel_stream::kafka::KafkaClient;
    use rigel_stream::{ConsumeSpec, Flow, StartPosition, StreamClient};
    let profile = kafka_profile_with(t, root, interp, env)?;
    let client = KafkaClient::with_trust(
        &profile,
        // The engine runs these steps only for trusted workspaces, where weakened TLS is
        // honoured as it is for HTTP (`verify_tls = false`); token commands stay off.
        rigel_stream::config::ProfileTrust {
            allow_token_command: false,
            allow_insecure_properties: true,
        },
    )?
    // `localhost` is tried on every address it resolves to, and a failure names them.
    .settle_localhost()
    .await?;
    let start = match from {
        "earliest" | "beginning" => StartPosition::Earliest,
        _ => StartPosition::Latest,
    };
    let spec = ConsumeSpec {
        destination: topic.to_owned(),
        start,
        partitions: None,
        group: s(t, "group"),
        commit: false,
        stop_at_end: false,
        max_duration: None,
    };
    let (tx, rx) = mpsc::channel(1000);
    let src = format!("kafka:{topic}");
    let task = tokio::spawn(async move {
        let handler = Box::new(move |m: rigel_stream::StreamMessage| {
            let mut msg = Message::new(src.clone(), m.value.unwrap_or_default());
            msg.id = Some(format!("{}:{}", m.partition, m.offset));
            msg.key = m.key.map(|k| String::from_utf8_lossy(&k).into_owned());
            msg.headers = m
                .headers
                .into_iter()
                .map(|(k, v)| (k, String::from_utf8_lossy(&v).into_owned()))
                .collect();
            if tx.blocking_send(msg).is_err() {
                Flow::Stop
            } else {
                Flow::Continue
            }
        });
        let _ = client.consume(spec, handler).await;
    });
    Ok(Box::new(KafkaSource { rx, task }))
}

#[cfg(test)]
mod inline_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn item_brokers_need_no_profile_file() {
        let dir = tempfile::tempdir().unwrap();
        let arg = json!({"inline": {"brokers": "kafka-1:9092,kafka-2:9092", "client_id": "t"}});
        let t = table_for(dir.path(), "kafka", "kafka", &arg).unwrap();
        let p = kafka_profile(&t, dir.path()).unwrap();
        assert_eq!(p.brokers, "kafka-1:9092,kafka-2:9092");
        assert_eq!(p.client_id.as_deref(), Some("t"));
    }

    #[test]
    fn item_brokers_win_over_the_profile_and_fall_back_to_it_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("messaging")).unwrap();
        std::fs::write(
            dir.path().join("messaging/kafka.toml"),
            "brokers = \"from-profile:9092\"\n",
        )
        .unwrap();
        let none = table_for(dir.path(), "kafka", "kafka", &json!({"inline": {}})).unwrap();
        assert_eq!(
            kafka_profile(&none, dir.path()).unwrap().brokers,
            "from-profile:9092"
        );
        let arg = json!({"inline": {"brokers": "item:9092"}});
        let t = table_for(dir.path(), "kafka", "kafka", &arg).unwrap();
        assert_eq!(kafka_profile(&t, dir.path()).unwrap().brokers, "item:9092");
    }

    #[test]
    fn filter_reads_header_and_regex_fields() {
        let f = filter_from(Some(&json!({
            "header": {"name": "type", "contains": "creat"},
            "keyRegex": "^o-\\d+$",
            "bodyRegex": "paid"
        })))
        .unwrap();
        assert_eq!(f.header, None);
        assert_eq!(f.header_contains, Some(("type".into(), "creat".into())));
        assert!(f.key_regex.is_some() && f.body_regex.is_some());
        let eq = filter_from(Some(&json!({"header": {"name": "type", "value": "x"}}))).unwrap();
        assert_eq!(eq.header, Some(("type".into(), Some("x".into()))));
        let err = filter_from(Some(&json!({"bodyRegex": "("}))).err().unwrap();
        assert!(format!("{err:#}").contains("regular expression"), "{err:#}");
    }

    #[tokio::test]
    async fn expect_none_passes_on_silence_and_fails_on_a_match() {
        let (tx, mut rx) = mpsc::channel::<Message>(4);
        let f = filter_from(Some(&json!({"bodyContains": "bad"}))).unwrap();
        let w = Duration::from_millis(60);
        // Silence, and a non-matching message: passes.
        tx.send(Message::new("s", "fine")).await.unwrap();
        let ok = expect_none(&mut rx, "mem:s", &f, w).await.unwrap();
        assert_eq!(ok["absent"], true);
        // A matching message inside the window: fails and names the source.
        let mut m = Message::new("s", "bad news");
        m.key = Some("k9".into());
        tx.send(m).await.unwrap();
        let e = expect_none(&mut rx, "mem:s", &f, w).await.unwrap_err();
        assert!(
            format!("{e}").contains("expected no matching message"),
            "{e}"
        );
        assert!(format!("{e}").contains("k9"), "{e}");
    }

    #[tokio::test]
    async fn an_ended_source_is_not_a_pass_until_the_window_has_elapsed() {
        let (tx, mut rx) = mpsc::channel::<Message>(4);
        drop(tx);
        let f = filter_from(Some(&json!({"bodyContains": "bad"}))).unwrap();
        let w = Duration::from_millis(120);
        let t = std::time::Instant::now();
        let ok = expect_none(&mut rx, "mem:s", &f, w).await.unwrap();
        assert!(t.elapsed() >= w, "returned after {:?}", t.elapsed());
        assert_eq!(ok["ended"], true);
        assert_eq!(ok["windowMs"], 120);
    }

    #[tokio::test]
    async fn a_message_sent_before_the_listener_attached_is_invisible_to_a_late_open() {
        // The race behind `listenedBefore`: a source opened after the send never sees it,
        // one opened before does.
        let f = filter_from(Some(&json!({"bodyContains": "bad"}))).unwrap();
        let w = Duration::from_millis(60);
        let (tx, mut early) = mpsc::channel::<Message>(4);
        tx.send(Message::new("s", "bad news")).await.unwrap();
        assert!(expect_none(&mut early, "mem:s", &f, w).await.is_err());
        let (_tx2, mut late) = mpsc::channel::<Message>(4);
        assert_eq!(
            expect_none(&mut late, "mem:s", &f, w).await.unwrap()["absent"],
            true
        );
    }

    #[test]
    fn aliases_rewrite_addresses_but_not_tls() {
        let mut hosts = std::collections::BTreeMap::new();
        hosts.insert("kafka".to_owned(), "127.0.0.1".parse().unwrap());
        hosts.insert("cache".to_owned(), "127.0.0.2".parse().unwrap());
        let a = rigel_model::hosts::HostAliases::new(&hosts);
        let mut t = toml::Table::new();
        t.insert("brokers".into(), "kafka:9092,other:9092".into());
        apply_aliases("kafka", &mut t, &a);
        assert_eq!(s(&t, "brokers").unwrap(), "127.0.0.1:9092,other:9092");
        let mut r = toml::Table::new();
        r.insert("url".into(), "redis://cache:6379/2".into());
        apply_aliases("redis", &mut r, &a);
        assert_eq!(s(&r, "url").unwrap(), "redis://127.0.0.2:6379/2");
        let mut tls = toml::Table::new();
        tls.insert("url".into(), "rediss://cache:6379".into());
        apply_aliases("redis", &mut tls, &a);
        assert_eq!(s(&tls, "url").unwrap(), "rediss://cache:6379");
    }

    #[test]
    fn no_item_settings_and_no_profile_is_still_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = table_for(dir.path(), "kafka", "kafka", &json!({})).unwrap_err();
        assert!(
            format!("{err:#}").contains("no messaging profile"),
            "{err:#}"
        );
    }

    #[test]
    fn sasl_and_tls_from_the_item() {
        let dir = tempfile::tempdir().unwrap();
        let arg = json!({"inline": {
            "brokers": "b:9093", "tls": true, "sasl_mechanism": "plain",
            "sasl_username": "u", "sasl_password": "pw-from-variable"
        }});
        let t = table_for(dir.path(), "kafka", "kafka", &arg).unwrap();
        let p = kafka_profile(&t, dir.path()).unwrap();
        assert!(p.tls.unwrap().enabled);
        let sasl = p.sasl.unwrap();
        assert_eq!(sasl.username.as_deref(), Some("u"));
        assert_eq!(sasl.password.as_deref(), Some("pw-from-variable"));
    }

    #[test]
    fn message_address_maps_per_source_kind() {
        let dir = tempfile::tempdir().unwrap();
        let arg = json!({"inline": {"address": "broker.local:1884", "user": "me", "secret": "s3cr3t-value"}});
        let t = table_for(dir.path(), "mqtt", "mqtt", &arg).unwrap();
        let cfg = mqtt_config(&t).unwrap();
        assert_eq!((cfg.host.as_str(), cfg.port), ("broker.local", 1884));
        assert_eq!(cfg.username.as_deref(), Some("me"));
        assert_eq!(cfg.password.as_deref(), Some("s3cr3t-value"));
        let r = table_for(
            dir.path(),
            "redis",
            "redis",
            &json!({"inline": {"address": "redis://cache:6380"}}),
        )
        .unwrap();
        assert_eq!(redis_config(&r).unwrap().url, "redis://cache:6380");
    }

    #[test]
    fn amqp_item_user_wins_over_the_url_default() {
        let dir = tempfile::tempdir().unwrap();
        let arg = json!({"inline": {
            "address": "amqp://127.0.0.1:15672", "user": "rigel",
            "secret": "pw-from-variable", "extra": "orders"
        }});
        let t = table_for(dir.path(), "amqp", "amqp", &arg).unwrap();
        let cfg = amqp_config(&t).unwrap();
        assert_eq!(cfg.username, "rigel");
        assert_eq!(cfg.password.as_deref(), Some("pw-from-variable"));
        assert_eq!(cfg.vhost, "orders");
        assert_eq!(cfg.port, 15672);
    }

    #[test]
    fn amqp_url_userinfo_is_kept_without_item_fields() {
        let dir = tempfile::tempdir().unwrap();
        let arg = json!({"inline": {"address": "amqp://alice:pw@mq:5672/%2F"}});
        let t = table_for(dir.path(), "amqp", "amqp", &arg).unwrap();
        let cfg = amqp_config(&t).unwrap();
        assert_eq!(cfg.username, "alice");
    }
}

#[cfg(test)]
pub(crate) mod connection_tests {
    use super::*;
    use rigel_secrets::{MemoryStore, SecretKey, SecretStore};
    use serde_json::json;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn ctx(env: &str, store: Arc<dyn SecretStore>) -> HubContext {
        let mut vars = rigel_script::VariableScopes::default();
        vars.environment
            .insert("rabbit_host".into(), "mq.dev.internal".into());
        HubContext {
            vars,
            env_name: Some(env.into()),
            scope: "scope".into(),
            store: Some(store),
            production: rigel_model::env::is_production(env, false),
            allow_prod_publish: false,
            aliases: Default::default(),
        }
    }

    const ORDERS: &str = "kind = \"amqp\"\nenvironments = [\"dev\", \"staging\"]\nurl = \"amqp://app@{{rabbit_host}}:5672\"\npassword_var = \"ORDERS_RABBIT_PASSWORD\"\n";

    /// Every messaging file of testenv/collection/connections still loads as the connection named after
    /// its kind, untagged, with no literal secret.
    #[test]
    fn testenv_messaging_files_load_unchanged() {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testenv/collection/connections");
        let mut n = 0;
        for c in rigel_model::connection::list(&root, rigel_model::connection::Family::Messaging) {
            let (conn, warnings) = load_connection(&root, &c.kind, &c.name).unwrap();
            assert_eq!(conn.info.name, conn.info.kind);
            assert!(conn.info.available_in(Some("testenv")));
            assert!(warnings.is_empty(), "{}: {warnings:?}", c.name);
            n += 1;
        }
        assert_eq!(n, 5);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn named_connection_resolves_variables_and_keychain_secrets() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "connections/messaging/orders-rabbit.toml",
            ORDERS,
        );
        let store: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
        let hub = MessageHub::new(dir.path().to_path_buf());
        hub.set_context(ctx("dev", store.clone()));
        // Not signed in yet: the error says how.
        let e = hub
            .settings("amqp", "orders-rabbit", &json!({}))
            .await
            .err()
            .unwrap();
        let e = format!("{e:#}");
        assert!(
            e.contains("ORDERS_RABBIT_PASSWORD") && e.contains("Sign in to orders-rabbit"),
            "{e}"
        );
        // Signed in: stored in the keychain for this collection and environment.
        store
            .set(
                &SecretKey::new("scope", Some("dev"), "ORDERS_RABBIT_PASSWORD"),
                "from-keychain",
            )
            .unwrap();
        let (conn, t) = hub
            .settings("amqp", "orders-rabbit", &json!({}))
            .await
            .unwrap();
        assert_eq!(conn.info.environments, ["dev", "staging"]);
        let cfg = amqp_config(&t).unwrap();
        assert_eq!(cfg.host, "mq.dev.internal");
        assert_eq!(cfg.username, "app");
        assert_eq!(cfg.password.as_deref(), Some("from-keychain"));
    }

    /// Refuses connections to one host.
    #[derive(Debug)]
    pub(crate) struct DenyHost(pub(crate) &'static str);
    impl SendGuard for DenyHost {
        fn check(&self, _: &str, url: &str) -> Result<(), String> {
            if url.contains(self.0) {
                Err(format!("{} is denied", self.0))
            } else {
                Ok(())
            }
        }
    }

    /// Refuses only connections with TLS certificate checks off (`connect-insecure`).
    #[derive(Debug)]
    pub(crate) struct NoInsecureTls;
    impl SendGuard for NoInsecureTls {
        fn check(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn check_op(&self, op: &str, _: &str) -> Result<(), String> {
            if op == "connect-insecure" {
                Err("verify_tls = false is forbidden".into())
            } else {
                Ok(())
            }
        }
    }

    /// RIGEL-AUDIT-099 review: a Redis connection whose `rediss://` URL ends in `#insecure`,
    /// and an SMTP connection with `insecure = true`, ask the guard before connecting; the
    /// same connections with checks on do not. Run from the Kafka test (shared setup).
    async fn redis_and_smtp_without_certificate_checks_ask_the_guard() {
        let cases = [
            ("redis", "url = \"rediss://127.0.0.1:1/#insecure\"\n", true),
            ("redis", "url = \"rediss://127.0.0.1:1/\"\n", false),
            (
                "smtp",
                "host = \"127.0.0.1\"\nport = 1\nsecurity = \"starttls\"\ninsecure = true\n",
                true,
            ),
            (
                "smtp",
                "host = \"127.0.0.1\"\nport = 1\nsecurity = \"tls\"\ninsecure = true\n",
                true,
            ),
            (
                "smtp",
                "host = \"127.0.0.1\"\nport = 1\nsecurity = \"tls\"\n",
                false,
            ),
            // Plain SMTP: no TLS, so `insecure` changes nothing and is not refused.
            (
                "smtp",
                "host = \"127.0.0.1\"\nport = 1\ninsecure = true\n",
                false,
            ),
        ];
        for (kind, body, insecure) in cases {
            let dir = tempfile::tempdir().unwrap();
            write(
                dir.path(),
                "connections/messaging/c.toml",
                &format!("kind = \"{kind}\"\n{body}"),
            );
            let store: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
            let hub = MessageHub::new(dir.path().to_path_buf());
            hub.set_context(ctx("dev", store));
            hub.set_guard(Arc::new(NoInsecureTls));
            let refused = hub
                .settings(kind, "c", &json!({}))
                .await
                .err()
                .is_some_and(|e| format!("{e:#}").contains("verify_tls = false"));
            assert_eq!(refused, insecure, "{kind}: {body}");
        }
    }

    /// RIGEL-AUDIT-099: a Kafka connection that turns certificate checks off (`[tls]
    /// insecure_skip_verify` or a TLS-weakening property) asks the guard before connecting,
    /// to subscribe and to publish; one that keeps them on does not.
    #[tokio::test(flavor = "multi_thread")]
    async fn kafka_connections_without_certificate_checks_ask_the_guard() {
        redis_and_smtp_without_certificate_checks_ask_the_guard().await;
        let cases = [
            ("[tls]\nenabled = true\ninsecure_skip_verify = true\n", true),
            (
                "[properties]\n\"enable.ssl.certificate.verification\" = \"false\"\n",
                true,
            ),
            (
                "[properties]\n\"ssl.endpoint.identification.algorithm\" = \"none\"\n",
                true,
            ),
            ("tls = true\n", false),
        ];
        for (extra, insecure) in cases {
            let dir = tempfile::tempdir().unwrap();
            write(
                dir.path(),
                "connections/messaging/k.toml",
                &format!("kind = \"kafka\"\nbrokers = \"127.0.0.1:1\"\n{extra}"),
            );
            let store: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
            let hub = MessageHub::new(dir.path().to_path_buf());
            hub.set_context(ctx("dev", store));
            hub.set_guard(Arc::new(NoInsecureTls));
            let refused = |r: Result<(), anyhow::Error>| {
                r.err()
                    .is_some_and(|e| format!("{e:#}").contains("verify_tls = false"))
            };
            let sub = hub.settings("kafka", "k", &json!({})).await.map(|_| ());
            assert_eq!(refused(sub), insecure, "subscribe {extra}");
            // The publish path checks too, for callers that reach it with a table.
            let (_, t) = {
                let plain = MessageHub::new(dir.path().to_path_buf());
                plain.set_context(ctx("dev", Arc::new(MemoryStore::new())));
                plain.settings("kafka", "k", &json!({})).await.unwrap()
            };
            let scope = hub.pool_scope();
            let p = crate::publish::Publish::from_arg(&json!({"value": "x"}));
            let pubd = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                crate::publish::publish(
                    "kafka",
                    "t",
                    &t,
                    dir.path(),
                    &p,
                    Some(&NoInsecureTls),
                    &|s: &str| s.to_owned(),
                    Some("dev"),
                    &crate::publish::Lease::new(hub.pool(), &scope),
                ),
            )
            .await
            .map_or(Ok(()), |r| r.map(|_| ()));
            assert_eq!(refused(pubd), insecure, "publish {extra}");
        }
    }

    /// RIGEL-AUDIT-018/072: the broker host goes through the run's guard before the
    /// connection (and its stored password) is used, for subscribing as well as publishing.
    #[tokio::test(flavor = "multi_thread")]
    async fn broker_hosts_go_through_the_guard_before_connecting() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "connections/messaging/orders-rabbit.toml",
            ORDERS,
        );
        let store: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
        store
            .set(
                &SecretKey::new("scope", Some("dev"), "ORDERS_RABBIT_PASSWORD"),
                "pw",
            )
            .unwrap();
        let hub = MessageHub::new(dir.path().to_path_buf());
        hub.set_context(ctx("dev", store));
        hub.set_guard(Arc::new(DenyHost("mq.dev.internal")));
        let e = hub
            .settings("amqp", "orders-rabbit", &json!({}))
            .await
            .err()
            .unwrap();
        let e = format!("{e:#}");
        assert!(
            e.contains("orders-rabbit")
                && e.contains("mq.dev.internal:5672")
                && e.contains("denied"),
            "{e}"
        );
    }

    /// RIGEL-AUDIT-085/086: the guard sees the host the client will dial, not only the
    /// file's `url`: an item-level `url__inline`, a `host` next to a `url` or `endpoint`, and
    /// a Kafka `profile` pointing at another connection's brokers.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_host_the_client_dials_goes_through_the_guard() {
        let cases = [
            (
                "redis",
                "kind = \"redis\"\nurl = \"redis://good.example:6379\"\nurl__inline = \"redis://evil.example:6379\"\n",
                "evil.example:6379",
            ),
            (
                "mqtt",
                "kind = \"mqtt\"\nurl = \"mqtt://good.example:1883\"\nhost = \"evil.example\"\n",
                "evil.example:1883",
            ),
            (
                "amqp",
                "kind = \"amqp\"\nendpoint = \"good.example:5672\"\nhost = \"evil.example\"\n",
                "evil.example:5672",
            ),
            (
                "kafka",
                "kind = \"kafka\"\nprofile = \"evil-k\"\n",
                "evil.example:9092",
            ),
        ];
        for (kind, file, dialed) in cases {
            let dir = tempfile::tempdir().unwrap();
            write(
                dir.path(),
                &format!("connections/messaging/{kind}-c.toml"),
                file,
            );
            write(
                dir.path(),
                "connections/messaging/evil-k.toml",
                "kind = \"kafka\"\nbrokers = \"evil.example:9092\"\n",
            );
            let hub = MessageHub::new(dir.path().to_path_buf());
            hub.set_context(ctx("dev", Arc::new(MemoryStore::new())));
            hub.set_guard(Arc::new(DenyHost("evil.example")));
            let r = hub.settings(kind, &format!("{kind}-c"), &json!({})).await;
            let e = format!(
                "{:#}",
                r.err().unwrap_or_else(|| panic!("{kind}: not refused"))
            );
            assert!(e.contains(dialed) && e.contains("denied"), "{kind}: {e}");
        }
    }

    /// Allows every host name, refuses non-public addresses once resolved: the resolve-time
    /// half of `no_private_networks`, as a policy guard gives it.
    #[derive(Debug)]
    pub(crate) struct NoPrivate;
    impl SendGuard for NoPrivate {
        fn check(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn address_filter(&self, _: &str) -> Option<Arc<dyn rigel_engine::net::AddressFilter>> {
            Some(Arc::new(rigel_engine::net::DenyPrivateAddresses))
        }
    }

    /// RIGEL-AUDIT-081: the address rules see the address a messaging client really dials:
    /// a `[hosts]` alias (also the one the mail sender applies itself), a DNS answer
    /// (`localhost`, from the hosts file) and a literal IP. Without an address rule nothing
    /// is looked up, so a name that does not resolve still passes.
    #[tokio::test(flavor = "multi_thread")]
    async fn dialed_addresses_go_through_the_address_rules() {
        let cases = [
            (
                "redis",
                "kind = \"redis\"\nurl = \"redis://cache.example:6379\"\n",
                "cache.example:6379",
            ),
            (
                "amqp",
                "kind = \"amqp\"\nhost = \"localhost\"\n",
                "localhost:5672",
            ),
            (
                "mqtt",
                "kind = \"mqtt\"\nhost = \"10.9.8.7\"\n",
                "10.9.8.7:1883",
            ),
            (
                "smtp",
                "kind = \"smtp\"\nhost = \"mail.example\"\n",
                "mail.example:25",
            ),
        ];
        let mut hosts = std::collections::BTreeMap::new();
        hosts.insert("cache.example".to_owned(), "10.1.2.3".parse().unwrap());
        hosts.insert("mail.example".to_owned(), "10.1.2.4".parse().unwrap());
        for (kind, file, target) in cases {
            let dir = tempfile::tempdir().unwrap();
            write(
                dir.path(),
                &format!("connections/messaging/{kind}-c.toml"),
                file,
            );
            let mut c = ctx("dev", Arc::new(MemoryStore::new()));
            c.aliases = rigel_model::hosts::HostAliases::new(&hosts);
            let hub = MessageHub::new(dir.path().to_path_buf());
            hub.set_context(c.clone());
            hub.set_guard(Arc::new(NoPrivate));
            let r = hub.settings(kind, &format!("{kind}-c"), &json!({})).await;
            let e = format!(
                "{:#}",
                r.err().unwrap_or_else(|| panic!("{kind}: not refused"))
            );
            assert!(
                e.contains(&format!("{kind}-c")) && e.contains(target) && e.contains("non-public"),
                "{kind}: {e}"
            );
            // No address rule: the same connection is not looked up or refused.
            let hub = MessageHub::new(dir.path().to_path_buf());
            hub.set_context(c);
            hub.set_guard(Arc::new(DenyHost("nothing.invalid")));
            assert!(
                hub.settings(kind, &format!("{kind}-c"), &json!({}))
                    .await
                    .is_ok(),
                "{kind}"
            );
        }
    }

    /// The cloud clients' default hosts go through the guard too, not only an `endpoint`
    /// override (review of RIGEL-AUDIT-080/085).
    #[tokio::test(flavor = "multi_thread")]
    async fn cloud_default_hosts_go_through_the_guard() {
        let cases: [(&str, &str, &'static str); 3] = [
            (
                "sqs",
                "kind = \"sqs\"\nregion = \"eu-west-1\"\n",
                "sqs.eu-west-1.amazonaws.com",
            ),
            (
                "sns",
                "kind = \"sns\"\nregion = \"eu-west-1\"\n",
                "sns.eu-west-1.amazonaws.com",
            ),
            (
                "pubsub",
                "kind = \"pubsub\"\nproject = \"p\"\n",
                "pubsub.googleapis.com",
            ),
        ];
        for (kind, file, host) in cases {
            let dir = tempfile::tempdir().unwrap();
            write(
                dir.path(),
                &format!("connections/messaging/{kind}-c.toml"),
                file,
            );
            let hub = MessageHub::new(dir.path().to_path_buf());
            hub.set_context(ctx("dev", Arc::new(MemoryStore::new())));
            hub.set_guard(Arc::new(DenyHost(host)));
            let r = hub.settings(kind, &format!("{kind}-c"), &json!({})).await;
            let e = format!(
                "{:#}",
                r.err().unwrap_or_else(|| panic!("{kind}: not refused"))
            );
            assert!(
                e.contains(&format!("{host}:443")) && e.contains("denied"),
                "{kind}: {e}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_connection_not_tagged_for_the_environment_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "connections/messaging/orders-rabbit.toml",
            ORDERS,
        );
        let hub = MessageHub::new(dir.path().to_path_buf());
        hub.set_context(ctx("prod", Arc::new(MemoryStore::new())));
        let e = format!(
            "{:#}",
            hub.settings("amqp", "orders-rabbit", &json!({}))
                .await
                .err()
                .unwrap()
        );
        assert!(
            e.contains("orders-rabbit") && e.contains("'prod'") && e.contains("dev, staging"),
            "{e}"
        );
    }

    #[test]
    fn kinds_must_match_and_literals_are_refused_but_references_load() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "messaging/orders-rabbit.toml", ORDERS);
        let e = load_connection(dir.path(), "kafka", "orders-rabbit")
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains("`amqp` connection"), "{e:#}");
        write(
            dir.path(),
            "messaging/lit.toml",
            "kind = \"redis\"\npassword = \"hunter2\"\n",
        );
        let e = load_connection(dir.path(), "redis", "lit").err().unwrap();
        assert!(format!("{e:#}").contains("password_var"), "{e:#}");
        write(
            dir.path(),
            "messaging/vars.toml",
            "kind = \"redis\"\npassword = \"{{REDIS_PW}}\"\n",
        );
        assert!(load_connection(dir.path(), "redis", "vars").is_ok());
    }

    /// The URL password the old testenv amqp.toml had still loads, with a warning that never
    /// prints the password; the URL is redacted wherever it is shown.
    #[test]
    fn a_password_in_the_url_loads_with_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "messaging/amqp.toml",
            "url = \"amqp://rigel:rigel-secret@127.0.0.1:15672\"\ndeclare = true\n",
        );
        let (conn, warnings) = load_connection(dir.path(), "amqp", "amqp").unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("password_var"), "{warnings:?}");
        assert!(!warnings[0].contains("rigel-secret"));
        let cfg = amqp_config(&conn.table).unwrap();
        assert_eq!(cfg.password.as_deref(), Some("rigel-secret"));
        assert!(!format!("{cfg:?}").contains("rigel-secret"), "{cfg:?}");
        let url = s(&conn.table, "url").unwrap();
        assert_eq!(
            rigel_queues::redis_client::redact_url(&url),
            "amqp://rigel:***@127.0.0.1:15672"
        );
        // `*_env` keys still work and warn.
        write(
            dir.path(),
            "messaging/redis.toml",
            "password_env = \"SOME_VAR\"\n",
        );
        let (_, w) = load_connection(dir.path(), "redis", "redis").unwrap();
        assert!(w[0].contains("password_var"), "{w:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn production_publish_needs_the_flag() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "connections/messaging/redis.toml",
            "url = \"redis://127.0.0.1:1\"\n",
        );
        write(
            dir.path(),
            "connections/messaging/billing.toml",
            "kind = \"redis\"\nenvironments = [\"production\"]\nurl = \"redis://127.0.0.1:1\"\n",
        );
        let store: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
        let hub = MessageHub::new(dir.path().to_path_buf());
        hub.set_context(ctx("eu-prod", store.clone()));
        let e = hub
            .publish(&json!({"value": "x"}), "redis:channel:c", "")
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("--allow-prod-publish"), "{e:#}");
        // Staging is not production; the publish goes on (and fails to connect to port 1).
        let hub = MessageHub::new(dir.path().to_path_buf());
        hub.set_context(ctx("preprod", store.clone()));
        let e = hub
            .publish(&json!({"value": "x"}), "redis:channel:c", "")
            .await
            .unwrap_err();
        assert!(!format!("{e:#}").contains("--allow-prod-publish"), "{e:#}");
        // With the flag, production publishes are allowed.
        let hub = MessageHub::new(dir.path().to_path_buf());
        let mut c = ctx("eu-prod", store.clone());
        c.allow_prod_publish = true;
        hub.set_context(c);
        let e = hub
            .publish(&json!({"value": "x"}), "redis:channel:c", "")
            .await
            .unwrap_err();
        assert!(!format!("{e:#}").contains("--allow-prod-publish"), "{e:#}");
        // A production-only connection used with no environment is refused, naming it.
        let hub = MessageHub::new(dir.path().to_path_buf());
        let mut c = ctx("x", store);
        c.env_name = None;
        c.production = false;
        hub.set_context(c);
        let e = hub
            .publish(&json!({"value": "x"}), "redis:channel:c", "billing")
            .await
            .unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains("billing") && e.contains("production"), "{e}");
    }

    #[test]
    fn kafka_connections_take_nested_secrets_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut t: toml::Table = "kind = \"kafka\"\nbrokers = \"b:9093\"\nsasl_mechanism = \"plain\"\nsasl_username = \"app\"\nsasl_password_var = \"EVENTS_PW\"\n[tls]\nenabled = true\nkey_password_var = \"KEY_PW\"\n"
            .parse()
            .unwrap();
        resolve_named_secrets(&mut t, "events", Some("dev"), &|n| Some(format!("v-{n}"))).unwrap();
        let p = kafka_profile(&t, dir.path()).unwrap();
        assert_eq!(
            p.sasl.as_ref().unwrap().password.as_deref(),
            Some("v-EVENTS_PW")
        );
        assert_eq!(
            p.tls.as_ref().unwrap().key_password.as_deref(),
            Some("v-KEY_PW")
        );
        assert_eq!(p.security_protocol(), "SASL_SSL");
    }
}
