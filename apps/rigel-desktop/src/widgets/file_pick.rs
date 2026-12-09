//! Native file picking for panels (Body multipart/binary, future auth key
//! files, ...).
//!
//! Flow for a panel: call [`pick_files`], await the result, then pass each
//! path through [`plan`]. A file inside the collection folder is stored as a
//! collection-relative path. A file outside offers two choices:
//! [`Placement::CopyIntoCollection`] (recommended: portable and git-friendly)
//! or [`Placement::AbsoluteReference`] ("use from where it is": this user
//! allows that exact file, see `outside_files.rs`).

use std::path::{Path, PathBuf};

use gpui::{App, PathPromptOptions};

/// Folder (inside the collection) that copied files go to.
pub const FILES_DIR: &str = "files";

/// Open the native file picker. Resolves to the chosen paths (`None` when
/// cancelled or unavailable).
pub fn pick_files(
    cx: &mut App,
    multiple: bool,
    prompt: &str,
) -> impl std::future::Future<Output = Option<Vec<PathBuf>>> + use<> {
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple,
        prompt: Some(prompt.to_owned().into()),
    });
    async move { rx.await.ok().and_then(|r| r.ok()).flatten() }
}

/// What the user chose to do with a file outside the collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Copy into `<collection>/files/` and reference it relatively.
    CopyIntoCollection,
    /// Keep the absolute path (sent only once this user allowed the file).
    AbsoluteReference,
}

/// Where a picked file stands relative to the collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Already inside the collection; store this relative path.
    Inside(String),
    /// Outside the collection; ask the user to choose a [`Placement`].
    NeedsChoice(PathBuf),
}

/// Result of applying a placement: the string to store in the request and
/// whether the file stays outside the collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// Path to store (relative to the collection, or absolute).
    pub stored: String,
    /// The file stays outside: sending needs this user's allowance for it.
    pub needs_opt_in: bool,
}

/// Classify a picked path.
pub fn plan(root: &Path, picked: &Path) -> Plan {
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    let canon = std::fs::canonicalize(picked).unwrap_or_else(|_| picked.to_owned());
    match canon.strip_prefix(&canon_root) {
        Ok(rel) => Plan::Inside(
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/"),
        ),
        Err(_) => Plan::NeedsChoice(picked.to_owned()),
    }
}

/// Apply the user's choice for a file outside the collection.
pub fn resolve(root: &Path, picked: &Path, how: Placement) -> Result<Resolved, String> {
    match how {
        Placement::AbsoluteReference => Ok(Resolved {
            stored: picked.to_string_lossy().into_owned(),
            needs_opt_in: true,
        }),
        Placement::CopyIntoCollection => {
            let dir = root.join(FILES_DIR);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let name = picked
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .ok_or("not a file")?;
            // The copy is committed: its name must be valid on every OS.
            let name = rigel_model::portable::portable_file_name(&name, 100, "file");
            let (stem, ext) = match name.rsplit_once('.') {
                Some((s, e)) if !s.is_empty() => (s.to_owned(), format!(".{e}")),
                _ => (name.clone(), String::new()),
            };
            let dest = dir.join(rigel_model::portable::free_name_in_dir(&dir, &stem, &ext));
            std::fs::copy(picked, &dest).map_err(|e| e.to_string())?;
            let file = dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(Resolved {
                stored: format!("{FILES_DIR}/{file}"),
                needs_opt_in: false,
            })
        }
    }
}

/// `24 KB` style size of a file referenced by a request (relative paths are
/// resolved against `root`). `None` when the file is missing.
pub fn file_size_label(root: Option<&Path>, stored: &str) -> Option<String> {
    let p = Path::new(stored);
    let full = if p.is_absolute() {
        p.to_owned()
    } else {
        root?.join(p)
    };
    let len = std::fs::metadata(full).ok()?.len();
    Some(crate::model::human_size(len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_outside_and_copy() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("assets")).unwrap();
        std::fs::write(root.path().join("assets/a.png"), b"12345").unwrap();
        std::fs::write(other.path().join("b.png"), b"xyz").unwrap();

        assert_eq!(
            plan(root.path(), &root.path().join("assets/a.png")),
            Plan::Inside("assets/a.png".into())
        );
        let outside = other.path().join("b.png");
        assert_eq!(
            plan(root.path(), &outside),
            Plan::NeedsChoice(outside.clone())
        );

        let r = resolve(root.path(), &outside, Placement::CopyIntoCollection).unwrap();
        assert_eq!(r.stored, "files/b.png");
        assert!(!r.needs_opt_in);
        let r2 = resolve(root.path(), &outside, Placement::CopyIntoCollection).unwrap();
        assert_eq!(r2.stored, "files/b-2.png");

        let abs = resolve(root.path(), &outside, Placement::AbsoluteReference).unwrap();
        assert!(abs.needs_opt_in);
        assert_eq!(
            file_size_label(Some(root.path()), "files/b.png").unwrap(),
            "3 B"
        );
        assert!(file_size_label(Some(root.path()), "missing.bin").is_none());
    }
}
