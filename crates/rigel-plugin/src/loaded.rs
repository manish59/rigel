//! A compiled, pre-linked plugin with its effective capabilities.

use std::sync::Arc;

use crate::error::PluginError;
use crate::manifest::{Capabilities, Kind, Manifest};
use crate::runtime::{Limits, Prepared, Runtime, SecretProvider};
use crate::store::{InstalledPlugin, PluginStore};

/// A plugin ready to be instantiated. Cheap to share (`Arc`).
pub struct LoadedPlugin {
    /// The manifest.
    pub manifest: Manifest,
    /// The single kind this component implements.
    pub kind: Kind,
    /// Capabilities in force: what was granted and is still requested.
    pub caps: Capabilities,
    /// Requested capabilities that are not granted (needs consent).
    pub missing: Capabilities,
    /// Per-call limits.
    pub limits: Limits,
    pub(crate) secrets: SecretProvider,
    pub(crate) prepared: Prepared,
}

/// Default secret source: process environment variables of the same name.
pub fn env_secrets() -> SecretProvider {
    Arc::new(|name| std::env::var(name).ok())
}

impl LoadedPlugin {
    /// Compile `wasm` and check it links for the manifest's kind.
    pub(crate) fn compile_check(manifest: &Manifest, wasm: &[u8]) -> Result<(), PluginError> {
        let rt = Runtime::global()?;
        let kind = manifest.kinds[0];
        let component = rt.compile(&manifest.id, wasm)?;
        Prepared::new(rt, &manifest.id, kind, &component).map(|_| ())
    }

    /// Load an installed plugin from the store with the given limits and secret source.
    pub fn load(
        store: &PluginStore,
        plugin: &InstalledPlugin,
        limits: Limits,
        secrets: SecretProvider,
    ) -> Result<Arc<LoadedPlugin>, PluginError> {
        let wasm = store.read_wasm(plugin)?;
        Self::from_parts(plugin, &wasm, limits, secrets)
    }

    /// Build from already-read bytes (the hash was checked by the caller).
    pub fn from_parts(
        plugin: &InstalledPlugin,
        wasm: &[u8],
        limits: Limits,
        secrets: SecretProvider,
    ) -> Result<Arc<LoadedPlugin>, PluginError> {
        let rt = Runtime::global()?;
        let kind = plugin.manifest.kinds[0];
        let component = rt.compile(&plugin.manifest.id, wasm)?;
        let prepared = Prepared::new(rt, &plugin.manifest.id, kind, &component)?;
        Ok(Arc::new(LoadedPlugin {
            manifest: plugin.manifest.clone(),
            kind,
            caps: plugin.granted.clone(),
            missing: plugin.missing.clone(),
            limits,
            secrets,
            prepared,
        }))
    }

    /// Plugin id.
    pub fn id(&self) -> &str {
        &self.manifest.id
    }
}
