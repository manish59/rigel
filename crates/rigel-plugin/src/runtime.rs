//! The wasmtime host: engine, per-call limits, capability-checked host functions.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{
    Config, Engine, Store, StoreContextMut, StoreLimits, StoreLimitsBuilder, UpdateDeadline,
};
use wasmtime_wasi::clocks::HostWallClock;
use wasmtime_wasi::{DirPerms, FilePerms, WasiCtx, WasiCtxView, WasiView};

use crate::error::PluginError;
use crate::manifest::Capabilities;

/// Epoch tick length. Wall-clock limits are accurate to about this much.
const TICK: Duration = Duration::from_millis(10);
/// Largest HTTP response body a plugin can receive.
const MAX_HTTP_BODY: usize = 8 * 1024 * 1024;

mod w_db {
    wasmtime::component::bindgen!({ path: "wit", world: "database-driver" });
}
mod w_imp {
    wasmtime::component::bindgen!({ path: "wit", world: "import-format" });
}
mod w_auth {
    wasmtime::component::bindgen!({ path: "wit", world: "auth" });
}
mod w_script {
    wasmtime::component::bindgen!({ path: "wit", world: "script-functions" });
}

pub(crate) use w_auth::Auth as AuthBindings;
pub(crate) use w_db::DatabaseDriver as DbBindings;
pub(crate) use w_imp::ImportFormat as ImporterBindings;
pub(crate) use w_script::ScriptFunctions as ScriptBindings;

/// Resource limits applied to every call into a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Wasm "fuel" (roughly one unit per instruction) per call.
    pub fuel: u64,
    /// Wall-clock time per call, host functions included.
    pub wall: Duration,
    /// Linear memory cap in bytes.
    pub memory: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            fuel: 20_000_000_000,
            wall: Duration::from_secs(30),
            memory: 256 * 1024 * 1024,
        }
    }
}

type HttpOut = (u16, Vec<(String, String)>, Vec<u8>);

/// Source of secret values for the `secrets` capability.
pub type SecretProvider = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Wall clock that always reads the epoch (used when `time` is not granted).
struct FrozenClock;

impl HostWallClock for FrozenClock {
    fn resolution(&self) -> Duration {
        Duration::from_secs(1)
    }
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}

/// Per-instance host state.
pub struct HostState {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    caps: Capabilities,
    secrets: SecretProvider,
    plugin_id: String,
    pub(crate) cancel: Arc<AtomicBool>,
    deadline: Option<Instant>,
}

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// The process-wide engine plus its epoch ticker thread.
pub struct Runtime {
    engine: Engine,
}

impl Runtime {
    /// The shared runtime (created on first use).
    pub fn global() -> Result<&'static Runtime, PluginError> {
        static RT: OnceLock<Result<Runtime, String>> = OnceLock::new();
        RT.get_or_init(|| {
            let mut cfg = Config::new();
            cfg.consume_fuel(true);
            cfg.epoch_interruption(true);
            cfg.wasm_component_model(true);
            let engine = Engine::new(&cfg).map_err(|e| e.to_string())?;
            let weak = engine.weak();
            std::thread::Builder::new()
                .name("rigel-plugin-epoch".into())
                .spawn(move || {
                    while let Some(e) = weak.upgrade() {
                        std::thread::sleep(TICK);
                        e.increment_epoch();
                    }
                })
                .map_err(|e| e.to_string())?;
            Ok(Runtime { engine })
        })
        .as_ref()
        .map_err(|e| PluginError::Load {
            id: "<runtime>".into(),
            message: e.clone(),
        })
    }

    /// Compile a component.
    pub fn compile(&self, id: &str, wasm: &[u8]) -> Result<Component, PluginError> {
        Component::new(&self.engine, wasm).map_err(|e| PluginError::Load {
            id: id.into(),
            message: format!("{e:#}"),
        })
    }

    pub(crate) fn engine(&self) -> &Engine {
        &self.engine
    }
}

/// A compiled plugin, pre-linked for its kind.
pub(crate) enum Prepared {
    Db(w_db::DatabaseDriverPre<HostState>),
    Importer(w_imp::ImportFormatPre<HostState>),
    Auth(w_auth::AuthPre<HostState>),
    Script(w_script::ScriptFunctionsPre<HostState>),
}

macro_rules! impl_host {
    ($m:ident) => {
        impl $m::rigel::plugin::host::Host for HostState {
            fn http(
                &mut self,
                req: $m::rigel::plugin::host::HttpRequest,
            ) -> Result<$m::rigel::plugin::host::HttpResponse, String> {
                let (status, headers, body) =
                    self.do_http(&req.method, &req.url, req.headers, req.body)?;
                Ok($m::rigel::plugin::host::HttpResponse {
                    status,
                    headers,
                    body,
                })
            }
            fn secret(&mut self, name: String) -> Result<String, String> {
                self.do_secret(&name)
            }
            fn now_ms(&mut self) -> Result<u64, String> {
                self.do_now()
            }
            fn random_bytes(&mut self, len: u32) -> Result<Vec<u8>, String> {
                self.do_random(len)
            }
            fn log(&mut self, message: String) {
                eprintln!("[plugin {}] {message}", self.plugin_id);
            }
        }
    };
}
impl_host!(w_db);
impl_host!(w_imp);
impl_host!(w_auth);
impl_host!(w_script);

fn http_client() -> Result<&'static reqwest::Client, String> {
    static C: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn io_runtime() -> &'static tokio::runtime::Runtime {
    static R: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    R.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("rigel-plugin-io")
            .enable_all()
            .build()
            .expect("tokio runtime for plugin I/O")
    })
}

impl HostState {
    fn do_http(
        &mut self,
        method: &str,
        url: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<HttpOut, String> {
        let parsed = url::Url::parse(url).map_err(|e| format!("bad url: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(format!("scheme `{}` is not allowed", parsed.scheme()));
        }
        let host = parsed.host_str().ok_or("url has no host")?;
        if !self.caps.allows_host(host) {
            return Err(format!(
                "network access to `{host}` is not granted to plugin `{}`",
                self.plugin_id
            ));
        }
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
        let client = http_client()?;
        let mut rb = client.request(method, parsed);
        for (k, v) in headers {
            rb = rb.header(k, v);
        }
        if !body.is_empty() {
            rb = rb.body(body);
        }
        let remaining = self.deadline.map_or(Duration::from_secs(15), |d| {
            d.saturating_duration_since(Instant::now())
        });
        io_runtime().block_on(async move {
            let fut = async {
                let mut resp = rb.send().await.map_err(|e| e.to_string())?;
                let status = resp.status().as_u16();
                let headers = resp
                    .headers()
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.to_string(),
                            String::from_utf8_lossy(v.as_bytes()).into_owned(),
                        )
                    })
                    .collect();
                let mut out = Vec::new();
                while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
                    if out.len() + chunk.len() > MAX_HTTP_BODY {
                        return Err("response body too large".to_string());
                    }
                    out.extend_from_slice(&chunk);
                }
                Ok((status, headers, out))
            };
            tokio::time::timeout(remaining, fut)
                .await
                .map_err(|_| "request timed out".to_string())?
        })
    }

    fn do_secret(&mut self, name: &str) -> Result<String, String> {
        if !self.caps.secrets.iter().any(|s| s == name) {
            return Err(format!(
                "secret `{name}` is not granted to plugin `{}`",
                self.plugin_id
            ));
        }
        (self.secrets)(name).ok_or_else(|| format!("secret `{name}` is not set"))
    }

    fn do_now(&mut self) -> Result<u64, String> {
        if !self.caps.time {
            return Err(format!(
                "time is not granted to plugin `{}`",
                self.plugin_id
            ));
        }
        let d = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?;
        Ok(d.as_millis() as u64)
    }

    fn do_random(&mut self, len: u32) -> Result<Vec<u8>, String> {
        if !self.caps.random {
            return Err(format!(
                "random is not granted to plugin `{}`",
                self.plugin_id
            ));
        }
        if len > 1 << 20 {
            return Err("at most 1 MiB of random bytes per call".into());
        }
        let mut buf = vec![0u8; len as usize];
        getrandom::fill(&mut buf).map_err(|e| e.to_string())?;
        Ok(buf)
    }
}

/// A running plugin instance (its own store, memory and handles).
pub(crate) struct Instance<B> {
    pub(crate) store: Store<HostState>,
    pub(crate) bindings: B,
    pub(crate) id: String,
    pub(crate) limits: Limits,
    pub(crate) cancel: Arc<AtomicBool>,
    poisoned: bool,
}

static INSTANCE_SEQ: AtomicU64 = AtomicU64::new(0);

fn build_store(
    rt: &Runtime,
    id: &str,
    caps: &Capabilities,
    limits: Limits,
    secrets: SecretProvider,
) -> Result<Store<HostState>, PluginError> {
    let mut b = WasiCtx::builder();
    // No args, no inherited stdio, no sockets (denied by default), no preopens.
    for name in &caps.env {
        if let Ok(v) = std::env::var(name) {
            b.env(name, v);
        }
    }
    if let Some(fs) = &caps.filesystem
        && let Some(dir) = &fs.dir
    {
        let (d, f) = if fs.write {
            (DirPerms::all(), FilePerms::all())
        } else {
            (DirPerms::READ, FilePerms::READ)
        };
        b.preopened_dir(dir, ".", d, f)
            .map_err(|e| PluginError::Load {
                id: id.into(),
                message: format!("cannot open granted directory {}: {e}", dir.display()),
            })?;
    }
    if !caps.time {
        b.wall_clock(FrozenClock);
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let state = HostState {
        wasi: b.build(),
        table: ResourceTable::new(),
        limits: StoreLimitsBuilder::new()
            .memory_size(limits.memory)
            .instances(8)
            .tables(8)
            .memories(8)
            .trap_on_grow_failure(true)
            .build(),
        caps: caps.clone(),
        secrets,
        plugin_id: id.into(),
        cancel,
        deadline: None,
    };
    let mut store = Store::new(rt.engine(), state);
    store.limiter(|s| &mut s.limits);
    store.epoch_deadline_callback(|ctx: StoreContextMut<'_, HostState>| {
        let s = ctx.data();
        if s.cancel.load(Ordering::Relaxed) {
            return Err(wasmtime::Error::msg("cancelled"));
        }
        if s.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(wasmtime::Error::msg("wall-clock limit exceeded"));
        }
        Ok(UpdateDeadline::Continue(1))
    });
    Ok(store)
}

impl Prepared {
    /// Build the linker for `kind`, instantiate-pre the component.
    pub(crate) fn new(
        rt: &Runtime,
        id: &str,
        kind: crate::manifest::Kind,
        component: &Component,
    ) -> Result<Prepared, PluginError> {
        use crate::manifest::Kind;
        let err = |e: wasmtime::Error| PluginError::Load {
            id: id.into(),
            message: format!("{e:#}"),
        };
        let mut linker: Linker<HostState> = Linker::new(rt.engine());
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(err)?;
        match kind {
            Kind::Database => {
                w_db::DatabaseDriver::add_to_linker::<HostState, HasSelf<HostState>>(
                    &mut linker,
                    |s| s,
                )
                .map_err(err)?;
                let pre = linker.instantiate_pre(component).map_err(err)?;
                Ok(Prepared::Db(
                    w_db::DatabaseDriverPre::new(pre).map_err(err)?,
                ))
            }
            Kind::Importer => {
                w_imp::ImportFormat::add_to_linker::<HostState, HasSelf<HostState>>(
                    &mut linker,
                    |s| s,
                )
                .map_err(err)?;
                let pre = linker.instantiate_pre(component).map_err(err)?;
                Ok(Prepared::Importer(
                    w_imp::ImportFormatPre::new(pre).map_err(err)?,
                ))
            }
            Kind::Auth => {
                w_auth::Auth::add_to_linker::<HostState, HasSelf<HostState>>(&mut linker, |s| s)
                    .map_err(err)?;
                let pre = linker.instantiate_pre(component).map_err(err)?;
                Ok(Prepared::Auth(w_auth::AuthPre::new(pre).map_err(err)?))
            }
            Kind::Script => {
                w_script::ScriptFunctions::add_to_linker::<HostState, HasSelf<HostState>>(
                    &mut linker,
                    |s| s,
                )
                .map_err(err)?;
                let pre = linker.instantiate_pre(component).map_err(err)?;
                Ok(Prepared::Script(
                    w_script::ScriptFunctionsPre::new(pre).map_err(err)?,
                ))
            }
        }
    }
}

macro_rules! instantiate_fn {
    ($name:ident, $pre:ty, $bind:ty) => {
        pub(crate) fn $name(
            pre: &$pre,
            id: &str,
            caps: &Capabilities,
            limits: Limits,
            secrets: SecretProvider,
        ) -> Result<Instance<$bind>, PluginError> {
            let rt = Runtime::global()?;
            let mut store = build_store(rt, id, caps, limits, secrets)?;
            let cancel = store.data().cancel.clone();
            arm(&mut store, limits);
            let bindings = pre.instantiate(&mut store).map_err(|e| PluginError::Trap {
                id: id.into(),
                message: format!("instantiate: {e:#}"),
            })?;
            INSTANCE_SEQ.fetch_add(1, Ordering::Relaxed);
            Ok(Instance {
                store,
                bindings,
                id: id.into(),
                limits,
                cancel,
                poisoned: false,
            })
        }
    };
}

instantiate_fn!(
    instantiate_db,
    w_db::DatabaseDriverPre<HostState>,
    DbBindings
);
instantiate_fn!(
    instantiate_importer,
    w_imp::ImportFormatPre<HostState>,
    ImporterBindings
);
instantiate_fn!(instantiate_auth, w_auth::AuthPre<HostState>, AuthBindings);
instantiate_fn!(
    instantiate_script,
    w_script::ScriptFunctionsPre<HostState>,
    ScriptBindings
);

fn arm(store: &mut Store<HostState>, limits: Limits) {
    let _ = store.set_fuel(limits.fuel);
    store.data_mut().deadline = Some(Instant::now() + limits.wall);
    store.set_epoch_deadline(1);
}

impl<B> Instance<B> {
    /// Run one guest call under fresh fuel and wall-clock budgets.
    ///
    /// A trap, fuel exhaustion, timeout or memory-cap hit is returned as
    /// [`PluginError::Trap`] and poisons the instance (later calls fail fast).
    pub(crate) fn call<T>(
        &mut self,
        f: impl FnOnce(&B, &mut Store<HostState>) -> wasmtime::Result<T>,
    ) -> Result<T, PluginError> {
        if self.poisoned {
            return Err(PluginError::Trap {
                id: self.id.clone(),
                message: "instance is unusable after an earlier failure; reconnect".into(),
            });
        }
        self.cancel.store(false, Ordering::Relaxed);
        arm(&mut self.store, self.limits);
        match f(&self.bindings, &mut self.store) {
            Ok(v) => Ok(v),
            Err(e) => {
                self.poisoned = true;
                let mut msg = format!("{e:#}");
                if msg.contains("all fuel consumed") {
                    msg = "fuel limit exceeded (possible infinite loop)".into();
                }
                Err(PluginError::Trap {
                    id: self.id.clone(),
                    message: msg,
                })
            }
        }
    }
}

/// Map a guest `Result<T, String>` into [`PluginError::Guest`].
pub(crate) fn guest<T>(id: &str, r: Result<T, String>) -> Result<T, PluginError> {
    r.map_err(|message| PluginError::Guest {
        id: id.into(),
        message,
    })
}
