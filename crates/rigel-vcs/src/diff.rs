//! Request-level diff between two git trees.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path};

use rigel_model::Collection;
use rigel_model::fs::{COLLECTION_FILE, load_collection};
use rigel_model::project::PROJECT_FILE;

use crate::git::Repo;

/// A request, identified for display.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RequestRef {
    /// `.req.toml` path relative to the collection.
    pub path: String,
    /// Request name.
    pub name: String,
    /// HTTP method.
    pub method: String,
}

/// A request whose content changed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Modified {
    /// The request (new state).
    pub request: RequestRef,
    /// Which parts changed: name, method, url, params, headers, body, auth,
    /// scripts, settings, docs.
    pub fields: Vec<&'static str>,
}

/// A request moved without content changes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RenamedRequest {
    /// Old path.
    pub from: String,
    /// New path.
    pub to: String,
    /// The request (new state).
    pub request: RequestRef,
}

/// Request-level changes within one collection.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct CollectionChanges {
    /// Collection directory relative to the repo root (`.` for the root).
    pub collection: String,
    /// Requests added.
    pub added: Vec<RequestRef>,
    /// Requests removed.
    pub removed: Vec<RequestRef>,
    /// Requests modified.
    pub modified: Vec<Modified>,
    /// Requests renamed or moved.
    pub renamed: Vec<RenamedRequest>,
    /// Collection settings, variables or environments changed.
    pub settings_changed: bool,
}

impl CollectionChanges {
    fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.modified.is_empty()
            && self.renamed.is_empty()
            && !self.settings_changed
    }
}

/// Request-level changes across all collections in a pull.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct ChangeSummary {
    /// Per-collection changes (only collections that changed).
    pub collections: Vec<CollectionChanges>,
    /// Problems encountered (e.g. a collection that failed to parse).
    pub warnings: Vec<String>,
}

impl ChangeSummary {
    /// True when no request-level change was found.
    pub fn is_empty(&self) -> bool {
        self.collections.is_empty()
    }
}

fn safe_relative(p: &str) -> bool {
    !p.is_empty()
        && Path::new(p)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// Export the collection TOML files and project manifests of `rev` into `dest`; returns
/// collection roots.
fn export(
    repo: &Repo,
    rev: &str,
    dest: &Path,
    warnings: &mut Vec<String>,
) -> crate::Result<BTreeSet<String>> {
    let blobs: std::collections::HashMap<String, String> = repo
        .tree_toml_blobs(rev)?
        .into_iter()
        .filter(|(p, _)| safe_relative(p))
        .collect();
    let paths: Vec<String> = blobs.keys().cloned().collect();
    let manifest_suffix = format!("/{COLLECTION_FILE}");
    let roots: BTreeSet<String> = paths
        .iter()
        .filter_map(|p| {
            if p == COLLECTION_FILE {
                Some(String::new())
            } else {
                p.strip_suffix(&manifest_suffix).map(str::to_owned)
            }
        })
        .collect();
    // Project manifests too: a collection loads only inside its project (ADR 0030).
    let project_suffix = format!("/{PROJECT_FILE}");
    let wanted: Vec<String> = paths
        .into_iter()
        .filter(|p| {
            p == PROJECT_FILE
                || p.ends_with(&project_suffix)
                || roots.iter().any(|r| {
                    r.is_empty()
                        || p.strip_prefix(r.as_str())
                            .is_some_and(|s| s.starts_with('/'))
                })
        })
        .collect();
    let entries: Vec<(String, String)> = wanted
        .into_iter()
        .filter_map(|p| blobs.get(&p).map(|oid| (p, oid.clone())))
        .collect();
    let (files, warns) = repo.read_blobs(&entries)?;
    warnings.extend(warns);
    for (path, bytes) in files {
        let target = dest.join(&path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|source| crate::VcsError::Io {
                path: parent.to_owned(),
                source,
            })?;
        }
        std::fs::write(&target, bytes).map_err(|source| crate::VcsError::Io {
            path: target.clone(),
            source,
        })?;
    }
    Ok(roots)
}

/// Compare the collections in two revisions, request by request.
pub(crate) fn diff_trees(repo: &Repo, old_rev: &str, new_rev: &str) -> ChangeSummary {
    let mut summary = ChangeSummary::default();
    let (Ok(old_rev), Ok(new_rev)) = (repo.resolve(old_rev), repo.resolve(new_rev)) else {
        summary.warnings.push("could not resolve revisions".into());
        return summary;
    };
    let result = (|| -> crate::Result<()> {
        let old_dir = tempfile::tempdir().map_err(|source| crate::VcsError::Io {
            path: "tempdir".into(),
            source,
        })?;
        let new_dir = tempfile::tempdir().map_err(|source| crate::VcsError::Io {
            path: "tempdir".into(),
            source,
        })?;
        let old_roots = export(repo, &old_rev, old_dir.path(), &mut summary.warnings)?;
        let new_roots = export(repo, &new_rev, new_dir.path(), &mut summary.warnings)?;
        for root in old_roots.union(&new_roots) {
            let label = if root.is_empty() { "." } else { root.as_str() };
            let load = |base: &Path, present: bool| -> Result<Option<Collection>, String> {
                if !present {
                    return Ok(None);
                }
                load_collection(&base.join(root))
                    .map(Some)
                    .map_err(|e| format!("{label}: {e}"))
            };
            let old = load(old_dir.path(), old_roots.contains(root));
            let new = load(new_dir.path(), new_roots.contains(root));
            match (old, new) {
                (Ok(o), Ok(n)) => {
                    let ch = diff_collections(label, o.as_ref(), n.as_ref());
                    if !ch.is_empty() {
                        summary.collections.push(ch);
                    }
                }
                (Err(e), _) | (_, Err(e)) => summary.warnings.push(e),
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        summary.warnings.push(e.to_string());
    }
    summary
}

fn request_ref(path: &str, r: &rigel_model::Request) -> RequestRef {
    RequestRef {
        path: path.to_owned(),
        name: r.name.clone(),
        method: r.method.clone(),
    }
}

fn changed_fields(a: &rigel_model::Request, b: &rigel_model::Request) -> Vec<&'static str> {
    let checks: [(&'static str, bool); 10] = [
        ("name", a.name != b.name),
        ("method", a.method != b.method),
        ("url", a.url != b.url),
        ("params", a.params != b.params),
        ("headers", a.headers != b.headers),
        ("body", a.body != b.body),
        ("auth", a.auth != b.auth),
        ("scripts", a.scripts != b.scripts),
        ("settings", a.settings != b.settings),
        ("docs", a.docs != b.docs),
    ];
    checks
        .into_iter()
        .filter_map(|(n, changed)| changed.then_some(n))
        .collect()
}

/// Content key ignoring ordering (`seq`), used for rename detection.
fn content_key(r: &rigel_model::Request) -> String {
    let mut c = r.clone();
    c.seq = 0;
    format!("{c:?}")
}

fn diff_collections(
    label: &str,
    old: Option<&Collection>,
    new: Option<&Collection>,
) -> CollectionChanges {
    let mut out = CollectionChanges {
        collection: label.to_owned(),
        ..Default::default()
    };
    let index = |c: Option<&Collection>| -> BTreeMap<String, rigel_model::Request> {
        c.map(|c| {
            c.flatten()
                .into_iter()
                .map(|(_, r)| (r.path.clone(), r.request.clone()))
                .collect()
        })
        .unwrap_or_default()
    };
    let (o, n) = (index(old), index(new));
    out.settings_changed = match (old, new) {
        (Some(a), Some(b)) => a.meta != b.meta || a.environments != b.environments,
        _ => true,
    };
    let mut removed: Vec<(&String, &rigel_model::Request)> = Vec::new();
    let mut added: Vec<(&String, &rigel_model::Request)> = Vec::new();
    for (p, r) in &o {
        match n.get(p) {
            None => removed.push((p, r)),
            Some(nr) => {
                let fields = changed_fields(r, nr);
                if !fields.is_empty() {
                    out.modified.push(Modified {
                        request: request_ref(p, nr),
                        fields,
                    });
                }
            }
        }
    }
    for (p, r) in &n {
        if !o.contains_key(p) {
            added.push((p, r));
        }
    }
    // Pair removed + added requests with identical content as renames.
    let mut removed_by_content: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, (_, r)) in removed.iter().enumerate() {
        removed_by_content
            .entry(content_key(r))
            .or_default()
            .push(i);
    }
    let mut used = vec![false; removed.len()];
    for (p, r) in &added {
        let hit = removed_by_content
            .get_mut(&content_key(r))
            .and_then(|v| v.pop());
        match hit {
            Some(i) => {
                used[i] = true;
                out.renamed.push(RenamedRequest {
                    from: removed[i].0.clone(),
                    to: (*p).clone(),
                    request: request_ref(p, r),
                });
            }
            None => out.added.push(request_ref(p, r)),
        }
    }
    for (i, (p, r)) in removed.iter().enumerate() {
        if !used[i] {
            out.removed.push(request_ref(p, r));
        }
    }
    out
}
