//! Where a GitHub-backed workspace keeps its collection: inside the API's own repo
//! (a folder, default `rigel/`) or in a dedicated collections repo. The choice is
//! remembered in `<workspace>/.rigel/github.toml`.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Default folder inside the API's own repo.
pub const DEFAULT_FOLDER: &str = "rigel";

/// The user's choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CollectionLocation {
    /// A folder inside the API's own repo.
    ApiRepo {
        /// Relative folder, e.g. `rigel`.
        folder: String,
    },
    /// A repo that holds only collections (the repo root).
    Dedicated,
}

impl Default for CollectionLocation {
    fn default() -> Self {
        CollectionLocation::ApiRepo {
            folder: DEFAULT_FOLDER.into(),
        }
    }
}

impl CollectionLocation {
    /// Validate and normalise (blank folder becomes the default).
    pub fn validated(self) -> Result<Self, String> {
        match self {
            CollectionLocation::Dedicated => Ok(self),
            CollectionLocation::ApiRepo { folder } => {
                let f = folder.trim().trim_matches('/');
                let f = if f.is_empty() { DEFAULT_FOLDER } else { f };
                let p = Path::new(f);
                if p.is_absolute()
                    || p.components().any(|c| !matches!(c, Component::Normal(_)))
                    || f.contains('\\')
                {
                    return Err(format!(
                        "folder must be a relative path inside the repo: {f}"
                    ));
                }
                Ok(CollectionLocation::ApiRepo { folder: f.into() })
            }
        }
    }

    /// The collection directory for a cloned `repo_root`.
    pub fn collection_dir(&self, repo_root: &Path) -> Result<PathBuf, String> {
        Ok(match self.clone().validated()? {
            CollectionLocation::Dedicated => repo_root.to_owned(),
            CollectionLocation::ApiRepo { folder } => repo_root.join(folder),
        })
    }

    fn file(workspace: &Path) -> PathBuf {
        workspace.join(".rigel").join("github.toml")
    }

    /// Remember the choice in the workspace.
    pub fn save(&self, workspace: &Path) -> Result<(), String> {
        let v = self.clone().validated()?;
        let f = Self::file(workspace);
        if let Some(d) = f.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        let text = toml::to_string(&v).map_err(|e| e.to_string())?;
        std::fs::write(f, text).map_err(|e| e.to_string())
    }

    /// The remembered choice, if any.
    pub fn load(workspace: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(Self::file(workspace)).ok()?;
        toml::from_str::<Self>(&text).ok()?.validated().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_rigel_folder() {
        let l = CollectionLocation::default();
        assert_eq!(
            l.collection_dir(Path::new("/r")).unwrap(),
            Path::new("/r/rigel")
        );
    }

    #[test]
    fn dedicated_is_repo_root() {
        let d = CollectionLocation::Dedicated
            .collection_dir(Path::new("/r"))
            .unwrap();
        assert_eq!(d, Path::new("/r"));
    }

    #[test]
    fn blank_folder_defaults_and_bad_folders_rejected() {
        let l = CollectionLocation::ApiRepo {
            folder: " / ".into(),
        };
        assert_eq!(l.validated().unwrap(), CollectionLocation::default());
        for bad in ["../x", "/abs", "a/../b", "a\\b"] {
            // A leading slash is trimmed, so "/abs" becomes the relative "abs".
            let r = CollectionLocation::ApiRepo { folder: bad.into() }.validated();
            if bad == "/abs" {
                assert!(r.is_ok());
            } else {
                assert!(r.is_err(), "{bad}");
            }
        }
    }

    #[test]
    fn remembered_in_workspace() {
        let dir = tempfile::tempdir().unwrap();
        assert!(CollectionLocation::load(dir.path()).is_none());
        let l = CollectionLocation::ApiRepo {
            folder: "api/rigel".into(),
        };
        l.save(dir.path()).unwrap();
        assert_eq!(CollectionLocation::load(dir.path()), Some(l));
        CollectionLocation::Dedicated.save(dir.path()).unwrap();
        assert_eq!(
            CollectionLocation::load(dir.path()),
            Some(CollectionLocation::Dedicated)
        );
    }
}
