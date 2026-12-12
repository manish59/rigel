//! Create a new collection on disk: the one code path behind `rigel new` and
//! the desktop app's "New collection".
//!
//! [`Template::Example`] writes the sample requests `rigel new` has always
//! written; [`Template::Empty`] writes only what an empty collection needs
//! (`rigel.toml` and a `.gitignore` for local state), with no requests,
//! environments or example data. [`Template::Starter`] writes one of the
//! starter templates in [`templates::STARTERS`] (API checks, auth flows, CRUD,
//! data-driven, contract, GraphQL, realtime, database, messaging, end-to-end,
//! load and mock), embedded from `templates/<id>/` at build time.

pub mod templates;

use std::path::{Path, PathBuf};

use rigel_model::fs::{COLLECTION_FILE, save_collection_meta, save_environment_in, save_request};
use rigel_model::{
    Body, CollectionMeta, Environment, Request, Script, ScriptLang, Scripts, Variable,
};

use crate::WorkspaceError;

/// `.gitignore` of a new collection: `.rigel/` holds local-only state
/// (drafts, run records, history, policy) that never belongs in git.
pub const GITIGNORE: &str = ".rigel/\n";

/// `.gitattributes` written when the app initializes a git repository: request
/// files keep LF endings on every OS, so diffs stay clean across Windows and Unix.
pub const GITATTRIBUTES: &str = rigel_model::portable::GITATTRIBUTES;

/// What a new collection starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template {
    /// Two sample requests against httpbin.org and a `local` environment (`rigel new`).
    Example,
    /// Nothing but `rigel.toml` and `.gitignore`.
    Empty,
    /// A starter template by id (see [`templates::STARTERS`]).
    Starter(&'static str),
}

impl Template {
    /// The template with this id: `example`, `empty` or a starter id.
    pub fn from_id(id: &str) -> Option<Template> {
        match id {
            "example" => Some(Template::Example),
            "empty" => Some(Template::Empty),
            _ => templates::starter(id).map(|s| Template::Starter(s.id)),
        }
    }

    /// The id `rigel new --template` takes.
    pub fn id(&self) -> &'static str {
        match self {
            Template::Example => "example",
            Template::Empty => "empty",
            Template::Starter(id) => id,
        }
    }

    /// Display name.
    pub fn name(&self) -> &'static str {
        match self {
            Template::Example => "Quick example",
            Template::Empty => "Empty",
            Template::Starter(id) => templates::starter(id).map_or(id, |s| s.name),
        }
    }

    /// One-line description.
    pub fn description(&self) -> &'static str {
        match self {
            Template::Example => "Two sample requests against httpbin.org",
            Template::Empty => "Start from scratch: no requests, environments or data",
            Template::Starter(id) => templates::starter(id).map_or("", |s| s.description),
        }
    }

    /// Icon name for the desktop picker.
    pub fn icon(&self) -> &'static str {
        match self {
            Template::Example => "file-code",
            Template::Empty => "file",
            Template::Starter(id) => templates::starter(id).map_or("file", |s| s.icon),
        }
    }

    /// What it needs beyond Rigel itself (`None`: runs offline out of the box).
    pub fn needs(&self) -> Option<&'static str> {
        match self {
            Template::Example => Some("internet access to httpbin.org"),
            Template::Empty => None,
            Template::Starter(id) => templates::starter(id).and_then(|s| s.needs),
        }
    }

    /// Every template in picker order: empty, the quick example, then the starters.
    pub fn all() -> Vec<Template> {
        [Template::Empty, Template::Example]
            .into_iter()
            .chain(templates::STARTERS.iter().map(|s| Template::Starter(s.id)))
            .collect()
    }
}

/// Names Windows refuses as a file or folder name (any case, any extension).
const WINDOWS_RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Longest folder name derived from a collection name.
const MAX_DIR_NAME: usize = 64;

/// Folder name for a collection called `name`: slugified, never a name Windows
/// reserves, at most 64 characters.
pub fn collection_dir_name(name: &str) -> String {
    let slug = rigel_model::fs::slugify(name);
    let mut slug = if slug.len() > MAX_DIR_NAME {
        slug[..MAX_DIR_NAME].trim_end_matches('-').to_owned()
    } else {
        slug
    };
    if WINDOWS_RESERVED.contains(&slug.as_str()) {
        slug.push_str("-collection");
    }
    slug
}

/// Create `<parent>/<collection_dir_name(name)>/` and write a new collection for it
/// ([`create_collection`]). `parent` is created if missing; an existing, non-empty target is
/// refused. Returns the collection root.
pub fn create_collection_in(
    parent: &Path,
    name: &str,
    template: Template,
) -> Result<PathBuf, WorkspaceError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(WorkspaceError::InvalidName(
            "the collection needs a name".into(),
        ));
    }
    let root = parent.join(collection_dir_name(name));
    if root.exists() {
        let empty = root.is_dir()
            && std::fs::read_dir(&root)
                .map_err(|source| io(&root, source))?
                .next()
                .is_none();
        if !empty {
            return Err(WorkspaceError::NotEmpty(root));
        }
    }
    std::fs::create_dir_all(&root).map_err(|source| io(&root, source))?;
    create_collection(&root, name, template)
}

/// Write a new collection for `root` (created if missing) and return the collection root.
/// There is one layout (ADR 0030): environments and connections live in the project.
///
/// - `root` inside a project (below its root): the collection is written at `root`.
/// - `root` is a project root: the collection goes to `root/collections/<name>/`.
/// - `root` in no project: `root` becomes the project (`rigel-project.toml`, `environments/`,
///   `connections/`, `.gitignore`) and the collection goes to `root/collections/<name>/`.
///
/// The template's environments are merged into the project's (missing keys are added, the
/// project's values win, missing environments are added) and its connection folders
/// (`databases/`, `messaging/`, ...) go to `<project>/connections/` (a connection the project
/// already has is kept). Refuses a folder that already holds a `rigel.toml`.
pub fn create_collection(
    root: &Path,
    name: &str,
    template: Template,
) -> Result<PathBuf, WorkspaceError> {
    if root.join(COLLECTION_FILE).exists() {
        return Err(WorkspaceError::AlreadyCollection(root.to_owned()));
    }
    let abs = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let (project, coll, new_project) = match rigel_model::project::find_project(root) {
        Some(p) if p == abs => {
            let coll = p
                .join(rigel_model::project::COLLECTIONS_DIR)
                .join(collection_dir_name(name));
            (root.to_path_buf(), coll, false)
        }
        Some(p) => (p, root.to_path_buf(), false),
        None => {
            let coll = root
                .join(rigel_model::project::COLLECTIONS_DIR)
                .join(collection_dir_name(name));
            (root.to_path_buf(), coll, true)
        }
    };
    if coll != root {
        if coll.join(COLLECTION_FILE).exists() {
            return Err(WorkspaceError::AlreadyCollection(coll));
        }
        let busy = coll.is_dir()
            && std::fs::read_dir(&coll)
                .map_err(|source| io(&coll, source))?
                .next()
                .is_some();
        if busy {
            return Err(WorkspaceError::NotEmpty(coll));
        }
    }
    if let Template::Starter(id) = template {
        create_starter(&coll, name, id)?;
    } else {
        create_plain(&coll, name, template)?;
    }
    move_into_project(&coll, &project)?;
    if new_project {
        rigel_model::project::create_project(&project, name)?;
        write_gitattributes(&project)?;
    }
    Ok(coll)
}

/// Move what a template wrote into the collection folder but belongs to the project:
/// `environments/*.toml` merge into `<project>/environments/` (missing keys added, the
/// project's values win, missing environments added) and each connection folder moves to
/// `<project>/connections/<family>/` (a file the project already has is kept).
fn move_into_project(coll: &Path, project: &Path) -> Result<(), WorkspaceError> {
    let own_envs = coll.join(rigel_model::fs::ENV_DIR);
    if own_envs.is_dir() {
        let dest = project.join(rigel_model::fs::ENV_DIR);
        let existing = rigel_model::fs::environment_files(&dest)?;
        for (env, file) in rigel_model::fs::environment_files(&own_envs)? {
            match existing.iter().find(|(e, _)| e.name == env.name) {
                Some((have, path)) => {
                    let mut merged = have.clone();
                    for v in &env.variables {
                        if !merged.variables.iter().any(|x| x.key == v.key) {
                            merged.variables.push(v.clone());
                        }
                    }
                    if merged != *have {
                        rigel_model::fs::save_environment_file(path, &merged)?;
                    }
                }
                None => {
                    // Keep the template's file as written (its comments explain the values).
                    std::fs::create_dir_all(&dest).map_err(|source| io(&dest, source))?;
                    let to = match file.file_name() {
                        Some(n) if !dest.join(n).exists() => dest.join(n),
                        _ => dest.join(format!("{}.toml", rigel_model::fs::slugify(&env.name))),
                    };
                    std::fs::copy(&file, &to).map_err(|source| io(&to, source))?;
                }
            }
        }
        std::fs::remove_dir_all(&own_envs).map_err(|source| io(&own_envs, source))?;
    }
    for family in rigel_model::project::CONNECTION_FOLDERS {
        let from = coll.join(family);
        if !from.is_dir() {
            continue;
        }
        let to = project
            .join(rigel_model::project::CONNECTIONS_DIR)
            .join(family);
        std::fs::create_dir_all(&to).map_err(|source| io(&to, source))?;
        for e in std::fs::read_dir(&from).map_err(|source| io(&from, source))? {
            let e = e.map_err(|source| io(&from, source))?;
            let dest = to.join(e.file_name());
            if !dest.exists() {
                std::fs::rename(e.path(), &dest)
                    .or_else(|_| std::fs::copy(e.path(), &dest).map(|_| ()))
                    .map_err(|source| io(&dest, source))?;
            }
        }
        std::fs::remove_dir_all(&from).map_err(|source| io(&from, source))?;
    }
    Ok(())
}

/// [`create_collection`] for [`Template::Example`] and [`Template::Empty`].
fn create_plain(root: &Path, name: &str, template: Template) -> Result<(), WorkspaceError> {
    std::fs::create_dir_all(root).map_err(|source| io(root, source))?;
    // Every new collection keeps request files LF, so a Windows checkout with
    // core.autocrlf never shows line-ending-only changes.
    write_gitattributes(root)?;
    let example = template == Template::Example;
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: name.to_owned(),
            format: rigel_model::FORMAT_VERSION,
            description: example
                .then(|| "Created by `rigel new`. One file per request — commit it to git.".into()),
            auth: rigel_model::Auth::None,
            scripts: Scripts::default(),
        },
    )?;
    if example {
        write_examples(root)?;
    }
    let gitignore = root.join(".gitignore");
    std::fs::write(&gitignore, GITIGNORE).map_err(|source| io(&gitignore, source))?;
    if example {
        // Into the collection folder; `move_into_project` merges it into the project's.
        save_environment_in(
            &root.join(rigel_model::fs::ENV_DIR),
            &Environment {
                color: Default::default(),
                name: "local".into(),
                variables: vec![
                    Variable {
                        key: "base_url".into(),
                        value: "https://httpbin.org".into(),
                        enabled: true,
                        ..Default::default()
                    },
                    Variable {
                        key: "api_token".into(),
                        secret: true,
                        enabled: true,
                        ..Default::default()
                    },
                ],
                hosts: Default::default(),
            },
        )?;
    }
    Ok(())
}

/// Write `.gitattributes` (LF for request files) into `root`, unless one exists.
pub fn write_gitattributes(root: &Path) -> Result<(), WorkspaceError> {
    Ok(rigel_model::fs::write_gitattributes(root)?)
}

/// Write starter template `id` into `root`: every embedded file, with the
/// collection's `name` in `rigel.toml`. Refuses to overwrite any existing file.
fn create_starter(root: &Path, name: &str, id: &str) -> Result<(), WorkspaceError> {
    let files = templates::files(id)
        .filter(|f| !f.is_empty())
        .ok_or_else(|| WorkspaceError::UnknownTemplate(id.to_owned()))?;
    if files.iter().any(|(rel, _)| root.join(rel).exists()) {
        return Err(WorkspaceError::NotEmpty(root.to_owned()));
    }
    std::fs::create_dir_all(root).map_err(|source| io(root, source))?;
    write_gitattributes(root)?;
    for (rel, text) in files {
        let path = root.join(rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|source| io(dir, source))?;
        }
        let written = if *rel == COLLECTION_FILE {
            std::fs::write(&path, with_name(text, name))
        } else {
            std::fs::write(&path, text)
        };
        written.map_err(|source| io(&path, source))?;
    }
    let gitignore = root.join(".gitignore");
    if !gitignore.exists() {
        std::fs::write(&gitignore, GITIGNORE).map_err(|source| io(&gitignore, source))?;
    }
    Ok(())
}

/// `rigel.toml` text with its top-level `name = ...` set to `name`; comments and
/// layout stay as the template wrote them.
fn with_name(text: &str, name: &str) -> String {
    let line = format!("name = {}\n", toml::Value::String(name.to_owned()));
    let mut out = String::with_capacity(text.len() + line.len());
    let mut done = false;
    for l in text.split_inclusive('\n') {
        let t = l.trim_start();
        if !done && t.starts_with('[') {
            // No top-level name before the first table: add one here.
            out.push_str(&line);
            done = true;
        }
        if !done
            && t.strip_prefix("name")
                .is_some_and(|r| r.trim_start().starts_with('='))
        {
            out.push_str(&line);
            done = true;
            continue;
        }
        out.push_str(l);
    }
    if !done {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out
}

fn write_examples(root: &Path) -> Result<(), WorkspaceError> {
    let js = |code: &str| {
        Some(Script {
            lang: ScriptLang::Js,
            code: code.trim_start().into(),
        })
    };

    let mut get = Request::new("Get with query", "GET", "{{base_url}}/get");
    get.seq = 1;
    get.params = vec![rigel_model::KeyValue::new("hello", "world")];
    get.scripts.tests = js(r#"
rigel.test("status is 200", () => rigel.response.to.have.status(200));
rigel.test("echoes the query", () => {
  rigel.expect(rigel.response.json().args).to.deep.equal({ hello: "world" });
});
"#);
    save_request(&root.join("examples/get.req.toml"), &get)?;

    let mut post = Request::new("Post JSON", "POST", "{{base_url}}/post");
    post.seq = 2;
    post.body = Body::Json {
        text: "{\n  \"id\": \"{{$guid}}\",\n  \"user\": \"{{user}}\"\n}\n".into(),
    };
    post.scripts.pre_request = js(r#"rigel.environment.set("user", "ada");"#);
    post.scripts.tests = js(r#"
rigel.test("server received our JSON", () => {
  rigel.expect(rigel.response.json().json.user).to.equal("ada");
});
"#);
    save_request(&root.join("examples/post.req.toml"), &post)?;
    Ok(())
}

fn io(path: &Path, source: std::io::Error) -> WorkspaceError {
    WorkspaceError::Io {
        path: path.to_owned(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keys of `source` (recursively) missing from `saved`: fields the model does not
    /// know, which a typo in a template would silently drop.
    fn unknown_keys(source: &toml::Value, saved: &toml::Value, at: &str, out: &mut Vec<String>) {
        match (source, saved) {
            (toml::Value::Table(a), toml::Value::Table(b)) => {
                for (k, v) in a {
                    let path = format!("{at}.{k}");
                    match b.get(k) {
                        Some(w) => unknown_keys(v, w, &path, out),
                        None => out.push(path),
                    }
                }
            }
            (toml::Value::Array(a), toml::Value::Array(b)) => {
                for (i, (v, w)) in a.iter().zip(b).enumerate() {
                    unknown_keys(v, w, &format!("{at}[{i}]"), out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn every_starter_is_embedded_and_every_embedded_template_is_listed() {
        let embedded: Vec<&str> = templates::FILES.iter().map(|(id, _)| *id).collect();
        let listed: Vec<&str> = templates::STARTERS.iter().map(|s| s.id).collect();
        let mut a = embedded.clone();
        let mut b = listed.clone();
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b, "templates/ folders and STARTERS differ");
        for s in templates::STARTERS {
            let files = templates::files(s.id).unwrap();
            for must in [COLLECTION_FILE, "README.md"] {
                assert!(files.iter().any(|(p, _)| *p == must), "{}: no {must}", s.id);
            }
            assert!(!s.name.is_empty() && !s.description.is_empty() && !s.icon.is_empty());
            assert!(
                s.description.len() <= 70,
                "{}: description is not one short line",
                s.id
            );
            assert_eq!(Template::from_id(s.id), Some(Template::Starter(s.id)));
        }
        assert_eq!(Template::from_id("example"), Some(Template::Example));
        assert_eq!(Template::from_id("empty"), Some(Template::Empty));
        assert_eq!(Template::from_id("nope"), None);
        let all = Template::all();
        assert_eq!(all[0], Template::Empty);
        assert_eq!(all[1], Template::Example);
        assert_eq!(all.len(), 2 + templates::STARTERS.len());
    }

    #[test]
    fn every_starter_creates_a_clean_documented_collection() {
        use rigel_model::connection::{self, Family};
        for s in templates::STARTERS {
            let dir = tempfile::tempdir().unwrap();
            let root = create_collection_in(dir.path(), "Shop \"tests\"", Template::Starter(s.id))
                .unwrap();
            let c =
                rigel_model::fs::load_collection(&root).unwrap_or_else(|e| panic!("{}: {e}", s.id));
            assert_eq!(c.meta.name, "Shop \"tests\"", "{}", s.id);
            assert!(c.meta.description.is_some(), "{}: no description", s.id);
            assert!(root.join(".gitignore").exists() && root.join(".gitattributes").exists());
            let fast = crate::load_collection_parallel(&root).unwrap();
            assert_eq!(fast.flatten().len(), c.flatten().len(), "{}", s.id);

            let requests = c.flatten();
            assert!(!requests.is_empty(), "{}: no requests", s.id);
            for (_, r) in &requests {
                let docs = r.request.docs.as_deref().unwrap_or_default();
                assert!(docs.trim().len() > 40, "{}: {} has no docs", s.id, r.path);
                assert!(
                    r.request.scripts.tests.is_some(),
                    "{}: {} has no tests",
                    s.id,
                    r.path
                );
                // Every key in the file is one the model knows (no silently dropped typos).
                let source: toml::Value =
                    toml::from_str(&std::fs::read_to_string(root.join(&r.path)).unwrap()).unwrap();
                let saved = toml::Value::try_from(&r.request).unwrap();
                let mut unknown = Vec::new();
                unknown_keys(&source, &saved, "", &mut unknown);
                assert!(
                    unknown.is_empty(),
                    "{}: {} unknown keys {unknown:?}",
                    s.id,
                    r.path
                );
            }

            // Secrets: never a value in a file.
            for env in &c.environments {
                for v in env.variables.iter().filter(|v| v.secret) {
                    assert!(v.value.is_empty(), "{}: {} holds a secret", s.id, env.name);
                }
            }
            // Environments and connections are the project's (ADR 0030).
            let ctx = rigel_model::project::context_for(&root).unwrap();
            assert!(!root.join("environments").exists(), "{}", s.id);
            for family in Family::ALL {
                assert!(!root.join(family.dir()).exists(), "{}", s.id);
                for info in connection::list(&ctx.connections_root, family) {
                    assert!(info.error.is_none(), "{}: {:?}", s.id, info.error);
                    let (info, t) =
                        connection::load(&ctx.connections_root, family, &info.name).unwrap();
                    assert!(connection::load_warnings(&info, &t).is_empty(), "{}", s.id);
                    connection::check_save(&t).unwrap_or_else(|e| panic!("{}: {e}", s.id));
                }
            }
            if let Ok(rd) = std::fs::read_dir(ctx.connection_dir("databases")) {
                for e in rd {
                    let t: toml::Table =
                        toml::from_str(&std::fs::read_to_string(e.unwrap().path()).unwrap())
                            .unwrap();
                    assert!(connection::scan(&t).is_empty(), "{}: database secret", s.id);
                    assert!(!t.contains_key("password") && !t.contains_key("user"));
                }
            }
            // Load profiles and saved runs parse.
            if let Ok(rd) = std::fs::read_dir(root.join("load")) {
                for e in rd {
                    let p: rigel_model::LoadProfile =
                        toml::from_str(&std::fs::read_to_string(e.unwrap().path()).unwrap())
                            .unwrap();
                    p.validate().unwrap();
                }
            }
            if let Ok(rd) = std::fs::read_dir(root.join("runs")) {
                for e in rd {
                    let _: rigel_model::RunConfig =
                        toml::from_str(&std::fs::read_to_string(e.unwrap().path()).unwrap())
                            .unwrap();
                }
            }
        }
    }

    #[test]
    fn a_starter_never_overwrites_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        rigel_model::project::create_project(dir.path(), "P").unwrap();
        let api = dir.path().join("api");
        std::fs::create_dir_all(&api).unwrap();
        std::fs::write(api.join("README.md"), "mine").unwrap();
        let err = create_collection(&api, "X", Template::Starter("api-checks")).unwrap_err();
        assert!(matches!(err, WorkspaceError::NotEmpty(_)), "{err}");
        assert_eq!(
            std::fs::read_to_string(api.join("README.md")).unwrap(),
            "mine"
        );
        assert!(!api.join(COLLECTION_FILE).exists());
        let err = create_collection(&api, "X", Template::Starter("nope")).unwrap_err();
        assert!(err.to_string().contains("unknown template `nope`"), "{err}");
    }

    #[test]
    fn with_name_replaces_only_the_top_level_name() {
        let t = "# c\nname = \"Old\"\nformat = 1\n\n[[variables]]\nkey = \"name\"\nname = \"x\"\n";
        let out = with_name(t, "New \"one\" 'two'");
        let parsed: toml::Table = toml::from_str(&out).unwrap();
        assert_eq!(parsed["name"].as_str(), Some("New \"one\" 'two'"));
        assert!(out.starts_with("# c\nname = "), "{out}");
        assert!(
            out.ends_with("[[variables]]\nkey = \"name\"\nname = \"x\"\n"),
            "{out}"
        );
        assert_eq!(with_name("format = 1", "A"), "format = 1\nname = \"A\"\n");
        assert_eq!(
            with_name("format = 1\n[scripts]\n", "A"),
            "format = 1\nname = \"A\"\n[scripts]\n"
        );
    }

    #[test]
    fn empty_template_writes_only_the_collection_file_and_gitignore() {
        let dir = tempfile::tempdir().unwrap();
        let root = create_collection_in(dir.path(), "My API", Template::Empty).unwrap();
        // Outside a project the folder becomes one, the collection under collections/.
        assert_eq!(root, dir.path().join("my-api/collections/my-api"));
        assert!(dir.path().join("my-api/rigel-project.toml").is_file());
        let mut names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [".gitattributes", ".gitignore", "rigel.toml"]);
        assert_eq!(
            std::fs::read_to_string(root.join(".gitignore")).unwrap(),
            GITIGNORE
        );
        let c = rigel_model::fs::load_collection(&root).unwrap();
        assert_eq!(c.meta.name, "My API");
        assert!(c.meta.description.is_none());
        assert!(c.root.items.is_empty());
        // The project starts with a green `local` environment holding only `base_url`
        // (ADR 0033).
        assert_eq!(c.environments.len(), 1);
        let keys: Vec<&str> = c.environments[0]
            .variables
            .iter()
            .map(|v| v.key.as_str())
            .collect();
        assert_eq!(keys, ["base_url"]);
        // The fast loader agrees.
        let fast = crate::load_collection_parallel(&root).unwrap();
        assert!(fast.root.items.is_empty());
    }

    #[test]
    fn example_template_keeps_rigel_new_samples() {
        let dir = tempfile::tempdir().unwrap();
        let root = create_collection(dir.path(), "Demo", Template::Example).unwrap();
        assert_eq!(root, dir.path().join("collections/demo"));
        // The folder is a project (ADR 0030) with `local` selected.
        let meta = rigel_model::project::load_project(dir.path()).unwrap();
        assert_eq!(meta.name, "Demo");
        assert_eq!(meta.environment.as_deref(), Some("local"));
        let c = rigel_model::fs::load_collection(&root).unwrap();
        let local = c.environment("local").unwrap();
        assert!(local.variables.iter().any(|v| v.key == "base_url"));
        assert!(root.join("examples/get.req.toml").exists());
        assert!(root.join("examples/post.req.toml").exists());
        assert!(dir.path().join("environments/local.toml").exists());
        assert!(!root.join("environments").exists());
    }

    #[test]
    fn creates_a_missing_parent_and_accepts_an_empty_target() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("Documents/Rigel");
        let root = create_collection_in(&parent, "Shop", Template::Empty).unwrap();
        assert!(root.join(COLLECTION_FILE).exists());

        std::fs::create_dir(parent.join("orders")).unwrap();
        let root = create_collection_in(&parent, "Orders", Template::Empty).unwrap();
        assert!(root.join(COLLECTION_FILE).exists());

        // Inside a project, a new collection joins it and is no project of its own.
        let project = dir.path().join("proj");
        rigel_model::project::create_project(&project, "Proj").unwrap();
        let inner =
            create_collection_in(&project.join("collections"), "Inner", Template::Example).unwrap();
        assert!(!inner.join(rigel_model::project::PROJECT_FILE).exists());
        let ctx = rigel_model::project::context_for(&inner).unwrap();
        assert_eq!(ctx.project_root, project);
        // The template's environment merged into the project's `local`.
        let local =
            rigel_model::fs::load_environment(&project.join("environments/local.toml")).unwrap();
        assert!(local.variables.iter().any(|v| v.key == "base_url"));
        assert!(!inner.join("environments").exists());
    }

    #[test]
    fn refuses_a_non_empty_target_and_an_existing_collection() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("my-api");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("notes.txt"), "keep me").unwrap();
        let err = create_collection_in(dir.path(), "My API", Template::Empty).unwrap_err();
        assert!(matches!(err, WorkspaceError::NotEmpty(ref p) if *p == target));
        assert!(err.to_string().contains("not empty"));
        assert_eq!(
            std::fs::read_to_string(target.join("notes.txt")).unwrap(),
            "keep me"
        );
        assert!(!target.join(COLLECTION_FILE).exists());

        // A file with the target's name is refused too.
        std::fs::write(dir.path().join("file"), "x").unwrap();
        assert!(create_collection_in(dir.path(), "file", Template::Empty).is_err());

        let other = dir.path().join("other");
        create_collection(&other, "Other", Template::Empty).unwrap();
        assert!(matches!(
            create_collection(&other, "Other", Template::Empty),
            Err(WorkspaceError::AlreadyCollection(_))
        ));
    }

    #[test]
    fn a_starter_inside_a_project_merges_its_environments_and_connections() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        rigel_model::project::create_project(project, "Shop").unwrap();
        // The project already has `local` with its own base_url, and an `app` database.
        std::fs::write(
            project.join("environments/local.toml"),
            "name = \"local\"\n[[variables]]\nkey = \"base_url\"\nvalue = \"http://mine\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(project.join("connections/databases")).unwrap();
        std::fs::write(
            project.join("connections/databases/app.toml"),
            "kind = \"sqlite\"\npath = \"mine.db\"\n",
        )
        .unwrap();
        let root = create_collection_in(
            &project.join("collections"),
            "E2E",
            Template::Starter("e2e"),
        )
        .unwrap();
        assert_eq!(root, project.join("collections/e2e"));
        let local =
            rigel_model::fs::load_environment(&project.join("environments/local.toml")).unwrap();
        let get = |k: &str| {
            local
                .variables
                .iter()
                .find(|v| v.key == k)
                .map(|v| v.value.clone())
        };
        assert_eq!(
            get("base_url").as_deref(),
            Some("http://mine"),
            "project wins"
        );
        assert!(get("db_host").is_some(), "missing keys added");
        assert!(
            project.join("environments/mock.toml").is_file(),
            "missing env added"
        );
        assert!(
            std::fs::read_to_string(project.join("connections/databases/app.toml"))
                .unwrap()
                .contains("mine.db"),
            "the project's connection is kept"
        );
        assert!(project.join("connections/messaging/events.toml").is_file());
        assert!(!root.join("databases").exists() && !root.join("environments").exists());
        rigel_model::fs::load_collection(&root).unwrap();
    }

    #[test]
    fn refuses_a_blank_name() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            create_collection_in(dir.path(), "   ", Template::Empty),
            Err(WorkspaceError::InvalidName(_))
        ));
    }

    #[test]
    fn dir_names_are_slugs_and_never_windows_reserved() {
        assert_eq!(collection_dir_name("My API"), "my-api");
        assert_eq!(collection_dir_name("  Orders / v2 "), "orders-v2");
        assert_eq!(collection_dir_name("??"), "untitled");
        assert_eq!(collection_dir_name("../../etc"), "etc");
        for reserved in ["CON", "con", "Nul", "aux", "PRN", "COM1", "lpt9"] {
            let d = collection_dir_name(reserved);
            // rigel_model's slugify already makes reserved names safe (`con` -> `con_`).
            let lower = reserved.to_ascii_lowercase();
            assert!(d != lower && d.starts_with(&lower), "{reserved} -> {d}");
        }
        assert_eq!(collection_dir_name("console"), "console");
        assert_eq!(collection_dir_name("com10"), "com10");
        let long = collection_dir_name(&"a b ".repeat(50));
        assert!(long.len() <= 64 && !long.ends_with('-'));
    }

    #[test]
    fn gitattributes_keep_toml_lf() {
        let dir = tempfile::tempdir().unwrap();
        write_gitattributes(dir.path()).unwrap();
        let text = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
        assert!(text.contains("*.toml text eol=lf"), "{text}");
    }
}
