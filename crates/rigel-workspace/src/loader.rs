use std::path::Path;

use rigel_model::fs::{COLLECTION_FILE, ENV_DIR, FsError, load_environment};
use rigel_model::{Collection, CollectionMeta, Environment, Folder, Item, Request, RequestItem};

use crate::error::WorkspaceError;
use crate::walk::{Dir, Node, item_key, parse_toml, sorted_entries, walk};

/// Parse one `.req.toml` file (what a restored tab needs).
pub fn load_request(path: &Path) -> Result<Request, WorkspaceError> {
    Ok(parse_toml(path)?)
}

/// Same result as `rigel_model::fs::load_collection`, parsing files in parallel.
pub fn load_collection_parallel(root: &Path) -> Result<Collection, WorkspaceError> {
    let manifest = root.join(COLLECTION_FILE);
    if !manifest.is_file() {
        return Err(FsError::NotACollection(root.to_owned()).into());
    }
    let meta: CollectionMeta = parse_toml(&manifest)?;
    let environments = load_environments(&root.join(ENV_DIR))?;

    let tree = walk(root, root, true, &|path: &Path, rel: &str| {
        Ok(RequestItem {
            path: rel.to_owned(),
            request: parse_toml(path)?,
        })
    })?;
    let mut root_folder = into_folder(tree);
    root_folder.name = meta.name.clone();
    root_folder.auth = meta.auth.clone();
    root_folder.scripts = meta.scripts.clone();

    Ok(Collection {
        meta,
        root: root_folder,
        environments,
    })
}

fn load_environments(dir: &Path) -> Result<Vec<Environment>, FsError> {
    if !dir.is_dir() {
        return Ok(vec![]);
    }
    let mut envs = Vec::new();
    for (path, _) in sorted_entries(dir)? {
        if path.extension().is_some_and(|e| e == "toml") && path.is_file() {
            envs.push(load_environment(&path)?);
        }
    }
    Ok(envs)
}

fn into_folder(d: Dir<RequestItem>) -> Folder {
    let mut items: Vec<Item> = d
        .items
        .into_iter()
        .map(|n| match n {
            Node::Dir(sub) => Item::Folder(into_folder(*sub)),
            Node::Req(value) => Item::Request(value),
        })
        .collect();
    items.sort_by(|a, b| item_key(a).cmp(&item_key(b)));
    Folder {
        name: d.meta.name.unwrap_or(d.dir_name),
        seq: d.meta.seq,
        path: d.path,
        auth: d.meta.auth,
        scripts: rigel_model::Scripts {
            parallel: d.meta.parallel || d.meta.scripts.parallel,
            ..d.meta.scripts
        },
        items,
    }
}
