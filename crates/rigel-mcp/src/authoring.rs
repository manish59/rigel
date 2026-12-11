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
}
