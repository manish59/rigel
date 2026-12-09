//! Files outside a collection that this user chose to send from where they are
//! (BUG-011), and the "Files outside the collection" setting panels read.
//!
//! The allow-list lives in the app's per-user config folder (`outside-files.toml`),
//! never in the collection or project folder: anything there can arrive with a clone
//! or a pull, and a collection must not be able to allow itself to read `~/.ssh/...`
//! (SECURITY.md, threat model). Each entry is a collection root and the exact
//! canonical file paths this user allowed for it. Sends pass that list to the engine
//! ([`allowed`]); every other path outside the collection stays refused.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use gpui::Global;
use rigel_engine::AllowedFiles;
use serde::{Deserialize, Serialize};

use crate::model::OutsideFiles;

/// The current "Files outside the collection" setting, shared with panels. The app
/// sets it at startup and persists it when it changes ("Remember my choice").
#[derive(Debug, Clone, Copy, Default)]
pub struct OutsideFilesPref(pub OutsideFiles);

impl Global for OutsideFilesPref {}

/// On-disk form of the allow-list.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Doc {
    #[serde(default, rename = "collection")]
    collections: Vec<Entry>,
}

/// One collection's allowed files.
#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    root: PathBuf,
    #[serde(default)]
    files: Vec<PathBuf>,
}

/// Per-collection allow-lists of files outside the collection.
#[derive(Debug, Default)]
pub struct AllowList {
    path: Option<PathBuf>,
    map: BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    /// The app's own list: obeys the app-wide ephemeral switch ([`set_ephemeral`]).
    app_wide: bool,
}

/// `path` canonical, or as given when it cannot be resolved.
fn canon(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

impl AllowList {
    /// The list saved at `path` (empty when missing or unreadable).
    pub fn load(path: &Path) -> Self {
        let doc: Doc = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default();
        let mut map: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
        for e in doc.collections {
            map.entry(e.root).or_default().extend(e.files);
        }
        Self {
            path: Some(path.to_owned()),
            map,
            app_wide: false,
        }
    }

    /// The files allowed for the collection at `root`.
    pub fn allowed(&self, root: &Path) -> AllowedFiles {
        self.map
            .get(&canon(root))
            .map(|s| AllowedFiles::new(s.iter().cloned()))
            .unwrap_or_default()
    }

    /// True when `file` (canonicalized) is allowed for `root`.
    pub fn is_allowed(&self, root: &Path, file: &Path) -> bool {
        self.map
            .get(&canon(root))
            .is_some_and(|s| s.contains(&canon(file)))
    }

    /// Allow `file` for `root` and save. Returns its canonical path; fails when the
    /// file does not exist or the list cannot be written.
    pub fn allow(&mut self, root: &Path, file: &Path) -> Result<PathBuf, String> {
        let file = std::fs::canonicalize(file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        if !file.is_file() {
            return Err(format!("{} is not a file", file.display()));
        }
        if self
            .map
            .entry(canon(root))
            .or_default()
            .insert(file.clone())
        {
            self.save()?;
        }
        Ok(file)
    }

    fn save(&self) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if self.app_wide && !PERSIST.load(Ordering::Relaxed) {
            return Ok(());
        }
        let doc = Doc {
            collections: self
                .map
                .iter()
                .map(|(root, files)| Entry {
                    root: root.clone(),
                    files: files.iter().cloned().collect(),
                })
                .collect(),
        };
        let text = toml::to_string_pretty(&doc).map_err(|e| e.to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        rigel_model::fs::atomic_write(path, text.as_bytes()).map_err(|e| e.to_string())
    }
}

/// Write the allow-list to disk (off for demo and screenshot runs).
static PERSIST: AtomicBool = AtomicBool::new(true);

/// Keep allowances in memory only (the app's ephemeral mode).
pub fn set_ephemeral(on: bool) {
    PERSIST.store(!on, Ordering::Relaxed);
}

/// Where the app's allow-list is saved.
fn store_path() -> PathBuf {
    crate::paths::config_dir().join("outside-files.toml")
}

fn store() -> &'static Mutex<AllowList> {
    static STORE: OnceLock<Mutex<AllowList>> = OnceLock::new();
    STORE.get_or_init(|| {
        let mut list = AllowList::load(&store_path());
        list.app_wide = true;
        Mutex::new(list)
    })
}

fn with<T>(f: impl FnOnce(&mut AllowList) -> T) -> T {
    let mut g = store().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

/// The files outside `root` this user allowed (what sends pass to the engine).
pub fn allowed(root: &Path) -> AllowedFiles {
    with(|l| l.allowed(root))
}

/// True when this user allowed `file` for the collection at `root`.
pub fn is_allowed(root: &Path, file: &Path) -> bool {
    with(|l| l.is_allowed(root, file))
}

/// Allow `file` for the collection at `root` ("Use from where it is", "Allow this
/// file"). Does file I/O: call it off the UI thread.
pub fn allow(root: &Path, file: &Path) -> Result<PathBuf, String> {
    with(|l| l.allow(root, file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowances_are_per_collection_exact_and_saved() {
        let cfg = tempfile::tempdir().unwrap();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let file = other.path().join("report.pdf");
        let sibling = other.path().join("secret.txt");
        std::fs::write(&file, b"x").unwrap();
        std::fs::write(&sibling, b"y").unwrap();
        let path = cfg.path().join("outside-files.toml");

        let mut l = AllowList::load(&path);
        assert!(l.allowed(a.path()).is_empty());
        let canon_file = l.allow(a.path(), &file).unwrap();
        assert!(l.allowed(a.path()).contains(&canon_file));
        assert!(l.is_allowed(a.path(), &file));
        // Only that file, only for that collection.
        assert!(!l.is_allowed(a.path(), &sibling));
        assert!(!l.is_allowed(b.path(), &file));
        assert!(l.allow(a.path(), &other.path().join("gone.bin")).is_err());

        // Saved outside any collection, read back by the next start.
        let again = AllowList::load(&path);
        assert!(again.is_allowed(a.path(), &file));
        assert!(!again.is_allowed(b.path(), &file));
    }
}
