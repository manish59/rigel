//! QA cases, suite V: validation protocols (ADR 0041): requirements, traceability and
//! manual steps. The Requirements screen opens from the command palette (and the project
//! menu); a manual step is made from the new-item picker.

use std::path::PathBuf;

use gpui::AsyncWindowContext;
use rigel_model::{Request, RequestKind, Validation};

use super::{Case, Qa, sleep};

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        (
            "V1.1",
            "Requirements: table, add, traceability, open a test",
            v1_1
        ),
        (
            "V1.2",
            "Manual step: new item, instructions, validation, save",
            v1_2
        ),
        (
            "V2.1",
            "Protocol: run, sign a manual step, verify the evidence",
            v2_1
        ),
    ]
}

/// Two test items in the collection: an automated one and a manual one, citing requirements.
fn setup_items(q: &mut Qa) {
    let dir = q.collection().join("01-public");
    let mut manual = Request::of_kind("Dashboard shows yesterday's totals", RequestKind::Manual);
    manual.instructions = Some("1. Open the Finance dashboard.\n2. Compare the total.".into());
    manual.validation = Some(Validation {
        verifies: vec!["REQ-001".into(), "REQ-404".into()],
        expected: Some("Totals match to the cent.".into()),
        ..Validation::default()
    });
    let mut auto = Request::new("Health answers", "GET", "{{base_url}}/health");
    auto.validation = Some(Validation {
        verifies: vec!["REQ-001".into()],
        ..Validation::default()
    });
    for (file, req) in [
        ("97-dashboard.manual.toml", manual),
        ("98-health.req.toml", auto),
    ] {
        if let Err(e) = rigel_model::fs::save_request(&dir.join(file), &req) {
            q.fail(format!("setup: {file}: {e}"));
        }
    }
}

fn project_root(q: &mut Qa, cx: &mut AsyncWindowContext) -> PathBuf {
    q.read(cx, |v, _| {
        v.ws.as_ref().map(|w| w.project.project_root.clone())
    })
    .flatten()
    .unwrap_or_default()
}

async fn v1_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    setup_items(q);
    q.open_collection(cx).await;
    let root = project_root(q, cx);
    let reqs = [
        ("REQ-001", "Totals on the dashboard are correct.", "high"),
        ("REQ-002", "Orders never repeat an order id.", "medium"),
    ];
    let mut text = String::new();
    for (id, t, risk) in reqs {
        text.push_str(&format!(
            "[[requirement]]\nid = \"{id}\"\ntext = \"{t}\"\nrisk = \"{risk}\"\n\n"
        ));
    }
    if let Err(e) = std::fs::write(root.join("requirements.toml"), text) {
        q.fail(format!("setup: requirements.toml: {e}"));
        return;
    }
    if !q.palette(cx, "Requirements: list and traceability").await {
        return;
    }
    q.wait(cx, "the requirements to load", 15, |v, cx| {
        v.tools.open == Some(crate::panels::host::Tool::Requirements)
            && v.tools.requirements.read(cx).data().reqs.len() == 2
    })
    .await;
    sleep(cx, 400).await;
    q.shot(cx, "list").await;
    let (untested, unknown) = q
        .read(cx, |v, cx| {
            let t = &v.tools.requirements.read(cx).data().trace;
            (
                t.problems
                    .iter()
                    .filter(|p| p.requirement == "REQ-002")
                    .count(),
                t.problems
                    .iter()
                    .filter(|p| p.requirement == "REQ-404")
                    .count(),
            )
        })
        .unwrap_or_default();
    q.eq("REQ-002 is reported untested", untested, 1);
    q.eq("the unknown id REQ-404 is reported", unknown, 1);

    // Add a requirement: the form opens with the next id and the text field focused.
    q.click(cx, "req-add").await;
    sleep(cx, 300).await;
    q.type_text(cx, "Refunds are posted within one day.");
    sleep(cx, 200).await;
    q.shot(cx, "form").await;
    q.click(cx, "req-save").await;
    q.wait(cx, "the new requirement to be listed", 10, |v, cx| {
        v.tools.requirements.read(cx).data().reqs.len() == 3
    })
    .await;
    let file = std::fs::read_to_string(root.join("requirements.toml")).unwrap_or_default();
    q.contains("requirements.toml has REQ-003", &file, "REQ-003");
    q.contains("with the typed text", &file, "Refunds are posted");
    q.shot(cx, "added").await;

    // Click a test of REQ-001: the manual step opens.
    q.click(cx, "trace-test-0").await;
    q.wait(cx, "the manual step to open", 10, |v, _| {
        v.tabs
            .get(v.active)
            .and_then(|t| t.src.as_deref())
            .is_some_and(|s| s.ends_with(".manual.toml"))
    })
    .await;
    let closed = q.read(cx, |v, _| v.tools.open.is_none()).unwrap_or(false);
    q.check("the requirements window closed", closed);
    sleep(cx, 400).await;
    q.shot(cx, "opened-test").await;
}

async fn v1_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let root = project_root(q, cx);
    let text = "[[requirement]]\nid = \"REQ-007\"\ntext = \"The dashboard shows yesterday's totals.\"\nrisk = \"medium\"\n";
    let _ = std::fs::write(root.join("requirements.toml"), text);
    q.act(cx, |v, _, cx| v.show_type_picker(String::new(), cx));
    sleep(cx, 300).await;
    q.shot(cx, "picker").await;
    // "Manual step" is the last type in the picker.
    let last = crate::panels::protocols::picker::CHOICES.len() - 1;
    q.click(cx, &format!("pick-type-{last}")).await;
    q.wait(cx, "the manual step to open", 10, |v, _| {
        v.tabs
            .get(v.active)
            .and_then(|t| t.src.as_deref())
            .is_some_and(|s| s.ends_with(".manual.toml"))
    })
    .await;
    // Leave the inline rename of the new row.
    q.key(cx, "escape");
    sleep(cx, 300).await;
    let editor = q.shown(cx, "manual-instructions").await;
    let send = q.shown(cx, "send").await;
    q.check(
        "the manual editor is shown (no Send button)",
        editor && !send,
    );
    q.click(cx, "manual-instructions").await;
    q.type_text(cx, "1. Open the dashboard.");
    sleep(cx, 200).await;
    q.click(cx, "val-add").await;
    sleep(cx, 400).await;
    q.shot(cx, "picker-open").await;
    q.click(cx, "val-pick-0").await;
    q.click(cx, "val-risk-3").await;
    q.click(cx, "val-phase-3").await;
    sleep(cx, 300).await;
    q.shot(cx, "validation").await;
    let v = q
        .read(cx, |v, cx| {
            v.active_live().map(|l| l.draft.read(cx).request.clone())
        })
        .flatten();
    q.check(
        "the draft has the requirement, risk and phase",
        v.as_ref()
            .and_then(|r| r.validation.as_ref())
            .is_some_and(|v| {
                v.verifies == ["REQ-007"]
                    && v.risk == Some(rigel_model::Risk::High)
                    && v.phase == Some(rigel_model::Phase::Pq)
            }),
    );
    q.key(cx, "cmd-s");
    sleep(cx, 600).await;
    let src = q
        .read(cx, |v, _| v.tabs.get(v.active).and_then(|t| t.src.clone()))
        .flatten()
        .unwrap_or_default();
    let file = std::fs::read_to_string(q.collection().join(&src)).unwrap_or_default();
    q.contains("the file has [validation]", &file, "[validation]");
    q.contains("with the requirement id", &file, "REQ-007");
    q.contains("and the instructions", &file, "Open the dashboard");
    q.contains("as a manual step", &file, "manual");
}

/// The evidence on screen: pending steps, and the index of the manual step.
fn on_screen(q: &mut Qa, cx: &mut AsyncWindowContext) -> Option<(usize, Option<usize>)> {
    q.read(cx, |v, cx| {
        v.tools
            .requirements
            .read(cx)
            .shown_evidence()
            .map(|e| (e.pending(), e.steps.iter().position(|s| s.is_manual())))
    })
    .flatten()
}

async fn v2_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    setup_items(q);
    q.open_collection(cx).await;
    let root = project_root(q, cx);
    let text = "[[requirement]]\nid = \"REQ-001\"\ntext = \"Totals on the dashboard are correct.\"\nrisk = \"high\"\n";
    if let Err(e) = std::fs::write(root.join("requirements.toml"), text) {
        q.fail(format!("setup: requirements.toml: {e}"));
        return;
    }
    if !q.palette(cx, "Protocol: run").await {
        return;
    }
    q.wait(cx, "the run card", 15, |v, cx| {
        v.tools.open == Some(crate::panels::host::Tool::Requirements)
            && v.tools.requirements.read(cx).data().reqs.len() == 1
    })
    .await;
    sleep(cx, 500).await;
    if !q.shown(cx, "pr-start").await {
        q.fail("the Run protocol card did not open".to_owned());
        return;
    }
    q.click(cx, "pr-tester").await;
    q.type_text(cx, "Ada Tester");
    sleep(cx, 300).await;
    // An untrusted project is asked to trust first (the app's own trust decision).
    if q.shown(cx, "pr-trust").await {
        q.shot(cx, "untrusted").await;
        q.click(cx, "pr-trust").await;
        sleep(cx, 600).await;
    }
    q.shot(cx, "card").await;
    q.click(cx, "pr-start").await;
    q.wait(cx, "the evidence", 60, |v, cx| {
        v.tools.requirements.read(cx).shown_evidence().is_some()
    })
    .await;
    sleep(cx, 500).await;
    q.shot(cx, "evidence").await;
    let Some((pending, Some(ix))) = on_screen(q, cx) else {
        q.fail("the run has no manual step".to_owned());
        return;
    };
    q.eq("one manual step is pending", pending, 1);
    q.click(cx, &format!("step-pass-{ix}")).await;
    q.wait(cx, "the step to be recorded", 20, |v, cx| {
        v.tools
            .requirements
            .read(cx)
            .shown_evidence()
            .is_some_and(|e| e.pending() == 0)
    })
    .await;
    sleep(cx, 400).await;
    q.shot(cx, "signed").await;
    q.click(cx, "ev-verify").await;
    q.wait(cx, "the verification", 20, |v, cx| {
        v.tools.requirements.read(cx).verified() == Some(true)
    })
    .await;
    sleep(cx, 300).await;
    q.shot(cx, "verified").await;
    q.click(cx, "proto-back").await;
    sleep(cx, 800).await;
    q.shot(cx, "traceability").await;
    let runs = q
        .read(cx, |v, cx| v.tools.requirements.read(cx).data().runs.len())
        .unwrap_or(0);
    q.eq("the run is listed as a past run", runs, 1);
}
