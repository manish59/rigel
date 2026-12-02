//! Workspace trust for the desktop app: state, actions and banner text.
//!
//! The UI shows [`BANNER`] with a "Trust this collection" button while a
//! collection is [`Trust::Restricted`], and passes [`WorkspaceTrust::level`]
//! to the engine through `exec.rs`. Collections the app creates are trusted
//! with [`WorkspaceTrust::trust_created`].

#![allow(dead_code)] // wired into app.rs / render.rs / exec.rs by another lane

use std::path::{Path, PathBuf};

use rigel_engine::Trust;
use rigel_workspace::TrustStore;

/// Banner shown above an untrusted collection.
pub const BANNER: &str = "Restricted mode: scripts are skipped and request-level proxy, TLS and \
file settings are ignored until you trust this collection.";

/// Label of the banner's action button.
pub const TRUST_BUTTON: &str = "Trust this collection";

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
        Self::with_store(root, TrustStore::default_store())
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

    /// Trust a collection the app just created (the user made it).
    pub fn trust_created(root: &Path) {
        if let Some(s) = TrustStore::default_store() {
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
}
