//! Protocol evidence: setup requests, failing early, locks, dry-run reasons, verify.

use std::path::{Path, PathBuf};

use rigel_assure::protocol::{
    EVIDENCE_FILE, Evidence, ManualResult, ProtocolOptions, REPORT_FILE, SUMS_FILE, SignOptions,
    StepResult, run_protocol, sign_step, verify,
};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn opts(root: &Path, out: Option<PathBuf>) -> ProtocolOptions {
    let mut o = ProtocolOptions::new(root, "Ada");
    o.trust = rigel_engine::Trust::Full;
    o.environment = Some("qa".into());
    o.out = out;
    o
}

fn git_available() -> bool {
    let found = std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    tool_present(found, "git")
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

fn git(root: &Path, args: &[&str]) {
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}: {o:?}");
}

fn commit_all(root: &Path) {
    git(root, &["init", "-q"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "p"]);
}

async fn server() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{\"token\":\"abc\"}"))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/data"))
        .and(header("x-token", "abc"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/broken"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&s)
        .await;
    s
}

/// A login (no validation), a validated request that needs the login's token, and a manual
/// step.
fn project(root: &Path, base: &str) {
    write(root, "rigel-project.toml", "name = \"p\"\n");
    write(root, "rigel.toml", "name = \"c\"\n");
    write(
        root,
        "environments/qa.toml",
        &format!("name = \"qa\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"{base}\"\n"),
    );
    write(
        root,
        "requirements.toml",
        "[[requirement]]\nid = \"R1\"\ntext = \"t\"\nrisk = \"low\"\n",
    );
    write(
        root,
        "00-login.req.toml",
        "name = \"A Login\"\nmethod = \"GET\"\nurl = \"{{base_url}}/login\"\n\n\
         [scripts.tests]\ncode = \"pm.collectionVariables.set('token', pm.response.json().token);\"\n",
    );
    write(
        root,
        "01-data.req.toml",
        "name = \"M Data\"\nmethod = \"GET\"\nurl = \"{{base_url}}/data\"\n\n\
         [[headers]]\nkey = \"x-token\"\nvalue = \"{{token}}\"\n\n\
         [scripts.tests]\ncode = \"pm.test('ok', () => pm.response.to.have.status(200));\"\n\n\
         [validation]\nverifies = [\"R1\"]\n",
    );
    write(
        root,
        "02-look.manual.toml",
        "name = \"Z Look\"\ninstructions = \"Look.\"\n\n[validation]\nverifies = [\"R1\"]\n",
    );
}

fn setup(base: &str) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, base);
    (tmp, root)
}

#[tokio::test]
async fn setup_errors_fail_before_any_request() {
    let s = server().await;
    let (tmp, root) = setup(&s.uri());
    // An existing --out is refused before anything is sent.
    let out = tmp.path().join("evidence");
    std::fs::create_dir_all(&out).unwrap();
    let e = run_protocol(opts(&root, Some(out))).await.unwrap_err();
    assert!(e.contains("pick another --out"), "{e}");
    // So is an unknown environment, and no default folder is left behind.
    let mut o = opts(&root, None);
    o.environment = Some("nope".into());
    assert!(
        run_protocol(o)
            .await
            .unwrap_err()
            .contains("no environment")
    );
    assert!(!root.join(".rigel/evidence").exists());
    assert!(s.received_requests().await.unwrap().is_empty());
    // An untrusted project is refused.
    let mut o = ProtocolOptions::new(&root, "Ada");
    o.environment = Some("qa".into());
    assert!(run_protocol(o).await.unwrap_err().contains("not trusted"));
}

#[tokio::test]
async fn setup_requests_run_and_are_listed() {
    let s = server().await;
    let (tmp, root) = setup(&s.uri());
    let out = tmp.path().join("ev");
    let r = run_protocol(opts(&root, Some(out.clone()))).await.unwrap();
    let ev = &r.evidence;
    let data = ev
        .steps
        .iter()
        .find(|s| s.path == "01-data.req.toml")
        .unwrap();
    assert_eq!(data.result, StepResult::Pass, "{data:?}");
    assert_eq!(
        ev.steps.len(),
        2,
        "only validated and manual items are steps"
    );
    assert_eq!(ev.setup.len(), 1);
    assert_eq!(ev.setup[0].path, "00-login.req.toml");
    assert_eq!(ev.setup[0].status, "pass");
    assert!(ev.ok() && ev.pending() == 1);
    let html = std::fs::read_to_string(out.join(REPORT_FILE)).unwrap();
    assert!(html.contains("Setup steps") && html.contains("00-login.req.toml"));
    assert!(html.contains("Content-Security-Policy"));
    assert!(html.contains("INCOMPLETE: 1 manual step(s) pending"));

    // A failing setup item is a deviation of its own kind.
    write(
        &root,
        "03-broken.req.toml",
        "name = \"B Broken\"\nmethod = \"GET\"\nurl = \"{{base_url}}/broken\"\n\n\
         [scripts.tests]\ncode = \"pm.test('ok', () => pm.response.to.have.status(200));\"\n",
    );
    let r = run_protocol(opts(&root, Some(tmp.path().join("ev2"))))
        .await
        .unwrap();
    assert_eq!(r.evidence.deviations.len(), 1);
    assert_eq!(r.evidence.deviations[0].kind, "setup-failed");
}

#[tokio::test]
async fn not_run_steps_are_deviations_pending_is_not() {
    let s = server().await;
    let (tmp, root) = setup(&s.uri());
    let r = run_protocol(opts(&root, Some(tmp.path().join("ev"))))
        .await
        .unwrap();
    let mut ev = r.evidence;
    assert!(ev.ok() && ev.pending() == 1);
    let d = ev
        .steps
        .iter_mut()
        .find(|s| s.path == "01-data.req.toml")
        .unwrap();
    d.result = StepResult::Skipped;
    ev.refresh();
    assert_eq!(ev.deviations.len(), 1);
    assert_eq!(ev.deviations[0].kind, "not-run");
}

#[tokio::test]
async fn lock_serializes_signatures() {
    let s = server().await;
    let (tmp, root) = setup(&s.uri());
    let out = tmp.path().join("ev");
    run_protocol(opts(&root, Some(out.clone()))).await.unwrap();
    let sign = |dir: &Path| {
        sign_step(
            dir,
            SignOptions {
                step: "02-look.manual.toml".into(),
                result: ManualResult::Pass,
                tester: "T".into(),
                comment: None,
                screenshot: None,
            },
        )
    };
    // A held lock refuses the change.
    std::fs::write(out.join(".lock"), "").unwrap();
    assert!(sign(&out).unwrap_err().contains("in progress"));
    std::fs::remove_file(out.join(".lock")).unwrap();
    // Two signers at once: exactly one wins, the folder stays valid, no lock is left.
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let d = out.clone();
            std::thread::spawn(move || sign(&d))
        })
        .collect();
    let oks = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(Result::is_ok)
        .count();
    assert_eq!(oks, 1);
    assert!(verify(&out).unwrap().ok());
    assert!(!out.join(".lock").exists());
}

#[tokio::test]
async fn screenshots_keep_their_index_name() {
    let s = server().await;
    let (tmp, root) = setup(&s.uri());
    let out = tmp.path().join("ev");
    run_protocol(opts(&root, Some(out.clone()))).await.unwrap();
    let shot = tmp.path().join("a.PNG");
    std::fs::write(&shot, b"x").unwrap();
    let ev = sign_step(
        &out,
        SignOptions {
            step: "02-look.manual.toml".into(),
            result: ManualResult::Fail,
            tester: "T".into(),
            comment: None,
            screenshot: Some(shot),
        },
    )
    .unwrap();
    let rel = ev.steps[1]
        .manual
        .as_ref()
        .unwrap()
        .screenshot
        .clone()
        .unwrap();
    assert_eq!(rel, "screenshots/02-02-look-manual-toml.png");
    assert!(out.join(&rel).is_file());
    assert!(
        !out.join("screenshots").read_dir().unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp"))
    );
    assert!(verify(&out).unwrap().ok());
}

#[tokio::test]
async fn personal_overlay_and_policy_file_are_recorded() {
    if !git_available() {
        return;
    }
    let s = server().await;
    let (tmp, root) = setup(&s.uri());
    write(&root, ".gitignore", ".rigel/\nenvironments/.local/\n");
    write(&root, ".rigel/policy.toml", "# policy\n");
    write(
        &root,
        "environments/.local/qa.toml",
        "name = \"qa\"\n\n[[variables]]\nkey = \"extra\"\nvalue = \"1\"\n",
    );
    commit_all(&root);
    let out = tmp.path().join("ev");
    let ev = run_protocol(opts(&root, Some(out.clone())))
        .await
        .unwrap()
        .evidence;
    assert!(ev.clean_tree && ev.personal_overlay && ev.dry_run);
    assert_eq!(
        ev.dry_run_reason.as_deref(),
        Some("personal environment overlay applied")
    );
    let pf = ev.policy_file.as_ref().unwrap();
    assert_eq!(pf.path, ".rigel/policy.toml");
    assert_eq!(pf.sha256.len(), 64);
    let html = std::fs::read_to_string(out.join(REPORT_FILE)).unwrap();
    assert!(html.contains("NOT EVIDENCE (personal environment overlay applied)"));
}

#[tokio::test]
async fn dry_run_reasons_name_the_cause() {
    let s = server().await;
    let (tmp, root) = setup(&s.uri());
    let out = tmp.path().join("ev");
    let ev = run_protocol(opts(&root, Some(out.clone())))
        .await
        .unwrap()
        .evidence;
    let reason = ev.dry_run_reason.clone().unwrap();
    assert!(
        reason == "not a git repository" || reason == "git not installed",
        "{reason}"
    );
    let html = std::fs::read_to_string(out.join(REPORT_FILE)).unwrap();
    assert!(html.contains(&format!("NOT EVIDENCE ({reason})")));
    if git_available() {
        commit_all(&root);
        // An untracked file inside a new folder counts (--untracked-files=all).
        write(&root, "untracked/new.txt", "x");
        let ev = run_protocol(opts(&root, Some(tmp.path().join("ev2"))))
            .await
            .unwrap()
            .evidence;
        assert_eq!(ev.dry_run_reason.as_deref(), Some("uncommitted changes"));
    }
}

#[tokio::test]
async fn verify_flags_missing_core_files_and_symlinks() {
    let s = server().await;
    let (tmp, root) = setup(&s.uri());
    let out = tmp.path().join("ev");
    let r = run_protocol(opts(&root, Some(out.clone()))).await.unwrap();
    let v = verify(&out).unwrap();
    assert!(v.ok());
    assert_eq!(v.fingerprint, r.fingerprint);
    assert_eq!(v.fingerprint.len(), 64);
    assert!(v.to_text().contains("fingerprint: "));
    // A manifest that leaves out the log is not enough.
    let sums = std::fs::read_to_string(out.join(SUMS_FILE)).unwrap();
    let cut: String = sums
        .lines()
        .filter(|l| !l.ends_with("  log.jsonl"))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(out.join(SUMS_FILE), cut).unwrap();
    let v = verify(&out).unwrap();
    assert!(!v.ok());
    assert!(v.missing.iter().any(|m| m.starts_with("log.jsonl")));
    // ':' in a listed path is refused.
    std::fs::write(
        out.join(SUMS_FILE),
        format!("{sums}{}  C:evil\n", "0".repeat(64)),
    )
    .unwrap();
    assert!(verify(&out).is_err());
    std::fs::write(out.join(SUMS_FILE), &sums).unwrap();
    assert!(verify(&out).unwrap().ok());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/hosts", out.join("link.txt")).unwrap();
        let v = verify(&out).unwrap();
        assert_eq!(v.unsafe_entries, vec!["link.txt".to_owned()]);
        assert!(!v.ok());
    }
    let _: Evidence =
        serde_json::from_str(&std::fs::read_to_string(out.join(EVIDENCE_FILE)).unwrap()).unwrap();
}

#[tokio::test]
async fn default_folders_are_unique() {
    let s = server().await;
    let (_tmp, root) = setup(&s.uri());
    let a = run_protocol(opts(&root, None)).await.unwrap().dir;
    let b = run_protocol(opts(&root, None)).await.unwrap().dir;
    assert_ne!(a, b);
    assert!(a.starts_with(root.join(".rigel/evidence")));
}
