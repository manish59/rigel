//! WASM plugin system for Rigel.
//!
//! Plugins are WebAssembly components (WIT worlds in `wit/rigel-plugin.wit`) that extend
//! Rigel with database drivers, importers, auth schemes and script functions. They run
//! sandboxed under wasmtime with fuel, wall-clock and memory limits, and can touch
//! nothing (network, files, env vars, secrets, time, randomness) the user has not granted.
//! See `docs/plugins.md`.

pub mod db;
pub mod error;
pub mod kinds;
pub mod loaded;
pub mod manager;
pub mod manifest;
pub mod runtime;
pub mod store;

pub use db::WasmDbDriver;
pub use error::PluginError;
pub use kinds::{PluginAuth, PluginImporter, PluginScript, SignRequest, import_with};
pub use loaded::{LoadedPlugin, env_secrets};
pub use manager::PluginManager;
pub use manifest::{Capabilities, FsAccess, Kind, MANIFEST_FILE, Manifest};
pub use runtime::{Limits, SecretProvider};
pub use store::{InstallOutcome, InstalledPlugin, PluginStore, sha256_hex};
