//! The [`IntegrationService`] the runner calls: connection lookup, caching and dispatch.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rigel_script::IntegrationService;
use serde_json::Value;
use tokio::runtime::Handle;

use crate::browser::Browser;
use crate::config::{self, BROWSER_FILE, BrowserConfig, Context, OBSERVABILITY_DIR, STORAGE_DIR};
use crate::observability::Obs;
use crate::storage::S3;

/// Print credential warnings about a connection file (once per connection: callers cache).
fn warn_once(warnings: Vec<String>) {
    for w in warnings {
        eprintln!("{w}");
    }
}

/// Everything a run needs to know to serve `pm.storage`, `pm.logs`, `pm.traces`, `pm.browser`.
pub type Settings = Context;

/// Open connections of one run.
pub struct Integrations {
    ctx: Context,
    /// Folder holding `storage/` and `observability/`: the collection's own, or its
    /// project's `connections/` (ADR 0030).
    connections: std::path::PathBuf,
    handle: Handle,
    storage: Mutex<HashMap<String, Arc<S3>>>,
    obs: Mutex<HashMap<String, Arc<Obs>>>,
    browser_cfg: Result<BrowserConfig, String>,
    browser: tokio::sync::Mutex<Option<Browser>>,
}

impl std::fmt::Debug for Integrations {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Integrations")
            .field("ctx", &self.ctx)
            .finish()
    }
}

/// `<project>/connections` of the collection at `root`; outside a project a folder that
/// does not exist (nothing is configured).
fn connections_root(root: &Path) -> std::path::PathBuf {
    rigel_model::project::context_for(root).map_or_else(
        |_| root.join(rigel_model::project::CONNECTIONS_DIR),
        |c| c.connections_root,
    )
}

impl Integrations {
    /// Whether `root` has anything this service would serve (storage/, observability/, or an
    /// enabled browser.toml).
    pub fn configured(root: &Path) -> bool {
        let has_conns = rigel_model::project::context_for(root).is_ok_and(|c| {
            c.connection_dir(STORAGE_DIR).is_dir() || c.connection_dir(OBSERVABILITY_DIR).is_dir()
        });
        has_conns || root.join(BROWSER_FILE).is_file()
    }

    /// A service over `ctx` (`ctx.root` is the collection folder). Call inside a tokio
    /// runtime (scripts call back into it).
    pub fn new(ctx: Context) -> Arc<Self> {
        let browser_cfg = config::load_browser(&ctx.root);
        Arc::new(Self {
            connections: connections_root(&ctx.root),
            handle: Handle::current(),
            storage: Mutex::default(),
            obs: Mutex::default(),
            browser_cfg,
            browser: tokio::sync::Mutex::new(None),
            ctx,
        })
    }

    /// Stop the browser, if one was started.
    pub async fn close_all(&self) {
        if let Some(b) = self.browser.lock().await.take() {
            b.close().await;
        }
    }

    fn storage_for(&self, name: &str) -> Result<Arc<S3>, String> {
        if let Some(c) = self
            .storage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
        {
            return Ok(c.clone());
        }
        let (cfg, warnings) =
            config::load_storage_in(&self.connections, name, self.ctx.environment.as_deref())?;
        warn_once(warnings);
        let c = Arc::new(S3::new(&cfg, &self.ctx)?);
        self.storage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_owned(), c.clone());
        Ok(c)
    }

    fn obs_for(&self, name: &str) -> Result<Arc<Obs>, String> {
        if let Some(c) = self.obs.lock().unwrap_or_else(|e| e.into_inner()).get(name) {
            return Ok(c.clone());
        }
        let (cfg, warnings) = config::load_observability_in(
            &self.connections,
            name,
            self.ctx.environment.as_deref(),
        )?;
        warn_once(warnings);
        let c = Arc::new(Obs::new(&cfg, &self.ctx)?);
        self.obs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_owned(), c.clone());
        Ok(c)
    }

    /// Serve one call.
    pub async fn dispatch(
        &self,
        kind: &str,
        arg: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let conn = arg
            .get("conn")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let need_conn = || -> Result<(), String> {
            if conn.is_empty() {
                Err(format!("pm.{kind}: a connection name is required"))
            } else {
                Ok(())
            }
        };
        let per_call = arg
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .map_or(timeout, Duration::from_millis)
            .min(timeout);
        match kind {
            "storage" => {
                need_conn()?;
                self.storage_for(&conn)?
                    .run(&self.ctx, &arg, per_call)
                    .await
            }
            "logs" => {
                need_conn()?;
                self.obs_for(&conn)?.logs(&self.ctx, &arg, per_call).await
            }
            "traces" => {
                need_conn()?;
                self.obs_for(&conn)?.traces(&self.ctx, &arg, per_call).await
            }
            "browser" => {
                let mut cfg = self.browser_cfg.clone()?;
                // `{{variables}}` of the active environment work here like in every connection.
                if let Some(e) = cfg.executable.as_mut() {
                    *e = self.ctx.interp(e);
                }
                if !cfg.enabled {
                    return Err(
                        "pm.browser is not enabled for this collection (add `enabled = true` to browser.toml)"
                            .into(),
                    );
                }
                let op = arg.get("op").and_then(Value::as_str).unwrap_or("");
                let mut slot = self.browser.lock().await;
                if op == "close" {
                    if let Some(b) = slot.take() {
                        b.close().await;
                    }
                    return Ok(Value::Null);
                }
                if slot.is_none() {
                    if op != "open" {
                        return Err(format!(
                            "pm.browser.{op}: no page is open (call pm.browser.open(url) first)"
                        ));
                    }
                    *slot = Some(Browser::launch(&cfg).await?);
                }
                match slot.as_mut() {
                    Some(b) => b.run(&self.ctx, &arg, timeout).await,
                    None => Err("pm.browser: no browser".into()),
                }
            }
            other => Err(format!("unknown integration `{other}`")),
        }
    }
}

impl IntegrationService for Integrations {
    fn call(&self, kind: &str, arg: Value, timeout: Duration) -> Result<Value, String> {
        self.handle.block_on(self.dispatch(kind, arg, timeout))
    }
}
