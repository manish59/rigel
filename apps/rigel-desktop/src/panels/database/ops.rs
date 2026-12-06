//! The blocking side of Edit, Duplicate and Delete on a saved connection: item references,
//! keychain entries and connection files. No gpui; run on the blocking pool.

use std::path::{Path, PathBuf};

use rigel_db::ConnectionConfig;
use rigel_model::{Folder, Item, Request, RequestKind};
use rigel_secrets::{SecretKey, SecretStore};

use super::model;

/// Credentials the form generates names for (`DB_<NAME>_<WHAT>`).
pub const WHATS: [&str; 3] = ["USER", "PASSWORD", "URL"];

/// Every `[db]` item of the collection that names connection `name`: its file and contents.
pub fn items_using(root: &Path, name: &str) -> Result<Vec<(PathBuf, Request)>, String> {
    fn walk(f: &Folder, root: &Path, name: &str, out: &mut Vec<(PathBuf, Request)>) {
        for it in &f.items {
            match it {
                Item::Folder(sub) => walk(sub, root, name, out),
                Item::Request(r)
                    if r.request.kind == RequestKind::Db
                        && r.request.db.as_ref().is_some_and(|d| d.connection == name) =>
                {
                    out.push((root.join(&r.path), r.request.clone()));
                }
                Item::Request(_) => {}
            }
        }
    }
    let coll = rigel_model::fs::load_collection(root).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    walk(&coll.root, root, name, &mut out);
    Ok(out)
}

/// How many items use connection `name` (0 when the folder is not a collection).
pub fn count_uses(root: &Path, name: &str) -> usize {
    items_using(root, name).map_or(0, |v| v.len())
}

/// Point every item using `old` at `new`. Returns how many files were rewritten.
pub fn rewrite_uses(root: &Path, old: &str, new: &str) -> Result<usize, String> {
    if !root.join(rigel_model::fs::COLLECTION_FILE).exists() {
        return Ok(0);
    }
    let items = items_using(root, old)?;
    for (path, mut req) in items.iter().cloned() {
        if let Some(d) = req.db.as_mut() {
            d.connection = new.to_owned();
        }
        rigel_model::fs::save_request(&path, &req)
            .map_err(|e| format!("Cannot update {}: {e}", path.display()))?;
    }
    Ok(items.len())
}

/// Names of the collection's environments.
pub fn env_names(root: &Path) -> Vec<String> {
    super::conn::load_envs(root)
        .into_iter()
        .map(|e| e.name)
        .collect()
}

/// The keychain entries a connection owns: the generated `DB_<NAME>_*` names and any of
/// its `*_var` that start with that prefix.
pub fn owned_secret_names(name: &str, cfg: Option<&ConnectionConfig>) -> Vec<String> {
    let prefix = model::secret_var_name(name, "");
    let mut out: Vec<String> = WHATS
        .iter()
        .map(|w| model::secret_var_name(name, w))
        .collect();
    if let Some(c) = cfg {
        for v in [&c.user_var, &c.password_var, &c.url_var]
            .into_iter()
            .flatten()
        {
            if v.starts_with(&prefix) && !out.contains(v) {
                out.push(v.clone());
            }
        }
    }
    out
}

/// Remove `databases/<name>.toml` and the keychain entries it owns (collection-wide and
/// for every environment `envs`). Items naming it are left as they are: they show the
/// missing-connection callout.
pub fn delete_connection(
    root: &Path,
    name: &str,
    store: &dyn SecretStore,
    scope: &str,
    envs: &[String],
) -> Result<(), String> {
    let cfg = rigel_db::load_connection(&crate::project_ui::conns(root), name).ok();
    let path = rigel_db::config::connection_path(&crate::project_ui::conns(root), name);
    std::fs::remove_file(&path).map_err(|e| format!("Cannot remove {}: {e}", path.display()))?;
    for var in owned_secret_names(name, cfg.as_ref()) {
        for env in std::iter::once(None).chain(envs.iter().map(|e| Some(e.as_str()))) {
            let _ = store.delete(&SecretKey::new(scope, env, &var));
        }
    }
    Ok(())
}

/// Move keychain entries `(old variable, new variable)` collection-wide and for every
/// environment. An entry already written for the new name (`written`: `(env, variable)`,
/// typed in the form) wins; the old entry is removed either way.
pub fn move_secrets(
    store: &dyn SecretStore,
    scope: &str,
    envs: &[String],
    pairs: &[(String, String)],
    written: &[(Option<String>, String)],
) -> Vec<String> {
    let mut warnings = Vec::new();
    for (old, new) in pairs {
        if old == new {
            continue;
        }
        for env in std::iter::once(None).chain(envs.iter().map(|e| Some(e.as_str()))) {
            let from = SecretKey::new(scope, env, old);
            let Ok(Some(v)) = store.get(&from) else {
                continue;
            };
            let typed = written.iter().any(|(e, n)| e.as_deref() == env && n == new);
            if !typed && let Err(e) = store.set(&SecretKey::new(scope, env, new), &v) {
                warnings.push(format!("{new}: cannot store the secret: {e}"));
                continue;
            }
            let _ = store.delete(&from);
        }
    }
    warnings
}

/// The first free name for a copy of `name`: `<name>-copy`, `<name>-copy-2`, …
pub fn copy_name(name: &str, taken: &[String]) -> String {
    let base = format!("{name}-copy");
    let mut cand = base.clone();
    let mut n = 2;
    while taken.contains(&cand) {
        cand = format!("{base}-{n}");
        n += 1;
    }
    cand
}

/// "Duplicate": write `databases/<new>.toml` from `name`. Generated variable names follow
/// the new name; keychain entries and the environment values of its `{{variables}}` are
/// copied (never moved).
pub fn duplicate_connection(
    root: &Path,
    name: &str,
    new: &str,
    store: &dyn SecretStore,
    scope: &str,
) -> Result<(), String> {
    let cfg = rigel_db::load_connection(&crate::project_ui::conns(root), name)
        .map_err(|e| e.to_string())?;
    if rigel_db::config::connection_path(&crate::project_ui::conns(root), new).exists() {
        return Err(format!("A connection named {new} already exists"));
    }
    let (copy, pairs) = super::carry::renamed(&cfg, name, new);
    let envs = env_names(root);
    for (old, nv) in pairs.iter().filter(|(o, n)| o != n) {
        for env in std::iter::once(None).chain(envs.iter().map(|e| Some(e.as_str()))) {
            if let Ok(Some(v)) = store.get(&SecretKey::new(scope, env, old)) {
                store
                    .set(&SecretKey::new(scope, env, nv), &v)
                    .map_err(|e| format!("Cannot copy the secret {old}: {e}"))?;
            }
        }
    }
    // Environment values of renamed `{{variables}}`.
    let all = super::conn::load_envs(root);
    let mut per_env: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for e in &all {
        let vals: Vec<(String, String)> = pairs
            .iter()
            .filter(|(o, n)| o != n)
            .filter_map(|(o, n)| {
                e.vars
                    .iter()
                    .find(|(k, _)| k == o)
                    .map(|(_, v)| (n.clone(), v.clone()))
            })
            .collect();
        if !vals.is_empty() {
            per_env.push((e.name.clone(), vals));
        }
    }
    if !per_env.is_empty() {
        super::conn::write_env_values(root, &per_env)?;
    }
    rigel_db::save_connection(&crate::project_ui::conns(root), new, &copy)
        .map_err(|e| format!("Cannot save databases/{new}.toml: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::DbSpec;
    use rigel_secrets::MemoryStore;

    fn item(conn: &str) -> Request {
        let mut r = Request::new("q", "GET", "");
        r.kind = RequestKind::Db;
        r.db = Some(DbSpec {
            connection: conn.into(),
            sql: "SELECT 1".into(),
            params: Vec::new(),
        });
        r
    }

    #[test]
    fn rewrite_counts_and_updates_only_matching_items() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::write(root.join("rigel.toml"), "name = \"c\"\nformat = 1\n").unwrap();
        std::fs::write(root.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for (p, c) in [
            ("a.req.toml", "pg"),
            ("sub/b.req.toml", "pg"),
            ("c.req.toml", "x"),
        ] {
            rigel_model::fs::save_request(&root.join(p), &item(c)).unwrap();
        }
        assert_eq!(count_uses(root, "pg"), 2);
        assert_eq!(rewrite_uses(root, "pg", "main").unwrap(), 2);
        assert_eq!(count_uses(root, "pg"), 0);
        assert_eq!(count_uses(root, "main"), 2);
        assert_eq!(count_uses(root, "x"), 1);
    }

    #[test]
    fn move_keeps_typed_values_and_removes_the_old_entries() {
        let s = MemoryStore::new();
        let envs = vec!["dev".to_owned()];
        let k = |e: Option<&str>, n: &str| SecretKey::new("sc", e, n);
        s.set(&k(None, "DB_A_USER"), "ada").unwrap();
        s.set(&k(Some("dev"), "DB_A_PASSWORD"), "old").unwrap();
        let pairs = vec![
            ("DB_A_USER".to_owned(), "DB_B_USER".to_owned()),
            ("DB_A_PASSWORD".to_owned(), "DB_B_PASSWORD".to_owned()),
        ];
        s.set(&k(Some("dev"), "DB_B_PASSWORD"), "typed").unwrap();
        let w = move_secrets(
            &s,
            "sc",
            &envs,
            &pairs,
            &[(Some("dev".into()), "DB_B_PASSWORD".into())],
        );
        assert!(w.is_empty());
        assert_eq!(
            s.get(&k(None, "DB_B_USER")).unwrap().as_deref(),
            Some("ada")
        );
        assert_eq!(
            s.get(&k(Some("dev"), "DB_B_PASSWORD")).unwrap().as_deref(),
            Some("typed")
        );
        assert!(s.get(&k(None, "DB_A_USER")).unwrap().is_none());
        assert!(s.get(&k(Some("dev"), "DB_A_PASSWORD")).unwrap().is_none());
    }

    #[test]
    fn copy_names_skip_taken_ones() {
        assert_eq!(copy_name("pg", &[]), "pg-copy");
        assert_eq!(
            copy_name("pg", &["pg-copy".into(), "pg-copy-2".into()]),
            "pg-copy-3"
        );
    }
}
