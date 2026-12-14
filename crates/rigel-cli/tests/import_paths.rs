//! `rigel import` on files with relative `$ref`s and on Bruno directories.

use std::path::PathBuf;
use std::process::Command;

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../rigel-import/tests/fixtures")
        .join(rel)
}

fn import(input: &PathBuf, out: &std::path::Path) -> std::process::Output {
    rigel_isolated()
        .arg("import")
        .arg(input)
        .arg(out)
        .output()
        .unwrap()
}

#[test]
fn openapi_file_resolves_relative_refs() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("c");
    let res = import(&fixture("openapi/multi/main.yaml"), &out);
    assert!(res.status.success(), "{res:?}");
    assert!(
        !String::from_utf8_lossy(&res.stderr).contains("needs a file path"),
        "{res:?}"
    );
    let c = rigel_model::fs::load_collection(&out).unwrap();
    let post = c
        .flatten()
        .into_iter()
        .find(|(_, r)| r.request.name == "POST /pets")
        .unwrap()
        .1;
    let rigel_model::Body::Json { text } = &post.request.body else {
        panic!("json body")
    };
    assert!(text.contains("dogs"), "{text}");
}

#[test]
fn bruno_directory_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("c");
    let res = import(&fixture("bruno/shop"), &out);
    assert!(res.status.success(), "{res:?}");
    let c = rigel_model::fs::load_collection(&out).unwrap();
    assert_eq!(c.meta.name, "Shop (Bruno)");
    assert!(!c.flatten().is_empty());
}

#[test]
fn directory_with_other_format_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let res = rigel_isolated()
        .args(["import", "--format", "postman"])
        .arg(fixture("bruno/shop"))
        .arg(dir.path().join("c"))
        .output()
        .unwrap();
    assert!(!res.status.success());
}

/// `rigel import <postman export> --into <dir>`: a project (ADR 0030) with one collection
/// folder per collection under `collections/`, one shared `environments/` folder holding
/// the collection variables and globals, nothing overwritten.
#[test]
fn postman_export_into_a_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let into = dir.path().join("ws");
    std::fs::create_dir_all(into.join("collections/shop-api")).unwrap();
    let res = rigel_isolated()
        .arg("import")
        .arg(fixture("postman-export"))
        .arg("--into")
        .arg(&into)
        .output()
        .unwrap();
    assert!(res.status.success(), "{res:?}");
    let out = String::from_utf8_lossy(&res.stdout);
    assert!(
        out.contains("Imported 3 collection(s), 6 request(s)"),
        "{out}"
    );
    assert!(into.join(rigel_model::project::PROJECT_FILE).is_file());
    let shop = rigel_model::fs::load_collection(&into.join("collections/shop-api-2")).unwrap();
    assert_eq!(shop.meta.name, "Shop API");
    let envs: Vec<&str> = shop.environments.iter().map(|e| e.name.as_str()).collect();
    assert!(
        envs.contains(&"Shop local") && envs.contains(&"Staging"),
        "{envs:?}"
    );
    for e in &shop.environments {
        assert!(e.variables.iter().any(|v| v.key == "tenant"), "{}", e.name);
    }
    // Every collection of the project sees the same environments.
    let billing = rigel_model::fs::load_collection(&into.join("collections/billing-api")).unwrap();
    assert_eq!(billing.environments.len(), shop.environments.len());
    assert!(into.join("collections/health-checks/rigel.toml").is_file());
    assert!(
        std::fs::read_dir(into.join("collections/shop-api"))
            .unwrap()
            .next()
            .is_none(),
        "an existing folder is never written into"
    );
    // Without an output directory or --into: a usage error.
    let res = rigel_isolated()
        .arg("import")
        .arg(fixture("postman-export"))
        .output()
        .unwrap();
    assert!(!res.status.success());
}

/// `rigel export` never writes a credential, in any format (ADR 0029).
#[test]
fn export_never_writes_credentials() {
    let t = tempfile::tempdir().unwrap();
    let c = t.path().join("c");
    std::fs::create_dir_all(c.join("environments")).unwrap();
    std::fs::write(c.join("rigel.toml"), "name = \"C\"\nformat = 1\n").unwrap();
    std::fs::write(
        c.join("login.req.toml"),
        "name = \"Login\"\nseq = 1\nmethod = \"POST\"\nurl = \"{{base}}/login\"\n\n[auth]\ntype = \"basic\"\nusername = \"cli-alice\"\npassword = \"cli-s3cr3t\"\n",
    )
    .unwrap();
    std::fs::write(
        c.join("environments/dev.toml"),
        "name = \"dev\"\n\n[[variables]]\nkey = \"api_token\"\nvalue = \"cli-tok-9\"\n",
    )
    .unwrap();
    rigel_model::project::create_project(&c, "C").unwrap();
    for (format, env) in [
        ("postman", None),
        ("insomnia", None),
        ("openapi", None),
        ("openapi-yaml", None),
        ("har", None),
        ("curl", Some("dev")),
        ("postman-env", Some("dev")),
    ] {
        let mut cmd = rigel_isolated();
        cmd.arg("export").arg(&c).arg("--format").arg(format);
        if let Some(e) = env {
            cmd.arg("--env").arg(e);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{format}: {out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        for s in ["cli-alice", "cli-s3cr3t", "cli-tok-9"] {
            assert!(!text.contains(s), "{format} export holds {s}");
        }
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("secrets are left blank"),
            "{format}: the blanked secrets are reported"
        );
    }
}

/// `rigel import` outside a project: the folder becomes a project whose green `local`
/// environment takes `base_url` from the Postman `baseUrl` variable (ADR 0033); into a
/// project root, the import lands in `collections/` and existing environments are kept.
#[test]
fn import_makes_a_project_with_local_and_lands_in_collections_of_a_project() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("shop");
    let res = import(&fixture("postman/v21.json"), &out);
    assert!(res.status.success(), "{res:?}");
    assert!(out.join(rigel_model::project::PROJECT_FILE).is_file());
    let local = rigel_model::fs::load_environment(&out.join("environments/local.toml")).unwrap();
    assert_eq!(local.color.as_deref(), Some("green"));
    let base = local
        .variables
        .iter()
        .find(|v| v.key == "base_url")
        .unwrap();
    assert_eq!(base.value, "https://api.example.com");

    // A project root with its own environment: into collections/, `staging` kept, no `local`.
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(proj.join("environments")).unwrap();
    std::fs::write(
        proj.join("environments/staging.toml"),
        "name = \"staging\"\n",
    )
    .unwrap();
    rigel_model::project::create_project(&proj, "Proj").unwrap();
    let res = import(&fixture("postman/v21.json"), &proj);
    assert!(res.status.success(), "{res:?}");
    let stdout = String::from_utf8_lossy(&res.stdout);
    assert!(stdout.contains("collections"), "{stdout}");
    assert!(proj.join("collections/shop-api/rigel.toml").is_file());
    assert!(!proj.join("environments/local.toml").exists());
    assert!(proj.join("environments/staging.toml").is_file());
}

/// `rigel` with config, data and cache directories of this test process only, so tests never
/// write to the developer's trust store, history or vault (RIGEL-AUDIT-053).
fn rigel_isolated() -> Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"));
    c
}
