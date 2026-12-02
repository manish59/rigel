//! Small helpers shared by the spec importers (WSDL, RAML, GraphQL SDL) for
//! building the folder tree and confining local file references.

use std::path::{Path, PathBuf};

use rigel_model::{Auth, Folder, Item, Request, RequestItem, Scripts};

/// Put `req` into the nested folder `path` (created on demand), or at the root
/// when `path` is empty.
pub(crate) fn place(items: &mut Vec<Item>, path: &[String], req: Request) {
    let Some((first, rest)) = path.split_first() else {
        items.push(Item::Request(RequestItem {
            path: String::new(),
            request: req,
        }));
        return;
    };
    let pos = items
        .iter()
        .position(|i| matches!(i, Item::Folder(f) if f.name == *first));
    let idx = pos.unwrap_or_else(|| {
        items.push(Item::Folder(Folder {
            name: first.clone(),
            seq: 0,
            path: String::new(),
            auth: Auth::Inherit,
            scripts: Scripts::default(),
            items: vec![],
        }));
        items.len() - 1
    });
    if let Item::Folder(f) = &mut items[idx] {
        place(&mut f.items, rest, req);
    }
}

/// Assign `seq` numbers in document order, recursively.
pub(crate) fn number_items(items: &mut [Item]) {
    for (i, item) in items.iter_mut().enumerate() {
        let seq = i as u32;
        match item {
            Item::Folder(f) => {
                f.seq = seq;
                number_items(&mut f.items);
            }
            Item::Request(r) => r.request.seq = seq,
        }
    }
}

/// Files readable during an import, confined to a root directory.
pub(crate) struct Sandbox {
    root: Option<PathBuf>,
}

impl Sandbox {
    /// Confine reads to `root` (no root means no file access at all).
    pub(crate) fn new(root: Option<&Path>) -> Self {
        Self {
            root: root.and_then(|r| r.canonicalize().ok()),
        }
    }

    /// Resolve `reference` against `from_dir`. Remote URLs, missing files and
    /// paths that escape the root are refused with a human-readable reason.
    pub(crate) fn resolve(&self, from_dir: &Path, reference: &str) -> Result<PathBuf, String> {
        if reference.contains("://") {
            return Err(format!("remote reference `{reference}` is never fetched"));
        }
        let Some(root) = &self.root else {
            return Err(format!(
                "reference `{reference}` skipped (import from a file to resolve local references)"
            ));
        };
        let path = from_dir
            .join(reference)
            .canonicalize()
            .map_err(|_| format!("referenced file `{reference}` not found"))?;
        if !path.starts_with(root) {
            return Err(format!(
                "referenced file `{reference}` is outside the import directory; skipped"
            ));
        }
        Ok(path)
    }

    /// Read a confined file, capped at 16 MiB.
    pub(crate) fn read(&self, path: &Path) -> Result<String, String> {
        let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        if len > 16 * 1024 * 1024 {
            return Err(format!("`{}` is too large", path.display()));
        }
        std::fs::read_to_string(path).map_err(|e| e.to_string())
    }
}

/// Push `w` unless it is already present.
pub(crate) fn warn(w: &mut Vec<String>, msg: impl Into<String>) {
    let msg = msg.into();
    if !w.contains(&msg) {
        w.push(msg);
    }
}
