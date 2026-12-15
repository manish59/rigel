//! Regression tests for the 1.0 audit findings on protocol evidence (RIGEL-AUDIT-024..029,
//! 060). Wiremock only, no network.

use std::path::{Path, PathBuf};

use rigel_assure::protocol::{
    EVIDENCE_FILE, ProtocolOptions, REPORT_FILE, SUMS_FILE, StepResult, run_protocol, verify,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

async fn server() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ok"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&s)
        .await;
    s
}

const CHECK_200: &str = "[scripts.tests]\ncode = \"pm.test('status is 200', () => pm.response.to.have.status(200));\"\n";

/// Two requirements; `a/01-ok` verifies REQ-1 with a check, `b/02-ok` verifies REQ-2.
fn project(root: &Path, base: &str) {
    write(root, "rigel-project.toml", "name = \"audit\"\n");
    write(root, "rigel.toml", "name = \"c\"\n");
    write(
        root,
        "environments/qa.toml",
        &format!("name = \"qa\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"{base}\"\n"),
    );
    write(
        root,
        "requirements.toml",
        "[[requirement]]\nid = \"REQ-1\"\ntext = \"One.\"\nrisk = \"low\"\n\n\
         [[requirement]]\nid = \"REQ-2\"\ntext = \"Two.\"\nrisk = \"low\"\n",
    );
    write(
        root,
        "a/01-ok.req.toml",
        &format!(
            "name = \"Ok\"\nmethod = \"GET\"\nurl = \"{{{{base_url}}}}/ok\"\n\n{CHECK_200}\n\
             [validation]\nverifies = [\"REQ-1\"]\nexpected = \"200\"\n"
        ),
    );
    write(
        root,
        "b/02-ok.req.toml",
        &format!(
            "name = \"Ok too\"\nmethod = \"GET\"\nurl = \"{{{{base_url}}}}/ok\"\n\n{CHECK_200}\n\
             [validation]\nverifies = [\"REQ-2\"]\nexpected = \"200\"\n"
        ),
    );
}

fn opts(root: &Path, out: PathBuf) -> ProtocolOptions {
    let mut o = ProtocolOptions::new(root, "Ada");
    o.trust = rigel_engine::Trust::Full;
    o.environment = Some("qa".into());
    o.out = Some(out);
    o
}

fn json(dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join(EVIDENCE_FILE)).unwrap()).unwrap()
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

/// RIGEL-AUDIT-024: deleting a capture together with its manifest line must not verify.
#[tokio::test]
async fn capture_deleted_with_its_manifest_line_is_missing() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("ev");
    let r = run_protocol(opts(&root, out.clone())).await.unwrap();
    let cap = r.evidence.steps[0].captures[0].clone();
    assert!(verify(&out).unwrap().ok());
    std::fs::remove_file(out.join(&cap)).unwrap();
    let sums: String = std::fs::read_to_string(out.join(SUMS_FILE))
        .unwrap()
        .lines()
        .filter(|l| !l.ends_with(&format!("  {cap}")))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(out.join(SUMS_FILE), sums).unwrap();
    let v = verify(&out).unwrap();
    assert!(!v.ok(), "a deleted capture verified: {}", v.to_text());
    assert!(v.missing.iter().any(|m| m.starts_with(&cap)), "{v:?}");
}

/// RIGEL-AUDIT-025: a validation step with no executable check never passes.
#[tokio::test]
async fn step_without_a_check_is_a_deviation() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    // The expected text says 200, the server answers 404, and nothing compares them.
    write(
        &root,
        "b/02-ok.req.toml",
        "name = \"No check\"\nmethod = \"GET\"\nurl = \"{{base_url}}/missing\"\n\n\
         [validation]\nverifies = [\"REQ-2\"]\nexpected = \"HTTP 200 with the order list.\"\n",
    );
    let out = tmp.path().join("ev");
    let r = run_protocol(opts(&root, out.clone())).await.unwrap();
    let step = r
        .evidence
        .steps
        .iter()
        .find(|s| s.path == "b/02-ok.req.toml")
        .unwrap();
    assert_ne!(step.result, StepResult::Pass, "{}", step.actual);
    assert!(
        r.evidence
            .deviations
            .iter()
            .any(|d| d.step == "b/02-ok.req.toml" && d.kind == "no-check"),
        "{:?}",
        r.evidence.deviations
    );
    assert!(!r.evidence.ok());
    let html = std::fs::read_to_string(out.join(REPORT_FILE)).unwrap();
    assert!(!html.contains("NO DEVIATIONS"));
}

/// RIGEL-AUDIT-026: a `--folder` run records its scope and is not "NO DEVIATIONS" while a
/// requirement is untested.
#[tokio::test]
async fn scoped_run_records_scope_and_is_incomplete() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("ev");
    let mut o = opts(&root, out.clone());
    o.folder = Some("a".into());
    let r = run_protocol(o).await.unwrap();
    // Nothing deviated, but REQ-2 was not tested by this run.
    assert!(
        r.evidence.deviations.is_empty(),
        "{:?}",
        r.evidence.deviations
    );
    let v = json(&out);
    assert_eq!(v["scope"], "a", "{v}");
    let html = std::fs::read_to_string(out.join(REPORT_FILE)).unwrap();
    assert!(
        !html.contains("NO DEVIATIONS"),
        "partial run shown as a pass"
    );
    assert!(html.contains("INCOMPLETE") && html.contains("REQ-2"));
    assert!(html.contains("Scope"));
}

/// RIGEL-AUDIT-026: an untested requirement in a full run is not a complete pass either.
#[tokio::test]
async fn untested_requirement_is_incomplete() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    std::fs::remove_file(root.join("b/02-ok.req.toml")).unwrap();
    let out = tmp.path().join("ev");
    let r = run_protocol(opts(&root, out.clone())).await.unwrap();
    assert!(r.evidence.deviations.is_empty());
    let html = std::fs::read_to_string(out.join(REPORT_FILE)).unwrap();
    assert!(!html.contains("NO DEVIATIONS"));
    assert!(html.contains("INCOMPLETE"));
}

/// RIGEL-AUDIT-027: a protocol file ignored by git makes the run a dry run, and freeze refuses.
#[tokio::test]
async fn gitignored_protocol_file_is_a_dry_run() {
    if !git_available() {
        return;
    }
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    write(&root, ".gitignore", ".rigel/\nb/03-*.req.toml\n.DS_Store\n");
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "p"]);
    // A committed, clean tree is evidence; ordinary OS junk does not change that.
    write(&root, "a/.DS_Store", "junk");
    let r = run_protocol(opts(&root, tmp.path().join("e1")))
        .await
        .unwrap();
    assert!(!r.evidence.dry_run, "{:?}", r.evidence.dry_run_reason);
    // A hidden step that git does not see.
    write(
        &root,
        "b/03-hidden.req.toml",
        &format!(
            "name = \"Hidden\"\nmethod = \"GET\"\nurl = \"{{{{base_url}}}}/ok\"\n\n{CHECK_200}\n\
             [validation]\nverifies = [\"REQ-2\"]\n"
        ),
    );
    let r = run_protocol(opts(&root, tmp.path().join("e2")))
        .await
        .unwrap();
    assert!(
        r.evidence
            .steps
            .iter()
            .any(|s| s.path == "b/03-hidden.req.toml"),
        "the ignored step ran"
    );
    assert!(r.evidence.dry_run, "an ignored step ran on a 'clean' tree");
    let reason = r.evidence.dry_run_reason.clone().unwrap_or_default();
    assert!(reason.contains("b/03-hidden.req.toml"), "{reason}");
    let html = std::fs::read_to_string(tmp.path().join("e2").join(REPORT_FILE)).unwrap();
    assert!(html.contains("DRY RUN"));
    // Freezing that tree is refused.
    let r2 = root.clone();
    let f = tokio::task::spawn_blocking(move || rigel_assure::freeze::freeze(&r2, "v1", None))
        .await
        .unwrap();
    let Err(refusal) = f else {
        panic!("freeze accepted an ignored test");
    };
    let reasons = refusal.reasons;
    assert!(
        reasons.iter().any(|x| x.contains("b/03-hidden.req.toml")),
        "{reasons:?}"
    );
}

/// RIGEL-AUDIT-029: the evidence names the build, the executable and the hosts the run used.
#[tokio::test]
async fn evidence_records_build_executable_and_targets() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("ev");
    run_protocol(opts(&root, out.clone())).await.unwrap();
    let v = json(&out);
    assert!(
        v["tool_build"].as_str().is_some_and(|b| !b.is_empty()),
        "{v}"
    );
    let exe = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    let want: String = Sha256::digest(&exe)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(v["executable_sha256"], want.as_str());
    let host = s.uri();
    assert!(
        v["targets"]
            .as_array()
            .is_some_and(|t| t.iter().any(|h| h == host.as_str())),
        "{v}"
    );
    assert!(
        v["environment_sha256"]
            .as_str()
            .is_some_and(|h| h.len() == 64),
        "{v}"
    );
    assert!(v.get("os_user").is_some() && v.get("host").is_some(), "{v}");
    let html = std::fs::read_to_string(out.join(REPORT_FILE)).unwrap();
    let authority = host.trim_start_matches("http://");
    assert!(html.contains(&want) && html.contains(authority));
}

/// RIGEL-AUDIT-060: verify does not call a dry-run, failed or incomplete run "OK" alone.
#[tokio::test]
async fn verify_shows_dry_run_and_verdict() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    write(
        &root,
        "b/02-ok.req.toml",
        &format!(
            "name = \"Bad\"\nmethod = \"GET\"\nurl = \"{{{{base_url}}}}/missing\"\n\n{CHECK_200}\n\
             [validation]\nverifies = [\"REQ-2\"]\n"
        ),
    );
    let out = tmp.path().join("ev");
    run_protocol(opts(&root, out.clone())).await.unwrap();
    let text = verify(&out).unwrap().to_text();
    assert!(text.contains("DRY RUN"), "{text}");
    assert!(text.contains("DEVIATIONS FOUND"), "{text}");
    assert!(text.contains("Ada"), "{text}");
    let v = serde_json::to_value(verify(&out).unwrap()).unwrap();
    assert_eq!(v["dry_run"], true, "{v}");
    assert_eq!(v["verdict"], "fail", "{v}");
}
