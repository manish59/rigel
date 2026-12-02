//! Loads every installed plugin and wires it into the registries.

use std::collections::BTreeMap;
use std::sync::Arc;

use rigel_db::Registry;

use crate::db::WasmDbDriver;
use crate::kinds::{PluginAuth, PluginImporter, PluginScript};
use crate::loaded::{LoadedPlugin, env_secrets};
use crate::manifest::Kind;
use crate::runtime::{Limits, SecretProvider};
use crate::store::PluginStore;

/// All installed plugins, loaded and sorted by kind.
#[derive(Default)]
pub struct PluginManager {
    /// Loaded database drivers.
    pub databases: Vec<Arc<LoadedPlugin>>,
    /// Importers by format id.
    pub importers: Vec<Arc<LoadedPlugin>>,
    /// Auth schemes by plugin id.
    pub auth: BTreeMap<String, Arc<LoadedPlugin>>,
    /// Script libraries by plugin id.
    pub scripts: BTreeMap<String, Arc<LoadedPlugin>>,
    /// Plugins that could not be loaded (never fatal).
    pub problems: Vec<String>,
}

impl PluginManager {
    /// Load every plugin in `store` with default limits and env-var secrets.
    pub fn load(store: &PluginStore) -> Self {
        Self::load_with(store, Limits::default(), env_secrets())
    }

    /// Load with explicit limits and secret source.
    pub fn load_with(store: &PluginStore, limits: Limits, secrets: SecretProvider) -> Self {
        let mut m = Self::default();
        let (plugins, problems) = match store.list() {
            Ok(x) => x,
            Err(e) => {
                m.problems.push(e.to_string());
                return m;
            }
        };
        m.problems.extend(problems);
        for p in &plugins {
            match LoadedPlugin::load(store, p, limits, secrets.clone()) {
                Ok(l) => match l.kind {
                    Kind::Database => m.databases.push(l),
                    Kind::Importer => m.importers.push(l),
                    Kind::Auth => {
                        m.auth.insert(l.id().to_owned(), l);
                    }
                    Kind::Script => {
                        m.scripts.insert(l.id().to_owned(), l);
                    }
                },
                Err(e) => m.problems.push(format!("{}: {e}", p.manifest.id)),
            }
        }
        m
    }

    /// Register plugin database drivers into `registry` (built-in kinds are not replaced).
    pub fn register_databases(&mut self, registry: &mut Registry) {
        for p in &self.databases {
            match WasmDbDriver::new(p.clone()) {
                Ok(d) => {
                    let kind = rigel_db::DbDriver::kind(&d);
                    if registry.get(kind).is_ok() {
                        self.problems.push(format!(
                            "{}: database kind `{kind}` is already provided; plugin skipped",
                            p.id()
                        ));
                    } else {
                        d.register(registry);
                    }
                }
                Err(e) => self.problems.push(format!("{}: {e}", p.id())),
            }
        }
    }

    /// Importers to pass to [`crate::import_with`].
    pub fn plugin_importers(&mut self) -> Vec<PluginImporter> {
        let mut out = vec![];
        for p in &self.importers {
            match PluginImporter::new(p.clone()) {
                Ok(i) => out.push(i),
                Err(e) => self.problems.push(format!("{}: {e}", p.id())),
            }
        }
        out
    }

    /// The auth scheme provided by plugin `id`.
    pub fn auth_scheme(&self, id: &str) -> Option<PluginAuth> {
        self.auth
            .get(id)
            .and_then(|p| PluginAuth::new(p.clone()).ok())
    }

    /// The script library provided by plugin `id` (`pm.plugins.<id>`).
    pub fn script_library(&self, id: &str) -> Option<PluginScript> {
        self.scripts
            .get(id)
            .and_then(|p| PluginScript::new(p.clone()).ok())
    }
}

/// Convenience: build a registry with built-ins plus every installed database plugin.
pub fn registry_with_plugins(store: &PluginStore) -> Registry {
    let mut registry = Registry::with_builtin();
    let mut mgr = PluginManager::load(store);
    mgr.register_databases(&mut registry);
    for p in &mgr.problems {
        eprintln!("warning: plugin: {p}");
    }
    registry
}
