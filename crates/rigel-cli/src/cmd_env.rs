//! `rigel env` (list, copy, check, use) and `rigel migrate variables` (ADR 0030): the
//! environments of a project are the one place for variables.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use rigel_model::env::{CopyMode, copy_environment, missing_values, used_variables};
use rigel_model::fs::{COLLECTION_FILE, load_collection, save_environment_in};
use rigel_model::project::{self, ProjectContext};
use rigel_model::{Environment, Variable};
use serde::Serialize;

use crate::json_out;

/// Arguments of `rigel env`.
#[derive(Args)]
pub struct EnvArgs {
    #[command(subcommand)]
    cmd: EnvCmd,
}

#[derive(Subcommand)]
enum EnvCmd {
    /// List the environments (the selected one is marked).
    List {
        /// Collection or project folder.
        #[arg(default_value = ".")]
        dir: PathBuf,
    },
    /// Copy an environment. Secret values and the production flag are never copied.
    Copy {
        /// Environment to copy.
        from: String,
        /// Name of the new environment.
        to: String,
        /// Same keys, empty values (the default).
        #[arg(long, conflicts_with_all = ["with_values", "empty"])]
        keys_only: bool,
        /// Same keys and values (secret values stay empty).
        #[arg(long, conflicts_with = "empty")]
        with_values: bool,
        /// No variables.
        #[arg(long)]
        empty: bool,
        /// Collection or project folder.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// List the variables the requests use that an environment gives no value (exit 1 when
    /// any is missing, for CI). Secrets count when set in `RIGEL_SECRET_<NAME>` or the
    /// keychain.
    Check {
        /// Environment to check (default: the selected one).
        env: Option<String>,
        /// Collection or project folder.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Do not read the OS keychain (CI).
        #[arg(long)]
        no_keychain: bool,
    },
    /// Select the environment `rigel run` and `rigel send` use without `-e` (saved in
    /// `rigel-project.toml`).
    Use {
        /// Environment to select.
        env: String,
        /// Collection or project folder.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
}

/// Arguments of `rigel migrate`.
#[derive(Args)]
pub struct MigrateArgs {
    #[command(subcommand)]
    cmd: MigrateCmd,
}

#[derive(Subcommand)]
enum MigrateCmd {
    /// Move collection variables (`[[variables]]` in rigel.toml) into the environments: every
    /// environment gets the keys it lacks (its own value wins), secret values move in the
    /// keychain, and rigel.toml loses its `[[variables]]`. A collection in no project becomes
    /// one (`local`, or the first non-production environment, is selected).
    Variables {
        /// A collection, or a project folder (every collection in it).
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Show what would change; write nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

/// The context for `dir`: a collection folder, or a folder inside a project.
fn context_of(dir: &Path) -> ProjectContext {
    project::context_for(dir)
}

/// The collections a command about `dir` covers: `dir` itself when it is a collection,
/// else every collection of the project.
fn collections_of(dir: &Path) -> Vec<PathBuf> {
    if dir.join(COLLECTION_FILE).is_file() {
        return vec![dir.to_path_buf()];
    }
    match project::find_project(dir) {
        Some(root) => project::find_collections(&root),
        None => project::find_collections(dir),
    }
}

fn find<'a>(envs: &'a [Environment], name: &str) -> Result<&'a Environment> {
    envs.iter()
        .find(|e| e.name.eq_ignore_ascii_case(name))
        .with_context(|| {
            format!(
                "no environment named {name:?} (available: {})",
                envs.iter()
                    .map(|e| e.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

/// The environment `rigel run`/`send` use for the collection at `dir`: `explicit` (`-e`), or
/// the one selected in the project file.
pub(crate) fn selected(dir: &Path, explicit: Option<&str>) -> Option<String> {
    explicit
        .map(str::to_owned)
        .or_else(|| context_of(dir).selected_environment().map(str::to_owned))
}

/// `env` with the personal overlay of the collection at `dir` (`environments/.local/`).
pub(crate) fn with_overlay(dir: &Path, env: Environment) -> Result<Environment> {
    Ok(context_of(dir).with_overlay(&env)?)
}

#[derive(Serialize)]
struct EnvRow {
    name: String,
    variables: usize,
    production: bool,
    selected: bool,
}

/// Run `rigel env`.
pub fn run(args: EnvArgs, json: bool) -> Result<bool> {
    match args.cmd {
        EnvCmd::List { dir } => list(&dir, json),
        EnvCmd::Copy {
            from,
            to,
            keys_only: _,
            with_values,
            empty,
            dir,
        } => {
            let mode = if with_values {
                CopyMode::WithValues
            } else if empty {
                CopyMode::Empty
            } else {
                CopyMode::KeysOnly
            };
            copy(&dir, &from, &to, mode, json)
        }
        EnvCmd::Check {
            env,
            dir,
            no_keychain,
        } => check(&dir, env.as_deref(), !no_keychain, json),
        EnvCmd::Use { env, dir } => select(&dir, &env, json),
    }
}

fn list(dir: &Path, json: bool) -> Result<bool> {
    let ctx = context_of(dir);
    let envs = ctx.load_environments()?;
    let rows: Vec<EnvRow> = envs
        .iter()
        .map(|e| EnvRow {
            name: e.name.clone(),
            variables: e.variables.len(),
            production: rigel_model::env::is_production_env(e),
            selected: ctx.selected_environment() == Some(e.name.as_str()),
        })
        .collect();
    if json {
        json_out::emit(
            "env list",
            true,
            &serde_json::json!({ "environments": rows }),
            &[],
        );
        return Ok(true);
    }
    if rows.is_empty() {
        println!("no environments in {}", ctx.env_dir.display());
    }
    for r in rows {
        println!(
            "{} {} ({} variable{}){}",
            if r.selected { "*" } else { " " },
            r.name,
            r.variables,
            if r.variables == 1 { "" } else { "s" },
            if r.production { " [production]" } else { "" }
        );
    }
    Ok(true)
}

fn copy(dir: &Path, from: &str, to: &str, mode: CopyMode, json: bool) -> Result<bool> {
    let ctx = context_of(dir);
    let envs = ctx.load_environments()?;
    let src = find(&envs, from)?;
    if envs.iter().any(|e| e.name.eq_ignore_ascii_case(to)) {
        bail!("an environment named {to:?} already exists");
    }
    let target = ctx
        .env_dir
        .join(format!("{}.toml", rigel_model::fs::slugify(to)));
    if target.exists() {
        bail!("{} already exists", target.display());
    }
    let copy = copy_environment(src, to, mode);
    let path = save_environment_in(&ctx.env_dir, &copy)?;
    let secrets: Vec<&str> = copy
        .variables
        .iter()
        .filter(|v| v.secret)
        .map(|v| v.key.as_str())
        .collect();
    if json {
        json_out::emit(
            "env copy",
            true,
            &serde_json::json!({
                "from": src.name, "to": copy.name, "path": path.display().to_string(),
                "variables": copy.variables.len(), "needs_value": secrets,
            }),
            &[],
        );
        return Ok(true);
    }
    println!(
        "Created {} from {} ({} variable{})",
        path.display(),
        src.name,
        copy.variables.len(),
        if copy.variables.len() == 1 { "" } else { "s" }
    );
    if !secrets.is_empty() {
        println!("Secrets need a value in {to}: {}", secrets.join(", "));
    }
    Ok(true)
}

/// Fill blank secret values of `env` from `RIGEL_SECRET_<ENV>_<KEY>`, `RIGEL_SECRET_<KEY>`
/// and, with `keychain`, the OS keychain (project scope, then the old path scope).
fn fill_env_secrets(ctx: &ProjectContext, env: &mut Environment, keychain: bool) {
    crate::cmd_check::fill_secrets(env, true);
    if !keychain {
        return;
    }
    let (store, scope) = rigel_secrets::store_for(
        std::sync::Arc::new(rigel_secrets::KeychainStore::new()),
        ctx,
    );
    let name = env.name.clone();
    for v in env
        .variables
        .iter_mut()
        .filter(|v| v.secret && v.enabled && v.value.is_empty())
    {
        let key = rigel_secrets::SecretKey::new(&scope, Some(&name), &v.key);
        if let Ok(Some(val)) = store.get(&key) {
            v.value = val;
        }
    }
}

fn check(dir: &Path, env: Option<&str>, keychain: bool, json: bool) -> Result<bool> {
    let ctx = context_of(dir);
    let envs = ctx.load_environments()?;
    let Some(name) = env
        .map(str::to_owned)
        .or_else(|| ctx.selected_environment().map(str::to_owned))
    else {
        bail!("name the environment to check (no environment is selected in this project)");
    };
    let mut env = ctx.with_overlay(find(&envs, &name)?)?;
    fill_env_secrets(&ctx, &mut env, keychain);
    let mut used = BTreeSet::new();
    let mut defaults: Vec<Variable> = Vec::new();
    for c in collections_of(dir) {
        let coll = load_collection(&c)?;
        used.extend(used_variables(&coll));
        // Legacy collection variables are defaults below the environment.
        defaults.extend(coll.meta.variables.into_iter().filter(|v| !v.secret));
    }
    let mut effective = env.clone();
    for d in defaults {
        if !effective
            .variables
            .iter()
            .any(|v| v.key == d.key && v.enabled && !v.value.is_empty())
        {
            effective.variables.push(d);
        }
    }
    let missing = missing_values(&effective, &used);
    if json {
        json_out::emit(
            "env check",
            missing.is_empty(),
            &serde_json::json!({ "environment": env.name, "used": used, "missing": missing }),
            &[],
        );
        return Ok(missing.is_empty());
    }
    if missing.is_empty() {
        println!("{}: every variable the requests use has a value", env.name);
        return Ok(true);
    }
    println!(
        "{} is missing {}: {}",
        env.name,
        if missing.len() == 1 {
            "a value"
        } else {
            "values"
        },
        missing
            .iter()
            .map(|m| format!("`{m}`"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(false)
}

fn select(dir: &Path, env: &str, json: bool) -> Result<bool> {
    let Some(root) = project::find_project(dir) else {
        bail!(
            "{} is not inside a Rigel project (no {}); pass -e to `rigel run` instead",
            dir.display(),
            project::PROJECT_FILE
        );
    };
    let ctx = context_of(dir);
    let envs = ctx.load_environments()?;
    let name = find(&envs, env)?.name.clone();
    project::set_selected_environment(&root, Some(&name))?;
    if json {
        json_out::emit(
            "env use",
            true,
            &serde_json::json!({ "environment": name }),
            &[],
        );
    } else {
        println!("Selected environment {name}");
    }
    Ok(true)
}

/// Run `rigel migrate`.
pub fn migrate(args: MigrateArgs, json: bool) -> Result<bool> {
    let MigrateCmd::Variables { dir, dry_run } = args.cmd;
    let roots = collections_of(&dir);
    if roots.is_empty() {
        bail!("no collection in {}", dir.display());
    }
    let mut reports = Vec::new();
    let mut warnings = Vec::new();
    // Collections that became a project: with the defaults now in the environments, a run
    // without `-e` needs a selected environment to keep seeing them.
    let mut projects: Vec<(PathBuf, String)> = Vec::new();
    for root in roots {
        let plan = project::migrate_collection_variables(&root, true)?;
        if plan.is_empty() || dry_run {
            reports.push(plan);
            continue;
        }
        if !plan.secrets.is_empty() {
            let ctx = project::context_for(&root);
            let store = rigel_secrets::KeychainStore::new();
            if let Err(e) = rigel_secrets::move_migrated_secrets(&store, &ctx, &plan) {
                warnings.push(format!(
                    "{}: secret values were not moved ({e}); enter them again for each \
                     environment",
                    root.display()
                ));
            }
        }
        reports.push(project::migrate_collection_variables(&root, false)?);
        if project::find_project(&root).is_none() {
            let name = load_collection(&root)
                .map(|c| c.meta.name)
                .unwrap_or_default();
            let meta = project::create_project(&root, &name)?;
            projects.push((root.clone(), meta.environment.unwrap_or_default()));
        }
    }
    if json {
        let data: Vec<serde_json::Value> = reports
            .iter()
            .map(|r| {
                serde_json::json!({
                    "collection": r.root.display().to_string(),
                    "environments_dir": r.env_dir.display().to_string(),
                    "created": r.created,
                    "added": r.added.iter().map(|(e, k)| serde_json::json!({"environment": e, "key": k})).collect::<Vec<_>>(),
                    "kept": r.kept.iter().map(|(e, k)| serde_json::json!({"environment": e, "key": k})).collect::<Vec<_>>(),
                    "secrets": r.secrets.iter().map(|s| s.key.clone()).collect::<Vec<_>>(),
                    "removed": r.removed,
                })
            })
            .collect();
        json_out::emit(
            "migrate variables",
            true,
            &serde_json::json!({
                "dry_run": dry_run,
                "collections": data,
                "projects_created": projects
                    .iter()
                    .map(|(p, e)| serde_json::json!({"root": p.display().to_string(), "environment": e}))
                    .collect::<Vec<_>>(),
            }),
            &warnings,
        );
        return Ok(true);
    }
    for r in &reports {
        if r.is_empty() {
            println!(
                "{}: no collection variables, nothing to do",
                r.root.display()
            );
            continue;
        }
        let verb = if dry_run { "would move" } else { "moved" };
        println!(
            "{}: {verb} {} variable{} into {}",
            r.root.display(),
            r.removed,
            if r.removed == 1 { "" } else { "s" },
            r.env_dir.display()
        );
        for e in &r.created {
            println!("  created environment {e}");
        }
        for (e, k) in &r.added {
            println!("  {e}: + {k}");
        }
        for (e, k) in &r.kept {
            println!("  {e}: {k} kept (the environment's value wins)");
        }
        for s in &r.secrets {
            println!(
                "  secret {} → keychain for {}",
                s.key,
                s.environments.join(", ")
            );
        }
    }
    for (root, env) in &projects {
        println!(
            "{}: now a project ({}); runs without -e use {env}",
            root.display(),
            project::PROJECT_FILE
        );
    }
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    Ok(true)
}
