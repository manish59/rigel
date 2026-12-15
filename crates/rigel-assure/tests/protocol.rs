//! Protocol runs and the evidence package, against a wiremock server (no network).

use std::path::{Path, PathBuf};

use rigel_assure::protocol::{
    EVIDENCE_FILE, LOG_FILE, ManualResult, ProtocolOptions, REPORT_FILE, SUMS_FILE, SignOptions,
    StepResult, run_protocol, sign_step, verify,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SECRET: &str = "s3cret-value-9876";

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

async fn server() -> MockServer {
    let s = MockServer::start().await;
    // The app echoes the API key in a header and in the body: evidence must mask it.
    Mock::given(method("GET"))
        .and(path("/ok"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-echo-key", SECRET)
                .set_body_string(format!("{{\"key\":\"{SECRET}\",\"<b>\":1}}")),
        )
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/bad"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&s)
        .await;
    s
}

fn project(root: &Path, base: &str) {
    write(root, "rigel-project.toml", "name = \"Orders <QA>\"\n");
    write(root, "rigel.toml", "name = \"orders\"\n");
    write(
        root,
        "environments/qa.toml",
        &format!(
            "name = \"qa\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"{base}\"\n\n\
             [[variables]]\nkey = \"api_key\"\nvalue = \"{SECRET}\"\nsecret = true\n"
        ),
    );
    write(
        root,
        "requirements.toml",
        "[[requirement]]\nid = \"REQ-1\"\ntext = \"The ok endpoint answers 200.\"\nrisk = \"high\"\n\n\
         [[requirement]]\nid = \"REQ-2\"\ntext = \"The bad endpoint answers 200 too.\"\nrisk = \"low\"\n",
    );
    write(
        root,
        "01-ok.req.toml",
        "name = \"Ok\"\nmethod = \"GET\"\nurl = \"{{base_url}}/ok?key={{api_key}}\"\n\n\
         [[headers]]\nkey = \"Authorization\"\nvalue = \"Bearer {{api_key}}\"\n\n\
         [[headers]]\nkey = \"x-trace\"\nvalue = \"t-1\"\n\n\
         [scripts.tests]\ncode = \"pm.test('status is 200', () => pm.response.to.have.status(200));\"\n\n\
         [validation]\nverifies = [\"REQ-1\"]\nphase = \"OQ\"\nexpected = \"200 <ok>\"\n",
    );
    write(
        root,
        "02-bad.req.toml",
        "name = \"Bad\"\nmethod = \"GET\"\nurl = \"{{base_url}}/bad\"\n\n\
         [scripts.tests]\ncode = \"pm.test('status is 200', () => pm.response.to.have.status(200));\"\n\n\
         [validation]\nverifies = [\"REQ-2\"]\nphase = \"OQ\"\n",
    );
    write(
        root,
        "03-check.manual.toml",
        "name = \"Dashboard\"\ninstructions = \"Open the dashboard.\"\n\n\
         [validation]\nverifies = [\"REQ-2\"]\nphase = \"PQ\"\nexpected = \"Totals match.\"\n",
    );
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

fn all_text(dir: &Path) -> String {
    let mut out = String::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.push_str(&all_text(&p));
        } else {
            out.push_str(&String::from_utf8_lossy(&std::fs::read(&p).unwrap()));
        }
    }
    out
}

fn opts(root: &Path, tester: &str) -> ProtocolOptions {
    let mut o = ProtocolOptions::new(root, tester);
    o.trust = rigel_engine::Trust::Full;
    o
}

async fn run(root: &Path, out: &Path) -> rigel_assure::protocol::ProtocolRun {
    let mut o = opts(root, "Ada Tester");
    o.environment = Some("qa".into());
    o.out = Some(out.to_path_buf());
    run_protocol(o).await.unwrap()
}

#[tokio::test]
async fn run_writes_evidence_masks_secrets_and_flags_dry_run() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out: PathBuf = tmp.path().join("evidence");
    let r = run(&root, &out).await;
    let ev = &r.evidence;

    // Not a git repository: dry run, no commit.
    assert!(ev.dry_run && !ev.clean_tree && ev.commit.is_none());
    assert_eq!(ev.tester, "Ada Tester");
    assert_eq!(ev.environment.as_deref(), Some("qa"));
    assert_eq!(ev.steps.len(), 3);
    let step = |p: &str| ev.steps.iter().find(|s| s.path == p).unwrap();
    assert_eq!(step("01-ok.req.toml").result, StepResult::Pass);
    assert_eq!(step("02-bad.req.toml").result, StepResult::Fail);
    assert_eq!(step("03-check.manual.toml").result, StepResult::Pending);
    assert!(step("03-check.manual.toml").is_manual());
    assert_eq!(ev.deviations.len(), 1);
    assert_eq!(ev.deviations[0].step, "02-bad.req.toml");
    assert!(!ev.ok());
    let status = |id: &str| {
        ev.traceability
            .iter()
            .find(|t| t.requirement == id)
            .unwrap()
            .status
            .clone()
    };
    assert_eq!(status("REQ-1"), "pass");
    assert_eq!(status("REQ-2"), "fail");

    for f in [EVIDENCE_FILE, REPORT_FILE, SUMS_FILE, LOG_FILE] {
        assert!(out.join(f).is_file(), "{f}");
    }
    let ok_cap = step("01-ok.req.toml").captures.clone();
    assert_eq!(ok_cap.len(), 1);
    assert!(out.join(&ok_cap[0]).is_file());
    // evidence.json round-trips.
    let on_disk: rigel_assure::protocol::Evidence =
        serde_json::from_str(&std::fs::read_to_string(out.join(EVIDENCE_FILE)).unwrap()).unwrap();
    assert_eq!(&on_disk, ev);

    // The secret is nowhere in the folder, but the capture holds the response.
    let text = all_text(&out);
    assert!(!text.contains(SECRET), "secret leaked into the evidence");
    let cap = std::fs::read_to_string(out.join(&ok_cap[0])).unwrap();
    assert!(cap.contains("x-echo-key") && cap.contains("***"));
    // The request is captured too, credential headers masked.
    assert!(cap.contains("x-trace") && cap.contains("t-1"));
    let capv: serde_json::Value = serde_json::from_str(&cap).unwrap();
    let auth = capv["request"]["headers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| {
            h[0].as_str()
                .is_some_and(|k| k.eq_ignore_ascii_case("authorization"))
        })
        .unwrap();
    assert_eq!(auth[1], "***");

    // The report is escaped, flags the dry run and carries the manifest hash.
    let html = std::fs::read_to_string(out.join(REPORT_FILE)).unwrap();
    assert!(html.contains("DRY RUN"));
    assert!(html.contains("Orders &lt;QA&gt;") && !html.contains("Orders <QA>"));
    assert!(html.contains("200 &lt;ok&gt;"));
    assert!(!html.contains("http://") && !html.contains("<script"));
    let sums = std::fs::read_to_string(out.join(SUMS_FILE)).unwrap();
    assert!(sums.contains("  evidence.json\n") && sums.contains("  log.jsonl\n"));
    assert!(!sums.contains("SHA256SUMS"));

    // A second run into the same folder is refused.
    let mut o = opts(&root, "x");
    o.environment = Some("qa".into());
    o.out = Some(out.clone());
    let e = run_protocol(o).await.unwrap_err();
    assert!(e.contains("already exists"), "{e}");

    // Verify: clean, then tampered.
    assert!(verify(&out).unwrap().ok());
    std::fs::write(out.join(REPORT_FILE), "tampered").unwrap();
    std::fs::write(out.join("stray.txt"), "x").unwrap();
    std::fs::remove_file(out.join(&ok_cap[0])).unwrap();
    let v = verify(&out).unwrap();
    assert!(!v.ok());
    assert_eq!(v.mismatched, vec![REPORT_FILE.to_owned()]);
    assert_eq!(v.extra, vec!["stray.txt".to_owned()]);
    assert_eq!(v.missing, ok_cap);
}

#[tokio::test]
async fn sign_step_records_once_and_updates_traceability() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("evidence");
    run(&root, &out).await;
    let shot = tmp.path().join("shot.png");
    std::fs::write(&shot, b"png-bytes").unwrap();

    let opts = |result| SignOptions {
        step: "03-check.manual.toml".into(),
        result,
        tester: "Grace".into(),
        comment: Some("looked <fine>".into()),
        screenshot: Some(shot.clone()),
    };
    // An automated step cannot be signed.
    let mut bad = opts(ManualResult::Pass);
    bad.step = "01-ok.req.toml".into();
    assert!(sign_step(&out, bad).unwrap_err().contains("automated"));

    let ev = sign_step(&out, opts(ManualResult::Pass)).unwrap();
    let step = ev
        .steps
        .iter()
        .find(|s| s.path == "03-check.manual.toml")
        .unwrap();
    assert_eq!(step.result, StepResult::Pass);
    let m = step.manual.as_ref().unwrap();
    assert_eq!((m.tester.as_str(), m.result), ("Grace", ManualResult::Pass));
    assert!(out.join(m.screenshot.as_ref().unwrap()).is_file());
    // REQ-2 still fails (the automated test failed), the manual pass does not hide it.
    assert_eq!(ev.deviations.len(), 1);
    assert!(verify(&out).unwrap().ok());
    let html = std::fs::read_to_string(out.join(REPORT_FILE)).unwrap();
    assert!(html.contains("looked &lt;fine&gt;") && html.contains("Grace"));
    let log = std::fs::read_to_string(out.join(LOG_FILE)).unwrap();
    assert_eq!(log.lines().count(), 2);
    assert!(log.contains("sign-step"));

    // Never changed twice.
    let e = sign_step(&out, opts(ManualResult::Fail)).unwrap_err();
    assert!(e.contains("already has a recorded result"), "{e}");

    // A tampered folder cannot be signed into.
    std::fs::write(out.join("stray.txt"), "x").unwrap();
    let mut again = opts(ManualResult::Pass);
    again.step = "nope".into();
    assert!(
        sign_step(&out, again)
            .unwrap_err()
            .contains("fails verification")
    );
}

#[tokio::test]
async fn clean_git_tree_is_evidence() {
    if !git_available() {
        return;
    }
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "protocol"]);
    let out = tmp.path().join("evidence");
    let r = run(&root, &out).await;
    assert!(r.evidence.clean_tree && !r.evidence.dry_run);
    assert_eq!(r.evidence.commit.as_deref().map(str::len), Some(40));
    let html = std::fs::read_to_string(out.join(REPORT_FILE)).unwrap();
    assert!(!html.contains("DRY RUN"));

    // An uncommitted change makes the next run a dry run.
    write(&root, "notes.txt", "x");
    let r = run(&root, &tmp.path().join("evidence2")).await;
    assert!(r.evidence.dry_run && r.evidence.commit.is_some());
}

#[tokio::test]
async fn freeze_tag_is_recorded_in_the_evidence() {
    if !git_available() {
        return;
    }
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    // A project that passes `rigel validate`: no secret value in the file, a real manual step.
    write(
        &root,
        "environments/qa.toml",
        &format!(
            "name = \"qa\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"{}\"\n\n\
             [[variables]]\nkey = \"api_key\"\nvalue = \"\"\nsecret = true\n",
            s.uri()
        ),
    );
    write(
        &root,
        "03-check.manual.toml",
        "name = \"Dashboard\"\nkind = \"manual\"\ninstructions = \"Open the dashboard.\"\n\n\
         [validation]\nverifies = [\"REQ-2\"]\nphase = \"PQ\"\nexpected = \"Totals match.\"\n",
    );
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "protocol"]);

    // Not frozen: the report says so, and --require-frozen refuses.
    let r = run(&root, &tmp.path().join("e1")).await;
    assert_eq!(r.evidence.frozen_tag, None);
    let html = std::fs::read_to_string(tmp.path().join("e1").join(REPORT_FILE)).unwrap();
    assert!(html.contains("Not frozen: this commit has no freeze tag"));
    let mut o = opts(&root, "Ada Tester");
    o.environment = Some("qa".into());
    o.require_frozen = true;
    let e = run_protocol(o).await.err().unwrap();
    assert!(e.contains("no freeze tag"), "{e}");

    // Freeze it: the next run records the tag.
    git(&root, &["config", "user.name", "T"]);
    git(&root, &["config", "user.email", "t@example.com"]);
    let r2 = root.clone();
    let frozen =
        tokio::task::spawn_blocking(move || rigel_assure::freeze::freeze(&r2, "protocol-v1", None))
            .await
            .unwrap();
    if let Err(e) = &frozen {
        panic!("{e}");
    }
    let mut o = opts(&root, "Ada Tester");
    o.environment = Some("qa".into());
    o.out = Some(tmp.path().join("e2"));
    o.require_frozen = true;
    let r = run_protocol(o).await.unwrap();
    assert_eq!(r.evidence.frozen_tag.as_deref(), Some("protocol-v1"));
    let html = std::fs::read_to_string(tmp.path().join("e2").join(REPORT_FILE)).unwrap();
    assert!(html.contains("Frozen protocol: protocol-v1"));
    let report = rigel_assure::protocol::verify(&tmp.path().join("e2")).unwrap();
    assert_eq!(report.frozen_tag.as_deref(), Some("protocol-v1"));
    assert!(report.to_text().contains("frozen protocol: protocol-v1"));
}

#[tokio::test]
async fn folder_filter_and_default_location() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    write(
        &root,
        "sub/04-sub.req.toml",
        "name = \"Sub\"\nmethod = \"GET\"\nurl = \"{{base_url}}/ok\"\n\n[validation]\nverifies = [\"REQ-1\"]\n",
    );
    let mut o = opts(&root, "Ada");
    o.environment = Some("qa".into());
    o.folder = Some("sub".into());
    let r = run_protocol(o).await.unwrap();
    assert_eq!(r.evidence.steps.len(), 1);
    assert_eq!(r.evidence.steps[0].path, "sub/04-sub.req.toml");
    assert!(r.dir.starts_with(root.join(".rigel").join("evidence")));
    assert!(
        r.dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("-nogit-")
    );

    let mut o = opts(&root, "Ada");
    o.environment = Some("qa".into());
    o.folder = Some("nothing".into());
    assert!(run_protocol(o).await.is_err());
}

/// Rewrite `evidence.json` with `edit` and regenerate `SHA256SUMS` the way `sha256sum` would:
/// what someone with write access to the folder can do.
fn rewrite_and_reseal(out: &Path, edit: impl FnOnce(&mut serde_json::Value)) {
    use sha2::{Digest, Sha256};
    let p = out.join(EVIDENCE_FILE);
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    edit(&mut v);
    std::fs::write(&p, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    let mut sums = String::new();
    for l in std::fs::read_to_string(out.join(SUMS_FILE))
        .unwrap()
        .lines()
    {
        let (_, rel) = l.split_once("  ").unwrap();
        let h: String = Sha256::digest(std::fs::read(out.join(rel)).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        sums.push_str(&format!("{h}  {rel}\n"));
    }
    std::fs::write(out.join(SUMS_FILE), sums).unwrap();
}

/// Every failed step becomes a pass and the deviations disappear.
fn pass_everything(v: &mut serde_json::Value) {
    for st in v["steps"].as_array_mut().unwrap() {
        if st["result"] == "fail" {
            st["result"] = "pass".into();
        }
    }
    v["deviations"] = serde_json::json!([]);
}

fn sign(out: &Path, tester: &str) -> Result<rigel_assure::protocol::Evidence, String> {
    sign_step(
        out,
        SignOptions {
            step: "03-check.manual.toml".into(),
            result: ManualResult::Pass,
            tester: tester.into(),
            comment: None,
            screenshot: None,
        },
    )
}

/// RIGEL-AUDIT-006: signing a manual step keeps the run-time fingerprint provable.
#[tokio::test]
async fn signed_folder_still_proves_the_run_fingerprint() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("evidence");
    let fp_run = run(&root, &out).await.fingerprint;
    sign(&out, "Grace").unwrap();
    let v = verify(&out).unwrap();
    assert!(v.ok(), "{}", v.to_text());
    assert_ne!(v.fingerprint, fp_run, "signing changes the folder");
    assert_eq!(v.run_fingerprint.as_deref(), Some(fp_run.as_str()));
    assert_eq!(v.signatures, 1);
    assert!(v.to_text().contains(&fp_run), "{}", v.to_text());
}

/// RIGEL-AUDIT-006: a folder rewritten before a signature no longer shows the run-time
/// fingerprint, so the rewrite is caught by comparing it with the one recorded at run time.
#[tokio::test]
async fn rewrite_before_signing_breaks_the_run_fingerprint() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("evidence");
    let fp_run = run(&root, &out).await.fingerprint;
    rewrite_and_reseal(&out, pass_everything);
    // The report no longer matches the edited record, so signing refuses the folder; a
    // rewrite that also re-rendered the report would sign, but under another run fingerprint.
    match sign(&out, "Anyone") {
        Err(e) => assert!(e.contains("fails verification"), "{e}"),
        Ok(_) => {
            let v = verify(&out).unwrap();
            assert_ne!(v.run_fingerprint.as_deref(), Some(fp_run.as_str()));
        }
    }
    let v = verify(&out).unwrap();
    assert!(!v.ok() || v.run_fingerprint.as_deref() != Some(fp_run.as_str()));
}

/// RIGEL-AUDIT-006: after a signature, an automated result can no longer be rewritten and
/// re-sealed: the signature's history shows what changed.
#[tokio::test]
async fn rewrite_after_signing_is_detected() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("evidence");
    run(&root, &out).await;
    sign(&out, "Grace").unwrap();
    rewrite_and_reseal(&out, pass_everything);
    let v = verify(&out).unwrap();
    assert!(
        !v.ok(),
        "a rewritten automated result verified: {}",
        v.to_text()
    );
    assert!(!v.chain.is_empty(), "{}", v.to_text());
}

/// Regenerate `SHA256SUMS` over the files it lists (after a hand edit).
fn reseal(out: &Path) {
    rewrite_and_reseal(out, |_| {});
}

/// RIGEL-AUDIT-006 follow-up: the report a reviewer reads cannot be edited apart from the
/// record, even when the history is intact.
#[tokio::test]
async fn edited_report_is_detected() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("evidence");
    let fp_run = run(&root, &out).await.fingerprint;
    sign(&out, "Grace").unwrap();
    let html = std::fs::read_to_string(out.join(REPORT_FILE)).unwrap();
    std::fs::write(
        out.join(REPORT_FILE),
        html.replace("FAIL", "PASS").replace("fail", "pass"),
    )
    .unwrap();
    reseal(&out);
    let v = verify(&out).unwrap();
    assert_eq!(v.run_fingerprint.as_deref(), Some(fp_run.as_str()));
    assert!(!v.ok(), "an edited report verified: {}", v.to_text());
}

/// RIGEL-AUDIT-006 follow-up: an old-format sign-step line cannot switch the history check off.
#[tokio::test]
async fn legacy_log_line_cannot_downgrade_the_history_check() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("evidence");
    run(&root, &out).await;
    rewrite_and_reseal(&out, pass_everything);
    let mut log = std::fs::read_to_string(out.join(LOG_FILE)).unwrap();
    log.push_str("{\"what\":\"sign-step\",\"who\":\"x\"}\n");
    std::fs::write(out.join(LOG_FILE), log).unwrap();
    reseal(&out);
    let v = verify(&out).unwrap();
    assert!(!v.ok(), "a downgraded folder verified: {}", v.to_text());
}

/// RIGEL-AUDIT-076: the latest sign-step log line (who, at, detail) is covered too. Editing
/// any of them and regenerating `SHA256SUMS` must not verify.
#[tokio::test]
async fn edited_latest_sign_step_line_is_detected() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("evidence");
    run(&root, &out).await;
    sign(&out, "Grace").unwrap();
    assert!(verify(&out).unwrap().ok());
    let log = std::fs::read_to_string(out.join(LOG_FILE)).unwrap();
    let sums = std::fs::read(out.join(SUMS_FILE)).unwrap();
    let edits: [(&str, serde_json::Value); 3] = [
        ("who", "Mallory".into()),
        ("at", "2020-01-01T00:00:00Z".into()),
        ("detail", "03-check.manual.toml = fail".into()),
    ];
    for (field, value) in edits {
        let mut lines: Vec<String> = log.lines().map(str::to_owned).collect();
        let last = lines.last_mut().unwrap();
        let mut e: serde_json::Value = serde_json::from_str(last).unwrap();
        assert_eq!(e["what"], "sign-step", "the latest line is the signature");
        assert_ne!(e[field], value);
        e[field] = value;
        *last = e.to_string();
        std::fs::write(out.join(LOG_FILE), lines.join("\n") + "\n").unwrap();
        reseal(&out);
        let v = verify(&out).unwrap();
        assert!(
            !v.ok(),
            "an edited `{field}` in the latest sign-step line verified: {}",
            v.to_text()
        );
        assert!(!v.chain.is_empty(), "{}", v.to_text());
        std::fs::write(out.join(LOG_FILE), &log).unwrap();
        std::fs::write(out.join(SUMS_FILE), &sums).unwrap();
        assert!(verify(&out).unwrap().ok(), "restored");
    }
}

/// Review of RIGEL-AUDIT-076: an extra key on the latest sign-step line, or a line appended
/// after it, was covered only by the regenerable `SHA256SUMS`.
#[tokio::test]
async fn added_keys_or_lines_after_the_latest_signature_are_detected() {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("evidence");
    run(&root, &out).await;
    sign(&out, "Grace").unwrap();
    assert!(verify(&out).unwrap().ok());
    let log = std::fs::read_to_string(out.join(LOG_FILE)).unwrap();
    let sums = std::fs::read(out.join(SUMS_FILE)).unwrap();
    let mut lines: Vec<String> = log.lines().map(str::to_owned).collect();
    let mut e: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
    e["comment"] = "reviewed and approved by QA Lead".into();
    *lines.last_mut().unwrap() = e.to_string();
    let extra_key = lines.join("\n") + "\n";
    let appended = format!(
        "{log}{}\n",
        serde_json::json!({"what": "approve", "who": "QA Lead", "detail": "release approved"})
    );
    for (what, edited) in [("an extra key", extra_key), ("an appended line", appended)] {
        std::fs::write(out.join(LOG_FILE), &edited).unwrap();
        reseal(&out);
        let v = verify(&out).unwrap();
        assert!(
            !v.ok(),
            "{what} after the latest signature verified: {}",
            v.to_text()
        );
        assert!(!v.chain.is_empty(), "{}", v.to_text());
        std::fs::write(out.join(LOG_FILE), &log).unwrap();
        std::fs::write(out.join(SUMS_FILE), &sums).unwrap();
        assert!(verify(&out).unwrap().ok(), "restored");
    }
}
