//! `rigel … | head`: when the reader closes the pipe early, rigel exits 141 without a
//! panic message or a crash report (QA P4).
#![cfg(unix)]

mod common;

use std::io::Read;
use std::process::{Command, Stdio};

#[test]
fn closed_stdout_exits_141_quietly() {
    let c = common::Coll::new();
    // Big enough to overflow the pipe buffer (64 KiB) many times over.
    for i in 0..1500 {
        c.req(
            &format!("R{i}"),
            &format!(
                "method = \"GET\"\nurl = \"http://127.0.0.1:9/r{i}?pad={}\"\n",
                "a".repeat(60)
            ),
        );
    }
    let diag = tempfile::tempdir().unwrap();
    for format in ["postman", "curl", "har"] {
        let mut child = rigel_isolated()
            .args(["export", "--format", format])
            .arg(c.path())
            .env("RIGEL_DATA_DIR", diag.path())
            .env("RIGEL_CACHE_DIR", diag.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut first = [0u8; 16];
        child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut first)
            .unwrap();
        drop(child.stdout.take());
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(141), "{format}: {err}");
        assert!(!err.contains("panicked"), "{format}: {err}");
    }
    let reports = diag.path().join("diagnostics");
    let n = std::fs::read_dir(&reports)
        .map(|d| d.flatten().count())
        .unwrap_or(0);
    assert_eq!(n, 0, "no crash report in {}", reports.display());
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
