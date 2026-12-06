//! Secret scan logic for the Safety window: scan a collection and fix findings.
//! No UI here. Findings are redacted; a fix moves the secret straight into the
//! keychain (or a reference) without ever displaying it.

use std::path::Path;

use rigel_secrets::SecretStore;
use rigel_secretscan::{Finding, replace_secret};

use super::secrets;

/// What to do about a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fix {
    /// Move the value to the keychain as secret variable `var`; the file gets `{{var}}`.
    Keychain(String),
    /// Reference environment variable `var` (`env://var`); the file gets `{{var}}`.
    EnvRef(String),
    /// Keep the finding but stop reporting it.
    Ignore,
}

/// Scan `root`.
pub fn run(root: &Path) -> Result<Vec<Finding>, String> {
    rigel_secretscan::scan_dir(root).map_err(|e| e.to_string())
}

/// A variable name suggested for a finding: `GITHUB_TOKEN` for `github.token`.
pub fn default_var_name(f: &Finding) -> String {
    let base = f.rule.replace(['.', '-'], "_").to_ascii_uppercase();
    match base.as_str() {
        "AWS_ACCESS_KEY_ID" | "AWS_SECRET_ACCESS_KEY" | "SLACK_TOKEN" | "SLACK_WEBHOOK" => base,
        "JWT" | "AUTHORIZATION_HIGH_ENTROPY" => "AUTH_TOKEN".into(),
        "GITHUB_FINE_GRAINED_PAT" => "GITHUB_TOKEN".into(),
        "STRIPE_LIVE_KEY" | "STRIPE_TEST_KEY" => "STRIPE_KEY".into(),
        _ => base,
    }
}

/// True for a usable variable name.
pub fn valid_var(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Apply `fix` for `finding` under `root`; the secret variable goes into environment `env`
/// (the active one: variables live only in environments, ADR 0030). Returns a one-line
/// summary (no secrets).
pub fn apply(
    store: &dyn SecretStore,
    root: &Path,
    env: Option<&str>,
    finding: &Finding,
    fix: &Fix,
) -> Result<String, String> {
    let var = match fix {
        Fix::Ignore => {
            rigel_secretscan::add_ignore(root, finding).map_err(|e| e.to_string())?;
            return Ok(format!("Ignoring {} in {}", finding.rule, finding.file));
        }
        Fix::Keychain(v) | Fix::EnvRef(v) => v.trim().to_owned(),
    };
    if !valid_var(&var) {
        return Err("Use letters, digits and _ for the variable name".into());
    }
    let rel = Path::new(&finding.file);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("The finding points outside the collection".into());
    }
    let path = root.join(rel);
    let original = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let (updated, secret) = replace_secret(&original, finding, &format!("{{{{{var}}}}}"))
        .ok_or("This kind of secret cannot be replaced automatically; remove it by hand")?;
    std::fs::write(&path, &updated).map_err(|e| e.to_string())?;
    let done = match fix {
        Fix::Keychain(_) => secrets::set_keychain_value(store, root, env, &var, &secret),
        _ => secrets::set_reference(root, env, &var, &format!("env://{var}")),
    };
    if let Err(e) = done {
        // Put the file back: nothing was moved.
        let _ = std::fs::write(&path, original);
        return Err(e);
    }
    Ok(match fix {
        Fix::Keychain(_) => format!("Moved to the keychain as secret variable {{{{{var}}}}}"),
        _ => format!("Now reads {{{{{var}}}}} from env://{var}; set {var} in your environment"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_secrets::{MemoryStore, SecretKey};

    // Built at runtime so this file does not trip secret scanners itself.
    fn token() -> String {
        format!("ghp_{}", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6")
    }

    fn collection(root: &Path) {
        std::fs::write(root.join("rigel.toml"), "name = \"demo\"\n").unwrap();
        // A project with environment `local`: fixes declare their variable there.
        crate::test_project::make(root);
        std::fs::write(
            root.join("a.req.toml"),
            format!(
                "name = \"a\"\nmethod = \"GET\"\nurl = \"https://x.example\"\n\n[[headers]]\nkey = \"X-Token\"\nvalue = \"{}\"\n",
                token()
            ),
        )
        .unwrap();
    }

    #[test]
    fn scan_finds_redacted_and_keychain_fix_removes_the_secret_from_disk() {
        let d = tempfile::tempdir().unwrap();
        collection(d.path());
        let found = run(d.path()).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(!format!("{found:?}").contains(&token()));
        let store = MemoryStore::new();
        let msg = apply(
            &store,
            d.path(),
            Some("local"),
            &found[0],
            &Fix::Keychain(default_var_name(&found[0])),
        )
        .unwrap();
        assert!(!msg.contains(&token()));
        let text = std::fs::read_to_string(d.path().join("a.req.toml")).unwrap();
        assert!(
            text.contains("{{GITHUB_TOKEN}}") && !text.contains(&token()),
            "{text}"
        );
        assert!(run(d.path()).unwrap().is_empty());
        let key = SecretKey::new(
            crate::panels::env::secrets::scope_id(d.path()),
            Some("local"),
            "GITHUB_TOKEN",
        );
        assert_eq!(store.get(&key).unwrap().as_deref(), Some(token().as_str()));
        let env = std::fs::read_to_string(d.path().join("environments/local.toml")).unwrap();
        assert!(
            env.contains("GITHUB_TOKEN") && !env.contains(&token()),
            "{env}"
        );
        // Without an environment nothing changes: the file keeps its value.
        let d3 = tempfile::tempdir().unwrap();
        collection(d3.path());
        let f3 = run(d3.path()).unwrap();
        let fix = Fix::Keychain("GITHUB_TOKEN".into());
        let err = apply(&store, d3.path(), None, &f3[0], &fix).unwrap_err();
        assert!(err.contains("Choose an environment"), "{err}");
        assert_eq!(run(d3.path()).unwrap().len(), 1);
    }

    #[test]
    fn env_ref_fix_and_ignore_and_bad_names() {
        let d = tempfile::tempdir().unwrap();
        collection(d.path());
        let found = run(d.path()).unwrap();
        let store = MemoryStore::new();
        let local = Some("local");
        assert!(
            apply(
                &store,
                d.path(),
                local,
                &found[0],
                &Fix::EnvRef("bad name".into())
            )
            .is_err()
        );
        // A failed fix leaves the file untouched.
        assert_eq!(run(d.path()).unwrap().len(), 1);
        apply(
            &store,
            d.path(),
            local,
            &found[0],
            &Fix::EnvRef("GH".into()),
        )
        .unwrap();
        let env = std::fs::read_to_string(d.path().join("environments/local.toml")).unwrap();
        assert!(env.contains("env://GH"), "{env}");
        assert!(run(d.path()).unwrap().is_empty());

        let d2 = tempfile::tempdir().unwrap();
        collection(d2.path());
        let f2 = run(d2.path()).unwrap();
        apply(&store, d2.path(), local, &f2[0], &Fix::Ignore).unwrap();
        assert!(run(d2.path()).unwrap().is_empty());
        // The secret itself is still in the file: ignore does not remove it.
        assert!(
            std::fs::read_to_string(d2.path().join("a.req.toml"))
                .unwrap()
                .contains(&token())
        );
    }

    #[test]
    fn paths_outside_the_collection_are_refused() {
        let d = tempfile::tempdir().unwrap();
        collection(d.path());
        let mut f = run(d.path()).unwrap().remove(0);
        f.file = "../outside.toml".into();
        let store = MemoryStore::new();
        assert!(
            apply(
                &store,
                d.path(),
                Some("local"),
                &f,
                &Fix::EnvRef("X".into())
            )
            .is_err()
        );
    }
}
