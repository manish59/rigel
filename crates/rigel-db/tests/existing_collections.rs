//! ADR 0027 is backward compatible: every connection file shipped in `examples/`,
//! `templates/` and `testenv/` resolves exactly as it did before per-environment sections
//! existed, in every environment of its collection and with none.

use std::path::{Path, PathBuf};

use rigel_db::{ConnectionConfig, list_connections};
use rigel_model::connection::{self, Availability, Family};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every directory under `examples/`, `templates/` and `testenv/` that holds a connection
/// folder (a collection root).
fn collections() -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if depth > 4 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.filter_map(Result::ok) {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if depth > 0 && ["databases", "messaging", "storage", "observability"].contains(&name) {
                if !out.contains(&dir.to_path_buf()) {
                    out.push(dir.to_path_buf());
                }
            } else if !name.starts_with('.') && name != "target" {
                walk(&p, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    for top in ["examples", "templates", "testenv"] {
        walk(&repo().join(top), 0, &mut out);
    }
    out.sort();
    out
}

/// Environment names of a collection (`environments/*.toml` file stems and names).
fn env_names(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root.join("environments"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|e| {
            let p = e.path();
            (p.extension()? == "toml").then_some(())?;
            Some(
                rigel_model::fs::load_environment(&p)
                    .map(|e| e.name)
                    .unwrap_or_else(|_| p.file_stem().unwrap().to_string_lossy().into_owned()),
            )
        })
        .collect();
    v.extend(["dev".to_owned(), "prod".to_owned(), "staging".to_owned()]);
    v
}

/// The rule before ADR 0027: only the `environments` tag decided.
fn old_available(tags: &[String], env: Option<&str>) -> bool {
    tags.is_empty() || env.is_none_or(|e| tags.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

#[test]
fn every_shipped_collection_resolves_as_before() {
    let roots = collections();
    assert!(
        roots.len() >= 8,
        "expected the example, template and testenv collections, found {roots:?}"
    );
    let mut checked = 0;
    for root in &roots {
        let envs = env_names(root);
        let candidates: Vec<Option<&str>> = std::iter::once(None)
            .chain(envs.iter().map(|e| Some(e.as_str())))
            .collect();
        // Databases.
        let dbs = list_connections(root)
            .unwrap_or_else(|e| panic!("{}: databases/ no longer loads: {e}", root.display()));
        for (name, cfg) in &dbs {
            assert!(cfg.env.is_empty(), "{name}: shipped files have no sections");
            for env in &candidates {
                let eff: ConnectionConfig = cfg.for_env(*env).unwrap();
                assert_eq!(&eff, cfg, "{}: {name} in {env:?}", root.display());
                assert_eq!(
                    &cfg.effective(*env, true).unwrap(),
                    cfg,
                    "{name}: prod rule"
                );
                assert_eq!(
                    cfg.available_in(*env),
                    old_available(&cfg.environments, *env),
                    "{}: {name} in {env:?}",
                    root.display()
                );
                checked += 1;
            }
        }
        // Messaging, storage, observability.
        for family in Family::ALL {
            for info in connection::list(root, family) {
                assert!(
                    info.error.is_none(),
                    "{}: {} no longer loads: {:?}",
                    root.display(),
                    info.name,
                    info.error
                );
                let (_, t) = connection::load(root, family, &info.name).unwrap();
                for env in &candidates {
                    assert_eq!(connection::overlay(&t, *env), t, "{}", info.name);
                    let want = if old_available(&info.environments, *env) {
                        Availability::Ready
                    } else {
                        Availability::NotListed
                    };
                    assert_eq!(info.availability(*env), want, "{} in {env:?}", info.name);
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 50, "only {checked} checks ran");
}
