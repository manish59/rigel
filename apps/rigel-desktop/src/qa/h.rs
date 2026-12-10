//! QA cases, suite H: the collection runner (see `docs/qa/cases/H.md`).

use gpui::AsyncWindowContext;

use super::{Case, Qa, sleep};
use crate::panels::runner::model::RunPhase;

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        ("H1.1", "Run one folder: every request passes", h1_1),
        ("H1.2", "Run the whole folder", h1_2),
        ("H1.3", "Iterations: 2 runs every request twice", h1_3),
        ("H1.4", "Stop on first failure (bail)", h1_4),
        (
            "H2.1",
            "Failures: drill into a failed request, Failed only",
            h2_1
        ),
        (
            "H1.5",
            "Run folder / Run folder from the sidebar; the Folder dropdown",
            h1_5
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

/// The runner's folder dropdown entries: (path, label, depth).
fn folder_list(q: &mut Qa, cx: &mut AsyncWindowContext) -> Vec<(Option<String>, String, usize)> {
    q.read(cx, |v, cx| {
        v.tools
            .qa_runner()
            .map(|r| r.read(cx).folder_list())
            .unwrap_or_default()
    })
    .unwrap_or_default()
}

/// Open the Folder dropdown and click `folder` ("" for the whole collection).
async fn pick_folder(q: &mut Qa, cx: &mut AsyncWindowContext, folder: &str) -> bool {
    let want = (!folder.is_empty()).then(|| folder.to_owned());
    let Some(i) = folder_list(q, cx).iter().position(|f| f.0 == want) else {
        q.fail(format!("the Folder dropdown has no {folder:?}"));
        return false;
    };
    if !q.click(cx, "run-folder").await {
        return false;
    }
    let open = q
        .wait(cx, "the Folder dropdown to open", 3, |v, cx| {
            v.tools
                .qa_runner()
                .is_some_and(|r| r.read(cx).folder_menu_open())
        })
        .await;
    if !open || !q.click(cx, &format!("run-folder-opt-{i}")).await {
        return false;
    }
    let w2 = want.clone();
    q.wait(cx, &format!("the runner on {folder:?}"), 3, move |v, cx| {
        v.tools.qa_runner().is_some_and(|r| {
            let r = r.read(cx);
            !r.folder_menu_open() && r.qa_state().1 == w2
        })
    })
    .await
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
    q.note(format!("failed in a whole-folder run: {failed:?}"));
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

async fn h1_5(q: &mut Qa, cx: &mut AsyncWindowContext) {
    // A nested folder (setup: written into the case's copy before it opens).
    let nested = q.collection().join("02-crud/qa-nested");
    let _ = std::fs::create_dir_all(&nested);
    let _ = std::fs::write(
        nested.join("folder.toml"),
        "name = \"QA nested\"\nseq = 99\n",
    );
    let _ = std::fs::copy(
        q.collection().join("01-public/01-health.req.toml"),
        nested.join("01-health.req.toml"),
    );
    q.open_collection(cx).await;
    // Right-click the nested folder: Run folder… opens the runner on it.
    let key = q.reveal_row(cx, "02-crud/qa-nested").await;
    if !q
        .context(cx, &key, "Run folder…", Some("folder-menu"))
        .await
    {
        return;
    }
    let ok = q
        .wait(cx, "the runner on the folder", 10, |v, cx| {
            v.tools
                .qa_runner()
                .is_some_and(|r| r.read(cx).qa_state().1.as_deref() == Some("02-crud/qa-nested"))
        })
        .await;
    q.check("Run folder… opens the runner on that folder", ok);
    q.shot(cx, "runner-on-folder").await;
    let Some(s) = run(q, cx, 60).await else {
        return;
    };
    q.eq("the nested folder's one request ran", s.results.len(), 1);
    q.check("it passed", s.results.first().is_some_and(|r| r.1));
    // The Folder field is a dropdown: the whole collection, then every folder, nested
    // folders one level deeper.
    let list = folder_list(q, cx);
    q.eq(
        "the first entry is the whole folder",
        list.first().map(|f| (f.0.clone(), f.2)),
        Some((None, 0)),
    );
    let depth_of = |p: &str| list.iter().find(|f| f.0.as_deref() == Some(p)).map(|f| f.2);
    // One project tree (ADR 0035): the project's top-level folder is one level in, its
    // folders two, the nested one three.
    q.eq(
        "a folder of the top-level folder is two levels in",
        depth_of("02-crud"),
        Some(2),
    );
    q.eq(
        "the nested folder is three levels in",
        depth_of("02-crud/qa-nested"),
        Some(3),
    );
    let parent = list.iter().position(|f| f.0.as_deref() == Some("02-crud"));
    let child = list
        .iter()
        .position(|f| f.0.as_deref() == Some("02-crud/qa-nested"));
    q.check(
        "the nested folder is listed under its parent",
        parent.zip(child).is_some_and(|(a, b)| b > a),
    );
    q.click(cx, "run-folder").await;
    q.wait(cx, "the Folder dropdown", 3, |v, cx| {
        v.tools
            .qa_runner()
            .is_some_and(|r| r.read(cx).folder_menu_open())
    })
    .await;
    for (i, f) in list.iter().enumerate() {
        let shown = q.shown(cx, &format!("run-folder-opt-{i}")).await;
        q.check(format!("dropdown entry {i} ({}) is shown", f.1), shown);
    }
    q.shot(cx, "folder-dropdown").await;
    // Pick 01-public from the dropdown and run it.
    if let Some(i) = list
        .iter()
        .position(|f| f.0.as_deref() == Some("01-public"))
    {
        q.click(cx, &format!("run-folder-opt-{i}")).await;
    }
    let only = snap(q, cx).and_then(|s| s.only);
    q.eq(
        "picking 01-public selects it",
        only.as_deref(),
        Some("01-public"),
    );
    let Some(s) = run(q, cx, 60).await else {
        return;
    };
    q.eq("one result per request in 01-public", s.results.len(), 18);
    // Close the runner; collapse the folders and right-click the empty sidebar: Run
    // project… opens it on the whole project.
    q.key(cx, "cmd-alt-r");
    q.wait(cx, "the runner to close", 5, |v, _| {
        v.tools.qa_runner().is_none()
    })
    .await;
    for f in ["01-public", "02-crud", "03-auth", "04-errors"] {
        let f2 = f.to_owned();
        let open = q
            .read(cx, move |v, _| v.expanded.contains(&f2))
            .unwrap_or(false);
        if open {
            let k = q.row_key(cx, f);
            q.click(cx, &k).await;
        }
    }
    sleep(cx, 300).await;
    if !q
        .context(cx, "sidebar-body", "Run project", Some("collection-menu"))
        .await
    {
        return;
    }
    let ok = q
        .wait(cx, "the runner on the whole project", 10, |v, cx| {
            v.tools
                .qa_runner()
                .is_some_and(|r| r.read(cx).qa_state().1.is_none())
        })
        .await;
    q.check("Run project… opens the runner on the whole project", ok);
    q.shot(cx, "runner-on-collection").await;
}
