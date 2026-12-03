//! Collection and folder settings: load, edit and save `rigel.toml` and
//! `folder.toml`. Pure logic, unit tested.
//!
//! Saving re-reads the file and replaces only the edited fields (name,
//! description, auth, the four scripts, network), so variables, git settings,
//! retry policies and tags are never touched and secret values are never
//! blanked or leaked.

use std::path::{Path, PathBuf};

use rigel_model::fs;
use rigel_model::{
    Auth, CollectionMeta, FolderMeta, NetworkSettings, Request, Script, ScriptLang, Scripts,
};

/// What the settings sheet edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The collection root (`rigel.toml`).
    Collection,
    /// A folder (`folder.toml`), by path relative to the collection root.
    Folder(String),
}

/// The editable part of `rigel.toml` / `folder.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Display name.
    pub name: String,
    /// Description (collections only).
    pub description: String,
    /// Authentication inherited by the requests below.
    pub auth: Auth,
    /// Script slots.
    pub scripts: Scripts,
    /// Collection-wide network settings (collections only).
    pub network: Option<NetworkSettings>,
}

fn collection_file(root: &Path) -> PathBuf {
    root.join(fs::COLLECTION_FILE)
}

fn folder_dir(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.split('/').any(|s| s == ".." || s.is_empty()) || Path::new(rel).is_absolute() {
        return Err(format!("invalid folder path {rel:?}"));
    }
    Ok(root.join(rel))
}

fn read_collection(root: &Path) -> Result<CollectionMeta, String> {
    let file = collection_file(root);
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    toml::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))
}

/// A missing `folder.toml` is the default; any other failure is an error so a
/// file we cannot parse is never overwritten.
fn read_folder(dir: &Path) -> Result<FolderMeta, String> {
    let file = dir.join(fs::FOLDER_FILE);
    match std::fs::read_to_string(&file) {
        Ok(t) => toml::from_str(&t).map_err(|e| format!("{}: {e}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(FolderMeta::default()),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// Load the settings of `target` from disk.
pub fn load(root: &Path, target: &Target) -> Result<Settings, String> {
    match target {
        Target::Collection => {
            let m = read_collection(root)?;
            Ok(Settings {
                name: m.name,
                description: m.description.unwrap_or_default(),
                auth: m.auth,
                scripts: m.scripts,
                network: m.network,
            })
        }
        Target::Folder(rel) => {
            let dir = folder_dir(root, rel)?;
            let m = read_folder(&dir)?;
            let fallback = rel.rsplit('/').next().unwrap_or(rel).to_owned();
            Ok(Settings {
                name: m.name.unwrap_or(fallback),
                description: String::new(),
                auth: m.auth,
                scripts: m.scripts,
                network: None,
            })
        }
    }
}

/// Write `edited` into the file of `target`, keeping every other field.
pub fn save(root: &Path, target: &Target, edited: &Settings) -> Result<(), String> {
    match target {
        Target::Collection => {
            let mut m = read_collection(root)?;
            let name = edited.name.trim();
            if !name.is_empty() {
                m.name = name.to_owned();
            }
            let d = edited.description.trim();
            m.description = (!d.is_empty()).then(|| d.to_owned());
            m.auth = edited.auth.clone();
            merge_scripts(&mut m.scripts, &edited.scripts);
            m.network = edited.network.clone().filter(|n| !n.is_default());
            fs::save_collection_meta(root, &m).map_err(|e| e.to_string())
        }
        Target::Folder(rel) => {
            let dir = folder_dir(root, rel)?;
            let mut m = read_folder(&dir)?;
            let name = edited.name.trim();
            if !name.is_empty() {
                m.name = Some(name.to_owned());
            }
            m.auth = edited.auth.clone();
            merge_scripts(&mut m.scripts, &edited.scripts);
            fs::save_folder_meta(&dir, &m).map_err(|e| e.to_string())
        }
    }
}

/// Replace the four edited slots; retry policy and tags stay as they were.
fn merge_scripts(into: &mut Scripts, from: &Scripts) {
    into.pre_request = from.pre_request.clone();
    into.tests = from.tests.clone();
    into.setup = from.setup.clone();
    into.teardown = from.teardown.clone();
}

fn script(code: &Option<Script>) -> Option<Script> {
    code.clone()
}

/// Two throwaway requests that carry the settings through the request
/// panels: the first holds auth, network and pre-request/tests, the second
/// holds setup (in the pre-request slot) and teardown (in the tests slot).
pub fn to_drafts(s: &Settings) -> (Request, Request) {
    let mut main = Request::new("settings", "GET", "");
    main.auth = s.auth.clone();
    main.scripts.pre_request = script(&s.scripts.pre_request);
    main.scripts.tests = script(&s.scripts.tests);
    main.settings.network = s.network.clone();
    let mut hooks = Request::new("hooks", "GET", "");
    hooks.scripts.pre_request = script(&s.scripts.setup);
    hooks.scripts.tests = script(&s.scripts.teardown);
    (main, hooks)
}

fn clean(s: Option<Script>) -> Option<Script> {
    s.filter(|s| !s.code.trim().is_empty()).map(|s| Script {
        lang: ScriptLang::Js,
        code: s.code,
    })
}

/// Fold the edited throwaway requests back into settings (inverse of
/// [`to_drafts`]); `base` supplies name and description.
pub fn from_drafts(base: &Settings, main: &Request, hooks: &Request) -> Settings {
    Settings {
        name: base.name.clone(),
        description: base.description.clone(),
        auth: main.auth.clone(),
        scripts: Scripts {
            pre_request: clean(main.scripts.pre_request.clone()),
            tests: clean(main.scripts.tests.clone()),
            setup: clean(hooks.scripts.pre_request.clone()),
            teardown: clean(hooks.scripts.tests.clone()),
            ..Scripts::default()
        },
        network: main.settings.network.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{ProxyMode, Variable};

    fn js(code: &str) -> Option<Script> {
        Some(Script {
            lang: ScriptLang::Js,
            code: code.into(),
        })
    }

    fn setup(dir: &Path) {
        let meta = CollectionMeta {
            name: "API".into(),
            format: rigel_model::FORMAT_VERSION,
            description: None,
            variables: vec![
                Variable {
                    description: Default::default(),
                    key: "base".into(),
                    value: "http://x".into(),
                    secret: false,
                    enabled: true,
                    ..Default::default()
                },
                Variable {
                    description: Default::default(),
                    key: "token".into(),
                    value: String::new(),
                    secret: true,
                    enabled: true,
                    ..Default::default()
                },
            ],
            auth: Auth::None,
            scripts: Scripts {
                tags: vec!["smoke".into()],
                ..Scripts::default()
            },
            git: Default::default(),
            network: None,
        };
        fs::save_collection_meta(dir, &meta).unwrap();
        std::fs::create_dir_all(dir.join("users")).unwrap();
    }

    #[test]
    fn collection_round_trip_keeps_variables_and_extras() {
        let dir = tempfile::tempdir().unwrap();
        setup(dir.path());
        let before = std::fs::read_to_string(collection_file(dir.path())).unwrap();
        let t = Target::Collection;
        let mut s = load(dir.path(), &t).unwrap();
        assert_eq!(s.name, "API");

        // Unedited load -> save changes nothing on disk.
        save(dir.path(), &t, &s).unwrap();
        assert_eq!(
            std::fs::read_to_string(collection_file(dir.path())).unwrap(),
            before
        );

        s.name = "Renamed".into();
        s.description = "  Shop API  ".into();
        s.auth = Auth::Bearer {
            token: "{{token}}".into(),
        };
        s.scripts.setup = js("pm.environment.set('a','1')");
        s.network = Some(NetworkSettings {
            proxy: rigel_model::ProxySettings {
                mode: ProxyMode::None,
                ..Default::default()
            },
            ..Default::default()
        });
        save(dir.path(), &t, &s).unwrap();

        let m = read_collection(dir.path()).unwrap();
        assert_eq!(m.name, "Renamed");
        assert_eq!(m.description.as_deref(), Some("Shop API"));
        assert!(matches!(m.auth, Auth::Bearer { .. }));
        assert_eq!(m.variables.len(), 2);
        assert!(m.variables[1].secret && m.variables[1].value.is_empty());
        assert_eq!(m.scripts.tags, ["smoke"]);
        assert!(m.scripts.setup.is_some());
        assert_eq!(load(dir.path(), &t).unwrap().description, "Shop API");
    }

    #[test]
    fn folder_round_trip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        setup(dir.path());
        let t = Target::Folder("users".into());
        let mut s = load(dir.path(), &t).unwrap();
        // No folder.toml yet: the directory name stands in.
        assert_eq!(s.name, "users");
        assert_eq!(s.auth, Auth::Inherit);
        s.auth = Auth::None;
        s.scripts.pre_request = js("console.log(1)");
        s.scripts.teardown = js("cleanup()");
        save(dir.path(), &t, &s).unwrap();
        let back = load(dir.path(), &t).unwrap();
        assert_eq!(back.auth, Auth::None);
        assert_eq!(back.scripts.pre_request, js("console.log(1)"));
        assert_eq!(back.scripts.teardown, js("cleanup()"));
        assert_eq!(back.scripts.setup, None);
    }

    #[test]
    fn broken_files_are_never_overwritten_and_paths_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        setup(dir.path());
        std::fs::write(dir.path().join("users/folder.toml"), "seq = [oops").unwrap();
        let t = Target::Folder("users".into());
        assert!(load(dir.path(), &t).is_err());
        let s = Settings {
            name: "x".into(),
            description: String::new(),
            auth: Auth::None,
            scripts: Scripts::default(),
            network: None,
        };
        assert!(save(dir.path(), &t, &s).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("users/folder.toml")).unwrap(),
            "seq = [oops"
        );
        assert!(load(dir.path(), &Target::Folder("../etc".into())).is_err());
    }

    #[test]
    fn drafts_round_trip_through_the_panels() {
        let s = Settings {
            name: "n".into(),
            description: "d".into(),
            auth: Auth::None,
            scripts: Scripts {
                pre_request: js("a"),
                tests: js("b"),
                setup: js("c"),
                teardown: js("d"),
                ..Scripts::default()
            },
            network: None,
        };
        let (mut main, mut hooks) = to_drafts(&s);
        assert_eq!(hooks.scripts.pre_request, js("c"));
        assert_eq!(from_drafts(&s, &main, &hooks), s);
        // Clearing an editor clears the slot.
        main.scripts.tests = js("  ");
        hooks.scripts.tests = None;
        let e = from_drafts(&s, &main, &hooks);
        assert_eq!(e.scripts.tests, None);
        assert_eq!(e.scripts.teardown, None);
        assert_eq!(e.scripts.setup, js("c"));
    }
}
