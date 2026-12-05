//! Where the app keeps per-user files (settings and recents, caches, clones, trust).
//!
//! Release builds use the OS locations, moved by `RIGEL_CONFIG_DIR`,
//! `RIGEL_CACHE_DIR` and `RIGEL_DATA_DIR`. Test builds never touch the real
//! ones: every directory lives under one throwaway folder in the system temp
//! directory, so a test cannot add to the user's recent workspaces, trust a
//! folder or fill their cache.

use std::path::PathBuf;

use rigel_workspace::TrustStore;

fn resolve(var: &str, pick: fn(&directories::ProjectDirs) -> PathBuf, fallback: &str) -> PathBuf {
    rigel_workspace::env_dir(var)
        .or_else(|| directories::ProjectDirs::from("dev", "rigel", "Rigel").map(|d| pick(&d)))
        .unwrap_or_else(|| std::env::temp_dir().join(fallback))
}

/// Root of all test-time directories (one per test process).
fn test_root() -> &'static std::path::Path {
    use std::sync::OnceLock;
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("rigel-desktop-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    })
}

/// Settings, recent workspaces, network preferences, trust.
pub fn config_dir() -> PathBuf {
    if cfg!(test) {
        test_root().join("config")
    } else {
        resolve(
            "RIGEL_CONFIG_DIR",
            |d| d.config_dir().to_owned(),
            "rigel-config",
        )
    }
}

/// Response cache, session files, index.
pub fn cache_dir() -> PathBuf {
    if cfg!(test) {
        test_root().join("cache")
    } else {
        resolve(
            "RIGEL_CACHE_DIR",
            |d| d.cache_dir().to_owned(),
            "rigel-cache",
        )
    }
}

/// Clones, imported collections, diagnostics. The local (non-roaming) data
/// folder: `%LOCALAPPDATA%` on Windows, the same as the data dir elsewhere.
pub fn data_dir() -> PathBuf {
    if cfg!(test) {
        test_root().join("data")
    } else {
        resolve(
            "RIGEL_DATA_DIR",
            |d| d.data_local_dir().to_owned(),
            "rigel-data",
        )
    }
}

/// Where new and imported collections go when no collection says otherwise:
/// `~/Documents/Rigel` (or the OS equivalent), moved by `RIGEL_COLLECTIONS_DIR`. The New
/// collection dialog, the Import dialog with no collection open, a file dropped on the
/// window and the welcome screen's Postman/cURL imports all use it. Test builds use a
/// throwaway folder.
pub fn collections_dir() -> PathBuf {
    if cfg!(test) {
        return test_root().join("collections");
    }
    rigel_workspace::env_dir("RIGEL_COLLECTIONS_DIR")
        .or_else(|| {
            directories::UserDirs::new().map(|u| {
                u.document_dir()
                    .map(std::path::Path::to_owned)
                    .unwrap_or_else(|| u.home_dir().join("Documents"))
                    .join("Rigel")
            })
        })
        .unwrap_or_else(|| data_dir().join("collections"))
}

/// The trust store of the app (a throwaway one in tests).
pub fn trust_store() -> Option<TrustStore> {
    if cfg!(test) {
        Some(TrustStore::at(config_dir().join("trusted.toml")))
    } else {
        TrustStore::default_store()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_never_touch_the_real_directories() {
        let tmp = std::env::temp_dir();
        let real = directories::ProjectDirs::from("dev", "rigel", "Rigel");
        for d in [
            config_dir(),
            cache_dir(),
            data_dir(),
            crate::model::config_dir(),
            crate::model::settings_path(),
        ] {
            assert!(
                d.starts_with(&tmp),
                "{} is outside the temp dir",
                d.display()
            );
            if let Some(real) = &real {
                for r in [real.config_dir(), real.cache_dir(), real.data_local_dir()] {
                    assert!(
                        !d.starts_with(r),
                        "{} is a real Rigel directory",
                        d.display()
                    );
                }
            }
        }
        let store = trust_store().unwrap();
        assert!(store.file().starts_with(&tmp));
    }

    #[test]
    fn saving_settings_in_a_test_lands_in_the_temp_dir() {
        let mut s = crate::model::Settings::default();
        s.push_recent(std::path::Path::new("/tmp/big"));
        s.save(&crate::model::settings_path());
        assert!(crate::model::settings_path().is_file());
        assert!(crate::model::settings_path().starts_with(test_root()));
    }
}
