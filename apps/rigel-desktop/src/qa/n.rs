//! QA cases, suite N: API design (see `docs/qa/cases/N.md`).
//!
//! The API design window opens from the command palette (it has no shortcut). Setup copies
//! spec files into the case's collection copy, as a team keeps its OpenAPI next to its
//! requests. The SARIF save dialog and "Open in browser" are OS / system-browser steps:
//! SARIF is written through the dialog answer's own call, the browser is manual.

use std::path::{Path, PathBuf};

use gpui::{AsyncWindowContext, Entity};

use super::{Case, Qa, sleep};
use crate::panels::spec::SpecView;

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        (
            "N1.1",
            "Spec editor: opens the collection's spec, outline, jump",
            n1_1
        ),
        ("N1.2", "Spec editor: live diagnostics, save, reopen", n1_2),
        ("N1.3", "Spec editor: switch spec file", n1_3),
        (
            "N2.1",
            "Lint: problems, severity filter, rule switch, SARIF",
            n2_1
        ),
        (
            "N2.2",
            "Spec diff: breaking changes against the previous version",
            n2_2
        ),
        (
            "N2.3",
            "Test generation: preview, kinds, write into the collection",
            n2_3
        ),
        ("N2.4", "Documentation site: files listed and written", n2_4),
        ("N2.5", "Contract: sends are checked against the spec", n2_5),
    ]
}

/// Copy the test API's spec (and the QA fixtures) into the collection, as `api/…`.
fn setup_specs(q: &mut Qa) -> PathBuf {
    let api = q.collection().join("api");
    let _ = std::fs::create_dir_all(&api);
    let pairs = [
        (
            PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../testenv/api-server/openapi.yaml"
            )),
            "openapi.yaml",
        ),
        (q.data("import/openapi3.yaml"), "shop-v1.openapi.yaml"),
        (q.data("import/openapi3-v2.yaml"), "shop-v2.openapi.yaml"),
        (q.data("import/openapi3-lint.yaml"), "lint.openapi.yaml"),
    ];
    for (from, to) in pairs {
        if let Err(e) = std::fs::copy(&from, api.join(to)) {
            q.fail(format!("setup: copy {} failed: {e}", from.display()));
        }
    }
    api
}

fn spec(q: &mut Qa, cx: &mut AsyncWindowContext) -> Option<Entity<SpecView>> {
    q.read(cx, |v, _| v.tools.spec.clone()).flatten()
}

fn read_spec<R>(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    f: impl FnOnce(&SpecView) -> R,
) -> Option<R> {
    q.read(cx, |v, cx| v.tools.spec.as_ref().map(|s| f(s.read(cx))))
        .flatten()
}

/// Open the collection, then the API design window from the palette; waits until a spec
/// is open and analysed.
async fn open_spec(q: &mut Qa, cx: &mut AsyncWindowContext, command: &str) -> bool {
    q.open_collection(cx).await;
    if !q.palette(cx, command).await {
        return false;
    }
    q.wait(cx, "the API design window with a spec", 15, |v, cx| {
        v.tools.open == Some(crate::panels::host::Tool::Spec)
            && v.tools.spec.as_ref().is_some_and(|s| {
                let s = s.read(cx);
                s.path.is_some() && s.analysis.operations > 0
            })
    })
    .await
}

/// Pick the spec whose file name ends with `name` in the spec picker.
async fn pick_spec(q: &mut Qa, cx: &mut AsyncWindowContext, name: &str) -> bool {
    let files = read_spec(q, cx, |s| s.files.clone()).unwrap_or_default();
    let Some(ix) = files.iter().position(|f| f.ends_with(name)) else {
        q.fail(format!("{name} is not offered ({files:?})"));
        return false;
    };
    q.click(cx, "spec-pick").await;
    q.click(cx, &format!("spec-file-{ix}")).await;
    let n = name.to_owned();
    q.wait(cx, &format!("{name} to open"), 10, move |v, cx| {
        v.tools.spec.as_ref().is_some_and(|s| {
            let s = s.read(cx);
            s.path.as_ref().is_some_and(|p| p.ends_with(&n)) && !s.dirty
        })
    })
    .await
}

async fn n1_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    setup_specs(q);
    if !open_spec(q, cx, "API: edit an OpenAPI spec").await {
        return;
    }
    let (path, ops, title, outline) = read_spec(q, cx, |s| {
        (
            s.path.clone(),
            s.analysis.operations,
            s.analysis.title.clone(),
            s.analysis.outline.len(),
        )
    })
    .unwrap_or_default();
    q.check(
        format!("the collection's spec opened ({path:?})"),
        path.as_ref()
            .is_some_and(|p| p.ends_with("api/openapi.yaml")),
    );
    q.eq("title", title.as_str(), "Rigel test API");
    q.check(format!("operations found ({ops})"), ops >= 10);
    q.check(format!("outline has entries ({outline})"), outline > 0);
    for t in 0..6 {
        let shown = q.shown(cx, &format!("spec-tab-{t}")).await;
        q.check(format!("tab {t} is shown"), shown);
    }
    q.shot(cx, "editor").await;
    // Click an outline row: the editor jumps there.
    q.click(cx, "spec-outline-3").await;
    sleep(cx, 300).await;
    q.shot(cx, "outline-jump").await;
}

async fn n1_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let api = setup_specs(q);
    if !open_spec(q, cx, "API: edit an OpenAPI spec").await {
        return;
    }
    if !pick_spec(q, cx, "shop-v1.openapi.yaml").await {
        return;
    }
    let (e0, _, _) = read_spec(q, cx, |s| s.analysis.counts()).unwrap_or_default();
    q.eq("a valid spec has no errors", e0, 0);
    // Type a broken line at the end of the spec.
    let key = read_spec(q, cx, |s| {
        format!("code-editor-{}", s.editor.entity_id().as_u64())
    })
    .unwrap_or_default();
    if !q.click(cx, &key).await {
        return;
    }
    q.key(cx, "cmd-down");
    q.key(cx, "enter");
    q.type_text(cx, "x-broken: [unclosed");
    let ok = q
        .wait(cx, "live diagnostics to report the error", 10, |v, cx| {
            v.tools.spec.as_ref().is_some_and(|s| {
                let s = s.read(cx);
                s.dirty && s.analysis.counts().0 > 0
            })
        })
        .await;
    q.check("the broken spec shows an error and is unsaved", ok);
    q.shot(cx, "error").await;
    // Fix it (undo), save, and the file on disk holds the saved text.
    q.key(cx, "cmd-z");
    q.type_text(cx, "x-owner: qa");
    sleep(cx, 400).await;
    q.click(cx, "spec-save").await;
    q.wait(cx, "the spec to save", 5, |v, cx| {
        v.tools.spec.as_ref().is_some_and(|s| !s.read(cx).dirty)
    })
    .await;
    let text = std::fs::read_to_string(api.join("shop-v1.openapi.yaml")).unwrap_or_default();
    q.contains("the saved file has the edit", &text, "x-owner: qa");
    q.shot(cx, "saved").await;
}

async fn n1_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    setup_specs(q);
    if !open_spec(q, cx, "API: edit an OpenAPI spec").await {
        return;
    }
    q.click(cx, "spec-pick").await;
    q.shot(cx, "picker").await;
    let files = read_spec(q, cx, |s| s.files.len()).unwrap_or(0);
    q.check(
        format!("the picker lists the 4 specs ({files})"),
        files >= 4,
    );
    q.click(cx, "spec-picker-scrim").await;
    if pick_spec(q, cx, "shop-v2.openapi.yaml").await {
        let title = read_spec(q, cx, |s| s.analysis.version.clone()).unwrap_or_default();
        q.eq("version of the picked spec", title.as_str(), "2.0.0");
    }
    q.shot(cx, "switched").await;
}

async fn n2_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let api = setup_specs(q);
    if !open_spec(q, cx, "API: lint problems and rules").await {
        return;
    }
    if !pick_spec(q, cx, "lint.openapi.yaml").await {
        return;
    }
    q.click(cx, "spec-tab-1").await;
    let n = read_spec(q, cx, |s| s.analysis.diags.len()).unwrap_or(0);
    q.check(format!("the lint target has findings ({n})"), n > 0);
    let rules: Vec<String> = read_spec(q, cx, |s| {
        s.analysis.diags.iter().map(|d| d.rule.clone()).collect()
    })
    .unwrap_or_default();
    q.note(format!("rules: {rules:?}"));
    q.shot(cx, "problems").await;
    for (i, name) in ["all", "errors", "warnings", "other"].iter().enumerate() {
        q.click(cx, &format!("spec-sev-{i}")).await;
        let sev = read_spec(q, cx, |s| s.sev).unwrap_or(99);
        q.eq(&format!("filter {name}"), sev, i);
    }
    q.click(cx, "spec-sev-0").await;
    // Rules: switch the first rule off; its findings go away and the setting is saved.
    q.click(cx, "spec-rules").await;
    q.shot(cx, "rules").await;
    let before = read_spec(q, cx, |s| s.analysis.diags.len()).unwrap_or(0);
    q.click(cx, "spec-rule-on-0").await;
    sleep(cx, 600).await;
    let (after, cfg_path) =
        read_spec(q, cx, |s| (s.analysis.diags.len(), s.cfg_path.clone())).unwrap_or_default();
    q.note(format!("findings {before} -> {after}"));
    q.check(
        format!("the lint config was written ({})", cfg_path.display()),
        cfg_path.is_file(),
    );
    q.shot(cx, "rule-off").await;
    q.click(cx, "spec-rule-on-0").await;
    // Export SARIF: the button opens a save dialog (manual); its answer is written.
    q.point_at(cx, "spec-sarif").await;
    let out = api.join("lint.sarif");
    let o2 = out.clone();
    if let Some(s) = spec(q, cx) {
        let _ = cx.update(|_, app| s.update(app, |v, cx| v.qa_save_sarif(&o2, cx)));
    }
    sleep(cx, 300).await;
    let sarif: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out).unwrap_or_default())
            .unwrap_or_default();
    q.eq(
        "SARIF version",
        sarif["version"].as_str().unwrap_or(""),
        "2.1.0",
    );
    q.check(
        "SARIF lists results",
        sarif["runs"][0]["results"]
            .as_array()
            .is_some_and(|r| !r.is_empty()),
    );
    q.shot(cx, "sarif").await;
}

async fn n2_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    setup_specs(q);
    if !open_spec(q, cx, "API: compare spec versions").await {
        return;
    }
    if !pick_spec(q, cx, "shop-v2.openapi.yaml").await {
        return;
    }
    q.click(cx, "spec-tab-2").await;
    q.shot(cx, "no-base").await;
    let files = read_spec(q, cx, |s| s.files.clone()).unwrap_or_default();
    let Some(ix) = files
        .iter()
        .position(|f| f.ends_with("shop-v1.openapi.yaml"))
    else {
        q.fail("v1 is not offered as a baseline");
        return;
    };
    q.click(cx, "spec-base").await;
    q.click(cx, &format!("spec-file-{ix}")).await;
    let ok = q
        .wait(cx, "the diff", 10, |v, cx| {
            v.tools
                .spec
                .as_ref()
                .is_some_and(|s| s.read(cx).diff.is_some())
        })
        .await;
    if !ok {
        return;
    }
    let report = read_spec(q, cx, |s| match &s.diff {
        Some(Ok(r)) => Ok(r
            .changes
            .iter()
            .map(|c| {
                (
                    c.impact.as_str().to_owned(),
                    format!("{} {}", c.operation, c.message),
                )
            })
            .collect::<Vec<_>>()),
        Some(Err(e)) => Err(e.clone()),
        None => Err("none".into()),
    });
    let Some(Ok(changes)) = report else {
        q.fail(format!("diff failed: {report:?}"));
        return;
    };
    q.note(format!("changes: {changes:?}"));
    let breaking: Vec<&(String, String)> =
        changes.iter().filter(|(i, _)| i == "breaking").collect();
    q.check(
        format!("breaking changes found ({})", breaking.len()),
        breaking.len() >= 2,
    );
    q.check(
        "the removed GET /orders is breaking",
        breaking.iter().any(|(_, m)| m.contains("/orders")),
    );
    q.check(
        "the added DELETE /users/{id} is not breaking",
        changes
            .iter()
            .any(|(i, m)| i != "breaking" && m.to_lowercase().contains("delete")),
    );
    q.shot(cx, "diff").await;
    q.click(cx, "spec-diff-filter-1").await;
    let only = read_spec(q, cx, |s| s.only_breaking).unwrap_or(false);
    q.check("Breaking only is on", only);
    q.shot(cx, "breaking-only").await;
    // "Copy" writes the system clipboard: shown, clicked in the manual list.
    q.point_at(cx, "spec-diff-copy").await;
}

async fn n2_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    setup_specs(q);
    if !open_spec(q, cx, "API: generate tests from a spec").await {
        return;
    }
    if !pick_spec(q, cx, "shop-v1.openapi.yaml").await {
        return;
    }
    q.click(cx, "spec-tab-3").await;
    q.wait(cx, "the test preview", 10, |v, cx| {
        v.tools
            .spec
            .as_ref()
            .is_some_and(|s| !s.read(cx).preview.is_empty())
    })
    .await;
    let all = read_spec(q, cx, |s| s.preview.len()).unwrap_or(0);
    q.check(format!("tests are previewed ({all})"), all > 0);
    q.shot(cx, "preview").await;
    // "Missing required field" is on by default: switching it off gives fewer tests.
    q.click(cx, "spec-kind-1").await;
    sleep(cx, 600).await;
    let fewer = read_spec(q, cx, |s| s.preview.len()).unwrap_or(0);
    q.check(
        format!("fewer tests without missing-required ({all} -> {fewer})"),
        fewer < all,
    );
    q.click(cx, "spec-kind-1").await;
    sleep(cx, 600).await;
    // "Positive" is off by default: switching it on adds the happy-path requests.
    q.click(cx, "spec-kind-0").await;
    sleep(cx, 600).await;
    let more = read_spec(q, cx, |s| s.preview.len()).unwrap_or(0);
    q.check(
        format!("more tests with positive ({all} -> {more})"),
        more > all,
    );
    q.shot(cx, "with-positive").await;
    q.click(cx, "spec-kind-0").await;
    sleep(cx, 600).await;
    let back = read_spec(q, cx, |s| s.preview.len()).unwrap_or(0);
    q.eq("back to the default kinds", back, all);
    q.click(cx, "spec-case-1").await;
    q.shot(cx, "case-detail").await;
    // A target outside the collection is refused.
    let target = read_spec(q, cx, |s| s.target.clone());
    q.fill(cx, target.clone(), "../outside").await;
    q.click(cx, "spec-generate").await;
    sleep(cx, 300).await;
    let note = read_spec(q, cx, |s| {
        s.note.as_ref().map(|n| (n.text.clone(), n.error))
    })
    .flatten();
    q.check(
        format!("a folder outside the collection is refused ({note:?})"),
        note.as_ref().is_some_and(|(_, e)| *e),
    );
    q.fill(cx, target, "tests/generated").await;
    q.click(cx, "spec-generate").await;
    q.wait(cx, "the tests to be written", 10, |v, cx| {
        v.tools.spec.as_ref().is_some_and(|s| {
            s.read(cx)
                .note
                .as_ref()
                .is_some_and(|n| n.text.starts_with("Wrote"))
        })
    })
    .await;
    let dir = q.collection().join("tests/generated");
    let n = count_files(&dir, ".req.toml");
    q.eq("request files written", n, all);
    q.shot(cx, "written").await;
}

fn count_files(dir: &Path, suffix: &str) -> usize {
    let mut n = 0;
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.to_string_lossy().ends_with(suffix) {
                n += 1;
            }
        }
    }
    n
}

async fn n2_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    setup_specs(q);
    if !open_spec(q, cx, "API: generate documentation site").await {
        return;
    }
    q.click(cx, "spec-tab-4").await;
    q.wait(cx, "the site's file list", 10, |v, cx| {
        v.tools
            .spec
            .as_ref()
            .is_some_and(|s| !s.read(cx).docs_files.is_empty())
    })
    .await;
    let files = read_spec(q, cx, |s| s.docs_files.clone()).unwrap_or_default();
    q.check(
        format!("index.html is listed ({} files)", files.len()),
        files.iter().any(|(p, _)| p == "index.html"),
    );
    q.shot(cx, "files").await;
    let title = read_spec(q, cx, |s| s.docs_title.clone());
    q.fill(cx, title, "QA API docs").await;
    q.click(cx, "spec-docs-refresh").await;
    q.click(cx, "spec-docs-write").await;
    q.wait(cx, "the site to be written", 10, |v, cx| {
        v.tools
            .spec
            .as_ref()
            .is_some_and(|s| s.read(cx).docs_written.is_some())
    })
    .await;
    let index = q.collection().join("docs-site/index.html");
    let html = std::fs::read_to_string(&index).unwrap_or_default();
    q.contains("the written index.html has the title", &html, "QA API docs");
    q.check(
        "the page needs no network (no http(s) script or style links)",
        !html.contains("<script src=\"http")
            && !html.contains("<link rel=\"stylesheet\" href=\"http"),
    );
    // "Open" opens the system browser: shown, clicked in the manual list.
    q.point_at(cx, "spec-docs-open").await;
    q.shot(cx, "written").await;
}

async fn n2_5(q: &mut Qa, cx: &mut AsyncWindowContext) {
    setup_specs(q);
    if !open_spec(q, cx, "API: contract testing").await {
        return;
    }
    q.click(cx, "spec-tab-5").await;
    q.shot(cx, "contract-off").await;
    q.click(cx, "spec-contract-use").await;
    let root = q.collection();
    let r2 = root.clone();
    q.wait(cx, "the contract to be in use", 5, move |_, _| {
        crate::panels::spec::logic::contract::status(&r2).is_some_and(|(_, on)| on)
    })
    .await;
    q.shot(cx, "contract-on").await;
    q.key(cx, "escape");
    sleep(cx, 300).await;
    // Send two documented requests; their verdicts appear in the Contract tab.
    for rel in [
        "01-public/01-health.req.toml",
        "01-public/09-status-418.req.toml",
    ] {
        if q.open(cx, rel).await {
            let o = q.send(cx).await;
            q.note(format!("{rel}: {}", o.status()));
        }
    }
    let r3 = root.clone();
    q.wait(cx, "contract verdicts", 10, move |_, _| {
        crate::panels::spec::logic::contract::recent(&r3).len() >= 2
    })
    .await;
    let entries = crate::panels::spec::logic::contract::recent(&root);
    for e in &entries {
        q.note(format!(
            "{} {} {} -> {} violation(s)",
            e.operation,
            e.url,
            e.status,
            e.violations.len()
        ));
    }
    let health = entries.iter().find(|e| e.url.ends_with("/health"));
    q.check(
        "GET /health conforms to the spec",
        health.is_some_and(|e| e.violations.is_empty()),
    );
    q.palette(cx, "API: contract testing").await;
    q.click(cx, "spec-tab-5").await;
    q.shot(cx, "verdicts").await;
    // Switch off, then clear the log.
    q.click(cx, "spec-contract-on").await;
    let on = crate::panels::spec::logic::contract::status(&root).is_some_and(|(_, on)| on);
    q.check("the switch turns checking off", !on);
    q.click(cx, "spec-contract-clear").await;
    sleep(cx, 300).await;
    q.eq(
        "Clear empties the verdict log",
        crate::panels::spec::logic::contract::recent(&root).len(),
        0,
    );
    q.shot(cx, "cleared").await;
}
