//! Secret storage for Rigel: secret variable values live in the OS keychain,
//! never in collection files (which are committed to git).

pub mod providers;
pub mod reference;
pub mod resolver;

pub use reference::{RefError, Reference, Scheme};
pub use resolver::{Config, SecretsResolver};

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use indexmap::IndexMap;
use rigel_model::Variable;

/// Keychain service name under which every Rigel secret is stored.
pub const SERVICE: &str = "dev.rigel.Rigel";

/// Variable map as used by the engine and scripts (same type as `rigel_script::VarMap`).
pub type VarMap = IndexMap<String, String>;

/// Errors from a secret store.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The platform keychain reported a failure.
    #[error("keychain error: {0}")]
    Keychain(String),
    /// The secret (or its name) is larger than the OS keychain can hold.
    #[error("{0}")]
    TooLarge(String),
    /// The in-memory store lock was poisoned.
    #[error("secret store lock poisoned")]
    Poisoned,
}

/// Result alias for secret operations.
pub type Result<T> = std::result::Result<T, SecretError>;

/// Identifies one secret: a collection scope, an optional environment and a variable name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecretKey {
    /// Collection id, or a hash of the collection root path (see [`scope_for_root`]).
    pub scope: String,
    /// Environment name; `None` for collection-level variables.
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

    /// Injective keychain account string: `scope|env|name` with `%` and `|` escaped.
    pub fn account(&self) -> String {
        let esc = |s: &str| s.replace('%', "%25").replace('|', "%7C");
        match &self.environment {
            Some(e) => format!("{}|e:{}|{}", esc(&self.scope), esc(e), esc(&self.name)),
            None => format!("{}|-|{}", esc(&self.scope), esc(&self.name)),
        }
    }
}

/// Stable scope id for a collection root path (FNV-1a 64, hex): the scope every secret
/// had before projects, and still the scope of a collection without a project.
///
/// On Windows the path is first spelled one way (no `\\?\` prefix, upper-case
/// drive letter, `\` separators), so the desktop app and the CLI find the same
/// secrets whether or not the root they were given was canonicalized.
pub fn scope_for_root(root: &Path) -> String {
    rigel_model::project::path_scope(root)
}

#[cfg(test)]
fn scope_for_text(root: &str, windows: bool) -> String {
    rigel_model::project::path_scope_text(root, windows)
}

/// Keychain scope of a project (ADR 0030): its id, which moves with the folder. A
/// manifest without an id has no scope of its own (empty).
pub fn scope_for_project(meta: &rigel_model::project::ProjectMeta) -> String {
    meta.id.trim().to_owned()
}

/// Keychain scope of the collection at `root`: its project's id, or [`scope_for_root`]
/// when it has no project. Pair it with [`store_for`] so older secrets are still found.
pub fn scope_for_collection(root: &Path) -> String {
    rigel_model::project::context_for(root).id
}

/// A store that reads the project scope first and falls back to the old path-hash scope of
/// the collection ([`scope_for_root`]); a hit there is copied to the project scope, so
/// secrets survive making a collection part of a project, or moving it. Writes and deletes
/// go to the scope the key names.
pub struct FallbackStore {
    inner: std::sync::Arc<dyn SecretStore>,
    scope: String,
    legacy: String,
}

impl std::fmt::Debug for FallbackStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FallbackStore")
            .field("scope", &self.scope)
            .field("legacy", &self.legacy)
            .finish()
    }
}

impl FallbackStore {
    /// Read `scope` keys from `inner`, falling back to `legacy`.
    pub fn new(
        inner: std::sync::Arc<dyn SecretStore>,
        scope: impl Into<String>,
        legacy: impl Into<String>,
    ) -> Self {
        Self {
            inner,
            scope: scope.into(),
            legacy: legacy.into(),
        }
    }
}

impl SecretStore for FallbackStore {
    fn get(&self, key: &SecretKey) -> Result<Option<String>> {
        if let Some(v) = self.inner.get(key)? {
            return Ok(Some(v));
        }
        if key.scope != self.scope || self.legacy == self.scope {
            return Ok(None);
        }
        let old = SecretKey {
            scope: self.legacy.clone(),
            ..key.clone()
        };
        let Some(v) = self.inner.get(&old)? else {
            return Ok(None);
        };
        // Copy over; the old entry stays for older builds reading the same keychain.
        let _ = self.inner.set(key, &v);
        Ok(Some(v))
    }
    fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
        self.inner.set(key, value)
    }
    fn delete(&self, key: &SecretKey) -> Result<()> {
        self.inner.delete(key)
    }
}

/// The store and scope to use for `ctx`'s collection: `inner` as is for a collection without
/// a project, else a [`FallbackStore`] from the project id to the collection's old scope.
pub fn store_for(
    inner: std::sync::Arc<dyn SecretStore>,
    ctx: &rigel_model::project::ProjectContext,
) -> (std::sync::Arc<dyn SecretStore>, String) {
    if ctx.id == ctx.legacy_scope {
        return (inner, ctx.id.clone());
    }
    let store = FallbackStore::new(inner, ctx.id.clone(), ctx.legacy_scope.clone());
    (std::sync::Arc::new(store), ctx.id.clone())
}

/// Move the secret values of a variable migration
/// ([`rigel_model::project::migrate_collection_variables`]): each collection-level secret
/// (old scope, no environment) is stored for every environment that received the key, in the
/// project scope. Call with the dry-run report before the files are rewritten. The old entry
/// is deleted once copied. Returns how many values were stored.
pub fn move_migrated_secrets(
    store: &dyn SecretStore,
    ctx: &rigel_model::project::ProjectContext,
    report: &rigel_model::project::MigrationReport,
) -> Result<usize> {
    let mut stored = 0;
    for m in &report.secrets {
        let from = SecretKey::new(&ctx.legacy_scope, None, &m.key);
        let value = match &m.value {
            Some(v) => Some(v.clone()),
            None => store.get(&from)?,
        };
        let Some(value) = value.filter(|v| !v.is_empty()) else {
            continue;
        };
        for env in &m.environments {
            let to = SecretKey::new(&ctx.id, Some(env), &m.key);
            if store.get(&to)?.is_none_or(|v| v.is_empty()) {
                store.set(&to, &value)?;
                stored += 1;
            }
        }
        if m.value.is_none() {
            store.delete(&from)?;
        }
    }
    Ok(stored)
}

/// A place to keep secret values.
pub trait SecretStore: Send + Sync {
    /// Fetch a secret; `Ok(None)` when absent.
    fn get(&self, key: &SecretKey) -> Result<Option<String>>;
    /// Store or replace a secret.
    fn set(&self, key: &SecretKey, value: &str) -> Result<()>;
    /// Remove a secret; removing a missing one is not an error.
    fn delete(&self, key: &SecretKey) -> Result<()>;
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
}

/// Store backed by the OS keychain (service [`SERVICE`]).
#[derive(Debug, Clone)]
pub struct KeychainStore {
    service: String,
}

impl Default for KeychainStore {
    fn default() -> Self {
        Self {
            service: SERVICE.to_owned(),
        }
    }
}

impl KeychainStore {
    /// Store using the standard service name.
    pub fn new() -> Self {
        Self::default()
    }

    /// Store using a custom service name (used by the ignored real-keychain test).
    pub fn with_service(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    fn entry(&self, key: &SecretKey) -> Result<keyring::Entry> {
        keyring::Entry::new(&self.service, &key.account())
            .map_err(|e| SecretError::Keychain(e.to_string()))
    }
}

/// Windows Credential Manager limits: the secret blob is at most 2560 bytes
/// (stored as UTF-16, so 1280 UTF-16 code units), the account name 513
/// characters and the target name (`<account>.<service>`) 32767.
pub mod windows_limits {
    /// Largest credential blob, in bytes.
    pub const MAX_BLOB_BYTES: usize = 2560;
    /// Longest user name, in UTF-16 code units.
    pub const MAX_USERNAME: usize = 513;
    /// Longest generic target name, in UTF-16 code units.
    pub const MAX_TARGET: usize = 32767;
}

/// Check a secret against the Windows Credential Manager limits, with an
/// error that says what to do instead. The keyring crate would refuse these
/// too, but with a bare "too long"; nothing is ever truncated.
pub fn check_windows_limits(service: &str, key: &SecretKey, value: &str) -> Result<()> {
    use windows_limits::*;
    let account = key.account();
    let bytes = value.encode_utf16().count() * 2;
    if bytes > MAX_BLOB_BYTES {
        return Err(SecretError::TooLarge(format!(
            "secret `{}` is {} characters; Windows Credential Manager holds at most {} \
             (2560 bytes as UTF-16). Keep it in a file referenced from the collection, or in \
             an external secret provider (vault://, aws-sm://, azure-kv://, gcp-sm://)",
            key.name,
            value.chars().count(),
            MAX_BLOB_BYTES / 2
        )));
    }
    if account.encode_utf16().count() > MAX_USERNAME
        || account.encode_utf16().count() + 1 + service.encode_utf16().count() > MAX_TARGET
    {
        return Err(SecretError::TooLarge(format!(
            "the name of secret `{}` (with its environment and collection) is longer than the \
             {MAX_USERNAME} characters Windows Credential Manager allows; use shorter names",
            key.name
        )));
    }
    Ok(())
}

impl SecretStore for KeychainStore {
    fn get(&self, key: &SecretKey) -> Result<Option<String>> {
        match self.entry(key)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretError::Keychain(e.to_string())),
        }
    }
    fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
        if cfg!(windows) {
            check_windows_limits(&self.service, key, value)?;
        }
        self.entry(key)?
            .set_password(value)
            .map_err(|e| SecretError::Keychain(e.to_string()))
    }
    fn delete(&self, key: &SecretKey) -> Result<()> {
        match self.entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError::Keychain(e.to_string())),
        }
    }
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
            ..Default::default()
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
    fn account_is_injective() {
        let a = SecretKey::new("a|b", None, "c").account();
        let b = SecretKey::new("a", Some("b"), "c").account();
        let c = SecretKey::new("a", None, "b|c").account();
        assert!(a != b && a != c && b != c);
    }

    #[test]
    fn windows_credential_limits_fail_clearly_instead_of_truncating() {
        let key = SecretKey::new("0123456789abcdef", Some("dev"), "token");
        assert!(check_windows_limits(SERVICE, &key, &"x".repeat(1280)).is_ok());
        let err = check_windows_limits(SERVICE, &key, &"x".repeat(1281)).unwrap_err();
        assert!(matches!(err, SecretError::TooLarge(_)));
        assert!(err.to_string().contains("token") && err.to_string().contains("1281"));
        // Non-ASCII counts in UTF-16 units: 1280 two-unit emoji is 5120 bytes.
        assert!(check_windows_limits(SERVICE, &key, &"\u{1F600}".repeat(641)).is_err());
        let long = SecretKey::new("s", Some(&"e".repeat(300)), "n".repeat(300));
        assert!(matches!(
            check_windows_limits(SERVICE, &long, "v"),
            Err(SecretError::TooLarge(_))
        ));
    }

    #[test]
    fn windows_scope_ignores_verbatim_prefix_and_drive_case() {
        let plain = scope_for_text(r"C:\Users\me\api", true);
        for same in [
            r"\\?\C:\Users\me\api",
            r"c:\Users\me\api",
            r"C:/Users/me/api",
            r"C:\Users\me\api\",
        ] {
            assert_eq!(scope_for_text(same, true), plain, "{same}");
        }
        assert_ne!(scope_for_text(r"C:\Users\me\other", true), plain);
        // Unix paths hash exactly as before (existing keychain entries stay found).
        if !cfg!(windows) {
            assert_eq!(scope_for_text("/a", false), scope_for_root(Path::new("/a")));
        }
    }

    #[test]
    fn scope_hash_is_stable_and_distinct() {
        assert_eq!(
            scope_for_root(Path::new("/a")),
            scope_for_root(Path::new("/a"))
        );
        assert_ne!(
            scope_for_root(Path::new("/a")),
            scope_for_root(Path::new("/b"))
        );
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
    fn project_scope_falls_back_to_the_old_path_scope_and_copies_the_hit() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("shop");
        let c = root.join("collections/orders");
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join("rigel.toml"), "name = \"orders\"\n").unwrap();
        let mem = std::sync::Arc::new(MemoryStore::new());
        // Stored by beta.1 under the collection's path hash.
        let old = SecretKey::new(scope_for_root(&c), Some("dev"), "TOKEN");
        mem.set(&old, "s3cret").unwrap();

        // No project: the scope is still the path hash and the store is used as is.
        assert_eq!(scope_for_collection(&c), scope_for_root(&c));

        let meta = rigel_model::project::create_project(&root, "Shop").unwrap();
        let ctx = rigel_model::project::context_for(&c);
        assert_eq!(scope_for_project(&meta), meta.id);
        assert_eq!(scope_for_collection(&c), meta.id);
        let (store, scope) = store_for(mem.clone(), &ctx);
        assert_eq!(scope, meta.id);
        let new = SecretKey::new(&scope, Some("dev"), "TOKEN");
        assert_eq!(mem.get(&new).unwrap(), None);
        assert_eq!(store.get(&new).unwrap().as_deref(), Some("s3cret"));
        assert_eq!(
            mem.get(&new).unwrap().as_deref(),
            Some("s3cret"),
            "copied to the project scope"
        );
        assert_eq!(
            store
                .get(&SecretKey::new(&scope, Some("prod"), "TOKEN"))
                .unwrap(),
            None
        );
        // `lookup_named` through the wrapped store finds it too.
        mem.delete(&new).unwrap();
        let got = lookup_named(
            &|_| None,
            Some(store.as_ref()),
            &scope,
            Some("dev"),
            "TOKEN",
        );
        assert_eq!(got.as_deref(), Some("s3cret"));
    }

    #[test]
    fn migration_moves_collection_secrets_into_each_environment() {
        let t = tempfile::tempdir().unwrap();
        let c = t.path().join("api");
        std::fs::create_dir_all(c.join("environments")).unwrap();
        std::fs::write(
            c.join("rigel.toml"),
            "name = \"api\"\n[[variables]]\nkey = \"pw\"\nvalue = \"\"\nsecret = true\n",
        )
        .unwrap();
        std::fs::write(c.join("environments/dev.toml"), "name = \"dev\"\n").unwrap();
        std::fs::write(c.join("environments/prod.toml"), "name = \"prod\"\n").unwrap();
        let ctx = rigel_model::project::context_for(&c);
        let mem = MemoryStore::new();
        mem.set(&SecretKey::new(&ctx.legacy_scope, None, "pw"), "hunter2")
            .unwrap();
        // prod already has its own value in the keychain: it wins.
        mem.set(&SecretKey::new(&ctx.id, Some("prod"), "pw"), "prod-pw")
            .unwrap();
        let plan = rigel_model::project::migrate_collection_variables(&c, true).unwrap();
        assert_eq!(move_migrated_secrets(&mem, &ctx, &plan).unwrap(), 1);
        rigel_model::project::migrate_collection_variables(&c, false).unwrap();
        let get = |e: &str| mem.get(&SecretKey::new(&ctx.id, Some(e), "pw")).unwrap();
        assert_eq!(get("dev").as_deref(), Some("hunter2"));
        assert_eq!(get("prod").as_deref(), Some("prod-pw"));
        assert_eq!(
            mem.get(&SecretKey::new(&ctx.legacy_scope, None, "pw"))
                .unwrap(),
            None,
            "the collection-level entry is removed"
        );
        // Idempotent: nothing left to move.
        let again = rigel_model::project::migrate_collection_variables(&c, true).unwrap();
        assert_eq!(move_migrated_secrets(&mem, &ctx, &again).unwrap(), 0);
    }

    #[test]
    #[ignore = "touches the real OS keychain"]
    fn real_keychain_roundtrip() {
        let s = KeychainStore::with_service("dev.rigel.Rigel.test");
        let k = SecretKey::new("test-scope", Some("env"), "rigel-test-secret");
        s.set(&k, "hunter2").unwrap();
        assert_eq!(s.get(&k).unwrap().as_deref(), Some("hunter2"));
        s.delete(&k).unwrap();
        assert_eq!(s.get(&k).unwrap(), None);
    }
}
