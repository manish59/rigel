//! Git-friendly on-disk format.
//!
//! ```text
//! my-api/
//!   rigel.toml                 collection meta, variables, auth, scripts
//!   environments/
//!     dev.toml                 one file per environment
//!   users/                     a folder
//!     folder.toml              optional: name, seq, auth, scripts
//!     get-user.req.toml        one file per request
//! ```
//!
//! One small file per request keeps diffs readable and merge conflicts
//! local to the request that changed.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    Collection, CollectionMeta, Environment, Folder, FolderMeta, Item, Request, RequestItem,
};

pub const COLLECTION_FILE: &str = "rigel.toml";
pub const FOLDER_FILE: &str = "folder.toml";
pub const ENV_DIR: &str = "environments";
pub const REQUEST_EXT: &str = ".req.toml";

/// Extension of the earlier realtime connection files, still read.
pub const LEGACY_WS_EXT: &str = ".ws.toml";

#[derive(Debug, Error)]
pub enum FsError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path}: invalid TOML: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("failed to serialize {what}: {source}")]
    Serialize {
        what: String,
        source: toml::ser::Error,
    },
    #[error("{0} is not a Rigel collection (missing {COLLECTION_FILE})")]
    NotACollection(PathBuf),
}

fn read(path: &Path) -> Result<String, FsError> {
    std::fs::read_to_string(path).map_err(|source| FsError::Io {
        path: path.to_owned(),
        source,
    })
}

fn parse<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, FsError> {
    toml::from_str(&read(path)?).map_err(|source| FsError::Parse {
        path: path.to_owned(),
        source,
    })
}

fn write<T: Serialize>(path: &Path, value: &T) -> Result<(), FsError> {
    let text = toml::to_string_pretty(value).map_err(|source| FsError::Serialize {
        what: path.display().to_string(),
        source,
    })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| FsError::Io {
            path: parent.to_owned(),
            source,
        })?;
    }
    atomic_write(path, text.as_bytes())
}

/// Write `bytes` to `path` atomically: temp file in the same directory,
/// fsync, then rename over the target.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), FsError> {
    use std::io::Write;
    let io = |source| FsError::Io {
        path: path.to_owned(),
        source,
    };
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(())
}

/// Environment file; `name` defaults to the file stem.
#[derive(Deserialize)]
struct EnvFile {
    name: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    variables: Vec<crate::Variable>,
}

/// Load a collection directory.
pub fn load_collection(root: &Path) -> Result<Collection, FsError> {
    let manifest = root.join(COLLECTION_FILE);
    if !manifest.is_file() {
        return Err(FsError::NotACollection(root.to_owned()));
    }
    let meta: CollectionMeta = parse(&manifest)?;
    let environments = load_environments(&root.join(ENV_DIR))?;

    let mut root_folder = load_folder(root, root, true)?;
    root_folder.name = meta.name.clone();
    root_folder.auth = meta.auth.clone();
    root_folder.scripts = meta.scripts.clone();

    Ok(Collection {
        meta,
        root: root_folder,
        environments,
    })
}

pub fn load_environment(path: &Path) -> Result<Environment, FsError> {
    let file: EnvFile = parse(path)?;
    let stem = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.trim_end_matches(".toml").to_owned())
        .unwrap_or_default();
    Ok(Environment {
        name: file.name.unwrap_or(stem),
        color: file.color,
        variables: file.variables,
    })
}

fn load_environments(dir: &Path) -> Result<Vec<Environment>, FsError> {
    if !dir.is_dir() {
        return Ok(vec![]);
    }
    let mut envs = Vec::new();
    for path in sorted_entries(dir)? {
        if path.extension().is_some_and(|e| e == "toml") && path.is_file() {
            envs.push(load_environment(&path)?);
        }
    }
    Ok(envs)
}

fn sorted_entries(dir: &Path) -> Result<Vec<PathBuf>, FsError> {
    let rd = std::fs::read_dir(dir).map_err(|source| FsError::Io {
        path: dir.to_owned(),
        source,
    })?;
    let mut paths: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    Ok(paths)
}

fn has_run_configs(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|rd| {
        rd.filter_map(|e| e.ok()).any(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.ends_with(crate::run_config::RUN_EXT) || name == crate::diff_rules::DIFF_RULES_FILE
        })
    })
}

fn rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn load_folder(root: &Path, dir: &Path, is_root: bool) -> Result<Folder, FsError> {
    let meta_path = dir.join(FOLDER_FILE);
    let meta: FolderMeta = if !is_root && meta_path.is_file() {
        parse(&meta_path)?
    } else {
        FolderMeta::default()
    };
    let dir_name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut items = Vec::new();
    for path in sorted_entries(dir)? {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.starts_with('.') {
            continue;
        }
        // Symlinked directories are not followed: `a -> .` loops would explode.
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            if is_root && (name == ENV_DIR || name == "target" || name == "node_modules") {
                continue;
            }
            // `runs/` holds saved run configurations, not requests.
            if is_root && name == crate::run_config::RUNS_DIR && has_run_configs(&path) {
                continue;
            }
            items.push(Item::Folder(load_folder(root, &path, false)?));
        } else if name.ends_with(REQUEST_EXT) {
            let request: Request = parse(&path)?;
            items.push(Item::Request(RequestItem {
                path: rel(root, &path),
                request,
            }));
        } else if name.ends_with(LEGACY_WS_EXT) {
            let legacy: crate::kinds::LegacyConnection = parse(&path)?;
            let stem = name.trim_end_matches(LEGACY_WS_EXT);
            items.push(Item::Request(RequestItem {
                path: rel(root, &path),
                request: legacy.into_request(stem),
            }));
        }
    }
    items.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));

    Ok(Folder {
        name: meta.name.unwrap_or(dir_name),
        seq: meta.seq,
        path: rel(root, dir),
        auth: meta.auth,
        scripts: crate::Scripts {
            parallel: meta.parallel || meta.scripts.parallel,
            ..meta.scripts
        },
        items,
    })
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Turn a display name into a safe file name: `Get User #1` → `get-user-1`.
pub fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "untitled".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Write `rigel.toml`. Values of secret variables are blanked so they never
/// land in version control.
pub fn save_collection_meta(root: &Path, meta: &CollectionMeta) -> Result<(), FsError> {
    let mut meta = meta.clone();
    for v in &mut meta.variables {
        if v.secret && !crate::is_reference(&v.value) {
            v.value.clear();
        }
    }
    write(&root.join(COLLECTION_FILE), &meta)
}

pub fn save_folder_meta(folder_dir: &Path, meta: &FolderMeta) -> Result<(), FsError> {
    write(&folder_dir.join(FOLDER_FILE), meta)
}

/// Write a request to `path` (a `.req.toml` file).
///
/// A legacy `*.ws.toml` path is migrated: the request is written beside it as
/// `*.req.toml` and the old file is removed.
pub fn save_request(path: &Path, request: &Request) -> Result<(), FsError> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(stem) = name.strip_suffix(LEGACY_WS_EXT) {
        write(
            &path.with_file_name(format!("{stem}{REQUEST_EXT}")),
            request,
        )?;
        let _ = std::fs::remove_file(path);
        return Ok(());
    }
    write(path, request)
}

/// Convert every legacy `*.ws.toml` under `root` to a `*.req.toml` request.
/// Returns how many files were migrated. Existing `*.req.toml` files win.
pub fn migrate_legacy_realtime(root: &Path) -> Result<usize, FsError> {
    fn walk(dir: &Path, n: &mut usize) -> Result<(), FsError> {
        for path in sorted_entries(dir)? {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                walk(&path, n)?;
            } else if let Some(stem) = name.strip_suffix(LEGACY_WS_EXT) {
                let dest = path.with_file_name(format!("{stem}{REQUEST_EXT}"));
                if dest.exists() {
                    continue;
                }
                let legacy: crate::kinds::LegacyConnection = parse(&path)?;
                write(&dest, &legacy.into_request(stem))?;
                std::fs::remove_file(&path).map_err(|source| FsError::Io {
                    path: path.clone(),
                    source,
                })?;
                *n += 1;
            }
        }
        Ok(())
    }
    let mut n = 0;
    walk(root, &mut n)?;
    Ok(n)
}

/// Write an environment to `<root>/environments/<slug>.toml`. Secret values
/// are blanked so they never land in version control.
pub fn save_environment(root: &Path, env: &Environment) -> Result<PathBuf, FsError> {
    save_environment_as(root, env, &slugify(&env.name))
}

fn save_environment_as(root: &Path, env: &Environment, stem: &str) -> Result<PathBuf, FsError> {
    let mut env = env.clone();
    for v in &mut env.variables {
        if v.secret && !crate::is_reference(&v.value) {
            v.value.clear();
        }
    }
    let path = root.join(ENV_DIR).join(format!("{stem}.toml"));
    write(&path, &env)?;
    Ok(path)
}

/// Write a whole in-memory collection (e.g. from an importer) to `root`.
///
/// File and directory names are derived from display names with
/// [`slugify`] (deduplicated with `-2`, `-3`…); `seq` is rewritten from
/// item order, and the `path` fields of the input are ignored.
pub fn save_collection(root: &Path, collection: &Collection) -> Result<(), FsError> {
    save_collection_meta(root, &collection.meta)?;
    let mut taken = std::collections::HashSet::new();
    for env in &collection.environments {
        let stem = unique(&mut taken, slugify(&env.name));
        save_environment_as(root, env, &stem)?;
    }
    save_items(root, &collection.root.items, true)
}

fn unique(taken: &mut std::collections::HashSet<String>, base: String) -> String {
    let mut name = base.clone();
    let mut n = 2;
    while !taken.insert(name.clone()) {
        name = format!("{base}-{n}");
        n += 1;
    }
    name
}

fn save_items(dir: &Path, items: &[Item], is_root: bool) -> Result<(), FsError> {
    let mut taken = std::collections::HashSet::new();
    // Names `load_collection` skips at the root; a folder with one of these
    // names would not survive a round trip.
    if is_root {
        for reserved in [ENV_DIR, "target", "node_modules"] {
            taken.insert(reserved.to_owned());
        }
    }
    for (i, item) in items.iter().enumerate() {
        let seq = i as u32 + 1;
        match item {
            Item::Folder(f) => {
                let sub = dir.join(unique(&mut taken, slugify(&f.name)));
                save_folder_meta(
                    &sub,
                    &FolderMeta {
                        name: Some(f.name.clone()),
                        seq,
                        auth: f.auth.clone(),
                        scripts: crate::Scripts {
                            parallel: false,
                            ..f.scripts.clone()
                        },
                        parallel: f.scripts.parallel,
                    },
                )?;
                save_items(&sub, &f.items, false)?;
            }
            Item::Request(r) => {
                let file = format!(
                    "{}{REQUEST_EXT}",
                    unique(&mut taken, slugify(&r.request.name))
                );
                let mut req = r.request.clone();
                req.seq = seq;
                save_request(&dir.join(file), &req)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Auth, Body, Script, ScriptLang, Scripts, Variable};

    #[test]
    fn slugify_names() {
        assert_eq!(slugify("Get User #1"), "get-user-1");
        assert_eq!(slugify("  ??  "), "untitled");
        assert_eq!(slugify("Créer un compte"), "cr-er-un-compte");
    }

    #[test]
    fn round_trip_collection() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        save_collection_meta(
            root,
            &CollectionMeta {
                network: Default::default(),
                git: Default::default(),
                name: "Demo".into(),
                format: 1,
                description: None,
                variables: vec![Variable {
                    description: Default::default(),
                    key: "base".into(),
                    value: "http://x".into(),
                    secret: false,
                    enabled: true,
                    ..Default::default()
                }],
                auth: Auth::Bearer {
                    token: "{{token}}".into(),
                },
                scripts: Scripts::default(),
            },
        )
        .unwrap();

        let mut b = Request::new("B second", "POST", "{{base}}/b");
        b.seq = 2;
        b.body = Body::Json {
            text: "{\"a\": 1}\n".into(),
        };
        b.scripts.tests = Some(Script {
            lang: ScriptLang::Js,
            code: "pm.test('ok', () => {})\n".into(),
        });
        save_request(&root.join("users/b.req.toml"), &b).unwrap();

        let mut a = Request::new("A first", "GET", "{{base}}/a");
        a.seq = 1;
        save_request(&root.join("users/a.req.toml"), &a).unwrap();
        save_request(
            &root.join("health.req.toml"),
            &Request::new("Health", "GET", "{{base}}/health"),
        )
        .unwrap();
        save_folder_meta(
            &root.join("users"),
            &FolderMeta {
                name: Some("Users".into()),
                seq: 5,
                ..Default::default()
            },
        )
        .unwrap();

        save_environment(
            root,
            &Environment {
                color: Default::default(),
                name: "Dev".into(),
                variables: vec![Variable {
                    description: Default::default(),
                    key: "token".into(),
                    value: "s3cret".into(),
                    secret: true,
                    enabled: true,
                    ..Default::default()
                }],
            },
        )
        .unwrap();

        let c = load_collection(root).unwrap();
        let flat = c.flatten();
        let names: Vec<_> = flat.iter().map(|(_, r)| r.request.name.as_str()).collect();
        assert_eq!(names, ["Health", "A first", "B second"]);
        assert_eq!(flat[2].1.path, "users/b.req.toml");
        assert_eq!(flat[2].1.request, b);
        assert_eq!(flat[1].0.last().unwrap().name, "Users");

        // auth inherits from the collection root
        let (anc, item) = &flat[1];
        assert_eq!(
            Collection::effective_auth(anc, &item.request),
            &Auth::Bearer {
                token: "{{token}}".into()
            }
        );

        // secrets are not persisted
        let env = c.environment("dev").unwrap();
        assert_eq!(env.variables[0].value, "");
    }

    #[test]
    fn save_collection_round_trips_order_and_dedupes_names() {
        let dir = tempfile::tempdir().unwrap();
        let req = |n: &str| {
            Item::Request(RequestItem {
                path: String::new(),
                request: Request::new(n, "GET", "http://x"),
            })
        };
        let collection = Collection {
            meta: CollectionMeta {
                network: Default::default(),
                git: Default::default(),
                name: "Imported".into(),
                format: 1,
                description: None,
                variables: vec![],
                auth: Auth::None,
                scripts: Scripts::default(),
            },
            root: Folder {
                name: "Imported".into(),
                seq: 0,
                path: String::new(),
                auth: Auth::Inherit,
                scripts: Scripts::default(),
                items: vec![
                    req("Zeta"),
                    Item::Folder(Folder {
                        name: "Users & Admins".into(),
                        seq: 0,
                        path: String::new(),
                        auth: Auth::Inherit,
                        scripts: Scripts::default(),
                        items: vec![req("Get"), req("Get")],
                    }),
                    req("Alpha"),
                ],
            },
            environments: vec![],
        };
        save_collection(dir.path(), &collection).unwrap();
        let loaded = load_collection(dir.path()).unwrap();
        let flat: Vec<_> = loaded
            .flatten()
            .into_iter()
            .map(|(_, r)| r.path.clone())
            .collect();
        assert_eq!(
            flat,
            [
                "zeta.req.toml",
                "users-admins/get.req.toml",
                "users-admins/get-2.req.toml",
                "alpha.req.toml"
            ]
        );
        assert_eq!(loaded.flatten()[1].0[1].name, "Users & Admins");
    }

    #[test]
    fn secret_references_survive_saving() {
        let dir = tempfile::tempdir().unwrap();
        let var = |k: &str, v: &str| Variable {
            description: Default::default(),
            key: k.into(),
            value: v.into(),
            secret: true,
            enabled: true,
            ..Default::default()
        };
        let meta = CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "R".into(),
            format: 1,
            description: None,
            variables: vec![var("ref", "vault://kv/x#k"), var("raw", "hunter2")],
            auth: Auth::None,
            scripts: Scripts::default(),
        };
        save_collection_meta(dir.path(), &meta).unwrap();
        let text = std::fs::read_to_string(dir.path().join(COLLECTION_FILE)).unwrap();
        assert!(
            text.contains("vault://kv/x#k") && !text.contains("hunter2"),
            "{text}"
        );
    }

    #[test]
    fn secret_collection_variables_are_blanked() {
        let dir = tempfile::tempdir().unwrap();
        let meta = CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "S".into(),
            format: 1,
            description: None,
            variables: vec![
                Variable {
                    description: Default::default(),
                    key: "k".into(),
                    value: "hunter2".into(),
                    secret: true,
                    enabled: true,
                    ..Default::default()
                },
                Variable {
                    description: Default::default(),
                    key: "pub".into(),
                    value: "visible".into(),
                    secret: false,
                    enabled: true,
                    ..Default::default()
                },
            ],
            auth: Auth::None,
            scripts: Scripts::default(),
        };
        save_collection_meta(dir.path(), &meta).unwrap();
        let text = std::fs::read_to_string(dir.path().join(COLLECTION_FILE)).unwrap();
        assert!(!text.contains("hunter2"));
        assert!(text.contains("visible"));
    }

    pub(super) fn empty_collection(items: Vec<Item>, environments: Vec<Environment>) -> Collection {
        Collection {
            meta: CollectionMeta {
                network: Default::default(),
                git: Default::default(),
                name: "C".into(),
                format: 1,
                description: None,
                variables: vec![],
                auth: Auth::None,
                scripts: Scripts::default(),
            },
            root: Folder {
                name: "C".into(),
                seq: 0,
                path: String::new(),
                auth: Auth::Inherit,
                scripts: Scripts::default(),
                items,
            },
            environments,
        }
    }

    #[test]
    fn reserved_root_folder_names_survive_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let folder = |n: &str| {
            Item::Folder(Folder {
                name: n.into(),
                seq: 0,
                path: String::new(),
                auth: Auth::Inherit,
                scripts: Scripts::default(),
                items: vec![Item::Request(RequestItem {
                    path: String::new(),
                    request: Request::new(format!("in {n}"), "GET", "http://x"),
                })],
            })
        };
        let c = empty_collection(
            vec![
                folder("Target"),
                folder("node_modules"),
                folder("Environments"),
            ],
            vec![],
        );
        save_collection(dir.path(), &c).unwrap();
        let loaded = load_collection(dir.path()).unwrap();
        assert_eq!(loaded.flatten().len(), 3);
    }

    #[test]
    fn colliding_environment_names_are_deduped() {
        let dir = tempfile::tempdir().unwrap();
        let env = |n: &str, v: &str| Environment {
            color: Default::default(),
            name: n.into(),
            variables: vec![Variable {
                description: Default::default(),
                key: "k".into(),
                value: v.into(),
                secret: false,
                enabled: true,
                ..Default::default()
            }],
        };
        let c = empty_collection(vec![], vec![env("Prod (EU)", "1"), env("prod-eu", "2")]);
        save_collection(dir.path(), &c).unwrap();
        let loaded = load_collection(dir.path()).unwrap();
        assert_eq!(loaded.environments.len(), 2);
    }

    #[test]
    fn rejects_non_collection() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            load_collection(dir.path()),
            Err(FsError::NotACollection(_))
        ));
    }
}

#[cfg(test)]
mod wave7_tests {
    use super::*;
    use crate::{
        ClientCert, Example, KeyValue, NetworkSettings, ProxyMode, ProxySettings, RequestSnapshot,
        Variable,
    };

    #[test]
    fn examples_round_trip_in_request_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.req.toml");
        let mut r = Request::new("A", "GET", "{{base}}/a");
        r.examples.push(Example {
            name: "ok".into(),
            status: 201,
            headers: vec![KeyValue::new("X-A", "1")],
            body: "{\"a\":1}\nline2".into(),
            content_type: Some("application/json".into()),
            request_snapshot: Some(RequestSnapshot {
                method: "GET".into(),
                url: "http://x/a".into(),
                headers: vec![],
                body: Some("b".into()),
            }),
            match_query: vec![KeyValue::new("q", "1")],
            delay_ms: Some(10),
            body_file: Some("bodies/a.json".into()),
            ..Default::default()
        });
        save_request(&path, &r).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[[examples]]"));
        let back: Request = toml::from_str(&text).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn old_files_without_new_fields_load() {
        let r: Request = toml::from_str("name = \"A\"\nmethod = \"GET\"\nurl = \"u\"\n").unwrap();
        assert!(r.examples.is_empty());
        let m: CollectionMeta = toml::from_str("name = \"C\"\n").unwrap();
        assert!(m.network.is_none());
        let v: Variable = toml::from_str("key = \"k\"\n").unwrap();
        assert!(v.description.is_none());
        // Defaults are not written back.
        let text = toml::to_string_pretty(&Request::new("A", "GET", "u")).unwrap();
        assert!(!text.contains("examples"));
    }

    #[test]
    fn env_color_variable_description_and_network_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let env = Environment {
            name: "Prod".into(),
            color: Some("#ff0000".into()),
            variables: vec![Variable {
                key: "k".into(),
                value: "v".into(),
                secret: false,
                enabled: true,
                description: Some("the key".into()),
                ..Default::default()
            }],
        };
        let p = save_environment(root, &env).unwrap();
        assert_eq!(load_environment(&p).unwrap(), env);

        let meta = CollectionMeta {
            git: Default::default(),
            name: "C".into(),
            format: 1,
            description: None,
            variables: vec![],
            auth: crate::Auth::None,
            scripts: Default::default(),
            network: Some(NetworkSettings {
                proxy: ProxySettings {
                    mode: ProxyMode::Custom,
                    url: "http://p:8080".into(),
                    ..Default::default()
                },
                ..Default::default()
            }),
        };
        save_collection_meta(root, &meta).unwrap();
        let back: CollectionMeta = parse(&root.join(COLLECTION_FILE)).unwrap();
        assert_eq!(back, meta);
    }

    #[test]
    fn every_kind_round_trips() {
        use crate::*;
        let dir = tempfile::tempdir().unwrap();
        let mut items = vec![];
        for kind in [
            RequestKind::Websocket,
            RequestKind::Socketio,
            RequestKind::Sse,
            RequestKind::GraphqlWs,
            RequestKind::Grpc,
            RequestKind::Kafka,
            RequestKind::Message,
            RequestKind::Db,
            RequestKind::Graphql,
        ] {
            let mut r = Request::of_kind(format!("item {}", kind.as_str()), kind);
            if let Some(w) = &mut r.websocket {
                w.url = "wss://{{host}}/ws".into();
                w.headers = vec![KeyValue::new("X-A", "1")];
                w.messages = vec![SavedMessage {
                    name: "hi".into(),
                    format: MessageFormat::Json,
                    body: "{\"a\":1}".into(),
                    event: None,
                }];
                w.collect_secs = Some(3);
            }
            if let Some(g) = &mut r.grpc {
                g.target = "localhost:50051".into();
                g.service = "pkg.Svc".into();
                g.method = "Get".into();
                g.reflection = true;
                g.metadata = vec![KeyValue::new("authorization", "Bearer x")];
                g.message = "{\"id\":1}".into();
            }
            if let Some(k) = &mut r.kafka {
                k.topic = "orders".into();
                k.consume = Some(ConsumeSpec {
                    from: "earliest".into(),
                    filter: Some(MessageMatch {
                        key: Some("k".into()),
                        ..Default::default()
                    }),
                    limit: 2,
                    timeout_ms: 500,
                });
            }
            if let Some(m) = &mut r.message {
                m.source = "kafka:orders".into();
                m.publish = Some(PublishSpec {
                    value: "{}".into(),
                    ..Default::default()
                });
            }
            if let Some(d) = &mut r.db {
                d.connection = "main".into();
                d.sql = "select 1".into();
                d.params = vec!["{{id}}".into()];
            }
            items.push(Item::Request(RequestItem {
                path: String::new(),
                request: r,
            }));
        }
        let c = super::tests::empty_collection(items.clone(), vec![]);
        save_collection(dir.path(), &c).unwrap();
        let back = load_collection(dir.path()).unwrap();
        let flat = back.flatten();
        assert_eq!(flat.len(), 9);
        for (orig, (_, got)) in items.iter().zip(flat.iter()) {
            let Item::Request(o) = orig else { panic!() };
            let mut want = o.request.clone();
            want.seq = got.request.seq;
            assert_eq!(want, got.request, "{}", o.request.name);
        }
        let text = std::fs::read_to_string(dir.path().join("item-grpc.req.toml")).unwrap();
        assert!(
            text.contains("kind = \"grpc\"") && text.contains("[grpc]"),
            "{text}"
        );
        let text = std::fs::read_to_string(dir.path().join("item-graphql-ws.req.toml")).unwrap();
        assert!(text.contains("kind = \"graphql-ws\""), "{text}");
    }

    #[test]
    fn http_files_have_no_kind_and_old_files_load_as_http() {
        let text = toml::to_string_pretty(&Request::new("A", "GET", "u")).unwrap();
        assert!(!text.contains("kind"), "{text}");
        let r: Request = toml::from_str("name = \"A\"\nmethod = \"GET\"\nurl = \"u\"\n").unwrap();
        assert_eq!(r.kind, crate::RequestKind::Http);
        assert!(r.websocket.is_none());
        // A realtime request needs no method or top-level URL.
        let r: Request =
            toml::from_str("name = \"W\"\nkind = \"websocket\"\n[websocket]\nurl = \"ws://x\"\n")
                .unwrap();
        assert_eq!(r.target(), "ws://x");
    }

    #[test]
    fn legacy_ws_files_load_save_and_migrate() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("rigel.toml"), "name = \"C\"\n").unwrap();
        std::fs::create_dir(dir.path().join("realtime")).unwrap();
        let legacy = dir.path().join("realtime/chat.ws.toml");
        std::fs::write(
            &legacy,
            "name = \"Chat\"\nkind = \"socket_io\"\nurl = \"{{h}}/chat\"\nnamespace = \"/c\"\n\n[[messages]]\nname = \"hello\"\nformat = \"json\"\nbody = \"[1]\"\nevent = \"say\"\n",
        )
        .unwrap();
        let c = load_collection(dir.path()).unwrap();
        let flat = c.flatten();
        assert_eq!(flat.len(), 1);
        let req = &flat[0].1.request;
        assert_eq!(req.kind, crate::RequestKind::Socketio);
        assert_eq!(req.name, "Chat");
        let w = req.websocket.as_ref().unwrap();
        assert_eq!(w.namespace.as_deref(), Some("/c"));
        assert_eq!(w.messages[0].event.as_deref(), Some("say"));
        // Saving to the legacy path migrates it.
        save_request(&legacy, req).unwrap();
        assert!(!legacy.exists());
        let c = load_collection(dir.path()).unwrap();
        assert_eq!(c.flatten()[0].1.path, "realtime/chat.req.toml");
        assert_eq!(&c.flatten()[0].1.request.websocket, &Some(w.clone()));
        // Bulk migration.
        std::fs::write(
            dir.path().join("realtime/other.ws.toml"),
            "name = \"O\"\nurl = \"ws://o\"\n",
        )
        .unwrap();
        assert_eq!(migrate_legacy_realtime(dir.path()).unwrap(), 1);
        assert!(dir.path().join("realtime/other.req.toml").exists());
        assert_eq!(migrate_legacy_realtime(dir.path()).unwrap(), 0);
    }

    #[test]
    fn choice_variables_round_trip() {
        let v = Variable {
            key: "base".into(),
            value: "dev,staging".into(),
            choices: vec!["dev".into(), "staging".into(), "prod".into()],
            multi: true,
            ..Default::default()
        };
        let text = toml::to_string_pretty(&v).unwrap();
        assert!(
            text.contains("choices") && text.contains("multi = true"),
            "{text}"
        );
        let back: Variable = toml::from_str(&text).unwrap();
        assert_eq!(back, v);
        assert_eq!(back.selected(), vec!["dev", "staging"]);
        assert!(!back.outside_choices());
        let plain: Variable = toml::from_str("key = \"k\"\nvalue = \"a,b\"\n").unwrap();
        assert_eq!(plain.selected(), vec!["a,b"]);
        assert!(!toml::to_string_pretty(&plain).unwrap().contains("choices"));
        let off = Variable {
            value: "x".into(),
            choices: vec!["a".into()],
            ..Default::default()
        };
        assert!(off.outside_choices());
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub/f.txt");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        atomic_write(&p, b"one").unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
        let n = std::fs::read_dir(p.parent().unwrap()).unwrap().count();
        assert_eq!(n, 1);
    }

    #[test]
    fn debug_redacts_secrets() {
        let p = ProxySettings {
            password: Some("hunter2".into()),
            ..Default::default()
        };
        assert!(!format!("{p:?}").contains("hunter2"));
        let c = ClientCert {
            host: "*".into(),
            cert_path: "c.p12".into(),
            key_path: None,
            passphrase: Some("s3cret".into()),
        };
        let d = format!("{c:?}");
        assert!(!d.contains("s3cret") && d.contains("redacted"));
    }
}
