//! `rigel scan secrets <dir>`: findings with file and line, redacted, exit code by severity.

use std::process::{Command, Output};

fn rigel(args: &[&str]) -> Output {
    rigel_isolated().args(args).output().unwrap()
}

#[test]
fn finds_secrets_redacts_them_and_sets_the_exit_code() {
    let d = tempfile::tempdir().unwrap();
    // Built at run time so this file is not itself a finding.
    let aws = format!("AKIA{}", "QYLPMN5HHHFPZAM2");
    std::fs::write(
        d.path().join("prod.env.toml"),
        format!("name = \"prod\"\n\n[[variables]]\nkey = \"aws\"\nvalue = \"{aws}\"\n"),
    )
    .unwrap();
    std::fs::write(
        d.path().join("req.toml"),
        "Authorization = \"Bearer {{token}}\"\n",
    )
    .unwrap();
    let dir = d.path().to_str().unwrap();

    let o = rigel(&["scan", "secrets", dir]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("prod.env.toml:5:"), "{out}");
    assert!(out.contains("aws.access_key_id"), "{out}");
    assert!(!out.contains(&aws), "the secret is never printed");
    assert!(!out.contains("req.toml"), "placeholders are not findings");

    let o = rigel(&["scan", "secrets", dir, "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(v["data"]["findings"][0]["line"], 5);
    assert!(!String::from_utf8_lossy(&o.stdout).contains(&aws));

    // Below the threshold the run passes.
    std::fs::write(
        d.path().join("prod.env.toml"),
        format!("k = \"{}{}\"\n", "sk_test_", "4eC39HqLyjWDarjtT1zdp7dc"),
    )
    .unwrap();
    let o = rigel(&["scan", "secrets", dir, "--fail-on", "high"]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    let o = rigel(&["scan", "secrets", dir]);
    assert_eq!(o.status.code(), Some(1));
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
