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
//! A collection finds its project by walking up from its folder ([`find_project`]). There is
//! one layout: environments and connections live only at the project root. A collection with
//! no project above it is an error ([`FsError::NotInProject`]); the CLI says to run
//! `rigel new project` and the desktop offers "Create project here".
//!
//! Every loader that needs environments or connections asks [`context_for`].

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs::{ENV_DIR, FsError};
use crate::{Environment, Variable};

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
/// Colour of the [`DEFAULT_ENVIRONMENT`] a new project starts with (never production).
pub const DEFAULT_ENVIRONMENT_COLOR: &str = "green";
/// Variable holding the app's address in the [`DEFAULT_ENVIRONMENT`].
pub const BASE_URL_KEY: &str = "base_url";
/// `base_url` of a new project's [`DEFAULT_ENVIRONMENT`] unless the user or an import says
/// otherwise.
pub const DEFAULT_BASE_URL: &str = "http://localhost:3000";
/// Folders a collection may search upwards for [`PROJECT_FILE`] (its own folder included).
pub const MAX_LEVELS: usize = 8;
/// Connection folder names (each a family of connection files).
pub const CONNECTION_FOLDERS: [&str; 4] = ["databases", "messaging", "storage", "observability"];
/// Notes for AI agents a new project gets at its root.
pub const AGENTS_FILE: &str = "AGENTS.md";
/// Text of [`AGENTS_FILE`]: where the file format, `rigel validate` and the MCP tools are.
pub const AGENTS_MD: &str = include_str!("project/AGENTS.md");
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

/// Keychain scope derived from a folder path (FNV-1a 64, hex), used only for a hand-written
/// project file without an `id`. On Windows the path is first spelled one way (see
/// [`path_scope_text`]).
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

/// Save `collection` at `root`; when `root` is in no project it becomes one first, holding
/// the collection's environments (ADR 0030). For imports and generated collections.
pub fn save_collection_in_project(
    root: &Path,
    collection: &crate::Collection,
) -> Result<(), FsError> {
    if find_project(root).is_none() {
        for e in &collection.environments {
            crate::fs::save_environment_in(&root.join(ENV_DIR), e)?;
        }
        create_project(root, &collection.meta.name)?;
    }
    crate::fs::save_collection(root, collection)
}

/// Write an imported (or generated) `collection` into the project at `project_root`, in a
/// fresh `collections/<slug>` folder (`shop`, else `shop-2`, …). When `project_root` is no
/// project yet it becomes one named `project_name` first (ADR 0033): the import's
/// environments become the project's, and only without any the green `local` environment is
/// added. Existing environments are kept (they only gain missing keys). Returns the
/// collection root.
pub fn import_into_project(
    project_root: &Path,
    project_name: &str,
    mut collection: crate::Collection,
) -> Result<PathBuf, FsError> {
    let env_dir = project_root.join(ENV_DIR);
    if !project_root.join(PROJECT_FILE).is_file() {
        std::fs::create_dir_all(project_root).map_err(io(project_root))?;
        let have = crate::fs::load_environments_in(&env_dir)?;
        for e in &collection.environments {
            if !have.iter().any(|h| h.name == e.name) {
                crate::fs::save_environment_in(&env_dir, e)?;
            }
        }
        create_project(project_root, project_name)?;
    }
    // The importer's own `local` (made for collection variables when the import had no
    // environment) is not added next to a project's environments: its keys go into each.
    let have = crate::fs::environment_files(&env_dir)?;
    let lone_local = collection.environments.len() == 1
        && collection.environments[0].name == DEFAULT_ENVIRONMENT
        && !have.is_empty()
        && !have.iter().any(|(e, _)| e.name == DEFAULT_ENVIRONMENT);
    if lone_local {
        let vars = collection.environments.remove(0).variables;
        for (env, path) in have {
            let mut list = vec![env.clone()];
            if !fold_variables_into(&mut list, &vars).is_empty() {
                crate::fs::save_environment_file(&path, &list[0])?;
            }
        }
    }
    let base = project_root.join(COLLECTIONS_DIR);
    let slug = match crate::fs::slugify(&collection.meta.name) {
        s if s.is_empty() => "collection".to_owned(),
        s => s,
    };
    let mut dest = base.join(&slug);
    let mut n = 2;
    while dest.exists() {
        dest = base.join(format!("{slug}-{n}"));
        n += 1;
    }
    std::fs::create_dir_all(&dest).map_err(io(&dest))?;
    crate::fs::save_collection(&dest, &collection)?;
    Ok(dest)
}

/// Make `root` a project: writes `rigel-project.toml` (random id), `environments/local.toml`
/// when the project has no environment yet, the `.gitignore` lines and, when absent,
/// [`AGENTS_FILE`] (notes for AI agents). Moves nothing. The
/// selected environment is `local`, else the first that is not production, else the first. Fails
/// when `root` already is a project.
pub fn create_project(root: &Path, name: &str) -> Result<ProjectMeta, FsError> {
    create_project_with(root, name, None)
}

/// The environment a new project starts with: [`DEFAULT_ENVIRONMENT`], green (never
/// production), with [`BASE_URL_KEY`] set to `base_url` (default [`DEFAULT_BASE_URL`]).
pub fn default_environment(base_url: Option<&str>) -> Environment {
    let url = base_url
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or(DEFAULT_BASE_URL);
    Environment {
        name: DEFAULT_ENVIRONMENT.to_owned(),
        color: Some(DEFAULT_ENVIRONMENT_COLOR.to_owned()),
        variables: vec![Variable {
            key: BASE_URL_KEY.to_owned(),
            value: url.to_owned(),
            ..Default::default()
        }],
        hosts: Default::default(),
    }
}

/// Whether `key` names the app's base address (`base_url`, `baseUrl`, `base-url`,
/// `baseURL`, `base_uri`, `api_url`, `apiUrl`, `host_url`, `url`, `host`), the variable an
/// import's `local` environment takes its address from.
pub fn is_base_url_key(key: &str) -> bool {
    let k: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    matches!(
        k.as_str(),
        "baseurl" | "baseuri" | "apiurl" | "apibaseurl" | "hosturl" | "url" | "host" | "serverurl"
    )
}

/// [`create_project`] with the `base_url` of the [`DEFAULT_ENVIRONMENT`] it writes when the
/// project has no environment yet (`None`: [`DEFAULT_BASE_URL`]). Never writes a secret.
pub fn create_project_with(
    root: &Path,
    name: &str,
    base_url: Option<&str>,
) -> Result<ProjectMeta, FsError> {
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
        let local = default_environment(base_url);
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
    write_agents_notes(root)?;
    Ok(meta)
}

/// Set [`BASE_URL_KEY`] of the project's [`DEFAULT_ENVIRONMENT`] to `url` (added when
/// missing). Does nothing when the project has no such environment.
pub fn set_local_base_url(root: &Path, url: &str) -> Result<(), FsError> {
    let url = url.trim();
    if url.is_empty() {
        return Ok(());
    }
    let dir = root.join(ENV_DIR);
    let Some((mut env, path)) = crate::fs::environment_files(&dir)?
        .into_iter()
        .find(|(e, _)| e.name == DEFAULT_ENVIRONMENT)
    else {
        return Ok(());
    };
    match env.variables.iter_mut().find(|v| v.key == BASE_URL_KEY) {
        Some(v) => v.value = url.to_owned(),
        None => env.variables.insert(
            0,
            Variable {
                key: BASE_URL_KEY.to_owned(),
                value: url.to_owned(),
                ..Default::default()
            },
        ),
    }
    crate::fs::save_environment_file(&path, &env)
}

/// Write [`AGENTS_FILE`] at `root` unless one exists (a user's own file is never replaced).
pub fn write_agents_notes(root: &Path) -> Result<(), FsError> {
    let path = root.join(AGENTS_FILE);
    if path.exists() {
        return Ok(());
    }
    crate::fs::atomic_write(&path, AGENTS_MD.as_bytes())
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

/// Where a collection's environments and connections come from: its project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectContext {
    /// The collection folder this context was made for.
    pub collection_root: PathBuf,
    /// The project root (the folder holding [`PROJECT_FILE`]).
    pub project_root: PathBuf,
    /// Folder of the project's environment files (`<project>/environments`).
    pub env_dir: PathBuf,
    /// Folder holding `databases/`, `messaging/`, `storage/` and `observability/`
    /// (`<project>/connections`).
    pub connections_root: PathBuf,
    /// Keychain scope: the project id.
    pub id: String,
    /// The manifest.
    pub meta: ProjectMeta,
}

impl ProjectContext {
    /// Folder of the personal overlays (`environments/.local/`).
    pub fn local_env_dir(&self) -> PathBuf {
        self.env_dir.join(LOCAL_ENV_DIR)
    }

    /// The selected environment saved in the project file.
    pub fn selected_environment(&self) -> Option<&str> {
        self.meta.environment.as_deref()
    }

    /// Project name.
    pub fn name(&self) -> String {
        self.meta.name.clone()
    }

    /// True when the collection sits below the project root (not at it), so the
    /// environments are shared with the project's other collections.
    pub fn shares_environments(&self) -> bool {
        self.collection_root != self.project_root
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

/// The context of the collection at `collection_root`: its project's environments and
/// connections. Fails with [`FsError::NotInProject`] when no project is found above it, and
/// when the project file cannot be read.
pub fn context_for(collection_root: &Path) -> Result<ProjectContext, FsError> {
    let Some(found) = find_project(collection_root) else {
        return Err(FsError::NotInProject(collection_root.to_path_buf()));
    };
    let meta = load_project(&found)?;
    // Keep the caller's spelling when the collection folder is the project root.
    let same = std::path::absolute(collection_root).is_ok_and(|a| a == found);
    let project_root = if same {
        collection_root.to_path_buf()
    } else {
        found
    };
    let id = if meta.id.trim().is_empty() {
        path_scope(&project_root)
    } else {
        meta.id.clone()
    };
    Ok(ProjectContext {
        collection_root: collection_root.to_path_buf(),
        env_dir: project_root.join(ENV_DIR),
        connections_root: project_root.join(CONNECTIONS_DIR),
        project_root,
        id,
        meta,
    })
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
    // Personal host aliases (a local broker, a dev machine) replace the shared ones by name.
    env.hosts.extend(over.hosts);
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
    /// The manifest.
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

    /// The project a collection belongs to ([`Project::open`] of the project found above
    /// it); [`FsError::NotInProject`] when there is none.
    pub fn for_collection(collection_root: &Path) -> Result<Project, FsError> {
        match find_project(collection_root) {
            Some(root) => Project::open(&root),
            None => Err(FsError::NotInProject(collection_root.to_path_buf())),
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

/// Add `vars` to every environment that lacks the key (the environment's value wins);
/// with no environment, a [`DEFAULT_ENVIRONMENT`] one is created ([`default_environment`]:
/// green; its `base_url` is the first base-URL-like variable of `vars`, see
/// [`is_base_url_key`], else [`DEFAULT_BASE_URL`]). Secret values are not
/// carried (they live in the keychain). Importers use it for collection variables and
/// globals. Returns `(environment, key)` for every key added.
pub fn fold_variables_into(
    environments: &mut Vec<Environment>,
    vars: &[Variable],
) -> Vec<(String, String)> {
    if vars.is_empty() {
        return Vec::new();
    }
    if environments.is_empty() {
        let base = vars
            .iter()
            .find(|v| v.enabled && !v.secret && is_base_url_key(&v.key) && !v.value.is_empty())
            .map(|v| v.value.as_str());
        let mut local = default_environment(base);
        // The import's own `base_url` comes in below with its value.
        local
            .variables
            .retain(|x| !vars.iter().any(|v| v.key == x.key));
        environments.push(local);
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

#[cfg(test)]
mod tests;
