//! Authoring for AI agents: a secret-blind project overview, item writes checked by the
//! validator, and cross-service tests (HTTP → database → message → Redis) generated as plain
//! files with Python scripts that pass values between the steps.
//!
//! Everything returned names things (files, items, variables, connections); no value of an
//! environment variable or connection is ever read into a result. Writes stay inside the
//! collection: folder and file names are checked segment by segment, symlinked folders are
//! refused, and the final path is checked against the collection root after canonicalizing.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rigel_model::project::{self, CONNECTIONS_DIR};
use rigel_model::{Request, RequestKind};
use serde_json::{Value, json};

// Cross-service test authoring lives in `rigel-assure`, shared with the desktop wizard.
use rigel_assure::author::rel;
pub use rigel_assure::author::{
    CrossTestSpec, Expect, FileText, MatchSpec, Save, Step, create_cross_test, cross_test_files,
    existing_item_path, new_item_path, new_manual_path, preview, project_root, unset_before_use,
    write_items,
};

/// The file-format guide for agents (`docs/file-format.md`).
pub const GUIDE: &str = include_str!("../../../docs/file-format.md");
/// URI of the guide as an MCP resource.
pub const GUIDE_URI: &str = "rigel://docs/file-format";

/// Items listed per collection in [`overview`].
const MAX_ITEMS: usize = 300;

// ------------------------------------------------------------------ overview

/// Names-only view of a project: environments (variable names), connections (name, kind,
/// family) and collections (folders and items). `served` marks collections the agent may
/// run; `mask` hides credential-looking text in item targets.
pub fn overview(project: &Path, served: &[PathBuf], mask: impl Fn(&str) -> String) -> Value {
    let meta = project::load_project(project).ok();
    let mut envs = Vec::new();
    if let Ok(files) = rigel_model::fs::environment_files(&project.join(rigel_model::fs::ENV_DIR)) {
        for (e, path) in files {
            let (secret, plain): (Vec<_>, Vec<_>) = e.variables.iter().partition(|v| v.secret);
            envs.push(json!({
                "name": e.name,
                "file": rel(project, &path),
                "production": rigel_model::env::is_production_env(&e),
                "variables": plain.iter().map(|v| v.key.as_str()).collect::<Vec<_>>(),
                "secret_variables": secret.iter().map(|v| v.key.as_str()).collect::<Vec<_>>(),
            }));
        }
    }
    let mut conns = Vec::new();
    let croot = project.join(CONNECTIONS_DIR);
    for family in project::CONNECTION_FOLDERS {
        let dir = croot.join(family);
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "toml"))
            .collect();
        files.sort();
        for p in files {
            let name = p
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let kind = std::fs::read_to_string(&p)
                .ok()
                .and_then(|t| t.parse::<toml::Table>().ok())
                .and_then(|t| t.get("kind").and_then(|k| k.as_str().map(str::to_owned)))
                .unwrap_or_else(|| {
                    if family == "messaging" {
                        name.clone()
                    } else {
                        String::new()
                    }
                });
            conns.push(
                json!({"name": name, "family": family, "kind": kind, "file": rel(project, &p)}),
            );
        }
    }
    let served_canon: Vec<PathBuf> = served
        .iter()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    let mut collections = Vec::new();
    for c in project::find_collections(project) {
        let canon = std::fs::canonicalize(&c).unwrap_or_else(|_| c.clone());
        let entry = match rigel_model::fs::load_collection(&c) {
            Ok(col) => {
                let flat = col.flatten();
                let items: Vec<Value> = flat
                    .iter()
                    .take(MAX_ITEMS)
                    .map(|(_, it)| item_summary(&it.path, &it.request, &mask))
                    .collect();
                let mut folders = BTreeSet::new();
                for (anc, _) in &flat {
                    if let Some(f) = anc.last()
                        && !f.path.is_empty()
                    {
                        folders.insert(f.path.clone());
                    }
                }
                json!({
                    "name": col.meta.name,
                    "path": rel(project, &c),
                    "served": served_canon.contains(&canon),
                    "folders": folders,
                    "items": items,
                    "items_total": flat.len(),
                })
            }
            Err(e) => json!({
                "path": rel(project, &c),
                "served": served_canon.contains(&canon),
                "error": load_error(&e),
            }),
        };
        collections.push(entry);
    }
    json!({
        "project": {
            "name": meta.as_ref().map(|m| m.name.clone()),
            "root": project.display().to_string(),
            "selected_environment": meta.as_ref().and_then(|m| m.environment.clone()),
        },
        "environments": envs,
        "connections": conns,
        "collections": collections,
        "guide": GUIDE_URI,
        "next": "Write items with create_item / create_cross_test, check them with validate, \
                 then run. Variable values are never shown; refer to them as {{name}}.",
    })
}

fn item_summary(path: &str, r: &Request, mask: &impl Fn(&str) -> String) -> Value {
    let mut v = json!({"path": path, "name": r.name, "kind": r.kind.as_str()});
    match r.kind {
        RequestKind::Db => {
            if let Some(db) = &r.db {
                v["connection"] = json!(db.connection);
            }
        }
        RequestKind::Message => {
            if let Some(m) = &r.message {
                v["source"] = json!(m.source);
                v["mode"] = json!(if m.publish.is_some() {
                    "publish"
                } else {
                    "wait"
                });
            }
        }
        RequestKind::Kafka => {
            if let Some(k) = &r.kafka {
                v["topic"] = json!(k.topic);
            }
        }
        RequestKind::Mail => {
            if let Some(m) = &r.mail {
                v["to"] = json!(m.to);
                v["subject"] = json!(m.subject);
            }
        }
        _ => {
            v["method"] = json!(r.method.to_uppercase());
            v["url"] = json!(mask(&r.url));
        }
    }
    v
}

/// A load error without the file's content (paths and the parser's message only).
pub(crate) fn load_error(e: &rigel_model::fs::FsError) -> String {
    use rigel_model::fs::FsError;
    match e {
        FsError::Parse { path, source } => {
            format!("{}: {}", path.display(), source.message().trim())
        }
        other => other.to_string().lines().next().unwrap_or("").to_owned(),
    }
}

/// The TOML text of an item given as TOML or as a JSON object with the same keys.
pub fn item_text(toml_text: Option<&str>, item: Option<&Value>) -> Result<String, String> {
    match (toml_text, item) {
        (Some(t), None) => Ok(t.to_owned()),
        (None, Some(v)) => {
            if !v.is_object() {
                return Err("`item` must be a JSON object with the keys of an item file".into());
            }
            let t = toml::Value::try_from(v)
                .map_err(|e| format!("`item` cannot be written as TOML: {e}"))?;
            toml::to_string_pretty(&t).map_err(|e| e.to_string())
        }
        (Some(_), Some(_)) => Err("give `toml` or `item`, not both".into()),
        (None, None) => Err("give the item as `toml` (file text) or `item` (JSON)".into()),
    }
}

/// True when the item text is a manual step (`kind = "manual"`).
pub fn is_manual_text(text: &str) -> bool {
    text.parse::<toml::Table>()
        .ok()
        .and_then(|t| {
            t.get("kind")
                .and_then(|k| k.as_str().map(|k| k == "manual"))
        })
        .unwrap_or(false)
}

/// The item's `name` from its text, if it parses.
pub fn name_of(text: &str) -> Option<String> {
    toml::from_str::<Request>(text).ok().map(|r| r.name)
}

/// Words in a variable name that mark a credential (compared without `-`, `_`, spaces, case).
const SECRET_KEY_WORDS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "apikey",
    "accesskey",
    "privatekey",
    "credential",
    "session",
    "cookie",
    "signature",
    "bearer",
    "jwt",
    "dsn",
    "passphrase",
    "connectionstring",
];

/// Names ending in `key` that are identifiers, not credentials.
const KEY_NOT_SECRET: &[&str] = &[
    "partitionkey",
    "primarykey",
    "foreignkey",
    "sortkey",
    "messagekey",
    "cachekey",
    "idempotencykey",
    "hashkey",
    "rowkey",
    "uniquekey",
];

/// True when a variable named `key` looks like it holds a credential. Locators such as
/// `token_url` are not credentials (their values are still checked).
pub fn secret_looking_key(key: &str) -> bool {
    let n: String = key
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    let locator = ["url", "uri", "endpoint", "path", "host"]
        .iter()
        .any(|s| n.ends_with(s));
    if locator {
        return false;
    }
    let auth = (n.starts_with("auth") && !n.starts_with("author")) || n.ends_with("auth");
    let otp = n.starts_with("otp") || n.ends_with("otp");
    let key_suffix = n.ends_with("key") && !KEY_NOT_SECRET.contains(&n.as_str());
    auth || otp || key_suffix || SECRET_KEY_WORDS.iter().any(|w| n.contains(w))
}

/// True when a value looks like (or embeds) a credential: a password in a URL, a
/// `password=`/`token=` pair, a Basic/Bearer value or a long high-entropy token.
pub fn secret_looking_value(value: &str) -> bool {
    use regex::Regex;
    use std::sync::OnceLock;
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            r"(?i)[a-z][a-z0-9+.\-]*://[^/\s:@]*:[^/\s@{]+@",
            r"(?i)(^|[\s;&?,])(password|passwd|pwd|pass|secret|token|apikey|api_key|accesskey|sig|signature)\s*=\s*[^\s&;{]",
            r"(?i)^\s*(basic|bearer)\s+\S+",
        ]
        .iter()
        .filter_map(|r| Regex::new(r).ok())
        .collect()
    });
    if res.iter().any(|r| r.is_match(value)) {
        return true;
    }
    value
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+')))
        .any(|chunk| {
            chunk.len() >= 24
                && chunk.bytes().any(|b| b.is_ascii_digit())
                && chunk.bytes().any(|b| b.is_ascii_alphabetic())
                && rigel_secretscan::entropy(chunk) >= 3.5
        })
}

const SECRETS_ELSEWHERE: &str = "Secrets never go in project files: the person sets them in the \
    Rigel app (stored in the vault/keychain) or with `rigel secrets`, and CI supplies them as \
    RIGEL_SECRET_* environment variables. Reference one in items as {{name}}";

/// `set_env_var`: write a plain (non-secret) variable into `environments/<env>.toml`, creating
/// the environment when missing. Refuses secret-looking keys and values, secret variables,
/// production environments, symbolic links and `description`s that look like credentials.
/// The result names things only; it never echoes the value.
pub fn set_env_var(
    project: &Path,
    env: &str,
    key: &str,
    value: &str,
    description: Option<&str>,
) -> Result<Value, String> {
    let env = env.trim();
    if env.is_empty() || env.len() > 64 || env.chars().any(|c| c.is_control()) {
        return Err("`env` must be a short environment name such as `local` or `qa`".into());
    }
    if rigel_model::env::is_production(env, false) {
        return Err(format!(
            "`{env}` looks like a production environment: production is read-only for agents, \
             nothing was written. A person edits it in the Rigel app"
        ));
    }
    if !rigel_model::env::valid_key(key) {
        return Err(format!(
            "`{key}` is not a valid variable name (no braces, quotes, backslashes or line breaks)"
        ));
    }
    if value.len() > 4096 {
        return Err("`value` is longer than 4096 bytes; it is not a plain setting".into());
    }
    // A paging cursor (`continuationToken = "2026-12-03|1"`) is a position, not a secret:
    // the value is weighed with the name (ADR 0048).
    if secret_looking_key(key) && !rigel_secretscan::is_paging_cursor(key, value) {
        return Err(format!(
            "`{key}` looks like a secret, so set_env_var will not write it. {SECRETS_ELSEWHERE}"
        ));
    }
    if secret_looking_value(value) || rigel_model::is_reference(value.trim()) {
        return Err(format!(
            "`value` looks like a credential (or a secret reference), so nothing was written. \
             {SECRETS_ELSEWHERE}"
        ));
    }
    let mut texts = vec![("value", format!("{key} = \"{}\"", value.replace('"', "'")))];
    if let Some(d) = description {
        texts.push(("description", d.to_owned()));
    }
    for (what, text) in &texts {
        if !rigel_secretscan::scan_text(what, text).is_empty() {
            return Err(format!(
                "`{what}` looks like a credential, so nothing was written. {SECRETS_ELSEWHERE}"
            ));
        }
    }

    let dir = project.join(rigel_model::fs::ENV_DIR);
    let link = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    if link(&dir) || (dir.exists() && !rigel_model::portable::is_within(&dir, project)) {
        return Err("`environments` is a symbolic link or outside the project; refusing".into());
    }
    let slug = rigel_model::fs::slugify(env);
    let target = dir.join(format!("{slug}.toml"));
    if link(&target) {
        return Err(format!(
            "environments/{slug}.toml is a symbolic link; refusing to write through it"
        ));
    }
    // Match by name or by file name, and never overwrite a different environment's file.
    let stem_of = |p: &Path| {
        p.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let existing = rigel_model::fs::environment_files(&dir)
        .map_err(|e| load_error(&e))?
        .into_iter()
        .find(|(e, p)| {
            e.name.eq_ignore_ascii_case(env) || stem_of(p).eq_ignore_ascii_case(env) || p == &target
        });
    let (mut environment, path, created) = match existing {
        Some((e, p)) => (e, Some(p), false),
        None => (
            rigel_model::Environment {
                name: env.to_owned(),
                ..Default::default()
            },
            None,
            true,
        ),
    };
    if let Some(p) = &path
        && (link(p) || !rigel_model::portable::is_within(p, project))
    {
        return Err(
            "the environment file is a symbolic link or outside the project; refusing".into(),
        );
    }
    if rigel_model::env::is_production_env(&environment)
        || rigel_model::env::is_production(&stem_of(path.as_deref().unwrap_or(&target)), false)
    {
        return Err(format!(
            "environment `{}` is marked production: it is read-only for agents, nothing was \
             written. A person edits it in the Rigel app",
            environment.name
        ));
    }
    let description = description.map(str::trim).filter(|d| !d.is_empty());
    let mut replaced = false;
    let mut was_disabled = false;
    match environment.variables.iter_mut().find(|v| v.key == key) {
        Some(v) if v.secret => {
            return Err(format!(
                "`{key}` is a secret variable in `{}`; set_env_var never touches secrets. \
                 {SECRETS_ELSEWHERE}",
                environment.name
            ));
        }
        Some(v) => {
            v.value = value.to_owned();
            if let Some(d) = description {
                v.description = Some(d.to_owned());
            }
            replaced = true;
            was_disabled = !v.enabled;
        }
        None => environment.variables.push(rigel_model::Variable {
            key: key.to_owned(),
            value: value.to_owned(),
            description: description.map(str::to_owned),
            enabled: true,
            ..Default::default()
        }),
    }
    let file = match path {
        Some(p) => {
            rigel_model::fs::save_environment_file(&p, &environment).map_err(|e| e.to_string())?;
            p
        }
        None => {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            rigel_model::fs::save_environment_file(&target, &environment)
                .map_err(|e| e.to_string())?;
            target
        }
    };
    let mut out = json!({
        "environment": environment.name,
        "file": rel(project, &file),
        "key": key,
        "created_environment": created,
        "replaced": replaced,
        "variables": environment.variables.iter().filter(|v| !v.secret).map(|v| v.key.as_str()).collect::<Vec<_>>(),
        "secret_variables": environment.variables.iter().filter(|v| v.secret).map(|v| v.key.as_str()).collect::<Vec<_>>(),
        "note": "Plain value written (not a secret). The file was rewritten by Rigel, so comments and formatting in it are not kept. Secrets are set by a person, never here.",
    });
    if was_disabled {
        out["enabled"] = json!(false);
        out["hint"] = json!(
            "this variable is disabled in the environment, so runs still do not use the new value; a person enables it in the Rigel app"
        );
    }
    Ok(out)
}

// ------------------------------------------------------------------ delete

/// What [`delete_item`] removed.
#[derive(Debug)]
pub struct Deleted {
    /// `file` or `folder`.
    pub kind: &'static str,
    /// Files removed, relative to the project, `/`-separated.
    pub files: Vec<String>,
    /// Folders removed (a folder delete only), relative to the project.
    pub folders: Vec<String>,
    /// Requirement ids the removed items said they verify.
    pub verified: Vec<String>,
}

/// Collect the files under `dir` that may be deleted; refuse symlinks and anything that is
/// not a Rigel item file or `folder.toml`. Folders are listed children first.
fn plan_folder_delete(
    dir: &Path,
    files: &mut Vec<PathBuf>,
    dirs: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            return Err(format!(
                "`{name}` inside the folder is a symbolic link; refusing to delete"
            ));
        }
        if ft.is_dir() {
            plan_folder_delete(&path, files, dirs)?;
        } else if name == rigel_model::fs::FOLDER_FILE || rigel_model::fs::is_item_file(&name) {
            files.push(path);
        } else {
            return Err(format!(
                "the folder holds `{name}`, which is not a Rigel item (only *.req.toml, \
                 *.manual.toml and folder.toml are deleted); nothing was removed. Delete the \
                 requests one by one or ask the user to remove the folder"
            ));
        }
    }
    dirs.push(dir.to_path_buf());
    Ok(())
}

/// Remove one file after checking, right before, that it is still a plain file (not a
/// symlink) inside `collection`.
fn remove_checked(collection: &Path, project: &Path, f: &Path) -> Result<(), String> {
    let shown = rel(project, f);
    let meta = std::fs::symlink_metadata(f).map_err(|e| format!("cannot delete `{shown}`: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "`{shown}` is no longer a plain file (a symbolic link?); refusing to delete"
        ));
    }
    if !rigel_model::portable::is_within(f, collection) {
        return Err(format!(
            "`{shown}` is outside the collection; refusing to delete"
        ));
    }
    std::fs::remove_file(f).map_err(|e| format!("cannot delete `{shown}`: {e}"))
}

/// Requirement ids an item file lists in `[validation].verifies` (empty when unreadable).
fn verified_by(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(v) = text.parse::<toml::Table>() else {
        return Vec::new();
    };
    v.get("validation")
        .and_then(|v| v.get("verifies"))
        .and_then(toml::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Delete one request/manual/test file, or a folder holding only Rigel item files and
/// `folder.toml`, inside `collection`. Refuses paths outside the collection, symlinks, the
/// collection root, `rigel.toml` and anything that is not a Rigel item. Files are in git, so
/// there is no other restriction.
pub fn delete_item(collection: &Path, project: &Path, rel_path: &str) -> Result<Deleted, String> {
    let cleaned = rel_path.trim().trim_matches(['/', '\\']).replace('\\', "/");
    if cleaned.is_empty() || cleaned == "." {
        return Err("refusing to delete the collection root".into());
    }
    let segs = rigel_assure::author::segments(&cleaned)?;
    if segs.is_empty() {
        return Err("refusing to delete the collection root".into());
    }
    let last = segs.last().map(String::as_str).unwrap_or_default();
    if last == rigel_model::fs::COLLECTION_FILE || last == rigel_model::project::PROJECT_FILE {
        return Err(format!("refusing to delete `{last}`"));
    }
    rigel_assure::author::no_symlinks(collection, &segs)?;
    let path = segs.iter().fold(collection.to_path_buf(), |p, s| p.join(s));
    let meta = std::fs::symlink_metadata(&path)
        .map_err(|_| format!("no item or folder at `{cleaned}` (see project_overview)"))?;
    if meta.file_type().is_symlink() {
        return Err("refusing to delete a symbolic link".into());
    }
    if !rigel_model::portable::is_within(&path, collection) {
        return Err("the path is outside the collection".into());
    }
    if meta.is_file() {
        if !rigel_model::fs::is_item_file(last) {
            return Err(format!(
                "`{cleaned}` is not a request or manual step (*.req.toml, *.manual.toml)"
            ));
        }
        let verified = verified_by(&path);
        remove_checked(collection, project, &path)?;
        return Ok(Deleted {
            kind: "file",
            files: vec![rel(project, &path)],
            folders: Vec::new(),
            verified,
        });
    }
    if !meta.is_dir() {
        return Err(format!("`{cleaned}` is not a file or folder"));
    }
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    plan_folder_delete(&path, &mut files, &mut dirs)?;
    files.sort();
    let mut verified: BTreeSet<String> = BTreeSet::new();
    for f in &files {
        verified.extend(verified_by(f));
    }
    for f in &files {
        remove_checked(collection, project, f)?;
    }
    // Children come first; `remove_dir` only removes empty folders, so anything unexpected
    // that appeared meanwhile survives.
    for d in &dirs {
        std::fs::remove_dir(d).map_err(|e| format!("cannot remove `{}`: {e}", rel(project, d)))?;
    }
    Ok(Deleted {
        kind: "folder",
        files: files.iter().map(|f| rel(project, f)).collect(),
        folders: dirs.iter().map(|d| rel(project, d)).collect(),
        verified: verified.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_text_from_json_or_toml() {
        let t = item_text(
            None,
            Some(&json!({"name": "x", "method": "GET", "url": "{{u}}"})),
        )
        .unwrap();
        assert!(t.contains("name = \"x\""), "{t}");
        assert!(item_text(Some("name = \"x\""), Some(&json!({}))).is_err());
        assert!(item_text(None, Some(&json!([1]))).is_err());
    }

    #[test]
    fn secret_heuristics() {
        for k in [
            "api_key",
            "auth",
            "jwt",
            "db_dsn",
            "passphrase",
            "otp",
            "connection_string",
            "signing_key",
        ] {
            assert!(secret_looking_key(k), "{k}");
        }
        for k in ["keyspace", "base_url", "region", "partition_key", "author"] {
            assert!(!secret_looking_key(k), "{k}");
        }
        for v in [
            "postgres://app:s3cr3tpw@db.internal/orders",
            "host=db;user=a;password=hunter2",
            "Bearer abc.def",
            "Basic dXNlcjpwYXNz",
            "Zk3Jq9Xw2Lp8Vn4Rt7Ys1Hd6Bc5Mf0A",
        ] {
            assert!(secret_looking_value(v), "{v}");
        }
        for v in [
            "https://api.example.com/v1/orders?page=2",
            "postgres://db.internal:5432/orders",
            "eu-west-1",
            "https://my-long-service-name.internal.example.com/health",
        ] {
            assert!(!secret_looking_value(v), "{v}");
        }
    }
}
