//! Run-to-run diff ignore rules: `runs/diff.toml` inside a collection.
//!
//! ```toml
//! # Paths ignored in every request's JSON body (a JSONPath subset:
//! # `$`, `.name`, `['name']`, `[0]`, `[*]`, `.*`, `..name`).
//! ignore = ["$.createdAt", "$..requestId", "$.items[*].updatedAt"]
//! # Response headers ignored in every request (case-insensitive).
//! ignore_headers = ["ETag", "Last-Modified"]
//!
//! # Extra rules for one request, by request path.
//! [requests."users/get-user"]
//! ignore = ["$.lastLogin"]
//! ignore_headers = ["X-Cache"]
//! ```
//!
//! The file is shared in git, like run configurations.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs::{FsError, atomic_write};
use crate::run_config::RUNS_DIR;

/// File name of the ignore rules inside `runs/`.
pub const DIFF_RULES_FILE: &str = "diff.toml";

/// Ignore rules of one scope (all requests, or one request).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoreRules {
    /// JSONPaths ignored in the response body.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore: Vec<String>,
    /// Response header names ignored (case-insensitive).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_headers: Vec<String>,
}

/// Contents of `runs/diff.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRules {
    /// JSONPaths ignored in every request's body.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore: Vec<String>,
    /// Header names ignored in every request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_headers: Vec<String>,
    /// Extra rules per request path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub requests: BTreeMap<String, IgnoreRules>,
}

impl DiffRules {
    /// Body paths ignored for `request` (global rules, then the request's own).
    pub fn paths_for<'a>(&'a self, request: &str) -> impl Iterator<Item = &'a str> + 'a {
        let own = self.requests.get(request);
        self.ignore
            .iter()
            .chain(own.into_iter().flat_map(|r| r.ignore.iter()))
            .map(String::as_str)
    }

    /// Header names ignored for `request`.
    pub fn headers_for<'a>(&'a self, request: &str) -> impl Iterator<Item = &'a str> + 'a {
        let own = self.requests.get(request);
        self.ignore_headers
            .iter()
            .chain(own.into_iter().flat_map(|r| r.ignore_headers.iter()))
            .map(String::as_str)
    }

    /// Whether there are no rules at all.
    pub fn is_empty(&self) -> bool {
        self.ignore.is_empty() && self.ignore_headers.is_empty() && self.requests.is_empty()
    }
}

/// Path of the rules file of the collection at `root`.
pub fn diff_rules_path(root: &Path) -> PathBuf {
    root.join(RUNS_DIR).join(DIFF_RULES_FILE)
}

/// Load `runs/diff.toml`; a missing file means no rules.
pub fn load_diff_rules(root: &Path) -> Result<DiffRules, FsError> {
    let path = diff_rules_path(root);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(DiffRules::default()),
        Err(source) => return Err(FsError::Io { path, source }),
    };
    toml::from_str(&crate::portable::normalize_newlines(&text))
        .map_err(|source| FsError::Parse { path, source })
}

/// Save `rules` to `runs/diff.toml`; returns the path.
pub fn save_diff_rules(root: &Path, rules: &DiffRules) -> Result<PathBuf, FsError> {
    let path = diff_rules_path(root);
    let dir = root.join(RUNS_DIR);
    std::fs::create_dir_all(&dir).map_err(|source| FsError::Io { path: dir, source })?;
    let text = toml::to_string_pretty(rules).map_err(|source| FsError::Serialize {
        what: DIFF_RULES_FILE.into(),
        source,
    })?;
    atomic_write(&path, text.as_bytes())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_scoping() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_diff_rules(dir.path()).unwrap().is_empty());
        let text = r#"
ignore = ["$.createdAt"]
ignore_headers = ["ETag"]
[requests."users/get"]
ignore = ["$.lastLogin"]
"#;
        std::fs::create_dir_all(dir.path().join("runs")).unwrap();
        std::fs::write(diff_rules_path(dir.path()), text).unwrap();
        let rules = load_diff_rules(dir.path()).unwrap();
        assert_eq!(
            rules.paths_for("users/get").collect::<Vec<_>>(),
            ["$.createdAt", "$.lastLogin"]
        );
        assert_eq!(
            rules.paths_for("other").collect::<Vec<_>>(),
            ["$.createdAt"]
        );
        assert_eq!(rules.headers_for("users/get").collect::<Vec<_>>(), ["ETag"]);
        save_diff_rules(dir.path(), &rules).unwrap();
        assert_eq!(load_diff_rules(dir.path()).unwrap(), rules);
        std::fs::write(diff_rules_path(dir.path()), "ignore = 3").unwrap();
        assert!(load_diff_rules(dir.path()).is_err());
    }
}
