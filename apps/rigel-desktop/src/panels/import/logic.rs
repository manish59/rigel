//! Import logic: format detection, preview plan and writing to disk.
//! Pure functions; the view in `mod.rs` stays thin.

use std::path::{Path, PathBuf};

use rigel_model::{Collection, Environment, Folder, Item};
use rigel_vcs::{CloneOpts, CollectionKind};

/// Largest file the import dialog will read (guards against dropping a disk image).
pub const MAX_IMPORT_BYTES: u64 = 64 * 1024 * 1024;

/// What the dialog is importing from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Pasted text (cURL command, JSON, YAML).
    Text(String),
    /// A dropped or chosen file.
    File(PathBuf),
    /// A dropped or chosen folder.
    Dir(PathBuf),
    /// A GitHub repository URL or `owner/repo`.
    Github(String),
}

/// What a source resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    /// Text ready for `rigel_import`.
    Text(String),
    /// A file (its path and text) or a Bruno folder (empty text): imported from disk so
    /// relative `$ref`s, WSDL imports and RAML `!include`s resolve.
    Path(PathBuf, String),
    /// Already a Rigel collection on disk: just open it.
    Rigel(PathBuf),
}

/// One line of the preview tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRow {
    /// Nesting depth (0 = collection root).
    pub depth: usize,
    /// Display label (`GET name` for requests, name for folders).
    pub label: String,
    /// True for a folder row.
    pub folder: bool,
}

/// Summary of what an import will create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Detected or chosen format id.
    pub format: String,
    /// Collection name.
    pub name: String,
    /// Number of requests.
    pub requests: usize,
    /// Number of folders (excluding the root).
    pub folders: usize,
    /// Number of environments.
    pub environments: usize,
    /// Preview rows (capped by `ROW_CAP`).
    pub rows: Vec<PlanRow>,
    /// Importer warnings.
    pub warnings: Vec<String>,
}

/// Preview rows shown at most.
pub const ROW_CAP: usize = 200;

/// Id of the first importer that recognizes `text`.
pub fn detect_format(text: &str) -> Option<&'static str> {
    if text.trim().is_empty() {
        return None;
    }
    rigel_import::importers()
        .iter()
        .find(|i| i.detect(text))
        .map(|i| i.id())
}

/// True when `s` looks like a GitHub repo reference rather than pasted content.
pub fn looks_like_github(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.contains(char::is_whitespace) {
        return false;
    }
    t.starts_with("https://github.com/")
        || t.starts_with("http://github.com/")
        || t.starts_with("git@github.com:")
        || t.starts_with("github.com/")
}

/// Classify raw user input (paste box) into a source.
pub fn classify_input(s: &str) -> Source {
    if looks_like_github(s) {
        Source::Github(s.trim().to_owned())
    } else {
        Source::Text(s.to_owned())
    }
}

/// Parse `text` and describe what importing it will create.
pub fn plan(text: &str, format: Option<&str>) -> Result<(Collection, Plan), String> {
    let imported = rigel_import::import(text, format).map_err(|e| e.to_string())?;
    let fmt = format
        .map(str::to_owned)
        .or_else(|| detect_format(text).map(str::to_owned))
        .unwrap_or_default();
    Ok(plan_of(imported, fmt))
}

/// Like [`plan`] for a file or a Bruno folder read from disk (see [`Loaded::Path`]).
pub fn plan_path(
    path: &Path,
    text: &str,
    format: Option<&str>,
) -> Result<(Collection, Plan), String> {
    let imported = rigel_import::import_path(path, text, format).map_err(|e| e.to_string())?;
    let fmt = format
        .map(str::to_owned)
        .or_else(|| path.is_dir().then(|| "bruno".to_owned()))
        .or_else(|| detect_format(text).map(str::to_owned))
        .unwrap_or_default();
    Ok(plan_of(imported, fmt))
}

/// Describe what importing `imported` (detected as `fmt`) will create.
fn plan_of(imported: rigel_import::Imported, fmt: String) -> (Collection, Plan) {
    let c = imported.collection;
    let mut rows = vec![PlanRow {
        depth: 0,
        label: c.meta.name.clone(),
        folder: true,
    }];
    let (mut requests, mut folders) = (0, 0);
    walk(&c.root, 1, &mut rows, &mut requests, &mut folders);
    let plan = Plan {
        format: fmt,
        name: c.meta.name.clone(),
        requests,
        folders,
        environments: c.environments.len(),
        rows,
        warnings: imported.warnings,
    };
    (c, plan)
}

fn walk(f: &Folder, depth: usize, rows: &mut Vec<PlanRow>, reqs: &mut usize, dirs: &mut usize) {
    for item in &f.items {
        match item {
            Item::Folder(sub) => {
                *dirs += 1;
                if rows.len() < ROW_CAP {
                    rows.push(PlanRow {
                        depth,
                        label: sub.name.clone(),
                        folder: true,
                    });
                }
                walk(sub, depth + 1, rows, reqs, dirs);
            }
            Item::Request(r) => {
                *reqs += 1;
                if rows.len() < ROW_CAP {
                    rows.push(PlanRow {
                        depth,
                        label: format!("{} {}", r.request.method, r.request.name),
                        folder: false,
                    });
                }
            }
        }
    }
}

/// Write `c` to a fresh, uniquely named folder under `target`; returns it. A project's
/// `collections/` folder gets it through [`rigel_model::project::import_into_project`]
/// (existing environments kept, ADR 0033).
pub fn write_collection(target: &Path, c: &Collection) -> Result<PathBuf, String> {
    if let Some(proj) = rigel_model::project::find_project(target)
        && target == proj.join(rigel_model::project::COLLECTIONS_DIR)
    {
        let name = crate::open_ui::folder_name(&proj);
        return rigel_model::project::import_into_project(&proj, &name, c.clone())
            .map_err(|e| e.to_string());
    }
    let slug = rigel_model::fs::slugify(&c.meta.name);
    let mut dest = target.join(&slug);
    let mut n = 2;
    while dest.exists() {
        dest = target.join(format!("{slug}-{n}"));
        n += 1;
    }
    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    // Outside a project the folder becomes one (ADR 0030).
    rigel_model::project::save_collection_in_project(&dest, c).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// Add `envs` to the collection at `root` as `environments/<slug>.toml`, never overwriting:
/// a name already used there (case-insensitive) or a file already there gets `-2`, `-3`…
/// (`QA staging` becomes `QA staging-2`). Returns (imported name, saved name) per
/// environment. Secret values are blanked on disk, as for every environment file.
pub fn add_environments(
    root: &Path,
    envs: &[Environment],
) -> Result<Vec<(String, String)>, String> {
    use rigel_model::fs::slugify;
    use std::collections::HashSet;
    let mut names: HashSet<String> = HashSet::new();
    let mut stems: HashSet<String> = HashSet::new();
    let dir = crate::project_ui::env_dir(root).unwrap_or_default();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for p in rd.filter_map(|e| e.ok().map(|e| e.path())) {
            if p.extension().is_none_or(|x| x != "toml") {
                continue;
            }
            if let Some(stem) = p.file_stem() {
                stems.insert(stem.to_string_lossy().to_lowercase());
            }
            if let Ok(e) = rigel_model::fs::load_environment(&p) {
                names.insert(e.name.to_lowercase());
            }
        }
    }
    let mut out = Vec::with_capacity(envs.len());
    for env in envs {
        let mut name = env.name.clone();
        let mut n = 2;
        while names.contains(&name.to_lowercase()) || stems.contains(&slugify(&name)) {
            name = format!("{}-{n}", env.name);
            n += 1;
        }
        let mut e = env.clone();
        e.name = name.clone();
        rigel_model::fs::save_environment(root, &e).map_err(|e| e.to_string())?;
        names.insert(name.to_lowercase());
        stems.insert(slugify(&name));
        out.push((env.name.clone(), name));
    }
    Ok(out)
}

/// The environments of the collection at `root`, in file order (as opening it loads them).
pub fn load_environments(root: &Path) -> Vec<Environment> {
    let dir = crate::project_ui::env_dir(root).unwrap_or_default();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "toml"))
                .collect()
        })
        .unwrap_or_default();
    paths.sort();
    paths
        .iter()
        .filter_map(|p| rigel_model::fs::load_environment(p).ok())
        .collect()
}

/// The message after environments were added to the open collection `coll`: short
/// enough for the status bar; a renamed one says why (`“QA” already exists, saved as
/// “QA-2”`).
pub fn envs_added_message(coll: &str, added: &[(String, String)]) -> String {
    let parts: Vec<String> = added
        .iter()
        .map(|(a, s)| {
            if a == s {
                format!("“{s}”")
            } else {
                format!("“{a}” already exists, saved as “{s}”")
            }
        })
        .collect();
    if added.iter().any(|(a, s)| a != s) {
        let parts: Vec<String> = added
            .iter()
            .zip(parts)
            .map(|((a, s), p)| if a == s { format!("Added {p}") } else { p })
            .collect();
        return parts.join("; ");
    }
    let what = if parts.len() == 1 {
        "environment"
    } else {
        "environments"
    };
    format!("Added {what} {} to {coll}", parts.join(", "))
}

/// Read a file for import, refusing huge or non-UTF-8 files.
pub fn read_text_file(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_IMPORT_BYTES {
        return Err(format!("{} is too large to import", path.display()));
    }
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Pick the importable thing inside a folder: a Rigel collection, a Bruno collection,
/// else the first top-level file an importer recognizes.
pub fn load_dir(dir: &Path) -> Result<Loaded, String> {
    if dir.join("rigel.toml").is_file() {
        return Ok(Loaded::Rigel(dir.to_owned()));
    }
    if dir.join("bruno.json").is_file() {
        return Ok(Loaded::Path(dir.to_owned(), String::new()));
    }
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    names.sort();
    for p in names {
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !matches!(ext, "json" | "yaml" | "yml" | "har" | "curl" | "sh" | "txt") {
            continue;
        }
        if let Ok(text) = read_text_file(&p)
            && detect_format(&text).is_some()
        {
            return Ok(Loaded::Path(p, text));
        }
    }
    Err("No importable file found in that folder".into())
}

/// Clone a GitHub repo to `dest` (if absent) and pick its collection.
pub fn load_github(url: &str, dest: &Path) -> Result<Loaded, String> {
    let url = rigel_vcs::expand_repo_url(url);
    if !dest.join(".git").exists() {
        std::fs::create_dir_all(dest.parent().unwrap_or(Path::new(".")))
            .map_err(|e| e.to_string())?;
        rigel_vcs::clone(
            &url,
            dest,
            &CloneOpts {
                branch: None,
                depth: Some(1),
            },
        )
        .map_err(|e| e.to_string())?;
    }
    let found = rigel_vcs::discover(dest).map_err(|e| e.to_string())?;
    if let Some(c) = found.iter().find(|c| c.kind == CollectionKind::Rigel) {
        return Ok(Loaded::Rigel(dest.join(&c.path)));
    }
    for kind in [CollectionKind::Postman, CollectionKind::OpenApi] {
        if let Some(c) = found.iter().find(|c| c.kind == kind) {
            let p = dest.join(&c.path);
            return read_text_file(&p).map(|t| Loaded::Path(p, t));
        }
    }
    Err("No Rigel, Postman or OpenAPI collection found in that repository".into())
}

/// Resolve any source to something importable (blocking; run off the UI thread).
pub fn load(source: &Source, clone_dir: &Path) -> Result<Loaded, String> {
    match source {
        Source::Text(t) => Ok(Loaded::Text(t.clone())),
        Source::File(p) => read_text_file(p).map(|t| Loaded::Path(p.clone(), t)),
        Source::Dir(p) => load_dir(p),
        Source::Github(u) => load_github(u, &clone_dir.join(crate::welcome::repo_name(u))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str, vars: &[(&str, &str, bool)]) -> Environment {
        let mut e = Environment {
            name: name.to_owned(),
            ..Default::default()
        };
        for (k, v, secret) in vars {
            e.variables.push(rigel_model::Variable {
                key: (*k).to_owned(),
                value: (*v).to_owned(),
                secret: *secret,
                ..Default::default()
            });
        }
        e
    }

    #[test]
    fn environments_are_added_without_overwriting() {
        let dir = crate::test_project::bare();
        let root = dir.path();
        rigel_model::fs::save_environment(
            root,
            &env("QA staging", &[("base", "http://old", false)]),
        )
        .unwrap();
        let before = std::fs::read(root.join("environments/qa-staging.toml")).unwrap();
        // A new name is kept; a taken one (any case) gets -2, then -3.
        let added = add_environments(
            root,
            &[
                env("Prod", &[("base", "https://prod", false)]),
                env("qa STAGING", &[("token", "s3cret", true)]),
                env("QA staging", &[]),
            ],
        )
        .unwrap();
        assert_eq!(
            added,
            [
                ("Prod".to_owned(), "Prod".to_owned()),
                ("qa STAGING".to_owned(), "qa STAGING-2".to_owned()),
                ("QA staging".to_owned(), "QA staging-3".to_owned()),
            ]
        );
        assert_eq!(
            std::fs::read(root.join("environments/qa-staging.toml")).unwrap(),
            before,
            "the existing environment is untouched"
        );
        let names: Vec<String> = load_environments(root)
            .into_iter()
            .map(|e| e.name)
            .collect();
        // File order: `qa-staging-2.toml` sorts before `qa-staging.toml`.
        assert_eq!(
            names,
            ["Prod", "qa STAGING-2", "QA staging-3", "QA staging"]
        );
        // Secrets never reach the file.
        let text = std::fs::read_to_string(root.join("environments/qa-staging-2.toml")).unwrap();
        assert!(!text.contains("s3cret"), "{text}");
        // A file whose stem is taken but whose name differs is not overwritten either.
        std::fs::write(
            root.join("environments/dev.toml"),
            "name = \"Development\"\n",
        )
        .unwrap();
        let added = add_environments(root, &[env("dev", &[])]).unwrap();
        assert_eq!(added[0].1, "dev-2");
        assert!(root.join("environments/dev-2.toml").is_file());
        assert_eq!(
            std::fs::read_to_string(root.join("environments/dev.toml")).unwrap(),
            "name = \"Development\"\n"
        );
    }

    #[test]
    fn envs_added_message_names_renames() {
        let one = vec![("QA".to_owned(), "QA".to_owned())];
        assert_eq!(
            envs_added_message("Shop", &one),
            "Added environment “QA” to Shop"
        );
        let renamed = vec![("QA".to_owned(), "QA-2".to_owned())];
        assert_eq!(
            envs_added_message("Shop", &renamed),
            "“QA” already exists, saved as “QA-2”"
        );
        let both = vec![
            ("Prod".to_owned(), "Prod".to_owned()),
            ("QA".to_owned(), "QA-2".to_owned()),
        ];
        assert_eq!(
            envs_added_message("Shop", &both),
            "Added “Prod”; “QA” already exists, saved as “QA-2”"
        );
    }

    const POSTMAN: &str = r#"{"info":{"name":"Demo","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
      "item":[{"name":"Users","item":[{"name":"List","request":{"method":"GET","url":"https://x.test/users"}}]},
              {"name":"Ping","request":{"method":"POST","url":"https://x.test/ping"}}]}"#;

    #[test]
    fn detects_formats() {
        assert_eq!(detect_format(POSTMAN), Some("postman"));
        assert_eq!(detect_format("curl -X GET https://a.test/x"), Some("curl"));
        assert_eq!(detect_format("   "), None);
        assert_eq!(detect_format("just some words"), None);
    }

    #[test]
    fn classifies_input() {
        assert!(matches!(
            classify_input(" https://github.com/acme/api "),
            Source::Github(u) if u == "https://github.com/acme/api"
        ));
        assert!(matches!(
            classify_input("curl https://github.com/x"),
            Source::Text(_)
        ));
        assert!(matches!(classify_input(POSTMAN), Source::Text(_)));
    }

    #[test]
    fn plan_counts_and_rows() {
        let (_, p) = plan(POSTMAN, None).unwrap();
        assert_eq!(p.format, "postman");
        assert_eq!(p.name, "Demo");
        assert_eq!((p.requests, p.folders), (2, 1));
        assert_eq!(p.rows[0].label, "Demo");
        assert!(
            p.rows
                .iter()
                .any(|r| r.folder && r.label == "Users" && r.depth == 1)
        );
        assert!(
            p.rows
                .iter()
                .any(|r| !r.folder && r.label == "GET List" && r.depth == 2)
        );
    }

    #[test]
    fn plan_curl_and_errors() {
        let (_, p) = plan("curl https://a.test/x -H 'A: b'", None).unwrap();
        assert_eq!(p.format, "curl");
        assert_eq!(p.requests, 1);
        assert!(plan("nonsense", None).is_err());
    }

    #[test]
    fn writes_unique_folders() {
        let t = tempfile::tempdir().unwrap();
        let (c, _) = plan(POSTMAN, None).unwrap();
        let a = write_collection(t.path(), &c).unwrap();
        let b = write_collection(t.path(), &c).unwrap();
        assert_ne!(a, b);
        let back = rigel_model::fs::load_collection(&a).unwrap();
        assert_eq!(back.root.items.len(), 2);
    }

    #[test]
    fn dir_loading() {
        let t = tempfile::tempdir().unwrap();
        assert!(load_dir(t.path()).is_err());
        std::fs::write(t.path().join("notes.txt"), "hello").unwrap();
        std::fs::write(t.path().join("c.json"), POSTMAN).unwrap();
        assert_eq!(
            load_dir(t.path()).unwrap(),
            Loaded::Path(t.path().join("c.json"), POSTMAN.into())
        );
        std::fs::write(t.path().join("rigel.toml"), "").unwrap();
        assert!(matches!(load_dir(t.path()).unwrap(), Loaded::Rigel(_)));
    }

    /// QA M1.9: a Bruno collection folder (bruno.json + .bru files) used to fail with
    /// "No importable file found in that folder".
    #[test]
    fn bruno_folder_is_imported() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        std::fs::write(
            d.join("bruno.json"),
            r#"{"version":"1","name":"Bru","type":"collection"}"#,
        )
        .unwrap();
        std::fs::create_dir(d.join("users")).unwrap();
        std::fs::write(
            d.join("users/list.bru"),
            "meta {\n  name: List\n  type: http\n  seq: 1\n}\n\nget {\n  url: https://x.test/users\n  body: none\n  auth: none\n}\n",
        )
        .unwrap();
        let loaded = load_dir(d).unwrap();
        let Loaded::Path(p, t2) = &loaded else {
            panic!("{loaded:?}")
        };
        let (_, plan) = plan_path(p, t2, None).unwrap();
        assert_eq!(plan.format, "bruno");
        assert_eq!(plan.name, "Bru");
        assert_eq!((plan.requests, plan.folders), (1, 1));
    }

    /// QA M1.6: an OpenAPI file with a relative `$ref` lost its request body ("relative
    /// $ref needs a file path") because the dialog imported the file's text.
    #[test]
    fn openapi_file_resolves_relative_refs() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        std::fs::create_dir(d.join("schemas")).unwrap();
        std::fs::write(
            d.join("schemas/user.yaml"),
            "NewUser:\n  type: object\n  properties:\n    name:\n      type: string\n      example: Ada\n",
        )
        .unwrap();
        let spec = d.join("openapi.yaml");
        std::fs::write(
            &spec,
            "openapi: 3.0.3\ninfo: {title: Split, version: '1'}\npaths:\n  /users:\n    post:\n      operationId: createUser\n      requestBody:\n        content:\n          application/json:\n            schema: {$ref: './schemas/user.yaml#/NewUser'}\n      responses: {'201': {description: ok}}\n",
        )
        .unwrap();
        let Loaded::Path(p, text) = load(&Source::File(spec), d).unwrap() else {
            panic!("a file loads as a path")
        };
        let (c, plan) = plan_path(&p, &text, None).unwrap();
        assert_eq!(plan.format, "openapi");
        assert!(
            !plan.warnings.iter().any(|w| w.contains("$ref")),
            "{:?}",
            plan.warnings
        );
        let req = &c.flatten()[0].1.request;
        assert!(
            format!("{:?}", req.body).contains("Ada"),
            "body from the referenced schema: {:?}",
            req.body
        );
    }

    #[test]
    fn missing_file_is_error() {
        let t = tempfile::tempdir().unwrap();
        assert!(read_text_file(&t.path().join("missing")).is_err());
    }
}
