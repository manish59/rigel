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
