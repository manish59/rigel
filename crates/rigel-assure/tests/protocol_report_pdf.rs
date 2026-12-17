//! PDF evidence reports (ADR 0045): rendering, determinism, the template sandbox, the change
//! history, and `rigel.evidence.publish` values in the evidence. No network (wiremock).
#![cfg(feature = "pdf")]

use std::path::Path;

use rigel_assure::protocol::{
    EVIDENCE_FILE, LOG_FILE, ManualResult, ProtocolOptions, ReportOptions, SUMS_FILE, SignOptions,
    add_report, run_protocol, sign_step, verify,
};
use rigel_assure::report_pdf;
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
    Mock::given(method("GET"))
        .and(path("/ok"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{\"items\":[1,2,3]}"))
        .mount(&s)
        .await;
    s
}

fn project(root: &Path, base: &str) {
    write(root, "rigel-project.toml", "name = \"Orders\"\n");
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
        "[[requirement]]\nid = \"REQ-1\"\ntext = \"Items are listed.\"\nrisk = \"high\"\n\n\
         [[requirement]]\nid = \"REQ-2\"\ntext = \"Python checks agree.\"\nrisk = \"low\"\n\n\
         [[requirement]]\nid = \"REQ-3\"\ntext = \"A person checks the dashboard.\"\nrisk = \"low\"\n",
    );
    write(
        root,
        "01-js.req.toml",
        "name = \"Items (JS)\"\nmethod = \"GET\"\nurl = \"{{base_url}}/ok\"\n\n\
         [scripts.tests]\ncode = '''\n\
         pm.test('200', () => pm.response.to.have.status(200));\n\
         rigel.evidence.publish('count', pm.response.json().items.length);\n\
         pm.evidence.publish('rule.outcome', { rule: 'R-7', ok: true, key: pm.environment.get('api_key') });\n\
         '''\n\n\
         [validation]\nverifies = [\"REQ-1\"]\nphase = \"OQ\"\nexpected = \"3 items\"\n",
    );
    write(
        root,
        "02-py.req.toml",
        "name = \"Items (Python)\"\nmethod = \"GET\"\nurl = \"{{base_url}}/ok\"\n\n\
         [scripts.tests]\nlang = \"python\"\ncode = '''\n\
         @rigel.test('status is 200')\n\
         def _():\n\
         \x20   assert rigel.response.code == 200\n\
         rigel.evidence.publish('table', [{'id': i} for i in rigel.response.json()['items']])\n\
         '''\n\n\
         [validation]\nverifies = [\"REQ-2\"]\nphase = \"OQ\"\n",
    );
    write(
        root,
        "03-big.req.toml",
        "name = \"Too much\"\nmethod = \"GET\"\nurl = \"{{base_url}}/ok\"\n\n\
         [scripts.tests]\ncode = '''\n\
         pm.test('200', () => pm.response.to.have.status(200));\n\
         rigel.evidence.publish('blob', 'x'.repeat(300 * 1024));\n\
         '''\n\n\
         [validation]\nverifies = [\"REQ-1\"]\nphase = \"OQ\"\n",
    );
    write(
        root,
        "04-check.manual.toml",
        "name = \"Dashboard\"\ninstructions = \"Open the dashboard.\"\n\n\
         [validation]\nverifies = [\"REQ-3\"]\nphase = \"PQ\"\n",
    );
}

async fn run(root: &Path, out: &Path) {
    let mut o = ProtocolOptions::new(root, "Ada Tester");
    o.trust = rigel_engine::Trust::Full;
    o.environment = Some("qa".into());
    o.out = Some(out.to_path_buf());
    run_protocol(o).await.unwrap();
}

async fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let s = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &s.uri());
    let out = tmp.path().join("evidence");
    run(&root, &out).await;
    (tmp, root, out)
}

fn log_lines(out: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(out.join(LOG_FILE))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn published_values_are_in_the_evidence_masked_and_bounded() {
    let (_tmp, _root, out) = fixture().await;
    let ev: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join(EVIDENCE_FILE)).unwrap()).unwrap();
    let step = |p: &str| {
        ev["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["path"] == p)
            .unwrap()
            .clone()
    };
    let js = step("01-js.req.toml");
    assert_eq!(js["result"], "pass", "{js}");
    assert_eq!(js["published"]["count"], 3);
    assert_eq!(js["published"]["rule.outcome"]["rule"], "R-7");
    // Secret values are masked like everything else in the evidence.
    assert_ne!(js["published"]["rule.outcome"]["key"], SECRET);
    let py = step("02-py.req.toml");
    assert_eq!(py["result"], "pass", "{py}");
    assert_eq!(
        py["published"]["table"],
        serde_json::json!([{"id": 1}, {"id": 2}, {"id": 3}])
    );
    // Past 256 KiB the script errors: the step fails and nothing oversized is stored.
    let big = step("03-big.req.toml");
    assert_eq!(big["result"], "fail");
    assert!(big["published"].is_null());
    assert!(big["actual"].as_str().unwrap().contains("256 KiB"), "{big}");
    let text = std::fs::read_to_string(out.join(EVIDENCE_FILE)).unwrap();
    assert!(!text.contains(SECRET));
    // evidence.json, and so the values, are hashed.
    let sums = std::fs::read_to_string(out.join(SUMS_FILE)).unwrap();
    assert!(sums.contains("  evidence.json\n"));
    assert!(verify(&out).unwrap().ok());
}

#[tokio::test]
async fn default_report_renders_deterministically_and_is_provable() {
    let (_tmp, _root, out) = fixture().await;
    let a = report_pdf::render(&out, None, false).unwrap();
    let b = report_pdf::render(&out, None, false).unwrap();
    assert!(a.pdf.starts_with(b"%PDF-"));
    assert_eq!(a.pdf, b.pdf, "two renders differ");
    assert_eq!(a.template, "builtin:default");
    let fp_before = verify(&out).unwrap().fingerprint;

    let r = add_report(&out, ReportOptions::default()).unwrap();
    assert_eq!(r.output, "report.pdf");
    assert_eq!(std::fs::read(out.join("report.pdf")).unwrap(), a.pdf);
    let v = verify(&out).unwrap();
    assert!(v.ok(), "{}", v.to_text());
    assert_eq!(v.reports, 1);
    assert_eq!(v.run_fingerprint.as_deref(), Some(fp_before.as_str()));
    assert!(out.join("history/000-SHA256SUMS").is_file());
    let line = log_lines(&out).pop().unwrap();
    assert_eq!(line["what"], "report");
    assert_eq!(line["output"], "report.pdf");
    assert_eq!(line["output_sha256"], r.sha256);
    assert_eq!(line["template_sha256"], a.template_sha256);
    assert_eq!(line["rigel_version"], env!("CARGO_PKG_VERSION"));

    // A signature after the report, then another report: history numbering continues, the
    // second report takes a new name, and the chain still verifies.
    sign_step(
        &out,
        SignOptions {
            step: "04-check.manual.toml".into(),
            result: ManualResult::Pass,
            tester: "Bo".into(),
            comment: None,
            screenshot: None,
        },
    )
    .unwrap();
    assert!(out.join("history/001-SHA256SUMS").is_file());
    let r2 = add_report(
        &out,
        ReportOptions {
            template: None,
            pdfa: true,
        },
    )
    .unwrap();
    assert_eq!(r2.output, "report-002.pdf");
    let v = verify(&out).unwrap();
    assert!(v.ok(), "{}", v.to_text());
    assert_eq!((v.signatures, v.reports), (1, 2));
    assert_eq!(v.run_fingerprint.as_deref(), Some(fp_before.as_str()));
    let pdfa = std::fs::read(out.join("report-002.pdf")).unwrap();
    assert!(
        String::from_utf8_lossy(&pdfa).contains("pdfaid"),
        "no PDF/A identification"
    );

    // Replacing a report, or a report line that claims another file, is detected.
    std::fs::write(out.join("report.pdf"), b"%PDF-forged").unwrap();
    let v = verify(&out).unwrap();
    assert!(!v.ok());
    assert!(v.chain.iter().any(|c| c.contains("report.pdf")), "{v:?}");
}

#[tokio::test]
async fn a_report_never_changes_results_and_needs_a_verified_folder() {
    let (_tmp, _root, out) = fixture().await;
    add_report(&out, ReportOptions::default()).unwrap();
    // Forge: a report line whose change also rewrote evidence.json.
    let path = out.join(EVIDENCE_FILE);
    let mut ev: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    ev["tester"] = "Mallory".into();
    std::fs::write(&path, serde_json::to_vec_pretty(&ev).unwrap()).unwrap();
    let v = verify(&out).unwrap();
    assert!(!v.ok());
    let e = add_report(&out, ReportOptions::default()).unwrap_err();
    assert!(e.contains("fails verification"), "{e}");
}

#[tokio::test]
async fn project_templates_are_sandboxed() {
    let (tmp, root, out) = fixture().await;
    let reports = root.join("reports");
    write(
        &reports,
        "summary.typ",
        "#import \"lib/helpers.typ\": shout\n\
         #let ev = json(\"evidence.json\")\n\
         = #shout(ev.protocol)\n\
         Count: #ev.steps.find(s => s.path == \"01-js.req.toml\").published.count \\\n\
         Verdict: #sys.inputs.at(\"verdict\") \\\n\
         Today: #datetime.today().display()\n",
    );
    write(&reports, "lib/helpers.typ", "#let shout(s) = upper(s)\n");
    let r = report_pdf::render(&out, Some(&reports.join("summary.typ")), false).unwrap();
    assert_eq!(r.template, "reports/summary.typ");
    assert_eq!(r.assets.len(), 1);
    assert_eq!(r.assets[0].0, "lib/helpers.typ");

    let added = add_report(
        &out,
        ReportOptions {
            template: Some(reports.join("summary.typ")),
            pdfa: false,
        },
    )
    .unwrap();
    assert_eq!(added.output, "report-summary.pdf");
    let line = log_lines(&out).pop().unwrap();
    assert_eq!(line["template"], "reports/summary.typ");
    assert_eq!(line["assets"][0]["path"], "lib/helpers.typ");
    assert!(verify(&out).unwrap().ok());

    // Outside files, parent folders, packages and symlinks are refused.
    std::fs::write(tmp.path().join("outside.txt"), "secret").unwrap();
    for (name, body) in [
        ("abs.typ", "#read(\"/etc/passwd\")"),
        ("up.typ", "#read(\"../../outside.txt\")"),
        ("up2.typ", "#read(\"../evidence/evidence.json\")"),
        ("pkg.typ", "#import \"@preview/example:0.1.0\": *"),
        ("link.typ", "#read(\"link.txt\")"),
        ("hidden.typ", "#read(\".env\")"),
    ] {
        write(&reports, name, body);
        write(&reports, ".env", "TOKEN=1");
        #[cfg(unix)]
        let _ =
            std::os::unix::fs::symlink(tmp.path().join("outside.txt"), reports.join("link.txt"));
        let e = report_pdf::render(&out, Some(&reports.join(name)), false).unwrap_err();
        assert!(e.contains("error"), "{name}: {e}");
        if name == "pkg.typ" {
            assert!(e.contains("packages"), "{e}");
        }
        // Errors carry the template name and line.
        assert!(e.contains(&format!("reports/{name}:1:")), "{name}: {e}");
    }
}

#[tokio::test]
async fn templates_are_part_of_the_freeze_digest() {
    let ok = std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), "SKIPPED, not run: git is not installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    project(root, "http://127.0.0.1:9");
    let git = |args: &[&str]| {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "a"]);
    let before = rigel_assure::freeze::digest(root).unwrap().sha256;
    write(root, "reports/summary.typ", "= Summary\n");
    git(&["add", "."]);
    git(&["commit", "-qm", "b"]);
    let after = rigel_assure::freeze::digest(root).unwrap().sha256;
    assert_ne!(before, after, "a report template must change the digest");
}

#[tokio::test]
async fn the_guide_example_template_renders() {
    let (_tmp, root, out) = fixture().await;
    write(&root, "reports/summary.typ", report_pdf::EXAMPLE_TEMPLATE);
    let r = report_pdf::render(&out, Some(&root.join("reports/summary.typ")), true).unwrap();
    assert!(r.pdf.starts_with(b"%PDF-"));
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
}
