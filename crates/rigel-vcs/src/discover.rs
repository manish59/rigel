//! Find Rigel collections, Postman exports and OpenAPI files in a repo.

use std::io::Read;
use std::path::Path;

use crate::{Result, VcsError};

/// What kind of collection source was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionKind {
    /// A Rigel collection directory (contains `rigel.toml`).
    Rigel,
    /// A Postman collection JSON file.
    Postman,
    /// An OpenAPI/Swagger description file.
    OpenApi,
}

/// A collection (or importable file) found in a repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundCollection {
    /// What was found.
    pub kind: CollectionKind,
    /// Directory (Rigel) or file, relative to the repo root; `.` is the root.
    pub path: String,
    /// Display name.
    pub name: String,
}

const SKIP_DIRS: [&str; 3] = [".git", "target", "node_modules"];
const SNIFF_BYTES: u64 = 16 * 1024;

fn prefix(path: &Path) -> Option<String> {
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(SNIFF_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn toml_name(manifest: &Path) -> Option<String> {
    let text = prefix(manifest)?;
    text.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("name")?.trim_start();
        let v = rest.strip_prefix('=')?.trim();
        Some(v.trim_matches('"').to_owned())
    })
}

fn json_name(text: &str) -> Option<String> {
    // First `"name"` after `"info"` in the prefix; good enough for a label.
    let after = &text[text.find("\"info\"")?..];
    let rest = after[after.find("\"name\"")? + 6..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start().strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_owned())
}

fn is_openapi(file_name: &str, text: Option<&str>) -> bool {
    let lower = file_name.to_ascii_lowercase();
    let ext_ok = ["yaml", "yml", "json"].iter().any(|e| lower.ends_with(e));
    if !ext_ok {
        return false;
    }
    let stem = lower.rsplit_once('.').map_or(lower.as_str(), |(s, _)| s);
    if stem == "openapi" || stem == "swagger" {
        return true;
    }
    text.is_some_and(|t| {
        t.lines().take(60).any(|l| {
            let l = l.trim_start();
            l.starts_with("openapi:")
                || l.starts_with("swagger:")
                || l.starts_with("\"openapi\"")
                || l.starts_with("\"swagger\"")
                || l.starts_with("{\"openapi\"")
                || l.starts_with("{\"swagger\"")
        })
    })
}

/// Walk `repo_root` and list every Rigel, Postman and OpenAPI source.
pub fn discover(repo_root: &Path) -> Result<Vec<FoundCollection>> {
    let mut found = Vec::new();
    walk(repo_root, repo_root, &mut found)?;
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

fn rel(root: &Path, p: &Path) -> String {
    let r = p.strip_prefix(root).unwrap_or(p);
    if r.as_os_str().is_empty() {
        ".".into()
    } else {
        r.to_string_lossy().replace('\\', "/")
    }
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<FoundCollection>) -> Result<()> {
    let io = |source| VcsError::Io {
        path: dir.to_owned(),
        source,
    };
    for entry in std::fs::read_dir(dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let ft = entry.file_type().map_err(io)?; // does not follow symlinks
        if ft.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) {
                walk(root, &path, out)?;
            }
        } else if ft.is_file() {
            if name == rigel_model::fs::COLLECTION_FILE {
                out.push(FoundCollection {
                    kind: CollectionKind::Rigel,
                    path: rel(root, dir),
                    name: toml_name(&path).unwrap_or_else(|| {
                        dir.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| name.clone())
                    }),
                });
            } else if name.ends_with(".json") || name.ends_with(".yaml") || name.ends_with(".yml") {
                let text = prefix(&path);
                let is_json = name.ends_with(".json");
                let postman = is_json
                    && (name.ends_with(".postman_collection.json")
                        || text.as_deref().is_some_and(|t| {
                            t.contains("getpostman.com") && t.contains("\"info\"")
                        }));
                if postman {
                    out.push(FoundCollection {
                        kind: CollectionKind::Postman,
                        path: rel(root, &path),
                        name: text
                            .as_deref()
                            .and_then(json_name)
                            .unwrap_or_else(|| name.clone()),
                    });
                } else if is_openapi(&name, text.as_deref()) {
                    out.push(FoundCollection {
                        kind: CollectionKind::OpenApi,
                        path: rel(root, &path),
                        name: name.clone(),
                    });
                }
            }
        }
    }
    Ok(())
}
