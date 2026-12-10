//! Environment rules shared by every surface (CLI, desktop, databases, messaging, storage),
//! and the environment operations of ADR 0030 (copy, keys kept in step across environments,
//! missing values).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::fs::FsError;
use crate::{Collection, Environment, Folder, Item, Variable};

/// Whether an environment is production: a red environment, or a name containing `prod`
/// (but not `preprod`, `pre-prod`, `non-prod` or `nonprod`). Case-insensitive.
pub fn is_production(name: &str, red: bool) -> bool {
    let n = name.to_lowercase();
    red || (n.contains("prod")
        && !["preprod", "pre-prod", "non-prod", "nonprod"]
            .iter()
            .any(|x| n.contains(x)))
}

/// [`is_production`] for a saved environment: `color = "red"` in its file counts as red.
pub fn is_production_env(env: &Environment) -> bool {
    let red = env
        .color
        .as_deref()
        .is_some_and(|c| c.trim().eq_ignore_ascii_case("red"));
    is_production(&env.name, red)
}

/// How [`copy_environment`] fills the new environment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CopyMode {
    /// Same keys, empty values (the source's values are only hints in the UI).
    #[default]
    KeysOnly,
    /// Same keys and values (secret values are never copied).
    WithValues,
    /// No variables.
    Empty,
}

/// An environment operation that cannot be done.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnvOpError {
    /// Not a usable variable name.
    #[error("`{0}` is not a valid variable name (no braces, quotes, backslashes or line breaks)")]
    InvalidKey(String),
    /// The name is taken.
    #[error("a variable named `{0}` already exists")]
    Exists(String),
    /// No environment has the variable.
    #[error("no environment has a variable named `{0}`")]
    Missing(String),
}

/// True when `key` can be a variable name: not empty, no surrounding spaces, at most 200
/// bytes, and none of `{ } " ' \` or control characters (it must survive inside `{{…}}` and
/// TOML strings).
pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.trim() == key
        && key.len() <= 200
        && !key
            .chars()
            .any(|c| matches!(c, '{' | '}' | '"' | '\'' | '\\') || c.is_control())
}

fn check_key(key: &str) -> Result<(), EnvOpError> {
    if valid_key(key) {
        Ok(())
    } else {
        Err(EnvOpError::InvalidKey(key.to_owned()))
    }
}

/// A copy of `src` named `name`. Secret values and the production marker (a red colour)
/// are never copied: the copy's secret keys are empty ("needs value").
pub fn copy_environment(src: &Environment, name: &str, mode: CopyMode) -> Environment {
    let red = src
        .color
        .as_deref()
        .is_some_and(|c| c.trim().eq_ignore_ascii_case("red"));
    let variables = match mode {
        CopyMode::Empty => vec![],
        CopyMode::KeysOnly | CopyMode::WithValues => src
            .variables
            .iter()
            .map(|v| {
                let keep = mode == CopyMode::WithValues && !v.secret;
                Variable {
                    value: if keep { v.value.clone() } else { String::new() },
                    ..v.clone()
                }
            })
            .collect(),
    };
    Environment {
        name: name.to_owned(),
        color: if red { None } else { src.color.clone() },
        variables,
        // Aliases send traffic to a chosen address: never copied into a production environment.
        hosts: if red || is_production(name, false) {
            Default::default()
        } else {
            src.hosts.clone()
        },
    }
}

/// Add `key` (empty) to every environment that lacks it. Returns how many got it.
pub fn add_key_everywhere(
    envs: &mut [Environment],
    key: &str,
    secret: bool,
) -> Result<usize, EnvOpError> {
    check_key(key)?;
    let mut n = 0;
    for e in envs.iter_mut() {
        if e.variables.iter().any(|v| v.key == key) {
            continue;
        }
        e.variables.push(Variable {
            key: key.to_owned(),
            secret,
            ..Default::default()
        });
        n += 1;
    }
    Ok(n)
}

/// Rename `old` to `new` in every environment. Refused when `new` already exists in one of
/// them or no environment has `old`. Returns how many environments changed. Request files
/// are rewritten separately ([`plan_request_rename`]).
pub fn rename_key_everywhere(
    envs: &mut [Environment],
    old: &str,
    new: &str,
) -> Result<usize, EnvOpError> {
    check_key(new)?;
    if old == new {
        return Ok(0);
    }
    if envs
        .iter()
        .any(|e| e.variables.iter().any(|v| v.key == new))
    {
        return Err(EnvOpError::Exists(new.to_owned()));
    }
    let mut n = 0;
    for e in envs.iter_mut() {
        for v in e.variables.iter_mut().filter(|v| v.key == old) {
            v.key = new.to_owned();
            n += 1;
        }
    }
    if n == 0 {
        return Err(EnvOpError::Missing(old.to_owned()));
    }
    Ok(n)
}

/// Remove `key` from every environment. Returns how many variables were removed.
pub fn delete_key_everywhere(envs: &mut [Environment], key: &str) -> usize {
    let mut n = 0;
    for e in envs.iter_mut() {
        let before = e.variables.len();
        e.variables.retain(|v| v.key != key);
        n += before - e.variables.len();
    }
    n
}

/// The names in `used` that `env` gives no value: absent, disabled or empty. Secret values
/// are not in files, so fill them (keychain, `RIGEL_SECRET_<NAME>`) into `env` first.
pub fn missing_values(env: &Environment, used: &BTreeSet<String>) -> Vec<String> {
    used.iter()
        .filter(|k| {
            !env.variables
                .iter()
                .any(|v| v.key == **k && v.enabled && !v.value.is_empty())
        })
        .cloned()
        .collect()
}

/// Add every `{{name}}` in `text` to `out`. Dynamic values (`{{$guid}}`) and expressions
/// (anything with spaces, pipes, dots or parentheses inside) are skipped.
pub fn placeholders(text: &str, out: &mut BTreeSet<String>) {
    let mut rest = text;
    while let Some(i) = rest.find("{{") {
        rest = &rest[i + 2..];
        let Some(j) = rest.find("}}") else { break };
        let name = rest[..j].trim();
        if !name.starts_with('$')
            && valid_key(name)
            && !name.contains([' ', '|', '(', ')', '%', '.'])
        {
            out.insert(name.to_owned());
        }
        rest = &rest[j + 2..];
    }
}

/// Names a script sets (`.set("name"`), which a run produces itself.
fn script_sets(text: &str, out: &mut BTreeSet<String>) {
    let mut rest = text;
    while let Some(i) = rest.find(".set(") {
        rest = &rest[i + 5..];
        let r = rest.trim_start();
        let Some(q) = r.chars().next().filter(|c| matches!(c, '"' | '\'' | '`')) else {
            continue;
        };
        let body = &r[1..];
        if let Some(end) = body.find(q)
            && end > 0
            && end <= 200
        {
            out.insert(body[..end].to_owned());
        }
    }
}

/// The variables a collection's requests, folders and collection settings use (`{{name}}`),
/// minus the ones the run sets itself (script `.set("name", …)` calls and `[[extract]]`
/// rules).
pub fn used_variables(collection: &Collection) -> BTreeSet<String> {
    fn walk(f: &Folder, text: &mut String, set: &mut BTreeSet<String>) {
        push(text, toml::to_string(&f.auth));
        push(text, toml::to_string(&f.scripts));
        for it in &f.items {
            match it {
                Item::Folder(sub) => walk(sub, text, set),
                Item::Request(r) => {
                    push(text, toml::to_string(&r.request));
                    set.extend(r.request.extract.iter().map(|x| x.name.clone()));
                }
            }
        }
    }
    fn push(text: &mut String, t: Result<String, toml::ser::Error>) {
        if let Ok(t) = t {
            text.push_str(&t);
            text.push('\n');
        }
    }
    let mut text = String::new();
    let mut set = BTreeSet::new();
    if let Some(n) = &collection.meta.network {
        push(&mut text, toml::to_string(n));
    }
    walk(&collection.root, &mut text, &mut set);
    let mut used = BTreeSet::new();
    placeholders(&text, &mut used);
    script_sets(&text, &mut set);
    used.retain(|k| !set.contains(k));
    used
}

/// `text` with every `{{old}}` (spaces inside the braces allowed) turned into `{{new}}`;
/// `None` when there is none.
pub fn replace_placeholder(text: &str, old: &str, new: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut changed = false;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        match after.find("}}") {
            Some(j) if after[..j].trim() == old => {
                out.push_str("{{");
                out.push_str(new);
                out.push_str("}}");
                rest = &after[j + 2..];
                changed = true;
            }
            _ => {
                out.push_str("{{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    changed.then_some(out)
}

/// Request files whose `{{old}}` a rename changes, and the rename itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenamePlan {
    /// Old name.
    pub old: String,
    /// New name.
    pub new: String,
    /// `.req.toml` files that change, sorted.
    pub files: Vec<PathBuf>,
}

impl RenamePlan {
    /// Rewrite `{{old}}` to `{{new}}` in [`RenamePlan::files`]. Returns how many changed.
    pub fn apply(&self) -> Result<usize, FsError> {
        let mut n = 0;
        for f in &self.files {
            let text = crate::fs::read_text(f)?;
            if let Some(out) = replace_placeholder(&text, &self.old, &self.new) {
                crate::fs::atomic_write(f, out.as_bytes())?;
                n += 1;
            }
        }
        Ok(n)
    }
}

/// The request files under `roots` (collection roots) that use `{{old}}`, for a preview
/// before [`RenamePlan::apply`]. Hidden folders, `environments/`, `target/` and
/// `node_modules/` are skipped; symlinks are not followed.
pub fn plan_request_rename(
    roots: &[PathBuf],
    old: &str,
    new: &str,
) -> Result<RenamePlan, EnvOpError> {
    check_key(new)?;
    let mut files = Vec::new();
    for root in roots {
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in rd.flatten() {
                let name = e.file_name();
                let name = name.to_string_lossy();
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() {
                    if !name.starts_with('.')
                        && !matches!(name.as_ref(), "environments" | "target" | "node_modules")
                    {
                        stack.push(e.path());
                    }
                } else if ft.is_file()
                    && name.ends_with(crate::fs::REQUEST_EXT)
                    && uses_placeholder(&e.path(), old)
                {
                    files.push(e.path());
                }
            }
        }
    }
    files.sort();
    files.dedup();
    Ok(RenamePlan {
        old: old.to_owned(),
        new: new.to_owned(),
        files,
    })
}

fn uses_placeholder(path: &Path, key: &str) -> bool {
    crate::fs::read_text(path).is_ok_and(|t| replace_placeholder(&t, key, key).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_rule() {
        assert!(is_production("Production", false));
        assert!(is_production("eu-prod", false));
        assert!(is_production("anything", true));
        assert!(!is_production("staging", false));
        assert!(!is_production("preprod", false));
        assert!(!is_production("Pre-Prod", false));
        assert!(!is_production("non-prod", false));
        assert!(!is_production("nonprod-eu", false));
    }

    #[test]
    fn red_colour_in_the_file_counts() {
        let mut e = Environment {
            name: "live".into(),
            color: None,
            variables: vec![],
            hosts: Default::default(),
        };
        assert!(!is_production_env(&e));
        e.color = Some(" Red ".into());
        assert!(is_production_env(&e));
        e.color = Some("#ff0000".into());
        assert!(!is_production_env(&e));
    }

    fn v(key: &str, value: &str, secret: bool) -> Variable {
        Variable {
            key: key.into(),
            value: value.into(),
            secret,
            ..Default::default()
        }
    }

    fn prod() -> Environment {
        Environment {
            name: "prod".into(),
            color: Some("red".into()),
            variables: vec![
                v("base_url", "https://api", false),
                v("password", "hunter2", true),
                v("vault", "vault://kv/x#k", true),
            ],
            hosts: Default::default(),
        }
    }

    fn values(e: &Environment) -> Vec<(&str, &str, bool)> {
        e.variables
            .iter()
            .map(|v| (v.key.as_str(), v.value.as_str(), v.secret))
            .collect()
    }

    #[test]
    fn copy_modes_never_copy_secrets_or_production() {
        let src = prod();
        let keys = copy_environment(&src, "staging", CopyMode::KeysOnly);
        assert_eq!(keys.name, "staging");
        assert_eq!(keys.color, None, "the production marker is not copied");
        assert_eq!(
            values(&keys),
            [
                ("base_url", "", false),
                ("password", "", true),
                ("vault", "", true)
            ]
        );
        let with = copy_environment(&src, "staging", CopyMode::WithValues);
        assert_eq!(
            values(&with),
            [
                ("base_url", "https://api", false),
                ("password", "", true),
                ("vault", "", true)
            ]
        );
        assert!(
            copy_environment(&src, "x", CopyMode::Empty)
                .variables
                .is_empty()
        );
        let mut yellow = src.clone();
        yellow.color = Some("yellow".into());
        assert_eq!(
            copy_environment(&yellow, "x", CopyMode::Empty)
                .color
                .as_deref(),
            Some("yellow")
        );
        assert!(!is_production_env(&copy_environment(
            &src,
            "qa",
            CopyMode::KeysOnly
        )));
    }

    #[test]
    fn keys_are_kept_in_step_across_environments() {
        let mut envs = vec![
            prod(),
            Environment {
                name: "dev".into(),
                ..Default::default()
            },
        ];
        assert_eq!(add_key_everywhere(&mut envs, "base_url", false).unwrap(), 1);
        assert_eq!(add_key_everywhere(&mut envs, "token", true).unwrap(), 2);
        assert!(
            envs[1]
                .variables
                .iter()
                .any(|v| v.key == "token" && v.secret)
        );
        assert!(matches!(
            add_key_everywhere(&mut envs, "a{b", false),
            Err(EnvOpError::InvalidKey(_))
        ));

        assert_eq!(
            rename_key_everywhere(&mut envs, "base_url", "api_url").unwrap(),
            2
        );
        assert!(
            envs.iter()
                .all(|e| e.variables.iter().any(|v| v.key == "api_url"))
        );
        assert_eq!(envs[0].variables[0].value, "https://api", "value kept");
        assert_eq!(
            rename_key_everywhere(&mut envs, "api_url", "token"),
            Err(EnvOpError::Exists("token".into()))
        );
        assert_eq!(
            rename_key_everywhere(&mut envs, "nope", "other"),
            Err(EnvOpError::Missing("nope".into()))
        );
        assert_eq!(delete_key_everywhere(&mut envs, "token"), 2);
        assert!(
            envs.iter()
                .all(|e| e.variables.iter().all(|v| v.key != "token"))
        );
    }

    #[test]
    fn missing_values_and_used_variables() {
        let mut c = crate::fs::tests::empty_collection(vec![], vec![]);
        let mut r = crate::Request::new("r", "GET", "{{base_url}}/x?u={{ user }}&g={{$guid}}");
        r.scripts.tests = Some(crate::Script {
            lang: crate::ScriptLang::Js,
            code: "pm.environment.set('token', 'x'); pm.variables.get('base_url')".into(),
        });
        r.headers
            .push(crate::KeyValue::new("Authorization", "Bearer {{token}}"));
        r.extract.push(crate::Extract {
            name: "order_id".into(),
            ..Default::default()
        });
        r.body = crate::Body::Raw {
            text: "{\"id\": \"{{order_id}}\", \"p\": \"{{password}}\"}".into(),
            content_type: None,
        };
        c.root.items.push(Item::Request(crate::RequestItem {
            path: "r.req.toml".into(),
            request: r,
        }));
        let used = used_variables(&c);
        assert_eq!(
            used.iter().map(String::as_str).collect::<Vec<_>>(),
            ["base_url", "password", "user"]
        );
        let env = prod();
        assert_eq!(missing_values(&env, &used), ["user"]);
        let mut blank = prod();
        blank.variables[1].value.clear();
        assert_eq!(missing_values(&blank, &used), ["password", "user"]);
    }

    #[test]
    fn rename_rewrites_request_files_after_a_preview() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("api");
        std::fs::create_dir_all(root.join("users")).unwrap();
        std::fs::create_dir_all(root.join("environments")).unwrap();
        let a = root.join("a.req.toml");
        let b = root.join("users/b.req.toml");
        let c = root.join("c.req.toml");
        std::fs::write(&a, "url = \"{{base_url}}/a\"\n").unwrap();
        std::fs::write(&b, "url = \"{{ base_url }}/b?x={{base_url_2}}\"\n").unwrap();
        std::fs::write(&c, "url = \"{{other}}\"\n").unwrap();
        std::fs::write(root.join("environments/dev.toml"), "x = \"{{base_url}}\"\n").unwrap();
        let plan = plan_request_rename(std::slice::from_ref(&root), "base_url", "api").unwrap();
        assert_eq!(plan.files, [a.clone(), b.clone()]);
        assert_eq!(
            std::fs::read_to_string(&a).unwrap(),
            "url = \"{{base_url}}/a\"\n"
        );
        assert_eq!(plan.apply().unwrap(), 2);
        assert_eq!(
            std::fs::read_to_string(&a).unwrap(),
            "url = \"{{api}}/a\"\n"
        );
        assert_eq!(
            std::fs::read_to_string(&b).unwrap(),
            "url = \"{{api}}/b?x={{base_url_2}}\"\n"
        );
        assert!(plan_request_rename(&[root], "base_url", "bad\"name").is_err());
    }

    #[test]
    fn placeholder_replacement() {
        assert_eq!(
            replace_placeholder("{{a}}{{ab}}{{ a }}", "a", "b").unwrap(),
            "{{b}}{{ab}}{{b}}"
        );
        assert_eq!(replace_placeholder("{{x}}", "a", "b"), None);
        assert_eq!(replace_placeholder("{{a", "a", "b"), None);
    }
}
