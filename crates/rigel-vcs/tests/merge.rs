use std::path::Path;
use std::process::Command;

use rigel_vcs::{MergeOutcome, Repo, Resolution, VcsError};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn have_git() -> bool {
    tool_present(Command::new("git").arg("--version").output().is_ok(), "git")
}

/// Whether `tool` can run (`found`). A missing tool fails the test when `RIGEL_REQUIRE_TOOLS`
/// names it (CI lists the tools its runners have); otherwise it prints a skip note that
/// `cargo test` shows, so a missing tool is never a silent pass (RIGEL-AUDIT-056).
fn tool_present(found: bool, tool: &str) -> bool {
    if found {
        return true;
    }
    let required = std::env::var("RIGEL_REQUIRE_TOOLS").unwrap_or_default();
    assert!(
        !required.split([' ', ',']).any(|t| t == tool),
        "{tool} is not installed, but RIGEL_REQUIRE_TOOLS lists it"
    );
    // Straight to the stderr handle: libtest hides `eprintln!` output of passing tests.
    use std::io::Write as _;
    let _ = writeln!(
        std::io::stderr(),
        "SKIPPED, not run: {tool} is not installed"
    );
    false
}

const REQ: &str = "name = \"List\"\nseq = 1\nmethod = \"GET\"\nurl = \"/a\"\n";

/// A repo on `main` with one request, one environment and a README, plus a `feature` branch.
fn setup() -> (tempfile::TempDir, Repo) {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    git(d, &["init", "-q", "-b", "main"]);
    git(d, &["config", "user.name", "T"]);
    git(d, &["config", "user.email", "t@example.com"]);
    git(d, &["config", "commit.gpgsign", "false"]);
    std::fs::write(d.join("rigel.toml"), "name = \"api\"\nformat = 1\n").unwrap();
    std::fs::write(d.join("list.req.toml"), REQ).unwrap();
    std::fs::write(d.join("README.md"), "hello\n").unwrap();
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "base"]);
    git(d, &["branch", "feature"]);
    let repo = Repo::open(d).unwrap();
    (tmp, repo)
}

fn commit_on(d: &Path, branch: &str, file: &str, content: &str) {
    git(d, &["switch", "-q", branch]);
    std::fs::write(d.join(file), content).unwrap();
    git(
        d,
        &["commit", "-q", "-am", &format!("edit {file} on {branch}")],
    );
}

#[test]
fn disjoint_field_edits_merge_without_conflicts() {
    if !have_git() {
        return;
    }
    let (tmp, repo) = setup();
    let d = tmp.path();
    // Adjacent lines: git's own text merge conflicts, the semantic merge does not.
    commit_on(
        d,
        "feature",
        "list.req.toml",
        "name = \"List\"\nseq = 1\nmethod = \"POST\"\nurl = \"/a\"\n",
    );
    commit_on(
        d,
        "main",
        "list.req.toml",
        "name = \"List\"\nseq = 1\nmethod = \"GET\"\nurl = \"/b\"\n",
    );
    match repo.merge("feature").unwrap() {
        MergeOutcome::Merged { auto_resolved, .. } => {
            assert_eq!(auto_resolved, ["list.req.toml"]);
        }
        other => panic!("{other:?}"),
    }
    let text = std::fs::read_to_string(d.join("list.req.toml")).unwrap();
    assert!(
        text.contains("method = \"POST\"") && text.contains("url = \"/b\""),
        "{text}"
    );
    assert!(!repo.merge_in_progress());
}

#[test]
fn same_field_conflict_is_reported_and_resolved_per_field() {
    if !have_git() {
        return;
    }
    let (tmp, repo) = setup();
    let d = tmp.path();
    let req = |url: &str, h: &str| {
        format!(
            "name = \"List\"\nseq = 1\nmethod = \"GET\"\nurl = \"{url}\"\n\n[[headers]]\nkey = \"X\"\nvalue = \"{h}\"\n"
        )
    };
    commit_on(d, "feature", "list.req.toml", &req("/theirs", "t"));
    commit_on(d, "main", "list.req.toml", &req("/ours", "o"));
    let MergeOutcome::Conflicted { conflicts, .. } = repo.merge("feature").unwrap() else {
        panic!("expected conflicts");
    };
    let fields: Vec<&str> = conflicts.iter().map(|c| c.field.as_str()).collect();
    assert_eq!(fields, ["headers[X].value", "url"]);
    let url = conflicts.iter().find(|c| c.field == "url").unwrap();
    assert_eq!(url.base.as_ref().unwrap(), "/a");
    assert_eq!(url.ours.as_ref().unwrap(), "/ours");
    assert_eq!(url.theirs.as_ref().unwrap(), "/theirs");
    assert!(repo.merge_in_progress());
    assert!(repo.merge_continue().is_err());

    let r = repo
        .resolve_conflict("list.req.toml", "url", Resolution::Theirs)
        .unwrap();
    assert!(!r.file_resolved);
    assert_eq!(r.remaining.len(), 1);
    assert_eq!(repo.conflicts().unwrap().len(), 1);

    // Header X was added on both sides with different values: write a custom one.
    let custom = serde_json::json!("mine");
    let r = repo
        .resolve_conflict(
            "list.req.toml",
            "headers[X].value",
            Resolution::Custom(custom),
        )
        .unwrap();
    assert!(r.file_resolved && r.merge_ready);
    let text = std::fs::read_to_string(d.join("list.req.toml")).unwrap();
    assert!(
        text.contains("url = \"/theirs\"") && text.contains("mine"),
        "{text}"
    );

    repo.merge_continue().unwrap();
    assert!(!repo.merge_in_progress());
    assert!(repo.status().unwrap().is_clean());
}

#[test]
fn text_files_fall_back_to_whole_file_conflicts() {
    if !have_git() {
        return;
    }
    let (tmp, repo) = setup();
    let d = tmp.path();
    commit_on(d, "feature", "README.md", "theirs\n");
    commit_on(d, "main", "README.md", "ours\n");
    let MergeOutcome::Conflicted { conflicts, .. } = repo.merge("feature").unwrap() else {
        panic!("expected conflicts");
    };
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].field, "");
    assert_eq!(conflicts[0].theirs.as_ref().unwrap(), "theirs\n");
    let r = repo
        .resolve_conflict("README.md", "", Resolution::Theirs)
        .unwrap();
    assert!(r.merge_ready);
    repo.merge_continue().unwrap();
    // Line endings follow the platform's git settings (CRLF with autocrlf on Windows).
    assert_eq!(
        std::fs::read_to_string(d.join("README.md"))
            .unwrap()
            .replace("\r\n", "\n"),
        "theirs\n"
    );
}

#[test]
fn abort_restores_the_tree_and_bad_fields_are_rejected() {
    if !have_git() {
        return;
    }
    let (tmp, repo) = setup();
    let d = tmp.path();
    commit_on(d, "feature", "list.req.toml", &REQ.replace("/a", "/t"));
    commit_on(d, "main", "list.req.toml", &REQ.replace("/a", "/o"));
    assert!(matches!(
        repo.merge("feature").unwrap(),
        MergeOutcome::Conflicted { .. }
    ));
    let err = repo
        .resolve_conflict("list.req.toml", "nope", Resolution::Ours)
        .unwrap_err();
    assert!(matches!(err, VcsError::Invalid { .. }), "{err}");
    repo.merge_abort().unwrap();
    assert!(!repo.merge_in_progress());
    assert!(
        std::fs::read_to_string(d.join("list.req.toml"))
            .unwrap()
            .contains("/o")
    );
}

#[test]
fn fast_forward_and_up_to_date() {
    if !have_git() {
        return;
    }
    let (tmp, repo) = setup();
    let d = tmp.path();
    assert_eq!(repo.merge("feature").unwrap(), MergeOutcome::UpToDate);
    commit_on(d, "feature", "README.md", "more\n");
    git(d, &["switch", "-q", "main"]);
    assert!(matches!(
        repo.merge("feature").unwrap(),
        MergeOutcome::Merged { .. }
    ));
    assert!(repo.merge("--evil").is_err());
}

#[test]
fn pull_merge_conflicts_against_the_upstream() {
    if !have_git() {
        return;
    }
    let (tmp, repo) = setup();
    let d = tmp.path();
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    git(
        d,
        &["remote", "add", "origin", origin.path().to_str().unwrap()],
    );
    git(d, &["push", "-q", "-u", "origin", "main"]);
    // Someone else pushes a change to the same field.
    let other = tempfile::tempdir().unwrap();
    git(
        other.path(),
        &["clone", "-q", origin.path().to_str().unwrap(), "."],
    );
    git(other.path(), &["config", "user.name", "O"]);
    git(other.path(), &["config", "user.email", "o@example.com"]);
    std::fs::write(
        other.path().join("list.req.toml"),
        REQ.replace("/a", "/remote"),
    )
    .unwrap();
    git(other.path(), &["commit", "-q", "-am", "remote"]);
    git(other.path(), &["push", "-q"]);
    std::fs::write(d.join("list.req.toml"), REQ.replace("/a", "/local")).unwrap();
    git(d, &["commit", "-q", "-am", "local"]);
    let MergeOutcome::Conflicted { conflicts, .. } = repo.pull_merge().unwrap() else {
        panic!("expected conflicts");
    };
    assert_eq!(conflicts[0].field, "url");
    assert_eq!(conflicts[0].theirs.as_ref().unwrap(), "/remote");
}
