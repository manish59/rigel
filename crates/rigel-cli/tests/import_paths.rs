//! `rigel import` on files with relative `$ref`s and on Bruno directories.

use std::path::PathBuf;
use std::process::Command;

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../rigel-import/tests/fixtures")
        .join(rel)
}

fn import(input: &PathBuf, out: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_rigel"))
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
    let res = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(["import", "--format", "postman"])
        .arg(fixture("bruno/shop"))
        .arg(dir.path().join("c"))
        .output()
        .unwrap();
    assert!(!res.status.success());
}

/// `rigel import <postman export> --into <dir>`: one collection folder per collection,
/// environments attached to the collections that use them, globals copied, nothing
/// overwritten.
#[test]
fn postman_export_into_a_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let into = dir.path().join("ws");
    std::fs::create_dir_all(into.join("shop-api")).unwrap();
    let res = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .arg("import")
        .arg(fixture("postman-export"))
        .arg("--into")
        .arg(&into)
        .output()
        .unwrap();
    assert!(res.status.success(), "{res:?}");
    let out = String::from_utf8_lossy(&res.stdout);
    assert!(out.contains("Imported 3 collection(s), 6 request(s)"), "{out}");
    let shop = rigel_model::fs::load_collection(&into.join("shop-api-2")).unwrap();
    assert_eq!(shop.meta.name, "Shop API");
    let envs: Vec<&str> = shop.environments.iter().map(|e| e.name.as_str()).collect();
    assert!(
        envs.contains(&"Shop local") && envs.contains(&"Staging"),
        "{envs:?}"
    );
    assert!(shop.meta.variables.iter().any(|v| v.key == "tenant"));
    let billing = rigel_model::fs::load_collection(&into.join("billing-api")).unwrap();
    assert_eq!(
        billing
            .environments
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["Staging"]
    );
    assert!(into.join("health-checks/rigel.toml").is_file());
    assert!(
        std::fs::read_dir(into.join("shop-api"))
            .unwrap()
            .next()
            .is_none(),
        "an existing folder is never written into"
    );
    // Without an output directory or --into: a usage error.
    let res = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .arg("import")
        .arg(fixture("postman-export"))
        .output()
        .unwrap();
    assert!(!res.status.success());
}
