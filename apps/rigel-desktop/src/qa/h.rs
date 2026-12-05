//! QA cases, suite H: the collection runner (see `docs/qa/cases/H.md`).

use gpui::AsyncWindowContext;

use super::{Case, Qa, sleep};
use crate::panels::runner::model::RunPhase;

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        ("H1.1", "Run one folder: every request passes", h1_1),
        ("H1.2", "Run the whole collection", h1_2),
        ("H1.3", "Iterations: 2 runs every request twice", h1_3),
        ("H1.4", "Stop on first failure (bail)", h1_4),
        (
            "H2.1",
            "Failures: drill into a failed request, Failed only",
            h2_1
        ),
    ]
}

#[derive(Debug, Clone)]
struct Snap {
    phase: RunPhase,
    only: Option<String>,
    iterations: u32,
    bail: bool,
    /// (path, passed) per result.
    results: Vec<(String, bool)>,
}

fn snap(q: &mut Qa, cx: &mut AsyncWindowContext) -> Option<Snap> {
    q.read(cx, |v, cx| {
        let r = v.tools.qa_runner()?;
        let r = r.read(cx);
        let (phase, only, iterations, bail, results) = r.qa_state();
        Some(Snap {
            phase,
            only,
            iterations,
            bail,
            results: results
                .iter()
                .map(|x| {
                    let ok = x.error.is_none()
                        && x.tests
                            .iter()
                            .all(|t| t.status != rigel_script::TestStatus::Failed);
                    (x.path.clone(), ok)
                })
                .collect(),
        })
    })
    .flatten()
}

/// Open the runner with its shortcut (⌥⌘R).
async fn open_runner(q: &mut Qa, cx: &mut AsyncWindowContext) -> bool {
    q.open_collection(cx).await;
    q.key(cx, "cmd-alt-r");
    let ok = q
        .wait(cx, "the runner", 5, |v, _| v.tools.qa_runner().is_some())
        .await;
    sleep(cx, 300).await;
    ok
}

/// Click the folder chip until it shows `folder` ("" for the whole collection).
async fn pick_folder(q: &mut Qa, cx: &mut AsyncWindowContext, folder: &str) -> bool {
    for _ in 0..12 {
        let cur = snap(q, cx).and_then(|s| s.only).unwrap_or_default();
        if cur == folder {
            return true;
        }
        q.click(cx, "run-folder").await;
    }
    q.fail(format!("the folder chip never showed {folder:?}"));
    false
}

/// Click Run and wait for the run to end.
async fn run(q: &mut Qa, cx: &mut AsyncWindowContext, secs: u64) -> Option<Snap> {
    q.click(cx, "run-start").await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        sleep(cx, 250).await;
        let s = snap(q, cx)?;
        if !matches!(s.phase, RunPhase::Running | RunPhase::Idle) {
            return Some(s);
        }
        if std::time::Instant::now() > deadline {
            q.fail(format!("the run did not finish in {secs} s"));
            return Some(s);
        }
    }
}

async fn h1_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if !open_runner(q, cx).await {
        return;
    }
    q.shot(cx, "runner").await;
    pick_folder(q, cx, "01-public").await;
    let Some(s) = run(q, cx, 60).await else {
        return;
    };
    q.eq("finished", s.phase, RunPhase::Finished);
    q.eq("one result per request in 01-public", s.results.len(), 18);
    let failed: Vec<_> = s
        .results
        .iter()
        .filter(|r| !r.1)
        .map(|r| r.0.clone())
        .collect();
    q.eq("failed requests", failed, Vec::<String>::new());
    q.shot(cx, "finished").await;
}

async fn h1_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if !open_runner(q, cx).await {
        return;
    }
    pick_folder(q, cx, "").await;
    let Some(s) = run(q, cx, 120).await else {
        return;
    };
    q.eq("finished", s.phase, RunPhase::Finished);
    let n = s.results.len();
    q.check(format!("every request ran ({n})"), n >= 60);
    let failed: Vec<_> = s
        .results
        .iter()
        .filter(|r| !r.1)
        .map(|r| r.0.clone())
        .collect();
    q.note(format!("failed in a whole-collection run: {failed:?}"));
    q.shot(cx, "collection").await;
}

async fn h1_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if !open_runner(q, cx).await {
        return;
    }
    pick_folder(q, cx, "01-public").await;
    q.click(cx, "run-iter-inc").await;
    let it = snap(q, cx).map(|s| s.iterations).unwrap_or(0);
    q.eq("+ sets 2 iterations", it, 2);
    let Some(s) = run(q, cx, 90).await else {
        return;
    };
    q.eq("two results per request", s.results.len(), 36);
    q.shot(cx, "two-iterations").await;
}

/// A folder whose second request fails its test (setup: files written before the run).
fn failing_folder(q: &Qa) {
    let dir = q.collection().join("05-qa-bail");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("folder.toml"), "name = \"05 QA bail\"\nseq = 5\n");
    for (i, (name, want)) in [("ok first", 200), ("fails", 201), ("never runs", 200)]
        .iter()
        .enumerate()
    {
        let _ = std::fs::write(
            dir.join(format!("{:02}.req.toml", i + 1)),
            format!(
                "name = \"{:02} {name}\"\nseq = {}\nmethod = \"GET\"\nurl = \"{{{{base_url}}}}/health\"\n\n[scripts.tests]\ncode = '''\npm.test(\"status\", () => pm.response.to.have.status({want}));\n'''\n",
                i + 1,
                i + 1
            ),
        );
    }
}

async fn h1_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    failing_folder(q);
    if !open_runner(q, cx).await {
        return;
    }
    pick_folder(q, cx, "05-qa-bail").await;
    let Some(s) = run(q, cx, 60).await else {
        return;
    };
    q.eq("without bail all three run", s.results.len(), 3);
    q.click(cx, "run-bail").await;
    let bail = snap(q, cx).map(|s| s.bail).unwrap_or(false);
    q.check("the bail chip turns on", bail);
    let Some(s) = run(q, cx, 60).await else {
        return;
    };
    q.eq(
        "with bail the run stops after the failure",
        s.results.len(),
        2,
    );
    q.shot(cx, "bailed").await;
}

async fn h2_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    failing_folder(q);
    if !open_runner(q, cx).await {
        return;
    }
    pick_folder(q, cx, "05-qa-bail").await;
    let Some(s) = run(q, cx, 60).await else {
        return;
    };
    let failed = s.results.iter().position(|r| !r.1);
    q.eq("the second request fails", failed, Some(1));
    q.click(cx, "run-row-1").await;
    q.shot(cx, "failure-detail").await;
    q.click(cx, "run-failed-only").await;
    q.shot(cx, "failed-only").await;
}
