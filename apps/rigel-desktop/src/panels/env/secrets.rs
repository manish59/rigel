//! Secret storage seam (contract C4).
//!
//! Mirrors the trait lane 7 ships in `rigel-secrets`; the lead swaps this
//! module's items for that crate's at merge. Secret variable values never go
//! to the collection files (`rigel_model::fs` blanks them); they live here.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Result;
use rigel_model::Variable;

/// Identifies one secret.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecretKey {
    /// Collection id or root-path hash.
    pub scope: String,
    /// Environment name; `None` for collection variables.
    pub environment: Option<String>,
    /// Variable name.
    pub name: String,
}

/// A place to keep secret values (OS keychain in production).
pub trait SecretStore: Send + Sync {
    /// Read a secret.
    fn get(&self, key: &SecretKey) -> Result<Option<String>>;
    /// Write a secret.
    fn set(&self, key: &SecretKey, value: &str) -> Result<()>;
    /// Remove a secret (absent is fine).
    fn delete(&self, key: &SecretKey) -> Result<()>;
}

/// In-memory store (tests, and the fallback until the keychain store lands).
#[derive(Default)]
pub struct MemoryStore {
    map: Mutex<HashMap<SecretKey, String>>,
}

impl MemoryStore {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<SecretKey, String>>> {
        self.map
            .lock()
            .map_err(|_| anyhow::anyhow!("secret store poisoned"))
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, key: &SecretKey) -> Result<Option<String>> {
        Ok(self.lock()?.get(key).cloned())
    }
    fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
        self.lock()?.insert(key.clone(), value.to_owned());
        Ok(())
    }
    fn delete(&self, key: &SecretKey) -> Result<()> {
        self.lock()?.remove(key);
        Ok(())
    }
}

/// The process-wide store the editor uses.
pub fn default_store() -> Arc<dyn SecretStore> {
    static STORE: OnceLock<Arc<MemoryStore>> = OnceLock::new();
    STORE
        .get_or_init(|| Arc::new(MemoryStore::default()))
        .clone()
}

/// A stable scope id for a collection root (FNV-1a of the path).
pub fn scope_id(root: &Path) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in root.to_string_lossy().as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn key(scope: &str, env: Option<&str>, name: &str) -> SecretKey {
    SecretKey {
        scope: scope.to_owned(),
        environment: env.map(str::to_owned),
        name: name.to_owned(),
    }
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
        }
    }

    #[test]
    fn persist_then_fill_round_trip() {
        let st = MemoryStore::default();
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
        let st = MemoryStore::default();
        let a = vec![var("a", "1", true), var("b", "2", true)];
        persist_secrets(&st, "s", None, &a, &[]).unwrap();
        let b = vec![var("a", "", true), var("b", "2", false)];
        persist_secrets(&st, "s", None, &b, &a).unwrap();
        assert_eq!(st.get(&key("s", None, "a")).unwrap(), None);
        assert_eq!(st.get(&key("s", None, "b")).unwrap(), None);
    }

    #[test]
    fn rename_moves_and_purge_removes() {
        let st = MemoryStore::default();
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
        assert_eq!(scope_id(Path::new("/a")), scope_id(Path::new("/a")));
        assert_ne!(scope_id(Path::new("/a")), scope_id(Path::new("/b")));
    }
}
