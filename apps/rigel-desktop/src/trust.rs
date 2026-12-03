//! Workspace trust for the desktop app: state, actions and banner text.
//!
//! The UI shows [`BANNER`] with a "Trust this collection" button while a
//! collection is [`Trust::Restricted`], and passes [`WorkspaceTrust::level`]
//! to the engine through `exec.rs`. Collections the app creates are trusted
//! with [`WorkspaceTrust::trust_created`].

use std::path::{Path, PathBuf};

use rigel_engine::Trust;
use rigel_workspace::TrustStore;

/// Banner shown above an untrusted collection.
pub const BANNER: &str = "Restricted mode: scripts are skipped and request-level proxy, TLS and \
file settings are ignored until you trust this collection.";

/// Label of the banner's action button.
pub const TRUST_BUTTON: &str = "Trust this collection";

/// The trust store: `RIGEL_TRUST_FILE` if set (same as the CLI), else the app config directory.
pub fn store() -> Option<TrustStore> {
    if cfg!(test) {
        return crate::paths::trust_store();
    }
    match std::env::var_os("RIGEL_TRUST_FILE") {
        Some(p) if !p.is_empty() => Some(TrustStore::at(p)),
        _ => TrustStore::default_store(),
    }
}

/// Trust state of the open collection.
#[derive(Debug, Clone)]
pub struct WorkspaceTrust {
    root: PathBuf,
    store: Option<TrustStore>,
    trusted: bool,
}

impl WorkspaceTrust {
    /// Look up `root` in the app's trust store.
    pub fn open(root: &Path) -> Self {
        Self::with_store(root, store())
    }

    /// Like [`open`](Self::open) with an explicit store (tests).
    pub fn with_store(root: &Path, store: Option<TrustStore>) -> Self {
        let trusted = store.as_ref().is_some_and(|s| s.is_trusted(root));
        Self {
            root: root.to_owned(),
            store,
            trusted,
        }
    }

    /// A collection the app itself generated (demo runs): trusted for this
    /// session only, nothing is written to the trust store.
    pub fn session_trusted(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            store: None,
            trusted: true,
        }
    }

    /// Level to hand to `SendOptions::trust` / `RunOptions::trust`.
    pub fn level(&self) -> Trust {
        if self.trusted {
            Trust::Full
        } else {
            Trust::Restricted
        }
    }

    /// True when the banner should be shown.
    pub fn show_banner(&self) -> bool {
        !self.trusted
    }

    /// The user clicked "Trust this collection". Returns an error message on failure.
    pub fn trust_now(&mut self) -> Result<(), String> {
        let store = self
            .store
            .as_ref()
            .ok_or("no config directory available to store trust")?;
        store.trust(&self.root).map_err(|e| e.to_string())?;
        self.trusted = true;
        Ok(())
    }

    /// Trust a collection the app just created (the user made it). Imports are
    /// not "created": their content comes from someone else and stays restricted.
    #[allow(dead_code)] // the app has no "new collection" flow yet
    pub fn trust_created(root: &Path) {
        if let Some(s) = store() {
            let _ = s.trust(root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_until_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::at(dir.path().join("t.toml"));
        let mut t = WorkspaceTrust::with_store(dir.path(), Some(store));
        assert!(t.show_banner());
        assert_eq!(t.level(), Trust::Restricted);
        t.trust_now().unwrap();
        assert!(!t.show_banner());
        assert_eq!(t.level(), Trust::Full);
    }

    #[test]
    fn trust_persists_in_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.toml");
        let root = dir.path().join("col");
        std::fs::create_dir(&root).unwrap();
        let mut t = WorkspaceTrust::with_store(&root, Some(TrustStore::at(path.clone())));
        t.trust_now().unwrap();
        let again = WorkspaceTrust::with_store(&root, Some(TrustStore::at(path)));
        assert!(!again.show_banner());
        assert_eq!(again.level(), Trust::Full);
    }

    #[test]
    fn no_store_stays_restricted_and_cannot_trust() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = WorkspaceTrust::with_store(dir.path(), None);
        assert!(t.trust_now().is_err());
        assert!(t.show_banner());
        assert_eq!(t.level(), Trust::Restricted);
    }

    #[test]
    fn session_trust_hides_banner_without_a_store() {
        let dir = tempfile::tempdir().unwrap();
        let t = WorkspaceTrust::session_trusted(dir.path());
        assert!(!t.show_banner());
        assert_eq!(t.level(), Trust::Full);
    }
}
