//! The API design window in real gpui windows: open a spec, edit it, lint,
//! diff, generate tests and docs, and contract-check a send in the app.

use std::path::{Path, PathBuf};

use gpui::TestAppContext;
use rigel_script::TestStatus;
use rigel_spec::Spec;
use rigel_testkit::fixture::Fixture;

use super::logic::contract;
use super::{SpecView, Tab};
use crate::e2e_tests::{Collection, open_app, open_view, send, test_counts, wait_until};

const SPEC: &str = r##"openapi: 3.0.3
info: {title: Pets, version: '1.0'}
servers: [{url: 'http://localhost/v1'}]
paths:
  /pets:
    post:
      operationId: createPet
      requestBody:
        required: true
        content:
          application/json:
            schema: {$ref: '#/components/schemas/NewPet'}
      responses:
        '201': {description: created}
components:
  schemas:
    NewPet:
      type: object
      required: [name]
      properties:
        name: {type: string, minLength: 1}
        age: {type: integer, minimum: 0}
"##;

fn project() -> (PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap().keep();
    std::fs::write(dir.join("rigel.toml"), "name = \"api\"\nformat = 1\n").unwrap();
    std::fs::write(dir.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
    let spec = dir.join("openapi.yaml");
    std::fs::write(&spec, SPEC).unwrap();
    (dir, spec)
}

fn opened(
    cx: &mut TestAppContext,
) -> (
    PathBuf,
    PathBuf,
    gpui::Entity<SpecView>,
    &mut gpui::VisualTestContext,
) {
    let (dir, spec) = project();
    let (view, vcx) = open_view(cx, SpecView::new);
    view.update(vcx, |v, cx| v.set_root(dir.clone(), cx));
    wait_until(vcx, "the spec to load", |c| {
        view.read_with(c, |v, _| v.path.is_some() && v.analysis.operations == 1)
    });
    (dir, spec, view, vcx)
}

#[gpui::test]
async fn spec_window_opens_and_analyses(cx: &mut TestAppContext) {
    let (_, spec, view, vcx) = opened(cx);
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.path.as_deref(), Some(spec.as_path()));
        assert_eq!(v.analysis.title, "Pets");
        assert_eq!(v.files.len(), 1);
        assert!(v.editor.read(cx).text().contains("createPet"));
        assert!(
            super::logic::flatten(&v.analysis.outline)
                .iter()
                .any(|(_, o)| o.label.contains("/pets"))
        );
    });
}

#[gpui::test]
async fn editing_shows_diagnostics_and_jump_moves_the_caret(cx: &mut TestAppContext) {
    let (_, _, view, vcx) = opened(cx);
    let broken = SPEC.replace(
        "operationId: createPet",
        "operationId: createPet\n      parameters: oops",
    );
    view.update(vcx, |v, cx| {
        v.editor.update(cx, |e, cx| e.set_text(&broken, cx));
        v.analyze(cx);
    });
    wait_until(vcx, "an error", |c| {
        view.read_with(c, |v, _| v.analysis.counts().0 > 0)
    });
    let d = view.read_with(vcx, |v, _| {
        v.analysis
            .diags
            .iter()
            .find(|d| d.severity == rigel_spec::diag::Severity::Error)
            .cloned()
            .unwrap()
    });
    vcx.update(|window, app| {
        view.update(app, |v, cx| v.jump(d.line, d.column, window, cx));
    });
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.tab, Tab::Editor);
        let text = v.editor.read(cx).text();
        let caret = v.editor.read(cx).caret_byte();
        let line = text[..caret].matches('\n').count() as u32 + 1;
        assert_eq!(line, d.line, "caret on line {line}");
    });
}

#[gpui::test]
async fn save_writes_the_file_and_format_pretty_prints_json(cx: &mut TestAppContext) {
    let (_, spec, view, vcx) = opened(cx);
    view.update(vcx, |v, cx| {
        v.editor
            .update(cx, |e, cx| e.set_text(&format!("{SPEC}# edited\n"), cx));
        v.dirty = true;
        v.save(cx);
    });
    wait_until(vcx, "the save", |c| view.read_with(c, |v, _| !v.dirty));
    assert!(std::fs::read_to_string(&spec).unwrap().contains("# edited"));

    // A compact JSON spec is pretty-printed.
    let json = spec.with_file_name("compact.json");
    std::fs::write(
        &json,
        r#"{"openapi":"3.0.3","info":{"title":"J","version":"1"},"paths":{}}"#,
    )
    .unwrap();
    view.update(vcx, |v, cx| v.open_file(json.clone(), cx));
    wait_until(vcx, "the json spec", |c| {
        view.read_with(c, |v, _| v.analysis.title == "J")
    });
    view.update(vcx, |v, cx| v.format(cx));
    let text = view.read_with(vcx, |v, cx| v.editor.read(cx).text());
    assert!(text.lines().count() > 3, "{text}");
}

#[gpui::test]
async fn disabling_a_rule_removes_its_findings_and_saves_the_config(cx: &mut TestAppContext) {
    let (dir, _, view, vcx) = opened(cx);
    let rule = view.read_with(vcx, |v, _| {
        v.analysis
            .diags
            .iter()
            .find(|d| d.rule == "operation-summary")
            .map(|d| d.rule.clone())
    });
    let rule = rule.expect("operation-summary should fire on the sample spec");
    view.update(vcx, |v, cx| v.set_rule_enabled(&rule, false, cx));
    wait_until(vcx, "the rule to stop firing", |c| {
        view.read_with(c, |v, _| v.analysis.diags.iter().all(|d| d.rule != rule))
    });
    let cfg = std::fs::read_to_string(dir.join(".rigel-lint.toml")).unwrap();
    assert!(cfg.contains("operation-summary = \"off\""), "{cfg}");
    // And back on.
    view.update(vcx, |v, cx| v.set_rule_enabled(&rule, true, cx));
    wait_until(vcx, "the rule to fire again", |c| {
        view.read_with(c, |v, _| v.analysis.diags.iter().any(|d| d.rule == rule))
    });
}

#[gpui::test]
async fn diff_view_highlights_breaking_changes(cx: &mut TestAppContext) {
    let (dir, _, view, vcx) = opened(cx);
    // The baseline had an extra optional property and a looser minimum.
    let old = dir.join("old.yaml");
    std::fs::write(
        &old,
        SPEC.replace(
            "age: {type: integer, minimum: 0}",
            "age: {type: integer}\n        tag: {type: string}",
        ),
    )
    .unwrap();
    view.update(vcx, |v, cx| {
        v.set_tab(Tab::Diff, cx);
        v.set_base(old.clone(), cx);
    });
    wait_until(vcx, "the diff", |c| {
        view.read_with(c, |v, _| v.diff.is_some())
    });
    let r = view.read_with(vcx, |v, _| v.diff.clone().unwrap().unwrap());
    assert!(
        r.changes
            .iter()
            .any(|c| c.id == "request-constraint-tightened"),
        "{:?}",
        r.changes
    );
    assert!(r.has_breaking());
    // Identical specs: no differences.
    view.update(vcx, |v, cx| v.set_base(dir.join("openapi.yaml"), cx));
    wait_until(vcx, "the empty diff", |c| {
        view.read_with(c, |v, _| {
            v.diff
                .as_ref()
                .is_some_and(|d| d.as_ref().is_ok_and(|r| r.changes.is_empty()))
        })
    });
    // A baseline that does not parse is reported, not hidden.
    let bad = dir.join("bad.yaml");
    std::fs::write(&bad, "openapi: [").unwrap();
    view.update(vcx, |v, cx| v.set_base(bad, cx));
    wait_until(vcx, "the diff error", |c| {
        view.read_with(c, |v, _| v.diff.as_ref().is_some_and(|d| d.is_err()))
    });
}

#[gpui::test]
async fn test_generation_previews_and_writes_requests(cx: &mut TestAppContext) {
    let (dir, _, view, vcx) = opened(cx);
    view.update(vcx, |v, cx| v.set_tab(Tab::Tests, cx));
    wait_until(vcx, "the preview", |c| {
        view.read_with(c, |v, _| !v.preview.is_empty())
    });
    let n = view.read_with(vcx, |v, _| v.preview.len());
    assert!(n >= 4, "{n}");
    // Deselecting every kind but one shrinks the preview.
    view.update(vcx, |v, cx| {
        for k in rigel_spec::testgen::CaseKind::ALL {
            if k != rigel_spec::testgen::CaseKind::Positive {
                v.toggle_kind(k, cx);
            }
        }
    });
    wait_until(vcx, "the smaller preview", |c| {
        view.read_with(c, |v, _| v.preview.len() == 1)
    });
    view.update(vcx, |v, cx| {
        for k in rigel_spec::testgen::CaseKind::ALL {
            if k != rigel_spec::testgen::CaseKind::Positive {
                v.toggle_kind(k, cx);
            }
        }
    });
    wait_until(vcx, "the full preview", |c| {
        view.read_with(c, |v, _| v.preview.len() == n)
    });
    view.update(vcx, |v, cx| v.generate(cx));
    wait_until(vcx, "the files", |c| {
        view.read_with(c, |v, _| v.note.as_ref().is_some_and(|n| !n.error))
    });
    let c = rigel_model::fs::load_collection(&dir).unwrap();
    let count = count_requests(&c.root);
    assert_eq!(count, n, "requests on disk");
    assert!(
        dir.join("tests/generated/createpet/01-positive.req.toml")
            .is_file()
    );
}

fn count_requests(f: &rigel_model::Folder) -> usize {
    f.items
        .iter()
        .map(|i| match i {
            rigel_model::Item::Folder(f) => count_requests(f),
            rigel_model::Item::Request(_) => 1,
        })
        .sum()
}

#[gpui::test]
async fn docs_site_previews_and_writes(cx: &mut TestAppContext) {
    let (dir, _, view, vcx) = opened(cx);
    view.update(vcx, |v, cx| v.set_tab(Tab::Docs, cx));
    wait_until(vcx, "the docs preview", |c| {
        view.read_with(c, |v, _| !v.docs_files.is_empty())
    });
    assert!(view.read_with(vcx, |v, _| {
        v.docs_files.iter().any(|(n, _)| n == "index.html")
    }));
    view.update(vcx, |v, cx| v.write_docs(cx));
    wait_until(vcx, "the site", |c| {
        view.read_with(c, |v, _| v.docs_written.is_some())
    });
    let index = std::fs::read_to_string(dir.join("docs-site/index.html")).unwrap();
    assert!(index.contains("Pets") && index.contains("/pets"));
}

fn spec_for_json_route(items: &str) -> String {
    format!(
        "openapi: 3.0.3\ninfo: {{title: t, version: '1'}}\npaths:\n  /json:\n    get:\n      responses:\n        '200':\n          description: ok\n          content:\n            application/json:\n              schema:\n                type: object\n                required: [ok, items]\n                properties:\n                  ok: {{type: boolean}}\n                  items: {{type: array, items: {{type: {items}}}}}\n"
    )
}

fn contract_send(cx: &mut TestAppContext, items: &str) -> (usize, usize, String) {
    let app = Fixture::start();
    let mut c = Collection::new();
    c.env("dev", &[("base", &app.url())]);
    let path = c.request("json", "GET", "/json", "", "");
    let (view, vcx) = open_app(cx, &c.dir);
    view.update(vcx, |v, cx| v.set_env(Some(0), cx));
    let spec = Spec::from_text(&spec_for_json_route(items), None).unwrap();
    contract::set_spec(&c.dir, Path::new("openapi.yaml"), spec);
    let shown = send(&view, vcx, &path);
    let r = shown.response();
    let (passed, failed) = test_counts(r);
    let error = r
        .tests
        .iter()
        .find(|t| t.status == TestStatus::Failed)
        .and_then(|t| t.error.clone())
        .unwrap_or_default();
    assert_eq!(r.tests[0].name, "contract: GET /json");
    (passed, failed, error)
}

#[gpui::test]
async fn contract_check_of_a_send_passes(cx: &mut TestAppContext) {
    let (passed, failed, error) = contract_send(cx, "integer");
    assert_eq!((passed, failed), (1, 0), "{error}");
}

#[gpui::test]
async fn contract_check_of_a_send_fails_correctly(cx: &mut TestAppContext) {
    let (passed, failed, error) = contract_send(cx, "string");
    assert_eq!((passed, failed), (0, 1));
    assert!(error.contains("$.items[0]"), "{error}");
    assert!(error.contains("expected string"), "{error}");
}

#[gpui::test]
async fn contract_tab_lists_verdicts_and_toggles(cx: &mut TestAppContext) {
    let (dir, _, view, vcx) = opened(cx);
    view.update(vcx, |v, cx| {
        v.set_tab(Tab::Contract, cx);
        v.use_as_contract(cx);
    });
    assert_eq!(
        contract::status(&dir).map(|(_, on)| on),
        Some(true),
        "contract is set and on"
    );
    view.update(vcx, |v, cx| v.set_contract_enabled(false, cx));
    assert_eq!(contract::status(&dir).map(|(_, on)| on), Some(false));
    assert!(contract::current(&dir).is_none());
    view.update(vcx, |v, cx| v.set_contract_enabled(true, cx));
    assert!(contract::current(&dir).is_some());
}
