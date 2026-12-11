//! Secret storage for Rigel: secret variable values live in an encrypted per-project vault
//! ([`VaultStore`], ADR 0037) under one OS-protected master key, never in collection files
//! (which are committed to git).

pub mod providers;
pub mod reference;
pub mod resolver;
pub mod vault;

pub use reference::{RefError, Reference, Scheme};
pub use resolver::{Config, SecretsResolver};
pub use vault::{
    KeyBackend, MasterKey, OsKeyBackend, VaultStore, default_store, key_file_fallback_in_use,
};

use std::collections::HashMap;
use std::sync::Mutex;

use indexmap::IndexMap;
use rigel_model::Variable;

/// Variable map as used by the engine and scripts (same type as `rigel_script::VarMap`).
pub type VarMap = IndexMap<String, String>;

/// Errors from a secret store.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The platform keychain reported a failure.
    #[error("keychain error: {0}")]
    Keychain(String),
    /// The secrets vault could not be read, written or locked.
    #[error("secrets vault: {0}")]
    Vault(String),
    /// The vault exists but the master key does not open it (wrong key or a changed file).
    /// Nothing is overwritten: reset it explicitly (`rigel secrets reset`) to start over.
    #[error(
        "Rigel can't decrypt the saved secrets for this project (the key changed or the file was \
         altered). Nothing was overwritten. To start over, reset them (`rigel secrets reset`, \
         which keeps the old file aside) and re-enter them"
    )]
    Undecryptable,
    /// The vault was written by a newer Rigel.
    #[error(
        "the saved secrets for this project were written by a newer Rigel; update Rigel to read \
         them"
    )]
    NewerFormat,
    /// The key that protects saved secrets is definitely gone or unusable (deleted keychain
    /// item, rebuilt Windows profile) while vaults exist. Resetting is the way forward.
    #[error("Rigel can't find the key that protects saved secrets: {0}")]
    KeyMissing(String),
    /// The master key could not be read from the OS (locked keychain, dismissed prompt, no
    /// keychain, an unreadable key file). Nothing was changed; fix it and retry.
    #[error("Rigel can't reach the key that protects saved secrets: {0}")]
    KeyUnavailable(String),
    /// The in-memory store lock was poisoned.
    #[error("secret store lock poisoned")]
    Poisoned,
}

/// Result alias for secret operations.
pub type Result<T> = std::result::Result<T, SecretError>;

/// Identifies one secret: a collection scope, an optional environment and a variable name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecretKey {
    /// The project id (see [`scope_for_project`]).
    pub scope: String,
    /// Environment name; `None` for named connection secrets shared by every environment.
    pub environment: Option<String>,
    /// Variable name.
    pub name: String,
}

impl SecretKey {
    /// Build a key.
    pub fn new(
        scope: impl Into<String>,
        environment: Option<&str>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            scope: scope.into(),
            environment: environment.map(str::to_owned),
            name: name.into(),
        }
    }

    /// Injective map key: `scope|env|name` with `%` and `|` escaped.
    pub fn account(&self) -> String {
        let esc = |s: &str| s.replace('%', "%25").replace('|', "%7C");
        match &self.environment {
            Some(e) => format!("{}|e:{}|{}", esc(&self.scope), esc(e), esc(&self.name)),
            None => format!("{}|-|{}", esc(&self.scope), esc(&self.name)),
        }
    }
}

/// Secret scope of a project (ADR 0030): its id, which moves with the folder. A
/// manifest without an id has no scope of its own (empty).
pub fn scope_for_project(meta: &rigel_model::project::ProjectMeta) -> String {
    meta.id.trim().to_owned()
}

/// What a reset did (or, for a preview, would do).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResetReport {
    /// Files set aside (preview: their current names).
    pub set_aside: Vec<String>,
    /// Vaults written by a newer Rigel: left alone, listed here.
    pub newer: Vec<String>,
}

/// A place to keep secret values.
pub trait SecretStore: Send + Sync {
    /// Fetch a secret; `Ok(None)` when absent.
    fn get(&self, key: &SecretKey) -> Result<Option<String>>;
    /// Store or replace a secret.
    fn set(&self, key: &SecretKey, value: &str) -> Result<()>;
    /// Remove a secret; removing a missing one is not an error.
    fn delete(&self, key: &SecretKey) -> Result<()>;
    /// Whether a secret with this key exists, the name compared without regard to ASCII case.
    /// The default asks [`SecretStore::get`] (and so copies the value); stores override it to
    /// answer without handing the value out.
    fn contains(&self, key: &SecretKey) -> Result<bool> {
        Ok(self.get(key)?.is_some())
    }
    /// Store a secret only when no secret of that name (ASCII case ignored) exists: `Ok(true)`
    /// when stored, `Ok(false)` when one was already there (left as it was). Stores make the
    /// check and the write one step; the default does not (a race is possible).
    fn set_new(&self, key: &SecretKey, value: &str) -> Result<bool> {
        if self.contains(key)? {
            return Ok(false);
        }
        self.set(key, value)?;
        Ok(true)
    }
    /// Drop anything cached for a project scope (call when a project closes).
    fn invalidate(&self, _scope: &str) {}
    /// Forget a remembered "key unavailable" failure so the next call asks the OS again.
    fn retry_key(&self) {}
    /// Set an unreadable project vault aside (renamed `<name>.vault.unreadable-<time>`) so
    /// secrets can be saved again. Returns the new file name, `None` when there was no vault.
    ///
    /// Refuses a vault that opens fine, and (without `force`) when the key is merely
    /// unavailable (locked, refused, transient): that is not a reason to discard secrets.
    fn reset(&self, _scope: &str, _force: bool) -> Result<Option<String>> {
        Ok(None)
    }
    /// [`SecretStore::reset`] for every vault file in the folder (every project, the GitHub
    /// sign-in, and stray copies such as sync-conflict files), skipping any that open fine
    /// and any written by a newer Rigel (reported in [`ResetReport::newer`]).
    fn reset_all(&self, _force: bool) -> Result<ResetReport> {
        Ok(ResetReport::default())
    }
    /// What [`SecretStore::reset`] (one project) or [`SecretStore::reset_all`] (`None`) would
    /// set aside right now, as current file names, without changing anything. Empty when
    /// there is nothing to reset.
    fn reset_preview(&self, _scope: Option<&str>, _force: bool) -> Result<ResetReport> {
        Ok(ResetReport::default())
    }
}

/// In-memory store for tests.
#[derive(Debug, Default)]
pub struct MemoryStore(Mutex<HashMap<SecretKey, String>>);

impl MemoryStore {
    /// Empty store.
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, key: &SecretKey) -> Result<Option<String>> {
        let map = self.0.lock().map_err(|_| SecretError::Poisoned)?;
        Ok(map.get(key).cloned())
    }
    fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
        let mut map = self.0.lock().map_err(|_| SecretError::Poisoned)?;
        map.insert(key.clone(), value.to_owned());
        Ok(())
    }
    fn delete(&self, key: &SecretKey) -> Result<()> {
        let mut map = self.0.lock().map_err(|_| SecretError::Poisoned)?;
        map.remove(key);
        Ok(())
    }
    fn contains(&self, key: &SecretKey) -> Result<bool> {
        let map = self.0.lock().map_err(|_| SecretError::Poisoned)?;
        Ok(map.keys().any(|k| same_key(k, key)))
    }
    fn set_new(&self, key: &SecretKey, value: &str) -> Result<bool> {
        let mut map = self.0.lock().map_err(|_| SecretError::Poisoned)?;
        if map.keys().any(|k| same_key(k, key)) {
            return Ok(false);
        }
        map.insert(key.clone(), value.to_owned());
        Ok(true)
    }
}

/// The same scope and environment and a name that differs at most in ASCII case.
fn same_key(a: &SecretKey, b: &SecretKey) -> bool {
    a.scope == b.scope && a.environment == b.environment && a.name.eq_ignore_ascii_case(&b.name)
}

/// Fill secret variables whose value is blank from the store into `out`.
///
/// Non-secret and disabled variables are ignored; a non-blank value already
/// in `out` is never overwritten. Returns how many were filled.
pub fn resolve_secrets(
    store: &dyn SecretStore,
    scope: &str,
    env: Option<&str>,
    vars: &[Variable],
    out: &mut VarMap,
) -> Result<usize> {
    let mut filled = 0;
    for v in vars.iter().filter(|v| v.secret && v.enabled) {
        if !v.value.is_empty() {
            out.entry(v.key.clone()).or_insert_with(|| v.value.clone());
            continue;
        }
        if out.get(&v.key).is_some_and(|x| !x.is_empty()) {
            continue;
        }
        if let Some(val) = store.get(&SecretKey::new(scope, env, &v.key))? {
            out.insert(v.key.clone(), val);
            filled += 1;
        }
    }
    Ok(filled)
}

/// Look up the secret a connection file names (`password_var = "NAME"`): the run's
/// variables (`vars`), then the store for `env`, then the store at collection level, then
/// the process variable `RIGEL_SECRET_<NAME>`. Never a bare process variable: a shared file
/// must not be able to name `GITHUB_TOKEN` as its password. Blank values count as missing.
pub fn lookup_named(
    vars: &dyn Fn(&str) -> Option<String>,
    store: Option<&dyn SecretStore>,
    scope: &str,
    env: Option<&str>,
    name: &str,
) -> Option<String> {
    if let Some(v) = vars(name).filter(|v| !v.is_empty()) {
        return Some(v);
    }
    if let Some(store) = store {
        for e in [env, None] {
            if let Ok(Some(v)) = store.get(&SecretKey::new(scope, e, name))
                && !v.is_empty()
            {
                return Some(v);
            }
            if env.is_none() {
                break;
            }
        }
    }
    std::env::var(format!("RIGEL_SECRET_{name}"))
        .ok()
        .filter(|v| !v.is_empty())
}

/// Move non-blank secret values out of `vars` into the store and blank them.
///
/// Secrets are not kept in the workspace session (it only holds request
/// drafts) and `rigel_model::fs` blanks them on save, so a non-blank secret
/// only appears via a hand-edited file or an older copy. Call this after
/// loading a collection or environment, or before saving an edit. Returns how
/// many were moved. External references (`vault://…`, see
/// [`rigel_engine::is_reference`]) are not secret values and stay in place.
pub fn migrate_from_session(
    store: &dyn SecretStore,
    scope: &str,
    env: Option<&str>,
    vars: &mut [Variable],
) -> Result<usize> {
    let mut moved = 0;
    for v in vars
        .iter_mut()
        .filter(|v| v.secret && !v.value.is_empty() && !rigel_engine::is_reference(&v.value))
    {
        store.set(&SecretKey::new(scope, env, &v.key), &v.value)?;
        v.value.clear();
        moved += 1;
    }
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_lookup_order_and_no_bare_process_variables() {
        let store = MemoryStore::new();
        let none = |_: &str| None;
        assert_eq!(
            lookup_named(&none, Some(&store), "s", Some("dev"), "PATH"),
            None
        );
        store
            .set(&SecretKey::new("s", None, "PW"), "collection-level")
            .unwrap();
        assert_eq!(
            lookup_named(&none, Some(&store), "s", Some("dev"), "PW").as_deref(),
            Some("collection-level")
        );
        store
            .set(&SecretKey::new("s", Some("dev"), "PW"), "dev-value")
            .unwrap();
        assert_eq!(
            lookup_named(&none, Some(&store), "s", Some("dev"), "PW").as_deref(),
            Some("dev-value")
        );
        let vars = |n: &str| (n == "PW").then(|| "from-vars".to_owned());
        assert_eq!(
            lookup_named(&vars, Some(&store), "s", Some("dev"), "PW").as_deref(),
            Some("from-vars")
        );
    }

    fn var(key: &str, value: &str, secret: bool) -> Variable {
        Variable {
            description: Default::default(),
            key: key.into(),
            value: value.into(),
            secret,
            enabled: true,
        }
    }

    #[test]
    fn migrate_leaves_external_references_in_place() {
        let s = MemoryStore::new();
        let mut vars = vec![
            var("a", "vault://kv/x#k", true),
            var("b", "plain-secret", true),
        ];
        assert_eq!(migrate_from_session(&s, "c", None, &mut vars).unwrap(), 1);
        assert_eq!(vars[0].value, "vault://kv/x#k");
        assert!(vars[1].value.is_empty());
    }

    #[test]
    fn memory_roundtrip_and_delete() {
        let s = MemoryStore::new();
        let k = SecretKey::new("c", Some("prod"), "token");
        assert_eq!(s.get(&k).unwrap(), None);
        s.set(&k, "x").unwrap();
        assert_eq!(s.get(&k).unwrap().as_deref(), Some("x"));
        s.delete(&k).unwrap();
        s.delete(&k).unwrap();
        assert_eq!(s.get(&k).unwrap(), None);
    }

    #[test]
    fn keys_are_scoped_by_env() {
        let s = MemoryStore::new();
        s.set(&SecretKey::new("c", Some("dev"), "t"), "d").unwrap();
        s.set(&SecretKey::new("c", None, "t"), "g").unwrap();
        assert_eq!(
            s.get(&SecretKey::new("c", Some("prod"), "t")).unwrap(),
            None
        );
        let dev = s.get(&SecretKey::new("c", Some("dev"), "t")).unwrap();
        assert_eq!(dev.as_deref(), Some("d"));
    }

    #[test]
    fn set_new_never_replaces_and_ignores_name_case() {
        let m = MemoryStore::new();
        let k = SecretKey::new("p", None, "DB_PASSWORD");
        assert!(m.set_new(&k, "first").unwrap());
        assert!(
            !m.set_new(&SecretKey::new("p", None, "db_password"), "second")
                .unwrap()
        );
        assert!(
            m.contains(&SecretKey::new("p", None, "Db_Password"))
                .unwrap()
        );
        assert!(
            !m.contains(&SecretKey::new("other", None, "DB_PASSWORD"))
                .unwrap()
        );
        assert_eq!(m.get(&k).unwrap().as_deref(), Some("first"));
    }

    #[test]
    fn account_is_injective() {
        let a = SecretKey::new("a|b", None, "c").account();
        let b = SecretKey::new("a", Some("b"), "c").account();
        let c = SecretKey::new("a", None, "b|c").account();
        assert!(a != b && a != c && b != c);
    }

    #[test]
    fn resolve_fills_only_blank_secrets() {
        let s = MemoryStore::new();
        s.set(&SecretKey::new("c", Some("e"), "tok"), "sek")
            .unwrap();
        s.set(&SecretKey::new("c", Some("e"), "plain"), "no")
            .unwrap();
        s.set(&SecretKey::new("c", Some("e"), "set"), "store")
            .unwrap();
        let vars = [
            var("tok", "", true),
            var("plain", "", false),
            var("set", "inline", true),
        ];
        let mut out = VarMap::new();
        let n = resolve_secrets(&s, "c", Some("e"), &vars, &mut out).unwrap();
        assert_eq!(n, 1);
        assert_eq!(out["tok"], "sek");
        assert!(!out.contains_key("plain"));
        assert_eq!(out["set"], "inline");
    }

    #[test]
    fn resolve_keeps_existing_nonblank_and_skips_missing() {
        let s = MemoryStore::new();
        s.set(&SecretKey::new("c", None, "a"), "store").unwrap();
        let vars = [var("a", "", true), var("b", "", true)];
        let mut out = VarMap::new();
        out.insert("a".into(), "override".into());
        assert_eq!(resolve_secrets(&s, "c", None, &vars, &mut out).unwrap(), 0);
        assert_eq!(out["a"], "override");
        assert!(!out.contains_key("b"));
    }

    #[test]
    fn migrate_moves_and_blanks() {
        let s = MemoryStore::new();
        let mut vars = vec![
            var("tok", "v", true),
            var("p", "keep", false),
            var("e", "", true),
        ];
        assert_eq!(
            migrate_from_session(&s, "c", Some("e"), &mut vars).unwrap(),
            1
        );
        assert_eq!(vars[0].value, "");
        assert_eq!(vars[1].value, "keep");
        let got = s.get(&SecretKey::new("c", Some("e"), "tok")).unwrap();
        assert_eq!(got.as_deref(), Some("v"));
        assert_eq!(s.get(&SecretKey::new("c", Some("e"), "e")).unwrap(), None);
    }

    #[test]
    fn the_scope_is_the_project_id() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("shop");
        let c = root.join("collections/orders");
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join("rigel.toml"), "name = \"orders\"\n").unwrap();
        assert!(
            rigel_model::project::context_for(&c).is_err(),
            "no project yet"
        );
        let meta = rigel_model::project::create_project(&root, "Shop").unwrap();
        let ctx = rigel_model::project::context_for(&c).unwrap();
        assert_eq!(scope_for_project(&meta), meta.id);
        assert_eq!(ctx.id, meta.id);
    }
}
