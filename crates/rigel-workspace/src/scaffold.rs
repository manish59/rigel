//! Create a new collection on disk: the one code path behind `rigel new` and
//! the desktop app's "New collection".
//!
//! [`Template::Example`] writes the sample requests `rigel new` has always
//! written; [`Template::Empty`] writes only what an empty collection needs
//! (`rigel.toml` and a `.gitignore` for local state), with no requests,
//! environments or example data.

use std::path::{Path, PathBuf};

use rigel_model::fs::{COLLECTION_FILE, save_collection_meta, save_environment, save_request};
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

/// Create `<parent>/<collection_dir_name(name)>/` and write a new collection in
/// it. `parent` is created if missing; an existing, non-empty target is refused.
/// Returns the collection root.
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
    create_collection(&root, name, template)?;
    Ok(root)
}

/// Write a new collection into `root` (created if missing). Refuses a folder
/// that already holds a `rigel.toml`.
pub fn create_collection(
    root: &Path,
    name: &str,
    template: Template,
) -> Result<(), WorkspaceError> {
    if root.join(COLLECTION_FILE).exists() {
        return Err(WorkspaceError::AlreadyCollection(root.to_owned()));
    }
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
            variables: if example {
                vec![Variable {
                    key: "base_url".into(),
                    value: "https://httpbin.org".into(),
                    enabled: true,
                    ..Default::default()
                }]
            } else {
                Vec::new()
            },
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
        save_environment(
            root,
            &Environment {
                color: Default::default(),
                name: "local".into(),
                variables: vec![Variable {
                    key: "api_token".into(),
                    secret: true,
                    enabled: true,
                    ..Default::default()
                }],
            },
        )?;
    }
    Ok(())
}

/// Write `.gitattributes` (LF for request files) into `root`, unless one exists.
pub fn write_gitattributes(root: &Path) -> Result<(), WorkspaceError> {
    Ok(rigel_model::fs::write_gitattributes(root)?)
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
pm.test("status is 200", () => pm.response.to.have.status(200));
pm.test("echoes the query", () => {
  pm.expect(pm.response.json().args).to.deep.equal({ hello: "world" });
});
"#);
    save_request(&root.join("examples/get.req.toml"), &get)?;

    let mut post = Request::new("Post JSON", "POST", "{{base_url}}/post");
    post.seq = 2;
    post.body = Body::Json {
        text: "{\n  \"id\": \"{{$guid}}\",\n  \"user\": \"{{user}}\"\n}\n".into(),
    };
    post.scripts.pre_request = js(r#"pm.environment.set("user", "ada");"#);
    post.scripts.tests = js(r#"
pm.test("server received our JSON", () => {
  pm.expect(pm.response.json().json.user).to.equal("ada");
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

    #[test]
    fn empty_template_writes_only_the_collection_file_and_gitignore() {
        let dir = tempfile::tempdir().unwrap();
        let root = create_collection_in(dir.path(), "My API", Template::Empty).unwrap();
        assert_eq!(root, dir.path().join("my-api"));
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
        assert!(c.meta.variables.is_empty());
        assert!(c.root.items.is_empty());
        assert!(c.environments.is_empty());
        // The fast loader agrees.
        let fast = crate::load_collection_parallel(&root).unwrap();
        assert!(fast.root.items.is_empty());
    }

    #[test]
    fn example_template_keeps_rigel_new_samples() {
        let dir = tempfile::tempdir().unwrap();
        create_collection(dir.path(), "Demo", Template::Example).unwrap();
        let c = rigel_model::fs::load_collection(dir.path()).unwrap();
        assert_eq!(c.meta.variables.len(), 1);
        assert!(dir.path().join("examples/get.req.toml").exists());
        assert!(dir.path().join("examples/post.req.toml").exists());
        assert!(dir.path().join("environments/local.toml").exists());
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
