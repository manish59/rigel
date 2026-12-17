//! Running a collection locally for [`crate::prove`] (the CLI and the desktop): the selected
//! environment with its personal overlay, `pm.db` / `pm.messages` backends from the
//! project's connections, production refused.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rigel_engine::{HttpClient, ResponseFault, RunOptions, RunSummary, Runner, Trust};
use rigel_model::{Collection, Environment};
use rigel_script::{Engines, VarMap};

/// Everything a local run needs besides the collection.
#[derive(Clone)]
pub struct LocalRun {
    /// Collection root (base for files and connections).
    pub root: PathBuf,
    /// Environment (already overlaid), if any.
    pub environment: Option<Environment>,
    /// Values on top of the environment (resolved secrets, `--var`).
    pub overrides: VarMap,
    /// Trust: restricted collections do not run scripts, so they cannot be proven.
    pub trust: Trust,
    /// HTTP client.
    pub http: HttpClient,
    /// Secret store for named connection secrets (`None`: the OS keychain).
    pub store: Option<Arc<dyn rigel_secrets::SecretStore>>,
    /// The policy guard every send passes (the project's or org's policy), `None`: no policy.
    pub guard: Option<Arc<dyn rigel_engine::single::SendGuard>>,
    /// Resolver for secret references (`vault://`, ...), `None`: they are sent as written.
    pub secret_resolver: Option<Arc<dyn rigel_engine::secret_refs::SecretResolver>>,
}

impl LocalRun {
    /// Run `scope` (folder or item path; empty: everything) of `c` once.
    pub async fn run(
        &self,
        c: Collection,
        scope: &str,
        fault: Option<Arc<dyn ResponseFault>>,
    ) -> Result<RunSummary, String> {
        // Folder fixtures start fresh for every run (each fault run of `prove` too).
        let scope_sel = (!scope.is_empty()).then_some(scope);
        let (mut fixtures, _) =
            crate::fixtures::start_for_run(&self.root, scope_sel, self.trust).await?;
        let (db, msgs) = rigel_hubs::build_hubs(&rigel_hubs::HubInputs {
            dir: &self.root,
            environment: self.environment.as_ref(),
            overrides: &self.overrides,
            run_values: &VarMap::new(),
            // Never production: `prove` refuses production environments up front, and the
            // hubs keep their own read-only guard for connections marked production.
            production: false,
            allow_prod_writes: false,
            allow_prod_publish: false,
            guard: self.guard.clone(),
            store: self.store.clone(),
        });
        let opts = RunOptions {
            environment: self.environment.clone(),
            environment_overrides: self.overrides.clone(),
            iterations: 1,
            only: (!scope.is_empty()).then(|| scope.to_owned()),
            base_dir: self.root.clone(),
            trust: self.trust,
            db: db.clone().map(|h| h as Arc<dyn rigel_script::DbService>),
            messages: msgs
                .clone()
                .map(|h| h as Arc<dyn rigel_script::MessageService>),
            response_fault: fault,
            guard: self.guard.clone(),
            secret_resolver: self.secret_resolver.clone(),
            run_values: fixtures.run_values().into_iter().collect(),
            capture: fixtures.capture_service(None),
            ..Default::default()
        };
        let runner = Runner::new(self.http.clone(), Engines::default());
        let summary = runner.run(&c, &opts, |_| {}).await;
        if let Some(d) = db {
            d.close_all().await;
        }
        if let Some(m) = msgs {
            m.close_all().await;
        }
        fixtures.stop().await;
        Ok(summary)
    }
}

/// The environment a run of the collection at `root` uses: `name`, else the project's
/// selected one; with its personal overlay. `Ok(None)` when there is none.
pub fn pick_environment(
    root: &Path,
    c: &Collection,
    name: Option<&str>,
) -> Result<Option<Environment>, String> {
    let ctx = rigel_model::project::context_for(root).ok();
    let sel = name.map(str::to_owned).or_else(|| {
        ctx.as_ref()
            .and_then(|x| x.selected_environment().map(str::to_owned))
    });
    let Some(sel) = sel else {
        return Ok(None);
    };
    let env = c
        .environment(&sel)
        .cloned()
        .or_else(|| {
            ctx.as_ref()
                .and_then(|x| x.load_environments().ok())
                .and_then(|all| all.into_iter().find(|e| e.name == sel))
        })
        .ok_or_else(|| {
            let names: Vec<&str> = c.environments.iter().map(|e| e.name.as_str()).collect();
            format!(
                "no environment named {sel:?} (available: {})",
                names.join(", ")
            )
        })?;
    match &ctx {
        Some(x) => x.with_overlay(&env).map(Some).map_err(|e| e.to_string()),
        None => Ok(Some(env)),
    }
}

/// Secret variables left empty in `env`, filled from `RIGEL_SECRET_<KEY>` (as `rigel run`).
pub fn secrets_from_process_env(env: Option<&Environment>) -> VarMap {
    let mut out = VarMap::new();
    for v in env
        .iter()
        .flat_map(|e| &e.variables)
        .filter(|v| v.secret && v.value.is_empty())
    {
        let k: String = v
            .key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        if let Ok(val) = std::env::var(format!("RIGEL_SECRET_{k}")) {
            out.insert(v.key.clone(), val);
        }
    }
    out
}
