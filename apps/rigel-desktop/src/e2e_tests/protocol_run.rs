//! Protocol runs on the Requirements screen: run a protocol against a local mock server,
//! sign its manual step, verify the evidence and see the results in traceability.

use std::path::Path;

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_assure::protocol::{ManualResult, StepResult};
use rigel_assure::trace::TraceStatus;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{open_view, wait_until};
use crate::panels::requirements::{EnvChoice, ProtocolCtx, RequirementsView};

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A project with one automated test (against `base`) and one manual step.
fn project(root: &Path, base: &str) {
    write(root, "rigel-project.toml", "name = \"Orders\"\n");
    write(root, "rigel.toml", "name = \"orders\"\n");
    write(
        root,
        "environments/qa.toml",
        &format!("name = \"qa\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"{base}\"\n"),
    );
    write(
        root,
        "requirements.toml",
        "[[requirement]]\nid = \"REQ-1\"\ntext = \"The health endpoint answers 200.\"\nrisk = \"high\"\n\n\
         [[requirement]]\nid = \"REQ-2\"\ntext = \"Totals are shown.\"\nrisk = \"low\"\n",
    );
    write(
        root,
        "01-health.req.toml",
        "name = \"Health\"\nmethod = \"GET\"\nurl = \"{{base_url}}/health\"\n\n\
         [scripts.tests]\ncode = \"pm.test('ok', () => pm.response.to.have.status(200));\"\n\n\
         [validation]\nverifies = [\"REQ-1\"]\nexpected = \"200\"\n",
    );
    write(
        root,
        "02-totals.manual.toml",
        "name = \"Totals\"\ninstructions = \"Open the dashboard.\"\n\n\
         [validation]\nverifies = [\"REQ-2\"]\nexpected = \"Totals match.\"\n",
    );
}

fn ctx(trusted: bool) -> ProtocolCtx {
    ProtocolCtx {
        envs: vec![EnvChoice {
            name: "qa".into(),
            prod: false,
        }],
        env: Some("qa".into()),
        trusted,
    }
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    trusted: bool,
) -> (Entity<RequirementsView>, &'a mut VisualTestContext) {
    let (view, cx) = open_view(cx, |_, _| RequirementsView::new());
    cx.update(|_, a| {
        view.update(a, |r, cx| {
            // As the host does: the project first, then its trust.
            r.set_project(Some(root.to_owned()), cx);
            r.set_context(ctx(trusted), cx);
        })
    });
    wait_until(cx, "the requirements", |c| {
        view.read_with(c, |r, _| !r.loading && r.data().reqs.len() == 2)
    });
    (view, cx)
}

#[gpui::test]
fn a_protocol_is_run_signed_and_verified(cx: &mut TestAppContext) {
    let rt = crate::exec::runtime();
    let server = rt.block_on(async {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&s)
            .await;
        s
    });
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, &server.uri());
    let (view, cx) = open(cx, &root, true);

    // The card opens; the name is required.
    cx.update(|w, a| view.update(a, |r, cx| r.open_run_dialog(w, cx)));
    cx.update(|_, a| view.update(a, |r, cx| r.start_run(cx)));
    assert!(view.read_with(cx, |r, _| r.shown_evidence().is_none()));

    // Run it as "Ada".
    cx.update(|w, a| {
        view.update(a, |r, cx| {
            r.set_tester("Ada Tester", w, cx);
            r.start_run(cx);
        })
    });
    wait_until(cx, "the evidence", |c| {
        view.read_with(c, |r, _| r.shown_evidence().is_some())
    });
    let ev = view.read_with(cx, |r, _| r.shown_evidence().unwrap().clone());
    assert_eq!(ev.tester, "Ada Tester");
    assert_eq!(ev.environment.as_deref(), Some("qa"));
    let auto = ev.steps.iter().find(|s| !s.is_manual()).unwrap();
    assert_eq!(auto.result, StepResult::Pass, "{auto:?}");
    assert_eq!(ev.pending(), 1);
    // The run is on disk under .rigel/evidence and listed after a reload.
    wait_until(cx, "the past run", |c| {
        view.read_with(c, |r, _| r.data().runs.len() == 1)
    });
    // Traceability uses the run: REQ-1 passed, REQ-2 waits for its manual step.
    let status = |c: &VisualTestContext, id: &str| {
        view.read_with(c, |r, _| {
            r.data()
                .trace
                .rows
                .iter()
                .find(|t| t.requirement == id)
                .map(|t| t.status)
        })
    };
    assert_eq!(status(cx, "REQ-1"), Some(TraceStatus::Pass));
    assert_ne!(status(cx, "REQ-2"), Some(TraceStatus::Pass));

    // Sign the manual step with a comment.
    let manual = ev
        .steps
        .iter()
        .find(|s| s.is_manual())
        .unwrap()
        .path
        .clone();
    cx.update(|w, a| {
        view.update(a, |r, cx| {
            r.set_comment(&manual, "Looks right.", w, cx);
            r.sign(manual.clone(), ManualResult::Pass, w, cx);
        })
    });
    wait_until(cx, "the signed step", |c| {
        view.read_with(c, |r, _| {
            r.shown_evidence().is_some_and(|e| e.pending() == 0)
        })
    });
    let ev = view.read_with(cx, |r, _| r.shown_evidence().unwrap().clone());
    let m = ev.steps.iter().find(|s| s.is_manual()).unwrap();
    let rec = m.manual.as_ref().unwrap();
    assert_eq!(rec.tester, "Ada Tester");
    assert_eq!(rec.comment.as_deref(), Some("Looks right."));
    assert_eq!(m.result, StepResult::Pass);

    // A second sign of the same step is refused in words, and nothing changes.
    cx.update(|w, a| {
        view.update(a, |r, cx| {
            r.sign(manual.clone(), ManualResult::Fail, w, cx);
        })
    });
    wait_until(cx, "the refusal", |c| {
        view.read_with(c, |r, _| r.step_error(&manual).is_some())
    });
    let ev = view.read_with(cx, |r, _| r.shown_evidence().unwrap().clone());
    assert_eq!(
        ev.steps.iter().find(|s| s.is_manual()).unwrap().result,
        StepResult::Pass
    );

    // Verify: the folder matches its hashes.
    cx.update(|_, a| view.update(a, |r, cx| r.verify_evidence(cx)));
    wait_until(cx, "the verification", |c| {
        view.read_with(c, |r, _| r.verified() == Some(true))
    });

    // Export PDF adds report.pdf to the folder through its history, and the folder still
    // verifies with the new fingerprint.
    let fp_before = view.read_with(cx, |r, _| r.shown_fingerprint().unwrap());
    cx.update(|_, a| view.update(a, |r, cx| r.export_pdf(cx)));
    wait_until(cx, "the PDF", |c| {
        view.read_with(c, |r, _| r.pdf_result().is_some())
    });
    let out = view
        .read_with(cx, |r, _| r.pdf_result())
        .unwrap()
        .expect("the PDF is written");
    assert_eq!(out, "report.pdf");
    let dir = view.read_with(cx, |r, _| r.data().runs[0].dir.clone());
    let pdf = std::fs::read(dir.join(&out)).unwrap();
    assert!(pdf.starts_with(b"%PDF"));
    assert_ne!(
        view.read_with(cx, |r, _| r.shown_fingerprint().unwrap()),
        fp_before,
        "the fingerprint on screen follows the folder"
    );
    assert_eq!(view.read_with(cx, |r, _| r.verified()), None);
    cx.update(|_, a| view.update(a, |r, cx| r.verify_evidence(cx)));
    wait_until(cx, "the verification after the PDF", |c| {
        view.read_with(c, |r, _| r.verified() == Some(true))
    });

    // Back on the list, and the past run opens again from disk.
    cx.update(|_, a| view.update(a, |r, cx| r.close_protocol(cx)));
    assert!(view.read_with(cx, |r, _| r.shown_evidence().is_none()));
    let dir = view.read_with(cx, |r, _| r.data().runs[0].dir.clone());
    cx.update(|_, a| view.update(a, |r, cx| r.open_evidence(dir, cx)));
    wait_until(cx, "the reopened evidence", |c| {
        view.read_with(c, |r, _| r.shown_evidence().is_some())
    });
    assert_eq!(
        view.read_with(cx, |r, _| r.shown_evidence().unwrap().pending()),
        0
    );
}

#[gpui::test]
fn an_untrusted_project_does_not_run(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, "http://127.0.0.1:9");
    let (view, cx) = open(cx, &root, false);
    cx.update(|w, a| {
        view.update(a, |r, cx| {
            r.open_run_dialog(w, cx);
            r.set_tester("Ada", w, cx);
            r.start_run(cx);
        })
    });
    cx.run_until_parked();
    assert!(view.read_with(cx, |r, _| r.shown_evidence().is_none()));
    assert!(!root.join(".rigel").exists());
    // Trusted later, the same card runs.
    cx.update(|_, a| view.update(a, |r, cx| r.set_context(ctx(true), cx)));
    cx.update(|_, a| view.update(a, |r, cx| r.start_run(cx)));
    wait_until(cx, "the evidence", |c| {
        view.read_with(c, |r, _| r.shown_evidence().is_some())
    });
}

fn have_git() -> bool {
    let found = std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok();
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

fn run_git(root: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .is_ok_and(|o| o.status.success())
}

#[gpui::test]
fn a_protocol_is_frozen_from_the_screen(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, "http://127.0.0.1:9");
    write(
        &root,
        "02-totals.manual.toml",
        "name = \"Totals\"\nkind = \"manual\"\ninstructions = \"Open the dashboard.\"\n\n\
         [validation]\nverifies = [\"REQ-2\"]\nexpected = \"Totals match.\"\n",
    );
    let (view, cx) = open(cx, &root, true);
    wait_until(cx, "the freeze status", |c| {
        view.read_with(c, |r, _| r.freeze_status().is_some())
    });

    // Not a git repository yet: the freeze is refused in words.
    cx.update(|w, a| {
        view.update(a, |r, cx| {
            r.open_freeze_form(w, cx);
            r.type_freeze("protocol-v1", "approved", w, cx);
            r.submit_freeze(cx);
        })
    });
    wait_until(cx, "the refusal", |c| {
        view.read_with(c, |r, _| !r.freeze_reasons().is_empty())
    });
    assert!(view.read_with(cx, |r, _| r.freeze_reasons()[0].contains("git")));
    cx.update(|_, a| view.update(a, |r, cx| r.close_freeze_form(cx)));

    // Commit it (skip visibly when git is missing), then freeze.
    if !have_git() {
        return;
    }
    assert!(run_git(&root, &["init", "-q"]));
    for (k, v) in [
        ("user.name", "T"),
        ("user.email", "t@example.com"),
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
    ] {
        assert!(run_git(&root, &["config", k, v]));
    }
    assert!(run_git(&root, &["add", "-A"]));
    assert!(run_git(&root, &["commit", "-q", "-m", "protocol"]));
    cx.update(|w, a| {
        view.update(a, |r, cx| {
            r.refresh_freeze(cx);
            r.open_freeze_form(w, cx);
            r.type_freeze("protocol-v1", "approved", w, cx);
            r.submit_freeze(cx);
        })
    });
    wait_until(cx, "the freeze", |c| {
        view.read_with(c, |r, _| r.freeze_done().is_some())
    });
    wait_until(cx, "the frozen status", |c| {
        view.read_with(c, |r, _| r.freeze_status().is_some_and(|s| s.is_frozen()))
    });
    assert_eq!(
        view.read_with(cx, |r, _| r.freeze_status().unwrap().headline()),
        "Frozen: protocol-v1"
    );

    // A run on the frozen commit shows the tag in its evidence.
    cx.update(|w, a| {
        view.update(a, |r, cx| {
            r.open_run_dialog(w, cx);
            r.set_tester("Ada Tester", w, cx);
            r.start_run(cx);
        })
    });
    wait_until(cx, "the evidence", |c| {
        view.read_with(c, |r, _| r.shown_evidence().is_some())
    });
    let tag = view.read_with(cx, |r, _| r.shown_evidence().unwrap().frozen_tag.clone());
    assert_eq!(tag.as_deref(), Some("protocol-v1"));
}

/// Trust belongs to one project: after switching to an untrusted one, git is not run there
/// (a repository's `core.fsmonitor` would execute) and the Freeze card refuses.
#[cfg(unix)]
#[gpui::test]
fn an_untrusted_project_never_runs_git(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    project(&a, "http://127.0.0.1:9");
    project(&b, "http://127.0.0.1:9");
    if !have_git() {
        return;
    }
    assert!(run_git(&b, &["init", "-q"]));
    let mark = tmp.path().join("fsmonitor-ran");
    let hook = tmp.path().join("hook.sh");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", mark.display())).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(run_git(
        &b,
        &["config", "core.fsmonitor", &hook.display().to_string()]
    ));

    let (view, cx) = open(cx, &a, true);
    wait_until(cx, "the freeze status", |c| {
        view.read_with(c, |r, _| r.freeze_status().is_some())
    });
    // The host opens B and only then pushes B's trust (here: untrusted).
    cx.update(|_, a_| {
        view.update(a_, |r, cx| {
            r.set_project(Some(b.clone()), cx);
            r.set_context(ctx(false), cx);
        })
    });
    cx.update(|w, a_| {
        view.update(a_, |r, cx| {
            r.open_freeze_form(w, cx);
            r.type_freeze("v1", "", w, cx);
            r.submit_freeze(cx);
        })
    });
    cx.run_until_parked();
    std::thread::sleep(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    assert!(view.read_with(cx, |r, _| r.freeze_status().is_none()));
    assert!(!mark.exists(), "git ran in an untrusted project");
}
