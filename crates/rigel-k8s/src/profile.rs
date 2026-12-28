//! Profiles: named kubeconfigs. The content of an imported one lives encrypted in the secrets
//! vault (ADR 0037) under the app-level scope `k8s`; a linked one is only a path. The settings
//! (permissions, approved programs, selected context and namespace) are in the user's config
//! folder, never in a project.
//!
//! All calls here block (files, and the OS keychain on first use): from async code with a
//! UI, run them with `spawn_blocking`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rigel_secrets::{SecretKey, SecretStore};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::kubeconfig::{self, LocalProgram, Source};
use crate::session::Permissions;

/// Vault scope of imported kubeconfigs.
const SCOPE: &str = "k8s";

/// Where a profile's kubeconfig is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    /// Encrypted copy in the secrets vault.
    Imported,
    /// Read from a file on every use.
    Linked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    source: SourceKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    #[serde(default)]
    allow_exec: bool,
    #[serde(default)]
    allow_write: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    namespace: Option<String>,
    #[serde(default)]
    trusted: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Settings {
    #[serde(default)]
    profiles: BTreeMap<String, Entry>,
}

/// One profile, for listing.
#[derive(Debug, Clone, Serialize)]
pub struct ProfileInfo {
    /// Profile name.
    pub name: String,
    /// Imported or linked.
    pub source: SourceKind,
    /// Linked file.
    pub path: Option<PathBuf>,
    /// exec, shell and port-forward allowed.
    pub allow_exec: bool,
    /// restart, scale and delete allowed.
    pub allow_write: bool,
    /// Selected context.
    pub context: Option<String>,
    /// Selected namespace.
    pub namespace: Option<String>,
}

/// A kubeconfig file read and checked, not yet saved.
pub struct Prepared {
    path: PathBuf,
    config: kube::config::Kubeconfig,
    /// Programs it runs: show them and get consent before [`ProfileStore::add`].
    pub programs: Vec<LocalProgram>,
    /// Things the user should know.
    pub warnings: Vec<String>,
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Prepared {
    /// Read `path` and report what adding it would involve.
    pub fn read(path: &Path) -> Result<Self> {
        let config = kubeconfig::read_file(path)?;
        let path = std::fs::canonicalize(path)
            .map_err(|e| Error::Io(format!("cannot open {}: {}", path.display(), e.kind())))?;
        let mut warnings = kubeconfig::warnings(&config);
        if path.ancestors().skip(1).any(|d| d.join(".git").exists()) {
            warnings.push(
                "this file is inside a git repository: make sure it is never committed".into(),
            );
        }
        Ok(Self {
            programs: kubeconfig::all_programs(&config),
            path,
            config,
            warnings,
        })
    }
}

/// Choices made when adding a profile.
#[derive(Debug, Clone, Copy, Default)]
pub struct AddOptions {
    /// Keep the path instead of a copy.
    pub link: bool,
    /// Allow exec, shell and port-forward.
    pub allow_exec: bool,
    /// Allow restart, scale and delete.
    pub allow_write: bool,
    /// Replace an existing profile of the same name.
    pub replace: bool,
    /// The user approved every program in [`Prepared::programs`].
    pub approve_programs: bool,
}

/// The user's config folder for Kubernetes settings: `$RIGEL_DATA_DIR/k8s` when set.
pub fn default_config_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("RIGEL_DATA_DIR").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir).join("k8s"));
    }
    directories::ProjectDirs::from("dev", "rigel", "Rigel")
        .map(|d| d.config_dir().join("k8s"))
        .ok_or_else(|| Error::Profile("cannot find your config folder".into()))
}

/// The profiles of this user.
pub struct ProfileStore {
    dir: PathBuf,
    secrets: Arc<dyn SecretStore>,
}

impl std::fmt::Debug for ProfileStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProfileStore")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if ok {
        Ok(())
    } else {
        Err(Error::Invalid(
            "a profile name is 1 to 64 letters, digits, dots, dashes or underscores".into(),
        ))
    }
}

fn secret_key(name: &str) -> SecretKey {
    SecretKey::new(SCOPE, None, name)
}

fn missing(name: &str) -> Error {
    Error::Profile(format!(
        "no Kubernetes profile named {name:?} (see `rigel k8s profile list`)"
    ))
}

fn vault(e: rigel_secrets::SecretError) -> Error {
    Error::Secrets(e.to_string())
}

impl ProfileStore {
    /// Profiles in `dir`, kubeconfig copies in `secrets`.
    pub fn new(dir: impl Into<PathBuf>, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            dir: dir.into(),
            secrets,
        }
    }

    fn file(&self) -> PathBuf {
        self.dir.join("profiles.toml")
    }

    fn load(&self) -> Result<Settings> {
        match std::fs::read_to_string(self.file()) {
            Ok(text) => toml::from_str(&text)
                .map_err(|_| Error::Profile(format!("{} is damaged", self.file().display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(Error::Io(format!(
                "cannot read {}: {}",
                self.file().display(),
                e.kind()
            ))),
        }
    }

    /// Read, change and write the settings under a lock.
    fn update<T>(&self, change: impl FnOnce(&mut Settings) -> Result<T>) -> Result<T> {
        let fail = |e: std::io::Error| {
            Error::Io(format!(
                "cannot save {}: {}",
                self.file().display(),
                e.kind()
            ))
        };
        std::fs::create_dir_all(&self.dir).map_err(fail)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("profiles.lock"))
            .map_err(fail)?;
        lock.lock().map_err(fail)?;
        let mut settings = self.load()?;
        let out = change(&mut settings)?;
        let text = toml::to_string_pretty(&settings)
            .map_err(|_| Error::Profile("cannot encode the profile settings".into()))?;
        let tmp = self.dir.join("profiles.toml.tmp");
        std::fs::write(&tmp, text).map_err(fail)?;
        std::fs::rename(&tmp, self.file()).map_err(fail)?;
        Ok(out)
    }

    /// Every profile.
    pub fn list(&self) -> Result<Vec<ProfileInfo>> {
        Ok(self
            .load()?
            .profiles
            .into_iter()
            .map(|(name, e)| ProfileInfo {
                name,
                source: e.source,
                path: e.path,
                allow_exec: e.allow_exec,
                allow_write: e.allow_write,
                context: e.context,
                namespace: e.namespace,
            })
            .collect())
    }

    /// Save a prepared kubeconfig as profile `name`.
    pub fn add(&self, name: &str, prepared: &Prepared, options: AddOptions) -> Result<()> {
        check_name(name)?;
        if !prepared.programs.is_empty() && !options.approve_programs {
            return Err(Error::ProgramNotTrusted(prepared.programs.clone()));
        }
        if !options.replace && self.load()?.profiles.contains_key(name) {
            return Err(Error::Profile(format!(
                "a profile named {name:?} already exists (use --replace)"
            )));
        }
        let entry = Entry {
            source: if options.link {
                SourceKind::Linked
            } else {
                SourceKind::Imported
            },
            path: options.link.then(|| prepared.path.clone()),
            allow_exec: options.allow_exec,
            allow_write: options.allow_write,
            context: None,
            namespace: None,
            trusted: prepared
                .programs
                .iter()
                .map(|p| p.fingerprint.clone())
                .collect(),
        };
        if options.link {
            self.secrets.delete(&secret_key(name)).map_err(vault)?;
        } else {
            let mut config = prepared.config.clone();
            kubeconfig::embed_files(&mut config)?;
            // JSON is YAML, so the stored copy loads like any kubeconfig.
            let text = serde_json::to_string(&config)
                .map_err(|_| Error::Kubeconfig("cannot encode the kubeconfig".into()))?;
            self.secrets.set(&secret_key(name), &text).map_err(vault)?;
        }
        self.update(|s| {
            s.profiles.insert(name.to_owned(), entry);
            Ok(())
        })
    }

    /// Forget a profile and its stored copy. The linked file is not touched.
    pub fn remove(&self, name: &str) -> Result<()> {
        let entry = self.entry(name)?;
        if entry.source == SourceKind::Imported {
            self.secrets.delete(&secret_key(name)).map_err(vault)?;
        }
        self.update(|s| {
            s.profiles.remove(name);
            Ok(())
        })
    }

    fn entry(&self, name: &str) -> Result<Entry> {
        self.load()?
            .profiles
            .remove(name)
            .ok_or_else(|| missing(name))
    }

    fn change(&self, name: &str, f: impl FnOnce(&mut Entry)) -> Result<()> {
        self.update(|s| {
            f(s.profiles.get_mut(name).ok_or_else(|| missing(name))?);
            Ok(())
        })
    }

    /// Change what a profile may do; `None` leaves a setting as it is.
    pub fn set_permissions(
        &self,
        name: &str,
        allow_exec: Option<bool>,
        allow_write: Option<bool>,
    ) -> Result<()> {
        self.change(name, |e| {
            e.allow_exec = allow_exec.unwrap_or(e.allow_exec);
            e.allow_write = allow_write.unwrap_or(e.allow_write);
        })
    }

    /// Remember the context and namespace of a profile. A new context forgets the namespace
    /// unless one is given.
    pub fn select(&self, name: &str, context: Option<&str>, namespace: Option<&str>) -> Result<()> {
        if let Some(c) = context {
            let source = self.source(name)?;
            if !source.config.contexts.iter().any(|n| n.name == c) {
                return Err(Error::NotFound(format!(
                    "no context named {c:?} (see `rigel k8s contexts`)"
                )));
            }
        }
        if let Some(ns) = namespace {
            crate::resources::check_resource_name("namespace", ns)?;
        }
        self.change(name, |e| {
            if let Some(c) = context {
                e.context = Some(c.to_owned());
                e.namespace = None;
            }
            if let Some(ns) = namespace {
                e.namespace = Some(ns.to_owned());
            }
        })
    }

    /// Approve the programs a profile's kubeconfig runs now (after showing them).
    pub fn approve(&self, name: &str, programs: &[LocalProgram]) -> Result<()> {
        self.change(name, |e| {
            e.trusted = programs.iter().map(|p| p.fingerprint.clone()).collect();
        })
    }

    /// Load a profile's kubeconfig with its permissions.
    pub fn source(&self, name: &str) -> Result<Source> {
        let entry = self.entry(name)?;
        let config = match (entry.source, &entry.path) {
            (SourceKind::Linked, Some(path)) => kubeconfig::read_file(path)?,
            (SourceKind::Linked, None) => {
                return Err(Error::Profile(format!("profile {name:?} has no file path")));
            }
            (SourceKind::Imported, _) => {
                let text = self
                    .secrets
                    .get(&secret_key(name))
                    .map_err(vault)?
                    .ok_or_else(|| {
                        Error::Profile(format!(
                            "the saved kubeconfig of profile {name:?} is gone; add it again"
                        ))
                    })?;
                kubeconfig::parse(&text)?
            }
        };
        Ok(Source {
            config,
            permissions: Permissions {
                exec: entry.allow_exec,
                write: entry.allow_write,
            },
            trusted: entry.trusted,
            selected: (entry.context, entry.namespace),
            label: name.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use rigel_secrets::MemoryStore;

    use super::*;

    const PLAIN: &str = "apiVersion: v1\nkind: Config\ncurrent-context: a\n\
        clusters: [{name: c, cluster: {server: 'https://x'}}]\n\
        contexts: [{name: a, context: {cluster: c, user: u}}, {name: b, context: {cluster: c, user: u}}]\n\
        users: [{name: u, user: {token: sekret-token}}]\n";

    fn setup() -> (tempfile::TempDir, ProfileStore, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("profile.yaml");
        std::fs::write(&file, PLAIN).unwrap();
        let store = ProfileStore::new(dir.path().join("cfg"), Arc::new(MemoryStore::new()));
        (dir, store, file)
    }

    #[test]
    fn imports_into_the_vault_and_never_into_settings_or_debug() {
        let (dir, store, file) = setup();
        store
            .add(
                "dev",
                &Prepared::read(&file).unwrap(),
                AddOptions::default(),
            )
            .unwrap();
        std::fs::remove_file(&file).unwrap();
        let source = store.source("dev").unwrap();
        assert_eq!(source.permissions(), Permissions::default());
        assert_eq!(source.contexts().len(), 2);
        let settings = std::fs::read_to_string(dir.path().join("cfg/profiles.toml")).unwrap();
        assert!(!settings.contains("sekret"));
        assert!(!format!("{source:?} {store:?}").contains("sekret"));
        store.remove("dev").unwrap();
        assert!(store.source("dev").is_err());
        assert_eq!(store.secrets.get(&secret_key("dev")).unwrap(), None);
    }

    #[test]
    fn remembers_selection_and_permissions() {
        let (_dir, store, file) = setup();
        let opts = AddOptions {
            link: true,
            ..Default::default()
        };
        store
            .add("l", &Prepared::read(&file).unwrap(), opts)
            .unwrap();
        assert!(
            store
                .add("l", &Prepared::read(&file).unwrap(), opts)
                .is_err()
        );
        store.select("l", None, Some("shop")).unwrap();
        assert!(store.select("l", Some("nope"), None).is_err());
        assert!(store.select("l", None, Some("../x")).is_err());
        store.select("l", Some("b"), None).unwrap();
        store.set_permissions("l", Some(true), None).unwrap();
        let p = &store.list().unwrap()[0];
        assert_eq!(
            (p.context.as_deref(), p.namespace.as_deref()),
            (Some("b"), None)
        );
        assert!(p.allow_exec && !p.allow_write);
    }

    #[test]
    fn a_linked_program_that_changes_is_refused_until_approved_again() {
        let (_dir, store, file) = setup();
        let text = PLAIN.replace("token: sekret-token", "exec: {command: helper, args: [a]}");
        std::fs::write(&file, &text).unwrap();
        let prepared = Prepared::read(&file).unwrap();
        let mut opts = AddOptions {
            link: true,
            ..Default::default()
        };
        assert!(matches!(
            store.add("l", &prepared, opts),
            Err(Error::ProgramNotTrusted(_))
        ));
        opts.approve_programs = true;
        store.add("l", &prepared, opts).unwrap();
        assert!(
            store
                .source("l")
                .unwrap()
                .untrusted_programs("a")
                .is_empty()
        );
        std::fs::write(&file, text.replace("[a]", "[b]")).unwrap();
        let source = store.source("l").unwrap();
        assert_eq!(source.untrusted_programs("a").len(), 1);
        store.approve("l", &source.programs()).unwrap();
        assert!(
            store
                .source("l")
                .unwrap()
                .untrusted_programs("a")
                .is_empty()
        );
    }

    #[test]
    fn names_are_checked() {
        let (_dir, store, file) = setup();
        let p = Prepared::read(&file).unwrap();
        for bad in ["", "a/b", "a b", &"x".repeat(65)] {
            assert!(store.add(bad, &p, AddOptions::default()).is_err(), "{bad}");
        }
    }
}
