//! Workspace trust: which collection roots the user has chosen to trust.
//!
//! The store lives in the app config directory, never inside a collection, so
//! a hostile repository cannot mark itself trusted. A root is trusted when it
//! or any ancestor directory is listed.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::error::WorkspaceError;

/// One trusted root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustEntry {
    /// Canonical path of the trusted directory.
    pub path: PathBuf,
    /// `origin` remote URL of the git checkout at trust time, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// Date trusted (`YYYY-MM-DD`, UTC).
    pub date: String,
}

/// Serialises read-modify-write of trust files in this process: two windows (or threads)
/// trusting at once must not drop each other's entry.
static WRITE: Mutex<()> = Mutex::new(());

/// Makes each temporary file name unique, so concurrent saves never write the same file.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Default, Serialize, Deserialize)]
struct TrustFile {
    #[serde(default)]
    trusted: Vec<TrustEntry>,
}

/// Persistent set of trusted collection roots.
#[derive(Debug, Clone)]
pub struct TrustStore {
    file: PathBuf,
}

/// Path of the trust file in the app config directory (`RIGEL_CONFIG_DIR`, else the OS location).
pub fn default_trust_file() -> Option<PathBuf> {
    crate::index::env_dir("RIGEL_CONFIG_DIR")
        .or_else(|| ProjectDirs::from("dev", "rigel", "Rigel").map(|d| d.config_dir().to_owned()))
        .map(|d| d.join("trusted.toml"))
}

impl TrustStore {
    /// A store backed by `file` (created on first `trust`).
    pub fn at(file: impl Into<PathBuf>) -> Self {
        Self { file: file.into() }
    }

    /// The store in the app config directory, if the OS has one.
    pub fn default_store() -> Option<Self> {
        default_trust_file().map(Self::at)
    }

    /// The backing file.
    pub fn file(&self) -> &Path {
        &self.file
    }

    fn load(&self) -> TrustFile {
        std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self, f: &TrustFile) -> Result<(), WorkspaceError> {
        let io = |source| WorkspaceError::Io {
            path: self.file.clone(),
            source,
        };
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let text = toml::to_string_pretty(f).map_err(|e| WorkspaceError::Encode {
            what: "trust store",
            message: e.to_string(),
        })?;
        let tmp = self.file.with_extension(format!(
            "toml.{}-{}.tmp",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&tmp, text).map_err(io)?;
        std::fs::rename(&tmp, &self.file).map_err(io)
    }

    /// True when `root` or one of its ancestors is trusted. A missing or
    /// unreadable store means nothing is trusted.
    pub fn is_trusted(&self, root: &Path) -> bool {
        let root = canonical(root);
        self.load()
            .trusted
            .iter()
            .any(|e| root.starts_with(&e.path))
    }

    /// Trust `root` (idempotent). Records the git `origin` URL when found.
    pub fn trust(&self, root: &Path) -> Result<(), WorkspaceError> {
        let root = canonical(root);
        let _guard = WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let mut f = self.load();
        if f.trusted.iter().any(|e| e.path == root) {
            return Ok(());
        }
        f.trusted.push(TrustEntry {
            remote: git_remote(&root),
            date: today(),
            path: root,
        });
        self.save(&f)
    }

    /// Stop trusting exactly `root`. Returns false when it was not listed
    /// itself (an ancestor may still make it trusted).
    pub fn revoke(&self, root: &Path) -> Result<bool, WorkspaceError> {
        let root = canonical(root);
        let _guard = WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let mut f = self.load();
        let before = f.trusted.len();
        f.trusted.retain(|e| e.path != root);
        if f.trusted.len() == before {
            return Ok(false);
        }
        self.save(&f)?;
        Ok(true)
    }

    /// Every trusted root.
    pub fn list(&self) -> Vec<TrustEntry> {
        self.load().trusted
    }
}

fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned())
}

/// `origin` URL from `<root>/.git/config`, without running git.
fn git_remote(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join(".git").join("config")).ok()?;
    let mut in_origin = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_origin = l.replace(' ', "") == "[remote\"origin\"]";
        } else if in_origin && let Some(v) = l.strip_prefix("url") {
            return v
                .trim_start()
                .strip_prefix('=')
                .map(|u| u.trim().to_owned());
        }
    }
    None
}

/// Today's UTC date as `YYYY-MM-DD`.
fn today() -> String {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400) as i64;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression (QA I11): parallel `trust` calls on one store shared a temp file name and
    /// raced read-modify-write, so a collection trusted a moment earlier became restricted.
    #[test]
    fn concurrent_trust_keeps_every_entry() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::at(dir.path().join("trusted.toml"));
        let roots: Vec<PathBuf> = (0..24)
            .map(|i| {
                let r = dir.path().join(format!("c{i}"));
                std::fs::create_dir_all(&r).unwrap();
                r
            })
            .collect();
        std::thread::scope(|s| {
            for r in &roots {
                let store = store.clone();
                s.spawn(move || store.trust(r).unwrap());
            }
        });
        for r in &roots {
            assert!(store.is_trusted(r), "{} lost", r.display());
        }
        assert_eq!(store.list().len(), roots.len());
    }

    #[test]
    fn trust_persists_and_covers_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::at(dir.path().join("cfg/trusted.toml"));
        let root = dir.path().join("work");
        let child = root.join("api/users");
        std::fs::create_dir_all(&child).unwrap();
        assert!(!store.is_trusted(&child));
        store.trust(&root).unwrap();
        store.trust(&root).unwrap();
        // A fresh handle reads the persisted file.
        let again = TrustStore::at(store.file());
        assert!(again.is_trusted(&root));
        assert!(again.is_trusted(&child));
        assert!(!again.is_trusted(dir.path()));
        assert!(!again.is_trusted(&dir.path().join("work2")));
        assert_eq!(again.list().len(), 1);
        assert_eq!(again.list()[0].date.len(), 10);
    }

    #[test]
    fn revoke_removes_exact_root_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::at(dir.path().join("t.toml"));
        let root = dir.path().join("a");
        let child = root.join("b");
        std::fs::create_dir_all(&child).unwrap();
        store.trust(&root).unwrap();
        assert!(!store.revoke(&child).unwrap());
        assert!(store.is_trusted(&child));
        assert!(store.revoke(&root).unwrap());
        assert!(!store.is_trusted(&child));
        assert!(store.list().is_empty());
    }

    #[test]
    fn records_git_origin() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("r");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(
            root.join(".git/config"),
            "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://example.com/x.git\n",
        )
        .unwrap();
        let store = TrustStore::at(dir.path().join("t.toml"));
        store.trust(&root).unwrap();
        assert_eq!(
            store.list()[0].remote.as_deref(),
            Some("https://example.com/x.git")
        );
    }

    #[test]
    fn corrupt_store_trusts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("t.toml");
        std::fs::write(&file, "not [toml").unwrap();
        assert!(!TrustStore::at(file).is_trusted(dir.path()));
    }

    #[test]
    fn date_is_civil() {
        let d = today();
        assert_eq!(d.as_bytes()[4], b'-');
        assert!(d.starts_with("20"));
    }
}
