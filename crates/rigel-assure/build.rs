//! Records the git commit Rigel was built from (`RIGEL_GIT_COMMIT`), for the evidence's
//! `tool_build` (RIGEL-AUDIT-029). Same rules as `rigel-diag`: a release pipeline may set
//! `RIGEL_GIT_COMMIT` itself; otherwise `git` is asked; without git the commit is "unknown".

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn main() {
    println!("cargo:rerun-if-env-changed=RIGEL_GIT_COMMIT");
    let commit = std::env::var("RIGEL_GIT_COMMIT")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| git(&["rev-parse", "--short=10", "HEAD"]))
        .unwrap_or_else(|| "unknown".into());
    // Rebuild when HEAD moves (a commit appends to logs/HEAD; a checkout rewrites HEAD).
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        for f in ["HEAD", "logs/HEAD"] {
            let p = std::path::Path::new(&dir).join(f);
            if p.exists() {
                println!("cargo:rerun-if-changed={}", p.display());
            }
        }
    }
    println!("cargo:rustc-env=RIGEL_GIT_COMMIT={commit}");
}
