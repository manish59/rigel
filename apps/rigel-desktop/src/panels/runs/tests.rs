//! Opens the Runs window against a real (local) demo server, runs a saved
//! configuration twice with one failing change, then compares and re-runs.

use std::collections::BTreeMap;
use std::path::Path;

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_model::run_config::{RunConfig, save_run_config};
use rigel_model::{Request, Script, ScriptLang};

use super::{Pane, RunsContext, RunsView, Sel};

/// The demo collection plus `checks/health` with an assertion on `expected`.
pub(crate) fn collection(dir: &Path, port: u16) {
    crate::demo::save_at(dir, port);
    let mut req = Request::new("Health", "GET", "{{base_url}}/health");
    req.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.test('status matches', () => pm.response.to.have.status(Number(pm.variables.get('expected') || 200)));".into(),
    });
    rigel_model::fs::save_request(&dir.join("checks/health.req.toml"), &req).unwrap();
    let mut cfg = RunConfig::named("Smoke");
    cfg.selection = vec!["checks".into()];
    cfg.description = "Health check".into();
    save_run_config(dir, &cfg).unwrap();
}

fn wait(vcx: &mut VisualTestContext, view: &Entity<RunsView>, ok: impl Fn(&RunsView) -> bool) {
    for _ in 0..400 {
        vcx.run_until_parked();
        if view.read_with(vcx, |v, _| ok(v)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("timed out waiting for the Runs window");
}

#[gpui::test]
async fn run_saved_config_twice_compare_and_rerun(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = crate::demo_server::bind().unwrap();
    crate::exec::runtime().spawn(crate::demo_server::serve(listener));
    collection(dir.path(), port);

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, true);
    });
    let (view, vcx) = cx.add_window_view(RunsView::new);
    view.update(vcx, |v, cx| {
        v.set_context(
            RunsContext {
                root: dir.path().to_path_buf(),
                trust: rigel_engine::Trust::Full,
                env_name: None,
            },
            cx,
        )
    });
    wait(vcx, &view, |v| {
        v.configs.len() == 1 && v.collection.is_some()
    });
    view.read_with(vcx, |v, _| {
        assert_eq!(v.configs[0].1.name, "Smoke");
        assert!(v.pick_items.iter().any(|i| i.path == "checks" && i.folder));
    });

    // First run: passes.
    view.update(vcx, |v, cx| {
        v.select(Sel::Config(0), cx);
        v.run_selected(cx);
    });
    wait(vcx, &view, |v| {
        v.live.is_none() && v.pane == Pane::Detail && v.all_runs.len() == 1
    });
    view.read_with(vcx, |v, _| {
        let d = v.detail.as_ref().unwrap();
        assert!(d.meta.success, "{:?}", d.summary.results);
        assert_eq!(d.summary.results.len(), 1);
        assert_eq!(d.meta.config.as_deref(), Some("Smoke"));
        assert_eq!(
            d.snapshot.config_file.as_deref(),
            Some("runs/smoke.run.toml")
        );
        assert!(!v.rows.is_empty());
    });

    // Second run with one failing change (Run with... override).
    let (cfg, file) = view.read_with(vcx, |v, _| {
        (v.configs[0].1.clone(), "runs/smoke.run.toml".to_owned())
    });
    let mut over = BTreeMap::new();
    over.insert("expected".to_owned(), "404".to_owned());
    view.update(vcx, |v, cx| {
        v.run_config(cfg, Some(file), over, None, None, cx);
    });
    wait(vcx, &view, |v| {
        v.live.is_none()
            && v.all_runs.len() == 2
            && v.pane == Pane::Detail
            && v.detail.as_ref().is_some_and(|d| !d.meta.success)
    });
    view.read_with(vcx, |v, _| {
        let d = v.detail.as_ref().unwrap();
        assert_eq!(d.meta.requests_failed, 1);
        assert_eq!(
            d.selected,
            Some(0),
            "the failing request is inspected first"
        );
        assert_eq!(v.history().len(), 2);
        assert_eq!(
            d.snapshot.overrides.get("expected").map(String::as_str),
            Some("404")
        );
    });

    // Compare with the previous run: one newly failing assertion.
    view.update(vcx, |v, cx| v.compare_with_previous(cx));
    wait(vcx, &view, |v| v.pane == Pane::Compare);
    view.read_with(vcx, |v, _| {
        let c = v.compare.as_ref().unwrap();
        assert_eq!(c.cmp.newly_failing.len(), 1);
        assert_eq!(c.cmp.newly_failing[0].test, "status matches");
        assert!(c.cmp.fixed.is_empty());
    });

    // Re-run the failing run: same overrides and seed, so it fails again.
    let failing_id = view.read_with(vcx, |v, _| v.all_runs[0].id.clone());
    view.update(vcx, |v, cx| v.open_run(&failing_id, cx));
    wait(vcx, &view, |v| v.pane == Pane::Detail);
    view.update(vcx, |v, cx| v.rerun(true, cx));
    wait(vcx, &view, |v| {
        v.live.is_none() && v.all_runs.len() == 3 && v.pane == Pane::Detail
    });
    view.read_with(vcx, |v, _| {
        let d = v.detail.as_ref().unwrap();
        assert!(!d.meta.success);
        assert_eq!(d.meta.rerun_of.as_deref(), Some(failing_id.as_str()));
        assert_eq!(d.meta.seed, v.all_runs[1].seed);
    });
    // The CLI sees the same records.
    assert_eq!(rigel_engine::run_store::list_ids(dir.path()).len(), 3);
}

#[gpui::test]
async fn baseline_pin_diff_and_stored_response(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = crate::demo_server::bind().unwrap();
    crate::exec::runtime().spawn(crate::demo_server::serve(listener));
    collection(dir.path(), port);
    // A request whose response follows a variable, so runs can differ.
    let user = Request::new("User", "GET", "{{base_url}}/users/{{uid}}");
    rigel_model::fs::save_request(&dir.path().join("checks/user.req.toml"), &user).unwrap();

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, true);
    });
    let (view, vcx) = cx.add_window_view(RunsView::new);
    view.update(vcx, |v, cx| {
        v.set_context(
            RunsContext {
                root: dir.path().to_path_buf(),
                trust: rigel_engine::Trust::Full,
                env_name: None,
            },
            cx,
        )
    });
    wait(vcx, &view, |v| {
        v.configs.len() == 1 && v.collection.is_some()
    });
    let cfg = view.read_with(vcx, |v, _| v.configs[0].1.clone());
    let run = |vcx: &mut VisualTestContext, uid: &str, n: usize| {
        let mut over = BTreeMap::new();
        over.insert("uid".to_owned(), uid.to_owned());
        let cfg = cfg.clone();
        view.update(vcx, |v, cx| {
            v.run_config(
                cfg,
                Some("runs/smoke.run.toml".into()),
                over,
                None,
                None,
                cx,
            )
        });
        wait(vcx, &view, |v| {
            v.live.is_none()
                && v.all_runs.len() == n
                && v.pane == Pane::Detail
                && v.detail
                    .as_ref()
                    .is_some_and(|d| d.meta.id == v.all_runs[0].id)
        });
    };

    // First run: keeps responses; pin it.
    run(vcx, "1", 1);
    view.update(vcx, |v, cx| {
        assert!(v.detail.as_ref().unwrap().has_responses);
        v.pin_baseline(cx);
        assert!(v.detail.as_ref().unwrap().is_baseline);
    });

    // Same upstream: no differences. Then a different user: one request differs.
    run(vcx, "1", 2);
    view.read_with(vcx, |v, _| {
        let c = v.detail.as_ref().unwrap().baseline_check.clone().unwrap();
        assert_eq!(c.differing, 0);
    });
    run(vcx, "2", 3);
    view.read_with(vcx, |v, _| {
        let c = v.detail.as_ref().unwrap().baseline_check.clone().unwrap();
        assert_eq!(c.differing, 1);
    });

    // The stored response of the inspected request, in the response viewer.
    let user_ix = view.read_with(vcx, |v, _| {
        let d = v.detail.as_ref().unwrap();
        d.summary
            .results
            .iter()
            .position(|r| r.path.ends_with("user.req.toml"))
            .unwrap()
    });
    view.update(vcx, |v, cx| {
        v.detail.as_mut().unwrap().selected = Some(user_ix);
        v.set_inspect_tab(super::InspectTab::Body, cx);
    });
    wait(vcx, &view, |v| {
        v.detail.as_ref().is_some_and(|d| d.responses.is_some())
    });
    view.update(vcx, |v, cx| {
        let d = v.detail.as_ref().unwrap();
        let r = d.stored_response(user_ix).unwrap();
        assert_eq!(r.status, Some(200));
        assert!(r.body.as_deref().unwrap().contains("\"id\""));
        assert!(v.body_viewer(cx).is_some());
    });

    // Compare with the baseline: the user request, field by field.
    view.update(vcx, |v, cx| v.compare_with_baseline(cx));
    wait(vcx, &view, |v| v.pane == Pane::Compare);
    view.read_with(vcx, |v, _| {
        let c = v.compare.as_ref().unwrap();
        assert!(c.against_baseline);
        let d = c.responses.as_ref().unwrap();
        assert_eq!(d.differing(), 1);
        let open = &d.requests[c.open_req.unwrap()];
        assert!(open.key.path.ends_with("user.req.toml"));
        let fields = super::model::field_changes(open);
        assert!(fields.iter().any(|f| f.path == "$.id"), "{fields:?}");
    });
}

#[gpui::test]
async fn editor_creates_duplicates_and_deletes_configs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), 1);
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, true);
    });
    let (view, vcx) = cx.add_window_view(RunsView::new);
    view.update(vcx, |v, cx| {
        v.set_context(
            RunsContext {
                root: dir.path().to_path_buf(),
                trust: rigel_engine::Trust::Full,
                env_name: Some("local".into()),
            },
            cx,
        )
    });
    wait(vcx, &view, |v| v.configs.len() == 1);

    // New configuration through the editor.
    view.update(vcx, |v, cx| {
        let window = cx.windows().first().copied();
        let _ = window;
        v.pane = Pane::Empty;
        cx.notify();
    });
    let window = vcx.windows()[0];
    window
        .update(vcx, |_, w, app| {
            view.update(app, |v, cx| {
                v.new_config(w, cx);
                let ed = v.editor.as_mut().unwrap();
                ed.cfg.selection.push("checks".into());
                ed.cfg.iterations = 2;
                ed.name
                    .update(cx, |s, cx| s.set_value("Nightly build", w, cx));
                ed.vars.update(cx, |s, cx| s.set_value("a=1\nb=2", w, cx));
                ed.matrix
                    .update(cx, |s, cx| s.set_value("region=eu,us", w, cx));
                v.save_editor(cx);
            });
        })
        .unwrap();
    wait(vcx, &view, |v| v.configs.len() == 2 && v.editor.is_none());
    let saved = rigel_model::run_config::list_run_configs(dir.path());
    let nightly = saved
        .iter()
        .find(|(_, c)| c.name == "Nightly build")
        .unwrap();
    assert_eq!(nightly.1.iterations, 2);
    assert_eq!(nightly.1.variables["b"], "2");
    assert_eq!(nightly.1.matrix["region"], vec!["eu", "us"]);
    assert_eq!(nightly.1.environment.as_deref(), Some("local"));

    // Duplicate and delete (two clicks).
    view.update(vcx, |v, cx| {
        v.select(Sel::Config(1), cx);
        v.duplicate_config(cx);
    });
    assert_eq!(
        rigel_model::run_config::list_run_configs(dir.path()).len(),
        3
    );
    view.update(vcx, |v, cx| {
        v.delete_config(0, cx);
        assert_eq!(v.configs.len(), 3, "first click only asks");
        v.delete_config(0, cx);
    });
    assert_eq!(
        rigel_model::run_config::list_run_configs(dir.path()).len(),
        2
    );
}

#[gpui::test]
async fn copy_failure_packet_in_detail_and_compare(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = crate::demo_server::bind().unwrap();
    crate::exec::runtime().spawn(crate::demo_server::serve(listener));
    collection(dir.path(), port);

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, true);
    });
    let (view, vcx) = cx.add_window_view(RunsView::new);
    view.update(vcx, |v, cx| {
        v.set_context(
            RunsContext {
                root: dir.path().to_path_buf(),
                trust: rigel_engine::Trust::Full,
                env_name: None,
            },
            cx,
        )
    });
    wait(vcx, &view, |v| {
        v.configs.len() == 1 && v.collection.is_some()
    });

    // Run 1: passes.
    view.update(vcx, |v, cx| {
        v.select(Sel::Config(0), cx);
        v.run_selected(cx);
    });
    wait(vcx, &view, |v| {
        v.live.is_none() && v.pane == Pane::Detail && v.all_runs.len() == 1
    });

    // Run 2: fails assertion `status matches`.
    let cfg = view.read_with(vcx, |v, _| v.configs[0].1.clone());
    let mut over = BTreeMap::new();
    over.insert("expected".to_owned(), "404".to_owned());
    view.update(vcx, |v, cx| {
        v.run_config(
            cfg,
            Some("runs/smoke.run.toml".into()),
            over,
            None,
            None,
            cx,
        );
    });
    wait(vcx, &view, |v| {
        v.live.is_none()
            && v.all_runs.len() == 2
            && v.pane == Pane::Detail
            && v.detail.as_ref().is_some_and(|d| !d.meta.success)
    });

    // Copy failure packet from Detail view.
    let copied = view.update(vcx, |v, cx| v.copy_failure_packet(cx));
    assert!(copied);
    view.read_with(vcx, |v, _| {
        assert!(v.packet_copied.is_some());
        assert_eq!(
            v.note.as_ref().map(|(k, s)| (*k, s.as_ref())),
            Some((super::NoteKind::Ok, "Copied failure packet for agent."))
        );
    });
    let clip = vcx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert!(clip.contains("# Rigel Failure Packet"), "{clip}");
    assert!(clip.contains("checks/health.req.toml"), "{clip}");
    assert!(clip.contains("status matches"), "{clip}");

    // Compare with previous run and copy failure packet from Compare view.
    view.update(vcx, |v, cx| v.compare_with_previous(cx));
    wait(vcx, &view, |v| v.pane == Pane::Compare);
    view.read_with(vcx, |v, _| {
        let c = v.compare.as_ref().unwrap();
        assert!(super::model::has_compare_regressions(
            &c.cmp,
            &c.cross_service,
            &c.b
        ));
        assert_eq!(c.cross_service.newly_failing_assertions().count(), 1);
    });
    let copied_cmp = view.update(vcx, |v, cx| v.copy_failure_packet(cx));
    assert!(copied_cmp);
    let clip_cmp = vcx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert!(clip_cmp.contains("# Rigel Failure Packet"), "{clip_cmp}");
    assert!(clip_cmp.contains("Compared against"), "{clip_cmp}");
    assert!(clip_cmp.contains("[NEWLY FAILING]"), "{clip_cmp}");
}
