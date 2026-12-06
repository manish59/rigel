//! Secret helpers for the environment editor, over `rigel_secrets`.
//!
//! Secret variable values never go to the collection files (`rigel_model::fs`
//! blanks them); they live in the OS keychain ([`KeychainStore`] in the app,
//! [`MemoryStore`] in tests).

use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::Result;
use rigel_model::Variable;

#[cfg(test)]
pub use rigel_secrets::MemoryStore;
pub use rigel_secrets::{SecretKey, SecretStore};

/// The process-wide store: the OS keychain (an in-memory store under test and in
/// `--qa` runs, which must never touch the user's keychain).
pub fn default_store() -> Arc<dyn SecretStore> {
    static STORE: OnceLock<Arc<dyn SecretStore>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            if cfg!(test) || crate::qa::active() {
                Arc::new(rigel_secrets::MemoryStore::new())
            } else {
                Arc::new(rigel_secrets::KeychainStore::new())
            }
        })
        .clone()
}

/// The keychain scope of a collection: its project's id (ADR 0030). Reads
/// `rigel-project.toml` (blocking, small). Empty outside a project (nothing opens there).
pub fn scope_id(root: &Path) -> String {
    let root = rigel_model::portable::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    rigel_model::project::context_for(&root)
        .map(|c| c.id)
        .unwrap_or_default()
}

/// The process store and the keychain scope of the collection at `root`.
pub fn store_for(root: &Path) -> (Arc<dyn SecretStore>, String) {
    with_store(default_store(), root)
}

/// [`store_for`] over another store (tests, injected stores).
pub fn with_store(inner: Arc<dyn SecretStore>, root: &Path) -> (Arc<dyn SecretStore>, String) {
    (inner, scope_id(root))
}

fn key(scope: &str, env: Option<&str>, name: &str) -> SecretKey {
    SecretKey::new(scope, env, name)
}

/// Fill blank secret variables from the store. Returns how many were filled.
pub fn fill_secrets(
    store: &dyn SecretStore,
    scope: &str,
    env: Option<&str>,
    vars: &mut [Variable],
) -> usize {
    let mut n = 0;
    for v in vars.iter_mut().filter(|v| v.secret && v.value.is_empty()) {
        if let Ok(Some(s)) = store.get(&key(scope, env, &v.key)) {
            v.value = s;
            n += 1;
        }
    }
    n
}

/// Write secret values to the store (blank values delete), and drop stored
/// secrets for names in `previous` that are no longer secret variables.
pub fn persist_secrets(
    store: &dyn SecretStore,
    scope: &str,
    env: Option<&str>,
    vars: &[Variable],
    previous: &[Variable],
) -> Result<()> {
    for v in vars.iter().filter(|v| v.secret) {
        let k = key(scope, env, &v.key);
        if v.value.is_empty() {
            store.delete(&k)?;
        } else {
            store.set(&k, &v.value)?;
        }
    }
    for old in previous.iter().filter(|v| v.secret) {
        if !vars.iter().any(|v| v.secret && v.key == old.key) {
            store.delete(&key(scope, env, &old.key))?;
        }
    }
    Ok(())
}

/// Move every secret of `vars` from one environment name to another.
pub fn move_env_secrets(
    store: &dyn SecretStore,
    scope: &str,
    from: &str,
    to: &str,
    vars: &[Variable],
) -> Result<()> {
    for v in vars.iter().filter(|v| v.secret) {
        let old = key(scope, Some(from), &v.key);
        if let Some(val) = store.get(&old)? {
            store.set(&key(scope, Some(to), &v.key), &val)?;
        }
        store.delete(&old)?;
    }
    Ok(())
}

/// Delete every secret of an environment.
pub fn purge_env_secrets(
    store: &dyn SecretStore,
    scope: &str,
    env: &str,
    vars: &[Variable],
) -> Result<()> {
    for v in vars.iter().filter(|v| v.secret) {
        store.delete(&key(scope, Some(env), &v.key))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(k: &str, v: &str, secret: bool) -> Variable {
        Variable {
            description: Default::default(),
            key: k.into(),
            value: v.into(),
            secret,
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn persist_then_fill_round_trip() {
        let st = MemoryStore::new();
        let vars = vec![var("token", "abc", true), var("host", "x", false)];
        persist_secrets(&st, "s", Some("prod"), &vars, &[]).unwrap();
        let mut blank = vec![var("token", "", true), var("host", "x", false)];
        assert_eq!(fill_secrets(&st, "s", Some("prod"), &mut blank), 1);
        assert_eq!(blank[0].value, "abc");
        // Other environments and the collection scope are separate.
        let mut other = vec![var("token", "", true)];
        assert_eq!(fill_secrets(&st, "s", Some("dev"), &mut other), 0);
        assert_eq!(fill_secrets(&st, "s", None, &mut other), 0);
    }

    #[test]
    fn blank_value_and_unsecret_delete() {
        let st = MemoryStore::new();
        let a = vec![var("a", "1", true), var("b", "2", true)];
        persist_secrets(&st, "s", None, &a, &[]).unwrap();
        let b = vec![var("a", "", true), var("b", "2", false)];
        persist_secrets(&st, "s", None, &b, &a).unwrap();
        assert_eq!(st.get(&key("s", None, "a")).unwrap(), None);
        assert_eq!(st.get(&key("s", None, "b")).unwrap(), None);
    }

    #[test]
    fn rename_moves_and_purge_removes() {
        let st = MemoryStore::new();
        let v = vec![var("t", "z", true)];
        persist_secrets(&st, "s", Some("a"), &v, &[]).unwrap();
        move_env_secrets(&st, "s", "a", "b", &v).unwrap();
        assert_eq!(st.get(&key("s", Some("a"), "t")).unwrap(), None);
        assert_eq!(
            st.get(&key("s", Some("b"), "t")).unwrap().as_deref(),
            Some("z")
        );
        purge_env_secrets(&st, "s", "b", &v).unwrap();
        assert_eq!(st.get(&key("s", Some("b"), "t")).unwrap(), None);
    }

    #[test]
    fn scope_id_is_stable_and_distinct() {
        // The scope is the project's id: the same for every collection of a project.
        let (a, b) = (
            crate::test_project::project(),
            crate::test_project::project(),
        );
        let inner = a.path().join("collections/orders");
        std::fs::create_dir_all(&inner).unwrap();
        assert!(!scope_id(a.path()).is_empty());
        assert_eq!(scope_id(a.path()), scope_id(a.path()));
        assert_eq!(scope_id(a.path()), scope_id(&inner));
        assert_ne!(scope_id(a.path()), scope_id(b.path()));
    }
}
