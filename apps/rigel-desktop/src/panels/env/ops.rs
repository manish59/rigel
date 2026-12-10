//! Environment create/rename/duplicate/delete and saving (no UI).

use std::path::Path;

use anyhow::{Context as _, Result};
use rigel_model::{Environment, Variable, fs};

use super::secrets::{self, SecretStore};

/// `base`, or `base 2`, `base 3`... so that it is not in `existing`.
pub fn unique_name(existing: &[&str], base: &str) -> String {
    let taken = |n: &str| existing.iter().any(|e| e.eq_ignore_ascii_case(n));
    if !taken(base) {
        return base.to_owned();
    }
    (2..)
        .map(|i| format!("{base} {i}"))
        .find(|n| !taken(n))
        .unwrap_or_else(|| base.to_owned())
}

/// Validate a new environment name.
pub fn check_name(existing: &[&str], current: Option<&str>, new: &str) -> Result<String, String> {
    let n = new.trim();
    if n.is_empty() {
        return Err("Name cannot be empty".into());
    }
    if fs::slugify(n).is_empty() {
        return Err("Name needs letters or digits".into());
    }
    let clash = existing.iter().any(|e| {
        Some(*e) != current && (e.eq_ignore_ascii_case(n) || fs::slugify(e) == fs::slugify(n))
    });
    if clash {
        return Err(format!("\u{201c}{n}\u{201d} already exists"));
    }
    Ok(n.to_owned())
}

fn env_file(root: &Path, name: &str) -> Result<std::path::PathBuf> {
    Ok(rigel_model::project::context_for(root)?
        .env_dir
        .join(format!("{}.toml", fs::slugify(name))))
}

/// Write one environment file; secret values go to the store.
pub fn save_env(
    root: &Path,
    store: &dyn SecretStore,
    scope: &str,
    env: &Environment,
    previous: &[Variable],
) -> Result<()> {
    secrets::persist_secrets(store, scope, Some(&env.name), &env.variables, previous)?;
    fs::save_environment(root, env).with_context(|| format!("saving environment {}", env.name))?;
    Ok(())
}

/// Delete an environment file and its stored secrets.
pub fn delete_env(
    root: &Path,
    store: &dyn SecretStore,
    scope: &str,
    env: &Environment,
) -> Result<()> {
    let path = env_file(root, &env.name)?;
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("deleting {}", path.display())),
    }
    secrets::purge_env_secrets(store, scope, &env.name, &env.variables)
}

/// Rename: write the new file, remove the old one, move the secrets.
pub fn rename_env(
    root: &Path,
    store: &dyn SecretStore,
    scope: &str,
    old: &str,
    env: &Environment,
) -> Result<()> {
    secrets::move_env_secrets(store, scope, old, &env.name, &env.variables)?;
    fs::save_environment(root, env)?;
    if fs::slugify(old) != fs::slugify(&env.name)
        && let Ok(p) = env_file(root, old)
    {
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::secrets::{MemoryStore, SecretKey};
    use super::*;

    fn var(k: &str, v: &str, secret: bool) -> Variable {
        Variable {
            description: Default::default(),
            key: k.into(),
            value: v.into(),
            secret,
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn unique_and_duplicate_names() {
        assert_eq!(unique_name(&["dev"], "prod"), "prod");
        assert_eq!(unique_name(&["dev", "Dev 2"], "dev"), "dev 3");
        assert_eq!(unique_name(&["dev", "dev copy"], "dev copy"), "dev copy 2");
    }

    #[test]
    fn name_validation() {
        assert!(check_name(&["dev"], None, "  ").is_err());
        assert!(check_name(&["dev"], None, "Dev").is_err());
        assert!(check_name(&["dev"], Some("dev"), "dev").is_ok());
        assert!(check_name(&["dev", "qa"], Some("dev"), "qa").is_err());
        assert_eq!(check_name(&["dev"], None, " prod ").unwrap(), "prod");
    }

    #[test]
    fn save_rename_delete_on_disk() {
        let dir = crate::test_project::bare();
        let st = MemoryStore::default();
        let env = Environment {
            color: Default::default(),
            name: "dev".into(),
            variables: vec![var("host", "h", false), var("tok", "zzz", true)],
            hosts: Default::default(),
        };
        save_env(dir.path(), &st, "sc", &env, &[]).unwrap();
        let file = dir.path().join("environments/dev.toml");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("host"));
        assert!(!text.contains("zzz"), "secret leaked to disk: {text}");

        let renamed = Environment {
            name: "staging".into(),
            ..env.clone()
        };
        rename_env(dir.path(), &st, "sc", "dev", &renamed).unwrap();
        assert!(!file.exists());
        assert!(dir.path().join("environments/staging.toml").exists());
        let key = |env: &str| SecretKey {
            scope: "sc".into(),
            environment: Some(env.into()),
            name: "tok".into(),
        };
        assert_eq!(st.get(&key("staging")).unwrap().as_deref(), Some("zzz"));
        assert_eq!(st.get(&key("dev")).unwrap(), None);

        delete_env(dir.path(), &st, "sc", &renamed).unwrap();
        assert!(!dir.path().join("environments/staging.toml").exists());
        assert_eq!(st.get(&key("staging")).unwrap(), None);
        // Deleting again is not an error.
        delete_env(dir.path(), &st, "sc", &renamed).unwrap();
    }
}
