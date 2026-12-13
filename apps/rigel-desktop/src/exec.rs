//! Request execution off the UI thread, on a shared tokio runtime.
//!
//! One request goes through `rigel_engine::send_one`, the same per-request
//! pipeline the collection runner uses: inherited auth, pre-request and test
//! scripts, 401 challenge retry, and the shared cookie jar.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use rigel_engine::auth::TokenCache;
use rigel_engine::{HttpClient, SendOptions, send_one};
use rigel_model::{Auth, Collection, Folder, Request};
use rigel_script::{ConsoleLine, Engines, TestResult, VariableScopes, Visualizer};

use crate::json::{ByteSource, Doc};

/// Shared tokio runtime for the engine and the demo server.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            // A send nests many async layers (net log, spool, run context, auth, redirects,
            // scripts); in debug builds that outgrew tokio's 2 MiB default thread stack.
            .thread_stack_size(8 * 1024 * 1024)
            .enable_all()
            .build()
            .unwrap_or_else(|e| {
                eprintln!("cannot start async runtime: {e}");
                std::process::exit(1)
            })
    })
}

/// A response body: bytes in memory, or a read-only map of a file (a body the
/// engine spooled to disk, or one from the response cache). Derefs to the
/// bytes; mapped pages are file-backed and do not count as app memory.
#[derive(Clone)]
pub struct Body {
    src: Arc<dyn ByteSource>,
    path: Option<std::path::PathBuf>,
}

impl Default for Body {
    fn default() -> Self {
        Self::from(Bytes::new())
    }
}

impl From<Bytes> for Body {
    fn from(b: Bytes) -> Self {
        Self {
            src: Arc::new(b),
            path: None,
        }
    }
}

impl std::ops::Deref for Body {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.src.bytes()
    }
}

/// A spooled body mapped read-only; the file goes when the last map drops.
struct SpoolMap {
    map: memmap2::Mmap,
    _file: Arc<rigel_engine::spool::SpooledBody>,
}

impl ByteSource for SpoolMap {
    fn bytes(&self) -> &[u8] {
        &self.map
    }
}

impl Body {
    /// A body shared from any byte source (the response cache's mapped files).
    pub fn shared(src: Arc<dyn ByteSource>) -> Self {
        Self { src, path: None }
    }

    /// Map a spooled body (the file stays until every map of it is dropped).
    pub fn spooled(s: Arc<rigel_engine::spool::SpooledBody>) -> std::io::Result<Self> {
        let file = std::fs::File::open(s.path())?;
        let map = crate::json::map_file(&file)?;
        Ok(Self {
            path: Some(s.path().to_owned()),
            src: Arc::new(SpoolMap { map, _file: s }),
        })
    }

    /// The bytes as a shareable source (documents index it without a copy).
    pub fn source(&self) -> Arc<dyn ByteSource> {
        self.src.clone()
    }

    /// The file behind a spooled body.
    pub fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    /// The body is a mapped file, not bytes in memory.
    pub fn is_mapped(&self) -> bool {
        self.path.is_some()
    }
}

/// Bodies above this are spooled to the cache directory as they arrive.
pub const SPOOL_THRESHOLD: u64 = rigel_engine::spool::DEFAULT_THRESHOLD;

fn spool_slot() -> &'static std::sync::RwLock<Option<Arc<rigel_engine::spool::SpoolConfig>>> {
    static S: OnceLock<std::sync::RwLock<Option<Arc<rigel_engine::spool::SpoolConfig>>>> =
        OnceLock::new();
    S.get_or_init(|| std::sync::RwLock::new(None))
}

/// Where large response bodies and their pretty copies go (the app cache).
pub fn spool_dir() -> std::path::PathBuf {
    spool_config().dir.clone()
}

/// Spool settings of every send (default: `<cache>/spool`, 5 MB).
pub fn spool_config() -> Arc<rigel_engine::spool::SpoolConfig> {
    if let Some(c) = spool_slot()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return c;
    }
    let c = Arc::new(rigel_engine::spool::SpoolConfig {
        dir: crate::paths::cache_dir().join("spool"),
        threshold: SPOOL_THRESHOLD,
    });
    *spool_slot().write().unwrap_or_else(|e| e.into_inner()) = Some(c.clone());
    c
}

/// Spool into `dir` from `threshold` bytes (tests, throwaway runs).
#[allow(dead_code)]
pub fn set_spool(dir: std::path::PathBuf, threshold: u64) {
    *spool_slot().write().unwrap_or_else(|e| e.into_inner()) =
        Some(Arc::new(rigel_engine::spool::SpoolConfig {
            dir,
            threshold,
        }));
}

/// Remove spool files and pretty copies an earlier run left behind (startup).
pub fn clean_spool() {
    let dir = spool_dir();
    rigel_engine::spool::clean_stale(&dir);
    let me = format!("{}-", std::process::id());
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            let ours = p
                .file_name()
                .and_then(|f| f.to_str())
                .is_some_and(|f| f.starts_with(&me));
            if p.extension().is_some_and(|x| x == "pretty") && !ours {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

/// A finished response, ready to display.
pub struct Resp {
    /// HTTP status code.
    pub status: u16,
    /// Reason phrase.
    pub status_text: String,
    /// Body size in bytes.
    pub size: u64,
    /// Total time in ms.
    pub time_ms: u64,
    /// A document built with the response (small bodies), taken by the view
    /// that shows it; the view rebuilds it from `body` when needed again.
    pub ready_doc: std::sync::Mutex<Option<Arc<Doc>>>,
    /// Response headers in order.
    pub headers: Vec<(String, String)>,
    /// The raw body: in memory, or a mapped file for large (spooled) bodies.
    pub body: Body,
    /// Test results from the request's scripts.
    #[allow(dead_code)] // read by the Tests/Console/Visualizer views once wired
    pub tests: Vec<TestResult>,
    /// Script console output (each line names its script; the Output tab).
    pub console: Vec<ConsoleLine>,
    /// `pm.visualizer.set` output, if a script set one.
    #[allow(dead_code)] // read by the Tests/Console/Visualizer views once wired
    pub visualizer: Option<Visualizer>,
    /// Phase timings, redirect target and script steps (the Timeline tab).
    pub timeline: Option<Box<crate::panels::response::timeline::Timeline>>,
    /// Variable scopes after extraction rules and scripts ran.
    pub vars: Option<Box<VariableScopes>>,
    /// The request exactly as it went out (the Request tab).
    pub sent: Option<Box<crate::panels::response::sent::Sent>>,
}

/// A send that ended without a response: why, and what its scripts printed
/// before it stopped.
#[derive(Debug)]
pub struct Failed {
    /// The error shown in the response pane.
    pub message: String,
    /// Script console lines, the error last.
    pub console: Vec<ConsoleLine>,
}

impl From<String> for Failed {
    fn from(message: String) -> Self {
        Self {
            message,
            console: Vec::new(),
        }
    }
}

/// Where a request is in its life.
pub enum RespState {
    /// Never sent.
    Idle,
    /// In flight.
    Loading,
    /// Failed before a response.
    Error(String),
    /// Got a response.
    Done(Arc<Resp>),
}

/// Everything needed to run a request, captured on the UI thread.
#[derive(Clone)]
pub struct Env {
    /// Shared client (connection pool and cookie jar).
    pub client: HttpClient,
    /// Shared OAuth token cache.
    pub tokens: Arc<TokenCache>,
    /// Variable scopes (environment, data, run values).
    pub vars: VariableScopes,
    /// Collection root for file uploads.
    pub base_dir: std::path::PathBuf,
    /// Auth inherited from folders/collection when the request says inherit.
    pub inherited_auth: Auth,
    /// Files outside the collection this user allowed (see `outside_files.rs`).
    pub allowed_outside_files: rigel_engine::AllowedFiles,
    /// Collection skeleton (folder chain with auth and scripts) for the
    /// request; see [`skeleton`]. When `None`, `inherited_auth` stands in.
    pub collection: Option<Arc<Collection>>,
    /// Request path relative to the collection root (empty for unsaved).
    pub path: String,
    /// Run pre-request and test scripts.
    pub run_scripts: bool,
    /// Workspace trust level (restricted skips scripts and risky settings).
    pub trust: rigel_engine::Trust,
    /// The active environment (tells the engine which variables are secret references).
    pub environment: Option<rigel_model::Environment>,
    /// Policy guard consulted before every send and redirect hop.
    pub guard: Option<Arc<dyn rigel_engine::single::SendGuard>>,
    /// Resolves `vault://` and friends in secret variables (full trust only).
    pub secret_resolver: Option<Arc<dyn rigel_engine::SecretResolver>>,
    /// Capture servers behind `pm.mail` / `pm.webhook` / `pm.sms`.
    pub capture: Option<Arc<dyn rigel_script::CaptureService>>,
    /// Seed of dynamic variables for this send (Preview shows the same values).
    pub seed: Option<u64>,
    /// Network-log key of the tab's request (its attempt history).
    pub netlog_key: Option<String>,
}

/// `pm.db` and `pm.messages` for one send, item stage or run: the same backends as
/// `rigel run` (`rigel-hubs`). Nothing opens until a script uses them; [`Hubs::close`]
/// closes what did. Empty for a restricted collection (SEC-08: its files would choose the
/// hosts credentials go to). Production follows the shared rule: `pm.db` writes and
/// `pm.messages.publish` are refused there (a script cannot be asked to confirm).
#[derive(Default)]
pub struct Hubs {
    /// `pm.db` (when the collection has `databases/`).
    pub db: Option<Arc<rigel_hubs::DbHub>>,
    /// `pm.messages`.
    pub messages: Option<Arc<rigel_hubs::MessageHub>>,
}

/// The database connections of this session: runs lease them from here, one run at a
/// time per connection, and give them back reset (a cancelled run drops its own).
fn db_pool() -> &'static Arc<rigel_hubs::DbPool> {
    static P: OnceLock<Arc<rigel_hubs::DbPool>> = OnceLock::new();
    P.get_or_init(rigel_hubs::DbPool::new)
}

/// The publish clients (Redis, MQTT, AMQP, NATS, Kafka producers) of this session.
fn message_pool() -> &'static Arc<rigel_hubs::MessagePool> {
    static P: OnceLock<Arc<rigel_hubs::MessagePool>> = OnceLock::new();
    P.get_or_init(rigel_hubs::MessagePool::new)
}

/// Start (once) the timer that closes idle connections past their limit, so nothing stays
/// open long after the last run.
fn start_sweeper() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        runtime().spawn(async {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                tick.tick().await;
                db_pool().sweep().await;
                message_pool().sweep().await;
            }
        });
    });
}

/// Close the session's idle database connections and publish clients (the project closed).
/// Connections a run is using are not touched; they go back to the pool, or close, when
/// that run ends.
pub fn evict_hubs() {
    runtime().spawn(async {
        db_pool().close_idle().await;
        message_pool().close_idle().await;
    });
}

impl Hubs {
    /// The backends for the collection at `root`. Call inside the runtime.
    pub fn new(
        root: &std::path::Path,
        environment: Option<&rigel_model::Environment>,
        vars: VariableScopes,
        trust: rigel_engine::Trust,
        guard: Option<Arc<dyn rigel_engine::single::SendGuard>>,
    ) -> Self {
        if trust != rigel_engine::Trust::Full
            || !root.join(rigel_model::fs::COLLECTION_FILE).is_file()
        {
            return Self::default();
        }
        let none = rigel_script::VarMap::default();
        let (db, messages) = rigel_hubs::build_hubs_with_vars(
            &rigel_hubs::HubInputs {
                dir: root,
                environment,
                overrides: &none,
                run_values: &none,
                production: false,
                allow_prod_writes: false,
                allow_prod_publish: false,
                guard,
                store: Some(crate::panels::env::secrets::default_store()),
            },
            vars,
        );
        // Re-running a db item must not reconnect: connections come from the session's
        // pool (keyed by project, effective settings and variable values).
        if let Some(h) = &db {
            h.use_pool(db_pool().clone());
        }
        if let Some(h) = &messages {
            h.use_pool(message_pool().clone());
        }
        start_sweeper();
        // A run in another project or environment closes what the last one left open: the
        // old connections would only sit there until their idle time ends.
        let scope = rigel_hubs::session_scope(root, environment.map(|e| e.name.as_str()));
        runtime().spawn(async move {
            db_pool().evict_other_than(&scope).await;
            message_pool().evict_other_than(&scope).await;
        });
        Self { db, messages }
    }

    /// Build the backends of a run from its options and attach them (`db`, `messages`).
    /// The one place the editor, the Runner panel and the Runs window do this, so they
    /// cannot drift. Call after the secrets are filled into `opts`; close when the run ends.
    pub(crate) fn attach_run(root: &std::path::Path, opts: &mut rigel_engine::RunOptions) -> Self {
        let hubs = Self::new(
            root,
            opts.environment.as_ref(),
            run_scopes(opts),
            opts.trust,
            opts.guard.clone(),
        );
        opts.db = hubs
            .db
            .clone()
            .map(|h| h as Arc<dyn rigel_script::DbService>);
        opts.messages = hubs
            .messages
            .clone()
            .map(|h| h as Arc<dyn rigel_script::MessageService>);
        hubs
    }

    /// The backends of a send in `env`.
    fn of(env: &Env) -> Self {
        Self::new(
            &env.base_dir,
            env.environment.as_ref(),
            env.vars.clone(),
            env.trust,
            env.guard.clone(),
        )
    }

    /// Hand them to the engine.
    fn apply(&self, opts: &mut SendOptions) {
        opts.db = self
            .db
            .clone()
            .map(|h| h as Arc<dyn rigel_script::DbService>);
        opts.messages = self
            .messages
            .clone()
            .map(|h| h as Arc<dyn rigel_script::MessageService>);
    }

    /// The run was cancelled: drop its database connections instead of returning them.
    pub async fn discard(&self) {
        if let Some(h) = &self.db {
            h.discard_all().await;
        }
        if let Some(h) = &self.messages {
            h.close_all().await;
        }
    }

    /// Close every connection a script opened (database ones go back to the pool).
    pub async fn close(&self) {
        if let Some(h) = &self.db {
            h.close_all().await;
        }
        if let Some(h) = &self.messages {
            h.close_all().await;
        }
    }
}

/// The variables a run's hubs resolve `{{name}}` in connection files against.
fn run_scopes(opts: &rigel_engine::RunOptions) -> VariableScopes {
    let mut v = VariableScopes::default();
    if let Some(e) = &opts.environment {
        for var in e.variables.iter().filter(|x| x.enabled) {
            v.environment.insert(var.key.clone(), var.value.clone());
        }
    }
    v.environment.extend(opts.environment_overrides.clone());
    v
}

/// The shared script engines.
fn engines() -> &'static Arc<Engines> {
    static E: OnceLock<Arc<Engines>> = OnceLock::new();
    E.get_or_init(|| Arc::new(Engines::default()))
}

/// Send one request through the engine, then pretty-print and index the body
/// on a blocking thread.
#[cfg_attr(not(test), allow(dead_code))] // tests send through it
pub async fn execute(env: Env, request: Request, build_doc: bool) -> Result<Resp, Failed> {
    execute_with(env, request, build_doc, None).await
}

/// [`execute`] publishing live progress (bytes, first page) to `progress`.
/// Bodies above [`SPOOL_THRESHOLD`] are spooled to [`spool_dir`].
pub async fn execute_with(
    env: Env,
    request: Request,
    build_doc: bool,
    progress: Option<Arc<rigel_engine::spool::Progress>>,
) -> Result<Resp, Failed> {
    let draft = request.clone();
    let (collection, request, mut opts) = prepare_send(&env, request);
    let hubs = Hubs::of(&env);
    hubs.apply(&mut opts);
    let scope = rigel_engine::netlog::NetScope::new(rigel_engine::netlog::Source::Send);
    let scope = match &env.netlog_key {
        Some(k) => scope.with_request(k.as_str(), Some(draft)),
        None => scope,
    };
    let transfer = rigel_engine::spool::Transfer {
        spool: Some(spool_config()),
        progress,
    };
    // Taken before anything runs, so pre-request scripts count from the same clock.
    let started_ms = crate::panels::protocols::model::now_ms();
    // Boxed: the whole send future is large; keep it on the heap, not the thread's stack.
    let out = Box::pin(rigel_engine::netlog::scope(
        scope,
        rigel_engine::spool::scope(
            transfer,
            send_one(
                &env.client,
                engines(),
                &collection,
                &env.path,
                &request,
                &opts,
            ),
        ),
    ))
    .await;
    hubs.close().await;
    let out = out.map_err(|e| e.to_string())?;
    let mut console = out.result.console;
    if let Some(e) = &out.result.error {
        console.push(ConsoleLine {
            level: "error".to_owned(),
            message: e.clone(),
            source: None,
        });
    }
    let Some(resp) = out.response else {
        let message = out
            .result
            .error
            .unwrap_or_else(|| "request failed".to_owned());
        return Err(Failed { message, console });
    };
    let sent_body_size = out.runtime.sent_body_size;
    let sent = out.runtime.sent.map(|request| {
        Box::new(crate::panels::response::sent::Sent {
            request,
            secrets: out.runtime.secrets,
            body_size: sent_body_size,
        })
    });
    let looks_json = resp
        .headers
        .iter()
        .any(|h| h.key.eq_ignore_ascii_case("content-type") && h.value.contains("json"));
    let headers = resp
        .headers
        .iter()
        .map(|h| (h.key.clone(), h.value.clone()))
        .collect();
    let size = resp.size;
    let body = match &resp.spool {
        Some(s) => Body::spooled(s.clone())
            .map_err(|e| format!("cannot open the spooled response body: {e}"))?,
        None => Body::from(resp.body.clone()),
    };
    // Small text bodies get their document here, off the UI thread, so the
    // response shows at once; large or binary ones are indexed by the view.
    let ct = resp
        .headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
        .map(|h| h.value.clone());
    let doc = if build_doc
        && !body.is_mapped()
        && !crate::panels::response::binary::is_binary(ct.as_deref(), &body)
    {
        let b = resp.body.clone();
        Some(
            tokio::task::spawn_blocking(move || Doc::build_slice(&b, looks_json))
                .await
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let t = &resp.timings;
    let timeline = crate::panels::response::timeline::Timeline {
        phases: crate::panels::response::timeline::Phases {
            dns: t.dns_ms,
            connect: t.connect_ms,
            tls: t.tls_ms,
            ttfb: t.ttfb_ms,
            download: t.download_ms,
            total: resp.time_ms as f64,
            reused: t.connection_reused,
        },
        http_version: resp.http_version.clone(),
        request_url: request.url.clone(),
        final_url: resp.final_url.clone(),
        steps: out.result.steps.clone(),
        method: request.method.clone(),
        status: Some(resp.status),
        started_ms,
    };
    Ok(Resp {
        timeline: Some(Box::new(timeline)),
        status: resp.status,
        status_text: resp.status_text,
        size,
        time_ms: resp.time_ms,
        ready_doc: std::sync::Mutex::new(doc),
        headers,
        body: if build_doc { body } else { Body::default() },
        tests: out.result.tests,
        console,
        visualizer: out.visualizer,
        vars: Some(Box::new(out.variables)),
        sent,
    })
}

/// What a send of `request` in `env` runs with: the collection skeleton, the
/// request with the app-wide defaults applied (timeout, redirects, TLS
/// verify) and the engine options. Shared by [`execute`] and [`preview`], so
/// a preview shows exactly what Send transmits.
fn prepare_send(env: &Env, mut request: Request) -> (Arc<Collection>, Request, SendOptions) {
    crate::panels::app_settings::prefs::current().apply_to_request(&mut request);
    let collection = env.collection.clone().unwrap_or_else(|| {
        let mut c = empty_collection();
        c.root.auth = env.inherited_auth.clone();
        c.meta.auth = env.inherited_auth.clone();
        Arc::new(c)
    });
    let mut opts = send_options(env);
    opts.seed = env.seed;
    (collection, request, opts)
}

/// What Send would transmit for `request` in `env` (nothing is sent; the
/// pre-request scripts run only with `run_scripts`).
pub async fn preview(
    env: Env,
    request: Request,
    run_scripts: bool,
) -> rigel_engine::prepared::RequestPreview {
    let (collection, request, opts) = prepare_send(&env, request);
    rigel_engine::prepared::preview_one(
        &env.client,
        engines(),
        &collection,
        &env.path,
        &request,
        &opts,
        rigel_engine::prepared::PreviewOptions {
            run_pre_request: run_scripts,
        },
    )
    .await
}

/// The engine options of `env` (shared by sends and script-only runs).
fn send_options(env: &Env) -> SendOptions {
    SendOptions {
        environment: env.environment.clone(),
        environment_overrides: env.vars.environment.clone(),
        // Run values (extracted, set by scripts or by hand) beat the environment (ADR 0030).
        run_values: env.vars.local.clone(),
        base_dir: env.base_dir.clone(),
        allowed_outside_files: env.allowed_outside_files.clone(),
        interactive: false,
        run_scripts: env.run_scripts,
        trust: env.trust,
        tokens: Some(env.tokens.clone()),
        guard: env.guard.clone(),
        secret_resolver: env.secret_resolver.clone(),
        capture: env.capture.clone(),
        contract: crate::panels::spec::logic::contract::current(&env.base_dir),
        ..SendOptions::default()
    }
}

/// Scripts of a protocol item run on their own (the tab owns the connection).
pub struct ItemRun {
    /// Test results (`pm.test`).
    pub tests: Vec<TestResult>,
    /// A failed script or setup.
    pub error: Option<String>,
    /// Variables after the scripts ran (environment and run values they set).
    pub variables: Option<VariableScopes>,
}

/// Run one stage of a protocol item's scripts (see [`rigel_engine::ItemStage`]).
pub async fn run_item_stage(env: Env, request: Request, stage: rigel_engine::ItemStage) -> ItemRun {
    let collection = env.collection.clone().unwrap_or_else(|| {
        let mut c = empty_collection();
        c.root.auth = env.inherited_auth.clone();
        c.meta.auth = env.inherited_auth.clone();
        Arc::new(c)
    });
    let mut opts = send_options(&env);
    let hubs = Hubs::of(&env);
    hubs.apply(&mut opts);
    let out = rigel_engine::send_item_stage(
        &env.client,
        engines(),
        &collection,
        &env.path,
        &request,
        &opts,
        stage,
    )
    .await;
    hubs.close().await;
    match out {
        Ok(out) => ItemRun {
            tests: out.result.tests,
            error: out.result.error,
            variables: Some(out.variables),
        },
        Err(e) => ItemRun {
            tests: Vec::new(),
            error: Some(e.to_string()),
            variables: None,
        },
    }
}

fn empty_collection() -> Collection {
    rigel_import::empty_collection("")
}

/// A collection holding only the folder chain above `request_path` (their
/// auth and scripts) plus the collection's own meta: everything `send_one`
/// reads, without loading the whole tree. A handful of small files.
pub fn skeleton(root: &Path, request_path: Option<&str>) -> Collection {
    let mut c = empty_collection();
    if let Some(meta) = std::fs::read_to_string(root.join(rigel_model::fs::COLLECTION_FILE))
        .ok()
        .and_then(|t| toml::from_str::<rigel_model::CollectionMeta>(&t).ok())
    {
        c.root.name = meta.name.clone();
        c.root.auth = meta.auth.clone();
        c.root.scripts = meta.scripts.clone();
        c.meta = meta;
    }
    let Some(p) = request_path else { return c };
    let parts: Vec<&str> = p.split('/').collect();
    let mut dir = root.to_path_buf();
    let mut rel = String::new();
    let mut chain: Vec<Folder> = Vec::new();
    for seg in &parts[..parts.len().saturating_sub(1)] {
        dir.push(seg);
        if !rel.is_empty() {
            rel.push('/');
        }
        rel.push_str(seg);
        let fm: rigel_model::FolderMeta =
            std::fs::read_to_string(dir.join(rigel_model::fs::FOLDER_FILE))
                .ok()
                .and_then(|t| toml::from_str(&t).ok())
                .unwrap_or_default();
        chain.push(Folder {
            name: fm.name.unwrap_or_else(|| (*seg).to_owned()),
            seq: fm.seq,
            path: rel.clone(),
            auth: fm.auth,
            scripts: fm.scripts,
            items: vec![],
        });
    }
    // Nest innermost first so each folder owns the next.
    let mut inner: Option<Folder> = None;
    for mut f in chain.into_iter().rev() {
        if let Some(child) = inner.take() {
            f.items.push(rigel_model::Item::Folder(child));
        }
        inner = Some(f);
    }
    if let Some(f) = inner {
        c.root.items.push(rigel_model::Item::Folder(f));
    }
    c
}

/// Collection-level context read from `rigel.toml` and the `folder.toml`
/// chain (cheap: a handful of small files, no full collection load).
pub struct Context {
    /// Nearest non-inherit auth from the collection or an ancestor folder.
    pub auth: Auth,
    /// Folder chain with auth and scripts, for `send_one`.
    pub collection: Arc<Collection>,
}

/// Read the collection context for the request at `request_path`.
pub fn read_context(root: &Path, request_path: Option<&str>) -> Context {
    let meta: Option<rigel_model::CollectionMeta> =
        std::fs::read_to_string(root.join(rigel_model::fs::COLLECTION_FILE))
            .ok()
            .and_then(|t| toml::from_str(&t).ok());
    let mut auth = meta.as_ref().map(|m| m.auth.clone()).unwrap_or(Auth::None);
    if let Some(p) = request_path {
        let mut dir = root.to_path_buf();
        let parts: Vec<&str> = p.split('/').collect();
        for seg in &parts[..parts.len().saturating_sub(1)] {
            dir.push(seg);
            let fm: Option<rigel_model::FolderMeta> =
                std::fs::read_to_string(dir.join(rigel_model::fs::FOLDER_FILE))
                    .ok()
                    .and_then(|t| toml::from_str(&t).ok());
            if let Some(fm) = fm
                && !fm.auth.is_inherit()
            {
                auth = fm.auth;
            }
        }
    }
    if auth.is_inherit() {
        auth = Auth::None;
    }
    Context {
        auth,
        collection: Arc::new(skeleton(root, request_path)),
    }
}

/// Handle to cancel an in-flight request (and watch its progress).
pub struct Cancel(
    tokio::sync::oneshot::Sender<()>,
    Arc<rigel_engine::spool::Progress>,
);

impl Cancel {
    /// Abort the request: the send's future is dropped, which closes the
    /// connection and deletes a partly spooled body.
    pub fn cancel(self) {
        let _ = self.0.send(());
    }

    /// Live progress of the send (bytes sent and received, first page).
    pub fn progress(&self) -> Arc<rigel_engine::spool::Progress> {
        self.1.clone()
    }
}

/// Run a request on the runtime. `setup` runs on a worker thread and builds
/// the execution environment (it may read files). The engine's `prepare`
/// future is not `Send`, so it is driven by `block_on` on a blocking thread.
pub fn spawn(
    setup: impl FnOnce() -> Env + Send + 'static,
    request: Request,
    build_doc: bool,
) -> (tokio::task::JoinHandle<Result<Resp, Failed>>, Cancel) {
    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
    let progress = rigel_engine::spool::Progress::new();
    let p = progress.clone();
    let handle = runtime().spawn_blocking(move || {
        let env = setup();
        tokio::runtime::Handle::current().block_on(async move {
            tokio::select! {
                r = execute_with(env, request, build_doc, Some(p)) => r,
                _ = &mut rx => Err(Failed::from("Cancelled".to_owned())),
            }
        })
    });
    (handle, Cancel(tx, progress))
}

/// "Get new token" for an OAuth 2.0 request: resolve its effective auth with
/// the same variables, defaults and collection chain as Send, run the grant
/// (browser login allowed) and store the token in `env.tokens`, scoped to
/// the collection, where the next Send finds and refreshes it.
pub fn fetch_oauth_token(
    setup: impl FnOnce() -> Env + Send + 'static,
    request: Request,
) -> tokio::task::JoinHandle<Result<rigel_engine::auth::oauth2::NewToken, String>> {
    runtime().spawn_blocking(move || {
        let env = setup();
        let (collection, request, mut opts) = prepare_send(&env, request);
        opts.interactive = true;
        tokio::runtime::Handle::current().block_on(rigel_engine::prepared::fetch_oauth2_token(
            &env.client,
            &collection,
            &env.path,
            &request,
            &opts,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::fs::{save_collection_meta, save_folder_meta};
    use rigel_model::{CollectionMeta, FolderMeta, Item, Script, ScriptLang, Scripts};

    fn script(code: &str) -> Option<Script> {
        Some(Script {
            lang: ScriptLang::Js,
            code: code.into(),
        })
    }

    #[test]
    fn skeleton_has_folder_chain_with_auth_and_scripts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        save_collection_meta(
            root,
            &CollectionMeta {
                network: Default::default(),
                name: "C".into(),
                format: 1,
                description: None,
                auth: Auth::Bearer {
                    token: "root".into(),
                },
                scripts: Scripts::default(),
                git: Default::default(),
            },
        )
        .unwrap();
        save_folder_meta(
            &root.join("a/b"),
            &FolderMeta {
                name: Some("B".into()),
                scripts: Scripts {
                    pre_request: script("1"),
                    tests: None,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        let c = skeleton(root, Some("a/b/x.req.toml"));
        assert_eq!(
            c.root.auth,
            Auth::Bearer {
                token: "root".into()
            }
        );
        let Item::Folder(a) = &c.root.items[0] else {
            panic!("folder a")
        };
        assert_eq!((a.name.as_str(), a.path.as_str()), ("a", "a"));
        let Item::Folder(b) = &a.items[0] else {
            panic!("folder b")
        };
        assert_eq!((b.name.as_str(), b.path.as_str()), ("B", "a/b"));
        assert!(b.scripts.pre_request.is_some());
        // The engine finds the same chain by path.
        assert_eq!(
            read_context(root, Some("a/b/x.req.toml")).collection,
            c.into()
        );
    }

    #[test]
    fn hubs_follow_trust_and_production() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join(rigel_model::fs::COLLECTION_FILE),
            "name = \"x\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("connections/databases")).unwrap();
        std::fs::create_dir_all(root.join("connections/messaging")).unwrap();
        std::fs::write(
            root.join("connections/messaging/bus.toml"),
            "kind = \"redis\"\nurl = \"redis://127.0.0.1:1\"\n",
        )
        .unwrap();
        let env = |name: &str, color: Option<&str>| rigel_model::Environment {
            name: name.to_owned(),
            color: color.map(str::to_owned),
            ..Default::default()
        };
        runtime().block_on(async {
            let vars = VariableScopes::default();
            // Restricted: nothing (SEC-08).
            let h = Hubs::new(
                root,
                None,
                vars.clone(),
                rigel_engine::Trust::Restricted,
                None,
            );
            assert!(h.db.is_none() && h.messages.is_none());
            // Not a collection: nothing.
            let h = Hubs::new(
                &root.join("connections/databases"),
                None,
                vars.clone(),
                rigel_engine::Trust::Full,
                None,
            );
            assert!(h.messages.is_none());
            let publish = serde_json::json!({
                "op": "publish", "source": "redis:channel:c", "connection": "bus", "value": "x"
            });
            // Production (red): a script's publish is refused, naming production.
            let red = env("live", Some("red"));
            let h = Hubs::new(
                root,
                Some(&red),
                vars.clone(),
                rigel_engine::Trust::Full,
                None,
            );
            assert!(h.db.is_some());
            let e = h
                .messages
                .as_ref()
                .unwrap()
                .run(publish.clone(), std::time::Duration::from_secs(2))
                .await
                .unwrap_err();
            assert!(format!("{e:#}").contains("production"), "{e:#}");
            // Not production: the publish goes on (and fails to connect to port 1).
            let dev = env("dev", None);
            let h = Hubs::new(root, Some(&dev), vars, rigel_engine::Trust::Full, None);
            let e = h
                .messages
                .as_ref()
                .unwrap()
                .run(publish, std::time::Duration::from_secs(2))
                .await
                .unwrap_err();
            assert!(!format!("{e:#}").contains("production"), "{e:#}");
            h.close().await;
        });
    }

    #[test]
    fn run_options_get_hubs_for_a_project_with_connections() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join(rigel_model::fs::COLLECTION_FILE),
            "name = \"x\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("connections/databases")).unwrap();
        std::fs::create_dir_all(root.join("connections/messaging")).unwrap();
        std::fs::write(
            root.join("connections/databases/d.toml"),
            "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = 1\ndatabase = \"x\"\nuser = \"u\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("connections/messaging/bus.toml"),
            "kind = \"redis\"\nurl = \"redis://127.0.0.1:1\"\n",
        )
        .unwrap();
        runtime().block_on(async {
            // What the Runner panel, the Runs window and Send all call.
            let mut opts = rigel_engine::RunOptions {
                trust: rigel_engine::Trust::Full,
                ..Default::default()
            };
            let h = Hubs::attach_run(root, &mut opts);
            assert!(opts.db.is_some() && opts.messages.is_some());
            h.close().await;
            // Restricted: none.
            let mut opts = rigel_engine::RunOptions {
                trust: rigel_engine::Trust::Restricted,
                ..Default::default()
            };
            Hubs::attach_run(root, &mut opts);
            assert!(opts.db.is_none() && opts.messages.is_none());
        });
    }

    /// BUG-014: the same `kind = "db"` item passes through Send and through the Runner
    /// panel's option path (`attach_run`), both with the connection's hub attached.
    #[test]
    fn a_db_item_passes_through_send_and_the_runner_alike() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        crate::test_project::make_bare(root);
        std::fs::write(
            root.join(rigel_model::fs::COLLECTION_FILE),
            "name = \"x\"\nformat = 1\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("connections/databases")).unwrap();
        std::fs::create_dir_all(root.join("connections/messaging")).unwrap();
        std::fs::write(
            root.join("connections/databases/seed.toml"),
            "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("connections/messaging/bus.toml"),
            "kind = \"redis\"\nurl = \"redis://127.0.0.1:1\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("one.req.toml"),
            "name = \"One\"\nkind = \"db\"\n\n[db]\nconnection = \"seed\"\nsql = \"SELECT 1 AS n\"\n\n\
             [scripts.tests]\nlang = \"js\"\ncode = \"pm.test('one row', () => pm.expect(pm.response.json().rows.length).to.equal(1))\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("msg.req.toml"),
            "name = \"Msg\"\nkind = \"message\"\n\n[message]\nsource = \"redis:chan\"\nconnection = \"bus\"\n",
        )
        .unwrap();
        let collection = Arc::new(rigel_model::fs::load_collection(root).unwrap());
        let one = collection
            .flatten()
            .into_iter()
            .map(|(_, r)| r)
            .find(|r| r.path == "one.req.toml")
            .expect("the db item")
            .clone();

        runtime().block_on(async {
            // Send path.
            let env = Env {
                client: HttpClient::new(None),
                tokens: Arc::new(TokenCache::default()),
                vars: VariableScopes::default(),
                base_dir: root.to_path_buf(),
                inherited_auth: Auth::None,
                allowed_outside_files: Default::default(),
                collection: Some(collection.clone()),
                path: one.path.clone(),
                run_scripts: true,
                trust: rigel_engine::Trust::Full,
                environment: None,
                guard: None,
                secret_resolver: None,
                capture: None,
                seed: None,
                netlog_key: None,
            };
            let send_hubs = Hubs::of(&env);
            assert!(send_hubs.db.is_some() && send_hubs.messages.is_some());
            send_hubs.close().await;
            let sent = execute(env, one.request.clone(), false)
                .await
                .unwrap_or_else(|f| panic!("send failed: {}", f.message));
            assert!(
                !sent.tests.is_empty() && sent.tests.iter().all(|t| t.error.is_none()),
                "{:?}",
                sent.tests
            );

            // Runner path: the options the Runner panel builds, with the hubs attached.
            // Built as the Runner panel builds them.
            let cfg = crate::panels::runner::model::RunConfig {
                only: Some("one.req.toml".into()),
                ..Default::default()
            };
            let mut opts = cfg.to_options(&collection, Vec::new(), root, rigel_engine::Trust::Full);
            let hubs = Hubs::attach_run(root, &mut opts);
            // The db hub and the messaging hub (a `kind = "message"` item needs it).
            assert!(opts.db.is_some() && opts.messages.is_some());
            let runner = rigel_engine::Runner::new(HttpClient::new(None), Engines::default());
            let summary = runner.run(&collection, &opts, |_| {}).await;
            hubs.close().await;
            assert_eq!(summary.results.len(), 1, "{:?}", summary.results);
            let r = &summary.results[0];
            assert!(r.error.is_none(), "{:?}", r.error);
            assert!(
                !r.tests.is_empty()
                    && r.tests
                        .iter()
                        .all(|t| t.status == rigel_script::TestStatus::Passed),
                "{:?}",
                r.tests
            );
        });
    }

    #[test]
    fn skeleton_without_collection_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let c = skeleton(dir.path(), None);
        assert!(c.root.items.is_empty());
    }

    /// A send to the in-process demo server with `token` and `id` set.
    #[cfg(feature = "python")]
    fn send_demo(request: Request) -> Result<Resp, Failed> {
        let dir = tempfile::tempdir().unwrap();
        let (listener, port) = crate::demo_server::bind().unwrap();
        runtime().spawn(crate::demo_server::serve(listener));
        let mut vars = VariableScopes::default();
        vars.environment
            .insert("base".into(), format!("http://127.0.0.1:{port}"));
        vars.environment.insert("id".into(), "7".into());
        vars.environment
            .insert("token".into(), "tok-secret-123".into());
        let env = Env {
            client: HttpClient::new(None),
            tokens: Arc::new(TokenCache::default()),
            vars,
            base_dir: dir.path().to_path_buf(),
            inherited_auth: Auth::None,
            allowed_outside_files: Default::default(),
            collection: None,
            path: String::new(),
            run_scripts: true,
            trust: rigel_engine::Trust::Full,
            environment: None,
            guard: None,
            secret_resolver: None,
            capture: None,
            seed: None,
            netlog_key: None,
        };
        runtime().block_on(execute(env, request, true))
    }

    #[cfg(feature = "python")]
    fn py(code: &str) -> Option<Script> {
        Some(Script {
            lang: ScriptLang::Python,
            code: code.into(),
        })
    }

    #[cfg(feature = "python")]
    #[test]
    fn print_shows_in_output_and_request_tab_shows_what_was_sent() {
        use crate::panels::response::output;
        let mut r = Request::new("u", "GET", "{{base}}/users/{{id}}");
        r.auth = Auth::Bearer {
            token: "{{token}}".into(),
        };
        r.scripts.pre_request = py("print('hello from pre', 1 + 1)");
        r.scripts.tests = py("print('status', pm.response.code)");
        let resp = send_demo(r).unwrap();
        let groups = output::groups(&resp.console);
        let titles: Vec<&str> = groups.iter().map(|g| g.title.as_str()).collect();
        assert_eq!(titles, ["Request · Pre-request", "Request · Tests"]);
        assert_eq!(groups[0].lines[0].message, "hello from pre 2");
        assert_eq!(groups[1].lines[0].message, "status 200");

        // The Request tab: the resolved URL, Authorization masked until revealed.
        let sent = resp.sent.as_deref().unwrap();
        assert_eq!(sent.request.method, "GET");
        assert!(
            sent.request.url.ends_with("/users/7"),
            "{}",
            sent.request.url
        );
        let auth = sent
            .request
            .headers
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case("authorization"))
            .unwrap();
        assert_eq!(auth.value, "Bearer tok-secret-123");
        assert_ne!(sent.header_value(&auth.key, &auth.value, false), auth.value);
        assert!(!sent.copy_text(false).contains("tok-secret-123"));
        assert_eq!(
            sent.header_value(&auth.key, &auth.value, true),
            "Bearer tok-secret-123"
        );
        assert!(sent.curl().contains("/users/7"));
    }

    #[cfg(feature = "python")]
    #[test]
    fn a_failing_script_keeps_its_output_and_traceback() {
        use crate::panels::response::output;
        let mut r = Request::new("u", "GET", "{{base}}/users/1");
        r.scripts.pre_request = py("print('before')\ndef f():\n    raise KeyError('id')\nf()\n");
        let failed = send_demo(r).err().unwrap();
        assert!(
            failed.message.starts_with("pre-request script:"),
            "{}",
            failed.message
        );
        let groups = output::groups(&failed.console);
        assert_eq!(groups.len(), 1, "{groups:?}");
        assert_eq!(groups[0].title, "Request · Pre-request");
        assert_eq!(groups[0].lines[0].message, "before");
        let err = &groups[0].lines[1];
        assert_eq!(err.level, "error");
        assert!(err.message.contains("KeyError"), "{}", err.message);
        assert!(err.message.contains("line 3, in f"), "{}", err.message);
    }
}
