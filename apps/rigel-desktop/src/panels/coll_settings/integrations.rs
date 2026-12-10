//! The collection's integration files: `storage/` and `observability/` connections and its
//! `browser.toml` (`pm.storage`, `pm.logs`, `pm.traces`, `pm.browser`). Listing, raw-file
//! save (validated the way a run loads it, never with a literal secret) and the run service.
//! The Connections sidebar section (`panels/conn_window`) is where people see and edit them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rigel_integrations::config::{self, BROWSER_FILE, FileKind, OBSERVABILITY_DIR, STORAGE_DIR};
use rigel_script::{VarMap, VariableScopes};

/// One connection file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// What it configures.
    pub kind: FileKind,
    /// Connection name (file stem), or `browser` for `browser.toml`.
    pub name: String,
    /// Path relative to the collection.
    pub rel: String,
}

/// Where the file of `item` lives: `browser.toml` in the collection at `root`, connections
/// in its project's `connections/` (ADR 0030).
pub fn path_of(root: &Path, kind: FileKind, rel: &str) -> PathBuf {
    match kind {
        FileKind::Browser => root.join(rel),
        _ => crate::project_ui::conns(root).join(rel),
    }
}

/// The connection files of the collection at `root`, grouped storage, observability, browser.
pub fn list(root: &Path) -> Vec<Item> {
    let mut out = vec![];
    let conns = crate::project_ui::conns(root);
    for (dir, kind) in [
        (STORAGE_DIR, FileKind::Storage),
        (OBSERVABILITY_DIR, FileKind::Observability),
    ] {
        for name in config::list_names(&conns, dir) {
            out.push(Item {
                kind,
                rel: format!("{dir}/{name}.toml"),
                name,
            });
        }
    }
    if root.join(BROWSER_FILE).is_file() {
        out.push(Item {
            kind: FileKind::Browser,
            name: "browser".into(),
            rel: BROWSER_FILE.into(),
        });
    }
    out
}

/// A name for a new file of `kind` that does not exist yet.
pub fn free_item(root: &Path, kind: FileKind) -> Item {
    match kind {
        FileKind::Browser => Item {
            kind,
            name: "browser".into(),
            rel: BROWSER_FILE.into(),
        },
        _ => {
            let (dir, base) = if kind == FileKind::Storage {
                (STORAGE_DIR, "store")
            } else {
                (OBSERVABILITY_DIR, "backend")
            };
            let mut n = 1;
            loop {
                let name = if n == 1 {
                    base.to_owned()
                } else {
                    format!("{base}-{n}")
                };
                let rel = format!("{dir}/{name}.toml");
                if !path_of(root, kind, &rel).exists() {
                    return Item { kind, name, rel };
                }
                n += 1;
            }
        }
    }
}

/// The item of a storage or observability file called `name` (the browser file has one name).
pub fn named_item(kind: FileKind, name: &str) -> Item {
    let dir = match kind {
        FileKind::Storage => STORAGE_DIR,
        FileKind::Observability => OBSERVABILITY_DIR,
        FileKind::Browser => return free_item(Path::new(""), kind),
    };
    let name = name.trim().to_owned();
    Item {
        kind,
        rel: format!("{dir}/{name}.toml"),
        name,
    }
}

/// Write `text` as the file of `item` after checking it loads and holds no literal secret.
/// `create`: the file is new, so a connection of that name in the group is refused rather
/// than overwritten.
pub fn save(root: &Path, item: &Item, text: &str, create: bool) -> Result<(), String> {
    if !config::valid_name(&item.name) {
        return Err(format!("`{}` is not a valid connection name", item.name));
    }
    let path = path_of(root, item.kind, &item.rel);
    if create && path.exists() {
        return Err(match item.kind {
            FileKind::Browser => "Browser settings already exist: edit them instead".into(),
            _ => format!(
                "A connection named `{}` already exists in this group",
                item.name
            ),
        });
    }
    config::validate(item.kind, text)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// Delete the file of `item`.
pub fn delete(root: &Path, item: &Item) -> Result<(), String> {
    std::fs::remove_file(path_of(root, item.kind, &item.rel)).map_err(|e| e.to_string())
}

/// The `pm.storage` / `pm.logs` / `pm.traces` / `pm.browser` service for a run of the
/// collection at `root`, or `None` when it has nothing configured. Call inside a tokio runtime.
pub fn service(
    root: &Path,
    environment: Option<&rigel_model::Environment>,
    overrides: &VarMap,
    run_id: &str,
) -> Option<Arc<rigel_integrations::Integrations>> {
    let root = rigel_model::portable::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if !rigel_integrations::Integrations::configured(&root) {
        return None;
    }
    let mut vars = VariableScopes::default();
    if let Some(e) = environment {
        for v in e.variables.iter().filter(|v| v.enabled) {
            vars.environment.insert(v.key.clone(), v.value.clone());
        }
    }
    vars.environment.extend(overrides.clone());
    let env_name = environment.map(|e| e.name.clone());
    let (store, scope) = crate::panels::env::secrets::store_for(&root);
    Some(rigel_integrations::Integrations::new(
        rigel_integrations::config::Context {
            scope,
            artifacts_dir: root.join(".rigel").join("artifacts"),
            root,
            vars,
            // The shared rule: named like production, or coloured red.
            production: environment.is_some_and(rigel_model::env::is_production_env),
            environment: env_name,
            store: Some(store),
            allow_prod_writes: false,
            run_id: run_id.to_owned(),
            guard: None,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_saves_validates_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(list(root).is_empty());

        let store = free_item(root, FileKind::Storage);
        assert_eq!(store.rel, "storage/store.toml");
        save(root, &store, config::template(FileKind::Storage), true).unwrap();
        let obs = free_item(root, FileKind::Observability);
        save(root, &obs, config::template(FileKind::Observability), true).unwrap();
        let b = free_item(root, FileKind::Browser);
        save(root, &b, config::template(FileKind::Browser), true).unwrap();

        let items = list(root);
        assert_eq!(
            items.iter().map(|i| i.rel.as_str()).collect::<Vec<_>>(),
            [
                "storage/store.toml",
                "observability/backend.toml",
                "browser.toml"
            ]
        );
        // A second storage connection gets the next free name.
        assert_eq!(free_item(root, FileKind::Storage).name, "store-2");

        // What was written loads the way a run loads it.
        let conns = crate::project_ui::conns(root);
        assert!(config::load_storage(&conns, "store").is_ok());
        assert!(config::load_observability(&conns, "backend").is_ok());
        assert!(config::load_browser(root).unwrap().enabled);

        // Editing an existing file overwrites it.
        save(root, &items[0], config::template(FileKind::Storage), false).unwrap();

        delete(root, &items[0]).unwrap();
        assert_eq!(list(root).len(), 2);
    }

    #[test]
    fn invalid_files_are_refused_before_they_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let item = free_item(dir.path(), FileKind::Storage);
        let e = save(
            dir.path(),
            &item,
            "kind = \"minio\"\nsecret = \"hunter2\"\n",
            true,
        )
        .unwrap_err();
        // A literal secret is refused before anything else (SEC-19).
        assert!(
            e.contains("literal secret") && e.contains("secret_var"),
            "{e}"
        );
        assert!(
            !crate::project_ui::conns(dir.path())
                .join("storage")
                .exists()
        );
        let bad = Item {
            name: "../x".into(),
            ..item
        };
        assert!(save(dir.path(), &bad, config::template(FileKind::Storage), true).is_err());
    }

    #[test]
    fn a_new_file_never_overwrites_a_connection_of_the_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let item = free_item(root, FileKind::Observability);
        // Someone saved `backend` (e.g. through the form) after the new file was started.
        save(root, &item, config::template(FileKind::Observability), true).unwrap();
        let e = save(root, &item, "kind = \"jaeger\"\nurl = \"http://x\"\n", true).unwrap_err();
        assert!(e.contains("already exists"), "{e}");
        let kept = std::fs::read_to_string(path_of(root, item.kind, &item.rel)).unwrap();
        assert!(kept.contains("loki"), "the first file is kept: {kept}");
        // The same name in another group is fine: names are unique within a group.
        let s = Item {
            kind: FileKind::Storage,
            name: "backend".into(),
            rel: "storage/backend.toml".into(),
        };
        save(root, &s, config::template(FileKind::Storage), true).unwrap();
        // Browser settings exist once.
        let b = free_item(root, FileKind::Browser);
        save(root, &b, config::template(FileKind::Browser), true).unwrap();
        assert!(save(root, &b, config::template(FileKind::Browser), true).is_err());
    }

    #[test]
    fn a_run_gets_a_service_only_when_something_is_configured() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _g = rt.enter();
        assert!(service(dir.path(), None, &VarMap::new(), "r").is_none());
        let b = free_item(dir.path(), FileKind::Browser);
        save(dir.path(), &b, config::template(FileKind::Browser), true).unwrap();
        assert!(service(dir.path(), None, &VarMap::new(), "r").is_some());
    }
}
