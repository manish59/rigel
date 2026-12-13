//! Find the Rigel collections inside a folder that is not one itself.
//!
//! A folder holding `rigel-project.toml` is reported once, as itself (it may have no
//! `rigel.toml`), and its inside is not searched, unless the searched folder is itself in a
//! project: then nested projects are searched like any folder.
//!
//! Opening a folder must never walk an unbounded tree: the search is breadth
//! first, depth-limited, capped by the number of directories it reads, skips
//! hidden and build/dependency directories, never follows symlinks, does not
//! look inside a collection it found, and can be cancelled between directories.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rigel_model::fs::COLLECTION_FILE;
use serde::Deserialize;

/// Directory names never searched (dependencies, build output, VCS data).
const SKIP: [&str; 9] = [
    "node_modules",
    "target",
    "vendor",
    "dist",
    "build",
    "__pycache__",
    "venv",
    "Library",
    "AppData",
];

/// Limits of [`find_collections`].
#[derive(Debug, Clone, Copy)]
pub struct FindLimits {
    /// Levels below the folder to look in (1: its direct children only).
    pub max_depth: usize,
    /// Directories read at most, the folder itself included.
    pub max_dirs: usize,
    /// Collections reported at most.
    pub max_found: usize,
}

impl Default for FindLimits {
    fn default() -> Self {
        Self {
            max_depth: 4,
            max_dirs: 4_000,
            max_found: 200,
        }
    }
}

/// A collection (or a project root, which may hold no `rigel.toml` itself) found under the
/// searched folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundCollection {
    /// Absolute path of the collection root.
    pub root: PathBuf,
    /// Path relative to the searched folder, `/`-separated.
    pub rel: String,
    /// The collection's name from its manifest (else the folder name).
    pub name: String,
}

/// What [`find_collections`] saw.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FindResult {
    /// Collections, sorted by relative path.
    pub found: Vec<FoundCollection>,
    /// A limit was hit or the search was cancelled: there may be more.
    pub truncated: bool,
    /// Directories read.
    pub dirs_read: usize,
}

#[derive(Deserialize)]
struct Manifest {
    name: String,
}

/// True when `dir` is a collection root (holds the collection manifest).
pub fn is_collection(dir: &Path) -> bool {
    dir.join(COLLECTION_FILE).is_file()
}

/// True when `dir` is a project root (holds the project file).
fn is_project(dir: &Path) -> bool {
    dir.join(rigel_model::project::PROJECT_FILE).is_file()
}

/// Search `dir` for collections within `limits`. `cancel`, when set, stops the
/// search early (the result is then marked truncated). Unreadable directories
/// are skipped.
pub fn find_collections(dir: &Path, limits: FindLimits, cancel: &AtomicBool) -> FindResult {
    let mut out = FindResult::default();
    // Inside a project its nested projects are searched like any folder (they are not
    // one member each); a project boundary stops the search only from outside one.
    let inside_project = rigel_model::project::find_project(dir).is_some();
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    queue.push_back((dir.to_owned(), 0));
    while let Some((d, depth)) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed)
            || out.dirs_read >= limits.max_dirs
            || out.found.len() >= limits.max_found
        {
            out.truncated = true;
            break;
        }
        out.dirs_read += 1;
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        let mut subdirs: Vec<PathBuf> = Vec::new();
        for e in rd.flatten() {
            // `file_type` does not follow symlinks: a link loop cannot trap us.
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || SKIP.contains(&name.as_ref()) {
                continue;
            }
            subdirs.push(e.path());
        }
        subdirs.sort();
        for sub in subdirs {
            // A project root is reported once, as itself: its inner collections are
            // its own business (opening it shows them all).
            if is_collection(&sub) || (!inside_project && is_project(&sub)) {
                out.found.push(found(dir, &sub));
            } else if depth + 1 < limits.max_depth {
                queue.push_back((sub, depth + 1));
            } else {
                // Deeper folders exist that were not searched.
                out.truncated = true;
            }
        }
    }
    out.found.truncate(limits.max_found);
    out.found.sort_by(|a, b| a.rel.cmp(&b.rel));
    out
}

fn found(base: &Path, root: &Path) -> FoundCollection {
    let manifest = if is_collection(root) {
        root.join(COLLECTION_FILE)
    } else {
        root.join(rigel_model::project::PROJECT_FILE)
    };
    let name = rigel_model::fs::read_text(&manifest)
        .ok()
        .and_then(|t| toml::from_str::<Manifest>(&t).ok())
        .map(|m| m.name)
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            root.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
    FoundCollection {
        root: root.to_owned(),
        rel: crate::walk::rel(base, root),
        name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coll(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(COLLECTION_FILE),
            format!("name = \"{name}\"\nformat = 1\n"),
        )
        .unwrap();
    }

    fn run(dir: &Path, limits: FindLimits) -> FindResult {
        find_collections(dir, limits, &AtomicBool::new(false))
    }

    #[test]
    fn finds_child_collections_sorted_with_names() {
        let t = tempfile::tempdir().unwrap();
        coll(&t.path().join("b-api"), "Billing");
        coll(&t.path().join("a-api"), "Accounts");
        coll(&t.path().join("services/orders"), "Orders");
        std::fs::create_dir_all(t.path().join("docs")).unwrap();
        let r = run(t.path(), FindLimits::default());
        let names: Vec<(&str, &str)> = r
            .found
            .iter()
            .map(|f| (f.rel.as_str(), f.name.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("a-api", "Accounts"),
                ("b-api", "Billing"),
                ("services/orders", "Orders")
            ]
        );
        assert!(!r.truncated);
    }

    #[test]
    fn a_project_is_reported_once_not_its_inner_collections() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("shop");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(
            p.join(rigel_model::project::PROJECT_FILE),
            "name = \"Shop\"\n",
        )
        .unwrap();
        coll(&p.join("api"), "Api");
        coll(&p.join("web"), "Web");
        let r = run(t.path(), FindLimits::default());
        assert_eq!(r.found.len(), 1);
        assert_eq!(r.found[0].rel, "shop");
        assert_eq!(r.found[0].name, "Shop");
    }

    #[test]
    fn inside_a_project_nested_projects_are_searched_through() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("shop");
        std::fs::create_dir_all(p.join("legacy")).unwrap();
        for d in [&p, &p.join("legacy")] {
            std::fs::write(d.join(rigel_model::project::PROJECT_FILE), "name = \"P\"\n").unwrap();
        }
        coll(&p.join("api"), "Api");
        coll(&p.join("legacy/old"), "Old");
        let r = run(&p, FindLimits::default());
        let rels: Vec<&str> = r.found.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["api", "legacy/old"]);
    }

    #[test]
    fn skips_hidden_dependency_dirs_and_collection_insides() {
        let t = tempfile::tempdir().unwrap();
        coll(&t.path().join(".git/x"), "Hidden");
        coll(&t.path().join("node_modules/pkg"), "Dep");
        coll(&t.path().join("target/debug"), "Build");
        coll(&t.path().join("api"), "Api");
        // A folder named like a collection inside a collection is not separate.
        coll(&t.path().join("api/nested"), "Nested");
        let r = run(t.path(), FindLimits::default());
        assert_eq!(r.found.len(), 1);
        assert_eq!(r.found[0].name, "Api");
    }

    #[test]
    fn depth_and_dir_limits_bound_the_walk() {
        let t = tempfile::tempdir().unwrap();
        coll(&t.path().join("a/b/c/d/e/deep"), "Deep");
        let r = run(t.path(), FindLimits::default());
        assert!(r.found.is_empty());
        assert!(r.truncated);
        assert!(r.dirs_read <= 5, "read {} dirs", r.dirs_read);

        for i in 0..50 {
            std::fs::create_dir_all(t.path().join(format!("w{i:02}/x"))).unwrap();
        }
        let r = run(
            t.path(),
            FindLimits {
                max_dirs: 10,
                ..FindLimits::default()
            },
        );
        assert_eq!(r.dirs_read, 10);
        assert!(r.truncated);
    }

    #[test]
    fn cancelled_search_stops_at_once() {
        let t = tempfile::tempdir().unwrap();
        coll(&t.path().join("api"), "Api");
        let r = find_collections(t.path(), FindLimits::default(), &AtomicBool::new(true));
        assert_eq!(r.dirs_read, 0);
        assert!(r.truncated);
        assert!(r.found.is_empty());
    }

    #[test]
    fn missing_folder_is_empty_not_an_error() {
        let t = tempfile::tempdir().unwrap();
        let r = run(&t.path().join("gone"), FindLimits::default());
        assert!(r.found.is_empty());
        assert_eq!(r.dirs_read, 1);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_loops_are_not_followed() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("a")).unwrap();
        std::os::unix::fs::symlink(t.path(), t.path().join("a/loop")).unwrap();
        let r = run(t.path(), FindLimits::default());
        assert!(r.found.is_empty());
        assert_eq!(r.dirs_read, 2);
    }
}
