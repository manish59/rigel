//! Projects (ADR 0030): one app, one git repository, one place for environments.
//!
//! ```text
//! shop/                          project root
//!   rigel-project.toml           name, stable id, selected environment
//!   environments/                the one place for variables
//!     local.toml
//!     .local/local.toml          personal values, git-ignored, overlay local.toml
//!   connections/databases/…      databases/, messaging/, storage/, observability/
//!   collections/orders/rigel.toml
//! ```
//!
//! A collection finds its project by walking up from its folder ([`find_project`]). With no
//! project file the collection is its own project ([`ProjectContext::is_implicit`]): its own
//! `environments/` and connection folders are used exactly as in beta.1. Inside a project a
//! collection that still has its own `environments/` (or connection folders) keeps using them
//! until they are moved, so making a folder a project changes nothing by itself.
//!
//! Every loader that needs environments or connections asks [`context_for`].

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs::{ENV_DIR, FsError};
use crate::{Collection, Environment, Variable};

/// Project manifest file name.
pub const PROJECT_FILE: &str = "rigel-project.toml";
/// Folder (under the project root) holding the connection folders.
pub const CONNECTIONS_DIR: &str = "connections";
/// Default folder (under the project root) for collections.
pub const COLLECTIONS_DIR: &str = "collections";
/// Folder (inside the environments folder) with personal, git-ignored values.
pub const LOCAL_ENV_DIR: &str = ".local";
/// Environment a new project starts with.
pub const DEFAULT_ENVIRONMENT: &str = "local";
/// Folders a collection may search upwards for [`PROJECT_FILE`] (its own folder included).
pub const MAX_LEVELS: usize = 8;
/// Connection folder names (each a family of connection files).
pub const CONNECTION_FOLDERS: [&str; 4] = ["databases", "messaging", "storage", "observability"];
/// Lines Rigel keeps in a project's `.gitignore`.
pub const GITIGNORE_LINES: [&str; 2] = [".rigel/", "environments/.local/"];

/// `[secrets]` in `rigel-project.toml`: extra patterns the secret scanner treats as secret.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretsCfg {
    /// Regular expressions (as text; compiled by the scanner).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<String>,
}

impl SecretsCfg {
    /// True when nothing is configured (the table is omitted).
    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }
}

/// `rigel-project.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMeta {
    /// Display name.
    pub name: String,
    /// Stable random id, created once and never derived from the path (keychain scope).
    #[serde(default)]
    pub id: String,
    /// Selected environment (survives reopening; `rigel run`/`send` use it without `-e`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Project secret patterns.
    #[serde(default, skip_serializing_if = "SecretsCfg::is_empty")]
    pub secrets: SecretsCfg,
}

/// A new random project id (32 lowercase hex characters).
pub fn new_project_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Keychain scope derived from a folder path (FNV-1a 64, hex): the scope collections used
/// before projects, and the scope of an implicit project. On Windows the path is first
/// spelled one way (see [`path_scope_text`]).
pub fn path_scope(root: &Path) -> String {
    path_scope_text(&root.to_string_lossy(), cfg!(windows))
}

/// [`path_scope`] of a path given as text; `windows` normalizes `\\?\`, drive case,
/// separators and a trailing backslash first.
pub fn path_scope_text(root: &str, windows: bool) -> String {
    let text = if windows {
        let n = crate::portable::normalize_windows_path(root);
        // `C:\repo\` and `C:\repo` are one root.
        if n.len() > 3 && n.ends_with('\\') {
            n[..n.len() - 1].to_owned()
        } else {
            n
        }
    } else {
        root.to_owned()
    };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// The nearest folder at or above `start` holding [`PROJECT_FILE`]. Looks at most
/// [`MAX_LEVELS`] folders and never above a git repository's root (the folder holding
/// `.git` is the last one checked).
pub fn find_project(start: &Path) -> Option<PathBuf> {
    let abs = std::path::absolute(start).unwrap_or_else(|_| start.to_path_buf());
    let mut dir: &Path = &abs;
    for _ in 0..MAX_LEVELS {
        if dir.join(PROJECT_FILE).is_file() {
            return Some(dir.to_path_buf());
        }
        if dir.join(".git").exists() {
            return None;
        }
        dir = dir.parent()?;
    }
    None
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> FsError + '_ {
    move |source| FsError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Read `<root>/rigel-project.toml`.
pub fn load_project(root: &Path) -> Result<ProjectMeta, FsError> {
    let path = root.join(PROJECT_FILE);
    let text = crate::fs::read_text(&path)?;
    toml::from_str(&text).map_err(|source| FsError::Parse { path, source })
}

/// Write `<root>/rigel-project.toml`.
pub fn save_project(root: &Path, meta: &ProjectMeta) -> Result<(), FsError> {
    let path = root.join(PROJECT_FILE);
    let text = toml::to_string_pretty(meta).map_err(|source| FsError::Serialize {
        what: path.display().to_string(),
        source,
    })?;
    std::fs::create_dir_all(root).map_err(io(root))?;
    crate::fs::atomic_write(&path, text.as_bytes())
}

/// Make `root` a project: writes `rigel-project.toml` (random id), `environments/local.toml`
/// when the project has no environment yet, and the `.gitignore` lines. Moves nothing. The
/// selected environment is `local`, else the first that is not production, else the first. Fails
/// when `root` already is a project.
pub fn create_project(root: &Path, name: &str) -> Result<ProjectMeta, FsError> {
    let path = root.join(PROJECT_FILE);
    if path.exists() {
        return Err(FsError::Io {
            path,
            source: std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "this folder already is a Rigel project",
            ),
        });
    }
    std::fs::create_dir_all(root).map_err(io(root))?;
    let env_dir = root.join(ENV_DIR);
    let mut envs = crate::fs::load_environments_in(&env_dir)?;
    if envs.is_empty() {
        let local = Environment {
            name: DEFAULT_ENVIRONMENT.to_owned(),
            ..Default::default()
        };
        crate::fs::save_environment_in(&env_dir, &local)?;
        envs.push(local);
    }
    // Never start on production when anything else exists.
    let selected = envs
        .iter()
        .find(|e| e.name == DEFAULT_ENVIRONMENT)
        .or_else(|| envs.iter().find(|e| !crate::env::is_production_env(e)))
        .unwrap_or(&envs[0])
        .name
        .clone();
    let meta = ProjectMeta {
        name: name.to_owned(),
        id: new_project_id(),
        environment: Some(selected),
        secrets: SecretsCfg::default(),
    };
    save_project(root, &meta)?;
    write_gitignore(root)?;
    Ok(meta)
}

/// Add the [`GITIGNORE_LINES`] missing from `<root>/.gitignore` (created if absent).
pub fn write_gitignore(root: &Path) -> Result<(), FsError> {
    let path = root.join(".gitignore");
    let mut text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io(&path)(e)),
    };
    let have: BTreeSet<&str> = text.lines().map(str::trim).collect();
    let missing: Vec<&str> = GITIGNORE_LINES
        .iter()
        .copied()
        .filter(|l| !have.contains(l))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    for l in missing {
        text.push_str(l);
        text.push('\n');
    }
    crate::fs::atomic_write(&path, text.as_bytes())
}

/// Save the selected environment in the project at `root` (`None` clears it).
pub fn set_selected_environment(root: &Path, name: Option<&str>) -> Result<(), FsError> {
    let mut meta = load_project(root)?;
    meta.environment = name.map(str::to_owned);
    save_project(root, &meta)
}

/// Where a collection's environments and connections come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectContext {
    /// The collection folder this context was made for.
    pub collection_root: PathBuf,
    /// The project root; the collection folder itself for an implicit project.
    pub project_root: PathBuf,
    /// Folder of the environment files in use.
    pub env_dir: PathBuf,
    /// Folder holding `databases/`, `messaging/`, `storage/` and `observability/`.
    pub connections_root: PathBuf,
    /// Keychain scope: the project id, or [`path_scope`] of the collection when implicit.
    pub id: String,
    /// The scope secrets of this collection were stored under before projects
    /// ([`path_scope`] of the collection folder). Equal to `id` when implicit.
    pub legacy_scope: String,
    /// The manifest; `None` for an implicit project.
    pub meta: Option<ProjectMeta>,
}

impl ProjectContext {
    /// True when no `rigel-project.toml` was found (the collection is its own project).
    pub fn is_implicit(&self) -> bool {
        self.meta.is_none()
    }

    /// Folder of the personal overlays (`environments/.local/`).
    pub fn local_env_dir(&self) -> PathBuf {
        self.env_dir.join(LOCAL_ENV_DIR)
    }

    /// The selected environment saved in the project file.
    pub fn selected_environment(&self) -> Option<&str> {
        self.meta.as_ref()?.environment.as_deref()
    }

    /// Project name (the collection folder name when implicit).
    pub fn name(&self) -> String {
        match &self.meta {
            Some(m) => m.name.clone(),
            None => self
                .project_root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }
    }

    /// True when the environments are the project's shared folder (not the collection's own).
    pub fn shares_environments(&self) -> bool {
        self.env_dir != self.collection_root.join(ENV_DIR)
    }

    /// The environments in [`ProjectContext::env_dir`], without personal overlays.
    pub fn load_environments(&self) -> Result<Vec<Environment>, FsError> {
        crate::fs::load_environments_in(&self.env_dir)
    }

    /// `env` with its personal overlay (`environments/.local/<env>.toml`) applied.
    pub fn with_overlay(&self, env: &Environment) -> Result<Environment, FsError> {
        let mut env = env.clone();
        apply_local_overlay(&self.env_dir, &mut env)?;
        Ok(env)
    }

    /// Folder of one connection family (`databases`, `messaging`, ...).
    pub fn connection_dir(&self, family_folder: &str) -> PathBuf {
        self.connections_root.join(family_folder)
    }
}

fn has_own_connections(dir: &Path) -> bool {
    // `kafka/` is the folder of older Kafka profiles, still read.
    CONNECTION_FOLDERS
        .iter()
        .chain(&["kafka"])
        .any(|f| dir.join(f).is_dir())
}

/// The context of the collection at `collection_root`: its project's environments and
/// connections, or its own when it has no project (or still has its own folders).
/// A project file that cannot be read is an error.
pub fn try_context_for(collection_root: &Path) -> Result<ProjectContext, FsError> {
    let legacy_scope = path_scope(collection_root);
    let own_envs = collection_root.join(ENV_DIR);
    let Some(found) = find_project(collection_root) else {
        return Ok(ProjectContext {
            collection_root: collection_root.to_path_buf(),
            project_root: collection_root.to_path_buf(),
            env_dir: own_envs,
            connections_root: collection_root.to_path_buf(),
            id: legacy_scope.clone(),
            legacy_scope,
            meta: None,
        });
    };
    let meta = load_project(&found)?;
    // Keep the caller's spelling when the collection folder is the project root.
    let same = std::path::absolute(collection_root).is_ok_and(|a| a == found);
    let project_root = if same {
        collection_root.to_path_buf()
    } else {
        found
    };
    let env_dir = if own_envs.is_dir() {
        own_envs
    } else {
        project_root.join(ENV_DIR)
    };
    let connections_root = if has_own_connections(collection_root) {
        collection_root.to_path_buf()
    } else {
        project_root.join(CONNECTIONS_DIR)
    };
    let id = if meta.id.trim().is_empty() {
        path_scope(&project_root)
    } else {
        meta.id.clone()
    };
    Ok(ProjectContext {
        collection_root: collection_root.to_path_buf(),
        project_root,
        env_dir,
        connections_root,
        id,
        legacy_scope,
        meta: Some(meta),
    })
}

/// [`try_context_for`] that never fails: an unreadable project file counts as a project
/// without a manifest (its folders are still used; the scope is its path).
pub fn context_for(collection_root: &Path) -> ProjectContext {
    match try_context_for(collection_root) {
        Ok(c) => c,
        Err(_) => {
            let mut c = ProjectContext {
                collection_root: collection_root.to_path_buf(),
                project_root: collection_root.to_path_buf(),
                env_dir: collection_root.join(ENV_DIR),
                connections_root: collection_root.to_path_buf(),
                id: path_scope(collection_root),
                legacy_scope: path_scope(collection_root),
                meta: None,
            };
            if let Some(found) = find_project(collection_root) {
                if !c.env_dir.is_dir() {
                    c.env_dir = found.join(ENV_DIR);
                }
                if !has_own_connections(collection_root) {
                    c.connections_root = found.join(CONNECTIONS_DIR);
                }
                c.id = path_scope(&found);
                c.project_root = found;
            }
            c
        }
    }
}

/// Apply `<env_dir>/.local/<slug of env name>.toml` to `env`: its variables replace those
/// with the same key and the others are added. Returns whether an overlay was found.
pub fn apply_local_overlay(env_dir: &Path, env: &mut Environment) -> Result<bool, FsError> {
    let path = env_dir
        .join(LOCAL_ENV_DIR)
        .join(format!("{}.toml", crate::fs::slugify(&env.name)));
    if !path.is_file() {
        return Ok(false);
    }
    let over = crate::fs::load_environment(&path)?;
    overlay_variables(&mut env.variables, over.variables);
    Ok(true)
}

/// Put `over` on top of `base`: same key replaces (keeping the base's secret flag when the
/// overlay does not set one), new keys are appended.
pub fn overlay_variables(base: &mut Vec<Variable>, over: Vec<Variable>) {
    for v in over {
        match base.iter_mut().find(|b| b.key == v.key) {
            Some(b) => {
                let secret = b.secret || v.secret;
                *b = v;
                b.secret = secret;
            }
            None => base.push(v),
        }
    }
}

/// A project and what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// Project root.
    pub root: PathBuf,
    /// The manifest (made up for an implicit project).
    pub meta: ProjectMeta,
    /// The project's environments (no personal overlays).
    pub environments: Vec<Environment>,
    /// Collection roots inside the project, sorted.
    pub collections: Vec<PathBuf>,
}

impl Project {
    /// Open the project at `root` (which holds `rigel-project.toml`).
    pub fn open(root: &Path) -> Result<Project, FsError> {
        let meta = load_project(root)?;
        let environments = crate::fs::load_environments_in(&root.join(ENV_DIR))?;
        Ok(Project {
            root: root.to_path_buf(),
            meta,
            environments,
            collections: find_collections(root),
        })
    }

    /// The collection at `collection_root` as its own project: its own environments, and the
    /// id of today's path-hash keychain scope.
    pub fn implicit(collection_root: &Path) -> Result<Project, FsError> {
        let name = crate::fs::read_text(&collection_root.join(crate::fs::COLLECTION_FILE))
            .ok()
            .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
            .and_then(|t| t.get("name").and_then(|n| n.as_str()).map(str::to_owned))
            .unwrap_or_default();
        Ok(Project {
            root: collection_root.to_path_buf(),
            meta: ProjectMeta {
                name,
                id: path_scope(collection_root),
                environment: None,
                secrets: SecretsCfg::default(),
            },
            environments: crate::fs::load_environments_in(&collection_root.join(ENV_DIR))?,
            collections: vec![collection_root.to_path_buf()],
        })
    }

    /// The project a collection belongs to: [`Project::open`] of the project found above it,
    /// else [`Project::implicit`].
    pub fn for_collection(collection_root: &Path) -> Result<Project, FsError> {
        match find_project(collection_root) {
            Some(root) => Project::open(&root),
            None => Project::implicit(collection_root),
        }
    }
}

/// Collection roots under a project root: breadth first, at most 4 levels and 4000 folders,
/// hidden and build folders skipped, symlinks not followed, nothing below a collection.
pub fn find_collections(root: &Path) -> Vec<PathBuf> {
    const SKIP: [&str; 6] = ["node_modules", "target", "vendor", "dist", "build", ENV_DIR];
    let mut out = Vec::new();
    if root.join(crate::fs::COLLECTION_FILE).is_file() {
        out.push(root.to_path_buf());
    }
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), 0usize)]);
    let mut read = 0;
    while let Some((dir, depth)) = queue.pop_front() {
        read += 1;
        if read > 4_000 {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut subs: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                !n.starts_with('.') && !SKIP.contains(&n.as_ref())
            })
            .map(|e| e.path())
            .collect();
        subs.sort();
        for sub in subs {
            if sub.join(crate::fs::COLLECTION_FILE).is_file() {
                out.push(sub);
            } else if depth + 1 < 4 {
                queue.push_back((sub, depth + 1));
            }
        }
    }
    out.sort();
    out
}

// ---------------------------------------------------------------------------
// Legacy collection variables
// ---------------------------------------------------------------------------

/// Add `vars` to every environment that lacks the key (the environment's value wins);
/// with no environment, a [`DEFAULT_ENVIRONMENT`] one is created. Secret values are not
/// carried (they live in the keychain). Returns `(environment, key)` for every key added.
pub fn fold_variables_into(
    environments: &mut Vec<Environment>,
    vars: &[Variable],
) -> Vec<(String, String)> {
    if vars.is_empty() {
        return Vec::new();
    }
    if environments.is_empty() {
        environments.push(Environment {
            name: DEFAULT_ENVIRONMENT.to_owned(),
            ..Default::default()
        });
    }
    let mut added = Vec::new();
    for env in environments.iter_mut() {
        for v in vars {
            if env.variables.iter().any(|x| x.key == v.key) {
                continue;
            }
            let mut v = v.clone();
            if v.secret && !crate::is_reference(&v.value) {
                v.value.clear();
            }
            added.push((env.name.clone(), v.key.clone()));
            env.variables.push(v);
        }
    }
    added
}

/// Move an in-memory collection's legacy `meta.variables` into its environments
/// ([`fold_variables_into`]); `meta.variables` is left empty.
pub fn fold_legacy_variables(c: &mut Collection) -> Vec<(String, String)> {
    let vars = std::mem::take(&mut c.meta.variables);
    fold_variables_into(&mut c.environments, &vars)
}

/// A secret the migration moves in the keychain: from the collection level of the old scope
/// to each listed environment of the project scope.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretMove {
    /// Variable name.
    pub key: String,
    /// A literal value found in `rigel.toml` (hand-edited file); normally `None` and the
    /// value is read from the keychain.
    pub value: Option<String>,
    /// Environments that get the value (those that did not have the key).
    pub environments: Vec<String>,
}

impl std::fmt::Debug for SecretMove {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretMove")
            .field("key", &self.key)
            .field("value", &self.value.as_ref().map(|_| "<redacted>"))
            .field("environments", &self.environments)
            .finish()
    }
}

/// What [`migrate_collection_variables`] did (or would do, in a dry run).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationReport {
    /// Collection root.
    pub root: PathBuf,
    /// Folder of the environments written.
    pub env_dir: PathBuf,
    /// Environments created (a collection without any gets `local`).
    pub created: Vec<String>,
    /// `(environment, key)` added to an environment.
    pub added: Vec<(String, String)>,
    /// `(environment, key)` the environment already had: its value was kept.
    pub kept: Vec<(String, String)>,
    /// Secrets to move in the keychain (see `rigel_secrets::move_migrated_secrets`).
    pub secrets: Vec<SecretMove>,
    /// Number of `[[variables]]` removed from `rigel.toml`.
    pub removed: usize,
    /// Nothing was written.
    pub dry_run: bool,
}

impl MigrationReport {
    /// True when the collection had no legacy variables (nothing to do).
    pub fn is_empty(&self) -> bool {
        self.removed == 0
    }
}

/// Move the legacy `[[variables]]` of the collection at `root` into its environments
/// (ADR 0030): every environment gets the keys it lacks (the environment's value wins), a
/// collection with no environment gets `local`, and `rigel.toml` loses its `[[variables]]`
/// (the rest of the file, comments included, is kept). Secret values are not in files: the
/// report lists them for the keychain move, which the caller does before calling this with
/// `dry_run = false`. Idempotent: a migrated collection reports nothing to do.
pub fn migrate_collection_variables(
    root: &Path,
    dry_run: bool,
) -> Result<MigrationReport, FsError> {
    let manifest = root.join(crate::fs::COLLECTION_FILE);
    if !manifest.is_file() {
        return Err(FsError::NotACollection(root.to_owned()));
    }
    let text = crate::fs::read_text(&manifest)?;
    let meta: crate::CollectionMeta = toml::from_str(&text).map_err(|source| FsError::Parse {
        path: manifest.clone(),
        source,
    })?;
    let ctx = try_context_for(root)?;
    let mut report = MigrationReport {
        root: root.to_path_buf(),
        env_dir: ctx.env_dir.clone(),
        dry_run,
        ..Default::default()
    };
    if meta.variables.is_empty() {
        return Ok(report);
    }
    report.removed = meta.variables.len();
    let mut envs = ctx.load_environments()?;
    if envs.is_empty() {
        report.created.push(DEFAULT_ENVIRONMENT.to_owned());
    }
    for v in &meta.variables {
        for e in &envs {
            if e.variables.iter().any(|x| x.key == v.key) {
                report.kept.push((e.name.clone(), v.key.clone()));
            }
        }
    }
    let added = fold_variables_into(&mut envs, &meta.variables);
    for v in meta.variables.iter().filter(|v| v.secret) {
        let environments: Vec<String> = added
            .iter()
            .filter(|(_, k)| *k == v.key)
            .map(|(e, _)| e.clone())
            .collect();
        if environments.is_empty() {
            continue;
        }
        let literal =
            (!v.value.is_empty() && !crate::is_reference(&v.value)).then(|| v.value.clone());
        report.secrets.push(SecretMove {
            key: v.key.clone(),
            value: literal,
            environments,
        });
    }
    report.added = added;
    if dry_run {
        return Ok(report);
    }
    let touched: BTreeSet<&str> = report
        .added
        .iter()
        .map(|(e, _)| e.as_str())
        .chain(report.created.iter().map(String::as_str))
        .collect();
    // Rewrite only the environment files that changed, under their own file names.
    let files = crate::fs::environment_files(&ctx.env_dir)?;
    for env in envs.iter().filter(|e| touched.contains(e.name.as_str())) {
        match files.iter().find(|(e, _)| e.name == env.name) {
            Some((_, path)) => crate::fs::save_environment_file(path, env)?,
            None => {
                crate::fs::save_environment_in(&ctx.env_dir, env)?;
            }
        }
    }
    crate::fs::atomic_write(&manifest, without_variables(&text)?.as_bytes())?;
    Ok(report)
}

/// `rigel.toml` text without its `[[variables]]` tables. Removes the blocks as text (so the
/// rest of the file and its comments stay), then checks the result parses to the same
/// manifest; if it does not (an unusual layout), the manifest is written out fresh.
fn without_variables(text: &str) -> Result<String, FsError> {
    let mut out = String::with_capacity(text.len());
    let mut skipping = false;
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with('[') {
            skipping = t.starts_with("[[variables]]")
                || t.starts_with("[variables")
                || t.starts_with("[[variables.");
        }
        if !skipping {
            out.push_str(line);
        }
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    let parse = |s: &str| toml::from_str::<toml::Table>(s).ok();
    let mut want = parse(text).unwrap_or_default();
    want.remove("variables");
    if parse(&out).is_some_and(|got| got == want) {
        return Ok(out);
    }
    toml::to_string_pretty(&want).map_err(|source| FsError::Serialize {
        what: crate::fs::COLLECTION_FILE.to_owned(),
        source,
    })
}

#[cfg(test)]
mod tests;
