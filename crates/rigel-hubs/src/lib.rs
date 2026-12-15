//! The `pm.db` and `pm.messages` backends of a run, shared by `rigel run`/`send`/`test` and
//! the desktop app (sends, the runner, Runs): one engine for code-first and visual tests.
//!
//! [`build_hubs`] opens nothing up front: connections open lazily on first use, once per
//! run, and [`db::DbHub::close_all`] / [`messages::MessageHub::close_all`] close them at the
//! end. Production rules are the same everywhere: a connection is read-only in a
//! production environment unless allowed, and publishes there need an explicit flag.

pub mod clients;
pub mod db;
pub mod endpoints;
pub mod messages;
pub mod publish;
mod timing;

use std::path::Path;
use std::sync::Arc;

use rigel_script::VariableScopes;

pub use clients::MessagePool;
pub use db::{DbHub, DbPool};
pub use messages::{HubContext, MessageHub};

/// The connections folder (`<project>/connections`) and keychain scope (the project id) of
/// the collection at `root`. Outside a project: a `connections` folder under `root` that
/// normally does not exist (nothing is configured) and no scope.
pub fn project_of(root: &Path) -> (std::path::PathBuf, String) {
    match rigel_model::project::context_for(root) {
        Ok(c) => (c.connections_root, c.id),
        Err(_) => (
            root.join(rigel_model::project::CONNECTIONS_DIR),
            String::new(),
        ),
    }
}

/// What a kept connection belongs to: the connections folder of the project and the
/// environment. A run under another scope closes what the previous one left behind.
pub(crate) fn pool_scope(connections: &Path, env: Option<&str>) -> String {
    format!("{}|{}", connections.display(), env.unwrap_or(""))
}

/// The scope of the connections a run at `dir` in environment `env` keeps in the shared
/// pools ([`DbPool`], [`MessagePool`]); pass it to their `evict_other_than` when a run in
/// another project or environment starts.
pub fn session_scope(dir: &Path, env: Option<&str>) -> String {
    let root = rigel_model::portable::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    pool_scope(&project_of(&root).0, env)
}

/// Whether `env` looks like a production environment by name (`prod`, `production`, ...).
pub fn env_is_production(env: Option<&str>) -> bool {
    env.is_some_and(|e| e.to_ascii_lowercase().contains("prod"))
}

/// What [`build_hubs`] needs to know about the run.
pub struct HubInputs<'a> {
    /// Collection directory.
    pub dir: &'a Path,
    /// The selected environment (its variables fill connection placeholders).
    pub environment: Option<&'a rigel_model::Environment>,
    /// `--env-var` style overrides of environment values (and resolved secrets).
    pub overrides: &'a rigel_script::VarMap,
    /// Run values (capture and mock addresses): the highest layer.
    pub run_values: &'a rigel_script::VarMap,
    /// Treat the run as production even when the environment's name does not say so.
    pub production: bool,
    /// Let `pm.db` write in a production run (connections with `allow_writes` only).
    pub allow_prod_writes: bool,
    /// Let `pm.messages.publish` publish in a production run.
    pub allow_prod_publish: bool,
    /// Policy guard publishes are checked against.
    pub guard: Option<Arc<dyn rigel_engine::single::SendGuard>>,
    /// Secret store for named secrets (`None`: the OS keychain).
    pub store: Option<Arc<dyn rigel_secrets::SecretStore>>,
}

impl HubInputs<'_> {
    fn store(&self) -> Arc<dyn rigel_secrets::SecretStore> {
        self.store
            .clone()
            .unwrap_or_else(|| rigel_secrets::default_store())
    }
}

/// Variable scopes that fill `{{placeholders}}` in connection files.
fn scopes_of(i: &HubInputs<'_>) -> VariableScopes {
    let mut v = VariableScopes::default();
    if let Some(e) = i.environment {
        for var in e.variables.iter().filter(|x| x.enabled) {
            v.environment.insert(var.key.clone(), var.value.clone());
        }
    }
    v.environment.extend(i.overrides.clone());
    // Run values (capture and mock addresses) win, as in the run (ADR 0030).
    v.local.extend(i.run_values.clone());
    v
}

/// Whether the run is production for publishes: the flag, or the environment by the shared
/// rule (`rigel_model::env`: red, or named like production).
fn production_of(i: &HubInputs<'_>) -> bool {
    i.production
        || i.environment
            .is_some_and(rigel_model::env::is_production_env)
}

/// Whether the run is production for writes (`pm.db`, `pm.storage`): as for publishes, and
/// also any environment whose name contains `prod` (the older, stricter rule is kept).
fn production_for_writes(i: &HubInputs<'_>) -> bool {
    production_of(i) || env_is_production(i.environment.map(|e| e.name.as_str()))
}

/// The `pm.storage`, `pm.logs`, `pm.traces` and `pm.browser` backend, when the collection has
/// `storage/`, `observability/` or a `browser.toml`. Call inside a tokio runtime.
pub fn build_integrations(
    i: &HubInputs<'_>,
    run_id: &str,
) -> Option<Arc<rigel_integrations::Integrations>> {
    let root = rigel_model::portable::canonicalize(i.dir).unwrap_or_else(|_| i.dir.to_path_buf());
    if !rigel_integrations::Integrations::configured(&root) {
        return None;
    }
    let env_name = i.environment.map(|e| e.name.clone());
    let scope = project_of(&root).1;
    let store = i.store();
    Some(rigel_integrations::Integrations::new(
        rigel_integrations::config::Context {
            scope,
            artifacts_dir: root.join(".rigel").join("artifacts"),
            root,
            vars: scopes_of(i),
            environment: env_name,
            store: Some(store),
            production: production_for_writes(i),
            allow_prod_writes: i.allow_prod_writes,
            run_id: run_id.to_owned(),
            guard: i.guard.clone(),
        },
    ))
}

/// The `pm.db` backend (when the collection has a `databases/` folder) and the
/// `pm.messages` backend (always: items may carry their own connection). Call inside a
/// tokio runtime.
pub fn build_hubs(i: &HubInputs<'_>) -> (Option<Arc<DbHub>>, Option<Arc<MessageHub>>) {
    build_hubs_with_vars(i, scopes_of(i))
}

/// [`build_hubs`] with the variable scopes already computed (the desktop's send has them;
/// `overrides` and `run_values` of `i` are not read).
pub fn build_hubs_with_vars(
    i: &HubInputs<'_>,
    vars: VariableScopes,
) -> (Option<Arc<DbHub>>, Option<Arc<MessageHub>>) {
    let env_name = i.environment.map(|e| e.name.clone());
    let root = rigel_model::portable::canonicalize(i.dir).unwrap_or_else(|_| i.dir.to_path_buf());
    // Connections and secrets come from the collection's project (ADR 0030).
    let (connections, scope) = project_of(&root);
    let db = connections
        .join(rigel_db::config::DATABASES_DIR)
        .is_dir()
        .then(|| {
            DbHub::with_store(
                root.clone(),
                vars.clone(),
                env_name.clone(),
                production_for_writes(i),
                i.allow_prod_writes,
                i.store(),
            )
        });
    if let Some(db) = &db {
        db.set_host_aliases(i.environment.map(|e| e.host_aliases()).unwrap_or_default());
        if let Some(g) = &i.guard {
            db.set_guard(g.clone());
        }
    }
    // Always available: items can carry their own connection (address, brokers, ...)
    // without a `messaging/` profile; connections open lazily on first use.
    let h = MessageHub::new(root.clone());
    if let Some(g) = &i.guard {
        h.set_guard(g.clone());
    }
    h.set_context(HubContext {
        vars,
        env_name,
        scope,
        store: Some(i.store()),
        production: production_of(i),
        allow_prod_publish: i.allow_prod_publish,
        aliases: i.environment.map(|e| e.host_aliases()).unwrap_or_default(),
    });
    (db, Some(h))
}
