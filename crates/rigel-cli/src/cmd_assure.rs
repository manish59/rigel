//! `rigel summary`, `rigel prove` and `rigel coverage`: checks on the tests themselves.
//!
//! * `summary <path>`: what a folder, item or collection tests, one line per check.
//! * `prove <path>`: re-run it with deliberate faults; exit 1 when a fault goes unnoticed.
//! * `coverage [<dir>]`: endpoints, tables, topics and keys checked / called / untouched.

use std::path::PathBuf;

use anyhow::{Result, anyhow, bail};
use clap::Args;
use rigel_assure::local::{LocalRun, pick_environment, secrets_from_process_env};
use rigel_assure::prove::{ProveOptions, refuse_production};

use crate::{cmd_trust, json_out};

/// Arguments of `rigel summary`.
#[derive(Args)]
pub struct SummaryArgs {
    /// A collection, folder or item file (default: the current folder).
    #[arg(default_value = ".")]
    pub path: PathBuf,
}

/// Arguments of `rigel prove`.
#[derive(Args)]
pub struct ProveArgs {
    /// A collection, folder or item file to prove (default: the current folder).
    #[arg(default_value = ".")]
    pub path: PathBuf,
    /// Prove only this folder or request of the collection (path or name), as `rigel run
    /// --folder` takes it.
    #[arg(long)]
    pub folder: Option<String>,
    /// Environment to run in (default: the project's selected one). Production is refused.
    #[arg(short = 'e', long = "env")]
    pub environment: Option<String>,
    /// Faults tried at most (each one is a full run of the path).
    #[arg(long, default_value_t = 40)]
    pub max_faults: usize,
    /// Run scripts and db/message steps even if the folder is not trusted.
    #[arg(long)]
    pub trust: bool,
    /// Policy files and options, as `rigel run` takes them.
    #[command(flatten)]
    pub policy: crate::cmd_policy::PolicyOpts,
}

/// Arguments of `rigel coverage`.
#[derive(Args)]
pub struct CoverageArgs {
    /// Project root or collection (default: the current folder).
    #[arg(default_value = ".")]
    pub path: PathBuf,
    /// OpenAPI file to measure against (default: openapi.* / swagger.* in the project).
    #[arg(long)]
    pub spec: Option<PathBuf>,
}

/// Run `rigel summary`.
pub fn summary(a: SummaryArgs, json: bool) -> Result<bool> {
    let s = rigel_assure::summarize_path(&a.path).map_err(|e| anyhow!(e))?;
    if json {
        json_out::emit("summary", true, &s, &[]);
    } else {
        print!("{}", s.to_text());
    }
    Ok(true)
}

/// The collection path `--folder` names: a folder or item path (below the path argument when
/// it is a folder), or a folder or request name. Fails when nothing matches.
fn folder_scope(c: &rigel_model::Collection, base: &str, folder: &str) -> Result<String> {
    let sel = folder.trim().trim_matches('/');
    let joined = if base.is_empty() {
        sel.to_owned()
    } else {
        format!("{base}/{sel}")
    };
    let mut by_name = None;
    for (anc, item) in c.flatten() {
        if item.path == joined || item.path == sel {
            return Ok(item.path.clone());
        }
        for f in anc.iter().filter(|f| !f.path.is_empty()) {
            if f.path == joined || f.path == sel {
                return Ok(f.path.clone());
            }
            if by_name.is_none() && f.name == sel {
                by_name = Some(f.path.clone());
            }
        }
        if by_name.is_none() && item.request.name == sel {
            by_name = Some(item.path.clone());
        }
    }
    by_name
        .ok_or_else(|| anyhow!("--folder {sel:?} matches no folder or request in the collection"))
}

/// Run `rigel prove`.
pub async fn prove(a: ProveArgs, json: bool) -> Result<bool> {
    let (root, scope) = rigel_assure::summary::locate(&a.path).map_err(|e| anyhow!(e))?;
    let collection = rigel_model::fs::load_collection(&root)?;
    let scope = match a.folder.as_deref() {
        None => scope,
        Some(f) => folder_scope(&collection, &scope, f)?,
    };
    let environment =
        pick_environment(&root, &collection, a.environment.as_deref()).map_err(|e| anyhow!(e))?;
    refuse_production(environment.as_ref()).map_err(|e| anyhow!(e))?;
    let trust = cmd_trust::decide(&root, a.trust);
    if trust != rigel_engine::Trust::Full {
        bail!(
            "prove runs the test scripts, and {} is not trusted: run `rigel trust {}` or pass --trust",
            root.display(),
            root.display()
        );
    }
    // The policy applies to every send of every fault run, as in `rigel run` (RIGEL-AUDIT-001).
    let guard = crate::cmd_policy::load(&a.policy, &root)?.map(|p| {
        crate::cmd_policy::guard(
            &std::sync::Arc::new(p),
            environment.as_ref().map(|e| e.name.as_str()),
            &collection.meta.name,
            a.policy.policy_approve,
        ) as std::sync::Arc<dyn rigel_engine::single::SendGuard>
    });
    let local = LocalRun {
        guard,
        secret_resolver: None,
        overrides: secrets_from_process_env(environment.as_ref()),
        root: root.clone(),
        environment,
        trust,
        http: rigel_engine::HttpClient::new(Some(std::time::Duration::from_secs(30))),
        store: None,
    };
    if !json {
        eprintln!(
            "proving {} (one passing run, then one run per fault)...",
            if scope.is_empty() {
                "the collection"
            } else {
                &scope
            }
        );
    }
    let report = rigel_assure::prove(
        &collection,
        &scope,
        ProveOptions {
            max_faults: a.max_faults.max(1),
        },
        |c, fault| {
            let local = local.clone();
            let scope = scope.clone();
            // Boxed: unboxed, the nested runner future overflows rustc 1.97's layout query
            // depth when `prove`'s own future is laid out.
            Box::pin(async move { local.run(c, &scope, fault).await })
        },
    )
    .await
    .map_err(|e| anyhow!(e))?;
    let ok = report.ok();
    if json {
        json_out::emit("prove", ok, &report, &[]);
    } else {
        print!("{}", report.to_text());
    }
    Ok(ok)
}

/// Run `rigel coverage`.
pub fn coverage(a: CoverageArgs, json: bool) -> Result<bool> {
    let cov = rigel_assure::coverage(&a.path, a.spec.as_deref());
    if json {
        json_out::emit("coverage", cov.errors.is_empty(), &cov, &[]);
    } else {
        print!("{}", cov.to_text());
    }
    Ok(cov.errors.is_empty())
}
