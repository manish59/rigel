//! Request execution off the UI thread, on a shared tokio runtime.
//!
//! The pipeline mirrors `rigel_engine::runner` (interpolate, prepare, auth,
//! send with 401 challenge retry, shared cookie jar). `Runner::run` returns
//! only a summary (status, tests, console), not the response body, so the
//! viewer cannot use it today; scripts and the Tests view are wired when the
//! engine exposes a single-request API (see `docs/desktop.md`).

use std::path::Path;
use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use rigel_engine::HttpClient;
use rigel_engine::auth::{self, AuthContext, TokenCache};
use rigel_engine::http::{prepare, script_view};
use rigel_model::{Auth, Request};
use rigel_script::VariableScopes;

use crate::json::Doc;

/// Shared tokio runtime for the engine and the demo server.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap_or_else(|e| {
                eprintln!("cannot start async runtime: {e}");
                std::process::exit(1)
            })
    })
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
    /// Pretty (when JSON) indexed body.
    pub doc: Arc<Doc>,
    /// Response headers in order.
    pub headers: Vec<(String, String)>,
    /// The raw body, shared with the HTTP layer.
    pub body: Bytes,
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
    /// Variable scopes (globals, collection, environment).
    pub vars: VariableScopes,
    /// Collection root for file uploads.
    pub base_dir: std::path::PathBuf,
    /// Auth inherited from folders/collection when the request says inherit.
    pub inherited_auth: Auth,
    /// Permit file parts outside the collection (explicit opt-in).
    pub allow_outside_files: bool,
}

/// Prepare and send one request, then pretty-print and index the body on a
/// blocking thread.
pub async fn execute(env: Env, request: Request, build_doc: bool) -> Result<Resp, String> {
    let view = script_view(&request);
    let effective = if request.auth.is_inherit() {
        env.inherited_auth.clone()
    } else {
        request.auth.clone()
    };
    let (mut prepared, _display) = prepare(
        &request,
        &view,
        &effective,
        &env.vars,
        Path::new(&env.base_dir),
        env.allow_outside_files,
    )
    .await
    .map_err(|e| e.to_string())?;
    let resolved = auth::resolve(&effective, &env.vars);
    let ctx = AuthContext {
        http: &env.client,
        tokens: &env.tokens,
        interactive: false,
    };
    auth::apply(&resolved, &mut prepared, &ctx)
        .await
        .map_err(|e| e.to_string())?;
    let mut resp = env
        .client
        .send(&prepared, &request.settings)
        .await
        .map_err(|e| e.to_string())?;
    if resp.status == 401
        && let Ok(Some(retry)) = auth::challenge(&resolved, &prepared, &resp, &ctx).await
        && let Ok(r) = env.client.send(&retry, &request.settings).await
    {
        resp = r;
    }
    let looks_json = resp
        .header("content-type")
        .is_some_and(|c| c.contains("json"));
    let headers = resp
        .headers
        .iter()
        .map(|h| (h.key.clone(), h.value.clone()))
        .collect();
    let size = resp.body.len() as u64;
    let body = resp.body.clone();
    let doc = if build_doc {
        let b = resp.body.to_vec();
        tokio::task::spawn_blocking(move || Doc::build(b, looks_json))
            .await
            .map_err(|e| e.to_string())?
    } else {
        Doc::build(Vec::new(), false)
    };
    Ok(Resp {
        status: resp.status,
        status_text: resp.status_text.clone(),
        size,
        time_ms: resp.timing.total_ms,
        doc,
        headers,
        body: if build_doc { body } else { Bytes::new() },
    })
}

/// Collection-level context read from `rigel.toml` and the `folder.toml`
/// chain (cheap: a handful of small files, no full collection load).
pub struct Context {
    /// Collection variables.
    pub variables: Vec<rigel_model::Variable>,
    /// Nearest non-inherit auth from the collection or an ancestor folder.
    pub auth: Auth,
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
        variables: meta.map(|m| m.variables).unwrap_or_default(),
        auth,
    }
}

/// Handle to cancel an in-flight request.
pub struct Cancel(tokio::sync::oneshot::Sender<()>);

impl Cancel {
    /// Abort the request.
    pub fn cancel(self) {
        let _ = self.0.send(());
    }
}

/// Run a request on the runtime. `setup` runs on a worker thread and builds
/// the execution environment (it may read files). The engine's `prepare`
/// future is not `Send`, so it is driven by `block_on` on a blocking thread.
pub fn spawn(
    setup: impl FnOnce() -> Env + Send + 'static,
    request: Request,
    build_doc: bool,
) -> (tokio::task::JoinHandle<Result<Resp, String>>, Cancel) {
    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
    let handle = runtime().spawn_blocking(move || {
        let env = setup();
        tokio::runtime::Handle::current().block_on(async move {
            tokio::select! {
                r = execute(env, request, build_doc) => r,
                _ = &mut rx => Err("Cancelled".to_owned()),
            }
        })
    });
    (handle, Cancel(tx))
}
