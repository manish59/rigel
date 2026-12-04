//! One directory walk shared by the loader and the index. Mirrors
//! `rigel_model::fs::load_folder` (ordering, skipped names), except that
//! top-level configuration directories holding no requests are left out
//! (see [`CONFIG_DIRS`]): they would only show as empty folders.

use std::fs::FileType;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use rigel_model::fs::{ENV_DIR, FOLDER_FILE, FsError, REQUEST_EXT};
use rigel_model::{FolderMeta, Item};
use serde::de::DeserializeOwned;

pub(crate) struct Dir<T> {
    pub dir_name: String,
    pub meta: FolderMeta,
    pub path: String,
    pub items: Vec<Node<T>>,
}

pub(crate) enum Node<T> {
    Dir(Box<Dir<T>>),
    Req(T),
}

pub(crate) fn parse_toml<T: DeserializeOwned>(path: &Path) -> Result<T, FsError> {
    let text = std::fs::read_to_string(path).map_err(|source| FsError::Io {
        path: path.to_owned(),
        source,
    })?;
    toml::from_str(&text).map_err(|source| FsError::Parse {
        path: path.to_owned(),
        source,
    })
}

pub(crate) fn rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Sort key used by `Item::sort_key` in rigel-model (private there).
pub(crate) fn item_key(item: &Item) -> (u32, &str) {
    match item {
        Item::Folder(f) => (f.seq, f.name.as_str()),
        Item::Request(r) => (r.request.seq, r.request.name.as_str()),
    }
}

/// Top-level directories that hold collection configuration (database and broker
/// connections, fixtures, load and run plans, ...), not requests. Left out of the
/// tree when they hold no request files.
pub(crate) const CONFIG_DIRS: [&str; 10] = [
    "databases",
    "kafka",
    "messaging",
    "fixtures",
    "runs",
    "load",
    "storage",
    "observability",
    "files",
    "mocks",
];

fn has_requests<T>(d: &Dir<T>) -> bool {
    d.items.iter().any(|n| match n {
        Node::Req(_) => true,
        Node::Dir(sub) => has_requests(sub),
    })
}

type Entries = Vec<(PathBuf, Option<FileType>)>;

pub(crate) fn sorted_entries(dir: &Path) -> Result<Entries, FsError> {
    let rd = std::fs::read_dir(dir).map_err(|source| FsError::Io {
        path: dir.to_owned(),
        source,
    })?;
    let mut v: Entries = rd
        .filter_map(|e| e.ok().map(|e| (e.path(), e.file_type().ok())))
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(v)
}

/// Walk `dir`, calling `leaf(abs_path, rel_path)` for each request file, in
/// parallel across entries. Errors are reported in traversal order.
pub(crate) fn walk<T, F>(
    root: &Path,
    dir: &Path,
    is_root: bool,
    leaf: &F,
) -> Result<Dir<T>, FsError>
where
    T: Send,
    F: Fn(&Path, &str) -> Result<T, FsError> + Sync,
{
    let meta_path = dir.join(FOLDER_FILE);
    let meta: FolderMeta = if !is_root && meta_path.is_file() {
        parse_toml(&meta_path)?
    } else {
        FolderMeta::default()
    };
    let dir_name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let entries: Entries = sorted_entries(dir)?
        .into_iter()
        .filter(|(p, _)| {
            !p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        })
        .collect();

    let results: Vec<Result<Option<Node<T>>, FsError>> = entries
        .par_iter()
        .map(|(path, ft)| {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            let is_dir = match ft {
                Some(ft) => ft.is_dir(),
                None => std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()),
            };
            if is_dir {
                if is_root && (name == ENV_DIR || name == "target" || name == "node_modules") {
                    return Ok(None);
                }
                let d = walk(root, path, false, leaf)?;
                if is_root && CONFIG_DIRS.contains(&name.as_ref()) && !has_requests(&d) {
                    return Ok(None);
                }
                Ok(Some(Node::Dir(Box::new(d))))
            } else if name.ends_with(REQUEST_EXT) {
                let rel = rel(root, path);
                let value = leaf(path, &rel)?;
                Ok(Some(Node::Req(value)))
            } else {
                Ok(None)
            }
        })
        .collect();

    let mut items = Vec::with_capacity(results.len());
    for r in results {
        if let Some(n) = r? {
            items.push(n);
        }
    }
    Ok(Dir {
        dir_name,
        meta,
        path: rel(root, dir),
        items,
    })
}
