//! `pm.db` / `pm.messages` / integrations for CLI runs: the flags, and the inputs handed to
//! the shared backends in `rigel-hubs` (the desktop app uses the same ones).

use std::sync::Arc;

pub use rigel_hubs::DbHub;

/// Flags that govern `pm.db` writes.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct E2eArgs {
    /// Treat this run as production for `pm.db` writes (also inferred from an environment
    /// whose name contains `prod`).
    #[arg(long)]
    pub production: bool,
    /// Let `pm.db` write to connections with `allow_writes` even in a production run.
    #[arg(long = "allow-prod-writes")]
    pub allow_prod_writes: bool,
    /// Let items and `pm.messages.publish` publish in a production run (an environment that
    /// is production by the shared rule: red, or named `prod`, not `preprod`/`non-prod`).
    #[arg(long = "allow-prod-publish")]
    pub allow_prod_publish: bool,
    /// Send a W3C `traceparent` and an `x-rigel-run-id` header with every request, so
    /// `pm.logs` / `pm.traces` can find what the app emitted for it.
    #[arg(long)]
    pub correlate: bool,
}

/// What [`build_hubs`] needs to know about the run.
pub struct HubInputs<'a> {
    /// Collection directory.
    pub dir: &'a std::path::Path,
    /// The loaded collection (its variables fill connection placeholders).
    pub collection: &'a rigel_model::Collection,
    /// The selected environment.
    pub environment: Option<&'a rigel_model::Environment>,
    /// `--var` style overrides.
    pub overrides: &'a rigel_script::VarMap,
    /// Collection-level overrides (secrets from the process environment).
    pub collection_overrides: &'a rigel_script::VarMap,
    /// Global variables.
    pub globals: &'a rigel_script::VarMap,
    /// Production / write flags.
    pub e2e: &'a E2eArgs,
    /// Policy guard publishes are checked against.
    pub guard: Option<Arc<dyn rigel_engine::single::SendGuard>>,
}

impl<'a> HubInputs<'a> {
    fn shared(&self) -> rigel_hubs::HubInputs<'a> {
        rigel_hubs::HubInputs {
            dir: self.dir,
            collection: self.collection,
            environment: self.environment,
            overrides: self.overrides,
            collection_overrides: self.collection_overrides,
            globals: self.globals,
            production: self.e2e.production,
            allow_prod_writes: self.e2e.allow_prod_writes,
            allow_prod_publish: self.e2e.allow_prod_publish,
            guard: self.guard.clone(),
            store: None,
        }
    }
}

/// The `pm.storage`, `pm.logs`, `pm.traces` and `pm.browser` backend (see
/// [`rigel_hubs::build_integrations`]).
pub fn build_integrations(
    i: &HubInputs<'_>,
    run_id: &str,
) -> Option<Arc<rigel_integrations::Integrations>> {
    rigel_hubs::build_integrations(&i.shared(), run_id)
}

/// The `pm.db` and `pm.messages` backends (see [`rigel_hubs::build_hubs`]).
pub fn build_hubs(i: &HubInputs<'_>) -> (Option<Arc<DbHub>>, Option<Arc<rigel_hubs::MessageHub>>) {
    rigel_hubs::build_hubs(&i.shared())
}
