//! Validation: the Validation panel saves `[validation]`, a manual step is created and edited,
//! and the Requirements screen edits `requirements.toml` and shows traceability.

use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use rigel_assure::trace::TraceStatus;
use rigel_model::{Phase, Risk};

use super::{Collection, open_app, wait_until};
use crate::app::AppView;
use crate::panels::protocols::picker::Choice;
use crate::panels::request::validation::{ValidationPanel, add_id};
use crate::panels::requirements::RequirementsView;

fn elapse(cx: &mut VisualTestContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
}

/// Create a manual step through the type picker; returns its path.
fn new_manual(view: &Entity<AppView>, cx: &mut VisualTestContext) -> String {
    cx.update(|w, a| {
        view.update(a, |v, cx| {
            v.show_type_picker(String::new(), cx);
            v.pick_type(Choice::Manual, w, cx);
        })
    });
    wait_until(cx, "the manual step tab", |c| {
        view.read_with(c, |v, _| {
            v.active_live().is_some_and(|l| l.manual.is_some())
        })
    });
    view.read_with(cx, |v, _| v.tabs[v.active].src.clone().unwrap())
}

#[gpui::test]
fn a_new_manual_step_is_a_manual_toml_with_its_own_editor(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    let path = new_manual(&view, cx);
    assert!(path.ends_with(".manual.toml"), "{path}");
    let text = std::fs::read_to_string(c.dir.join(&path)).unwrap();
    assert!(text.contains("kind = \"manual\""), "{text}");
    assert!(!text.contains("[validation]"), "{text}");
    // No request bar: the tab is not a hosted protocol view either.
    assert!(view.read_with(cx, |v, _| v.active_proto().is_none()));
}

#[gpui::test]
fn validation_fields_are_saved_and_an_empty_section_is_not(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    let path = new_manual(&view, cx);
    let panel = view
        .read_with(cx, |v, cx| {
            v.active_live()
                .and_then(|l| l.manual.clone())
                .map(|m| m.read(cx).validation.clone())
        })
        .unwrap()
        .downcast::<ValidationPanel>()
        .ok()
        .unwrap();
    cx.update(|_, a| {
        panel.update(a, |p, cx| {
            p.edit(cx, |v| {
                add_id(v, "REQ-001");
                v.risk = Some(Risk::High);
                v.phase = Some(Phase::Oq);
                v.expected = Some("Totals match.".into());
            })
        })
    });
    elapse(cx, 3000);
    let text = std::fs::read_to_string(c.dir.join(&path)).unwrap();
    assert!(text.contains("[validation]"), "{text}");
    assert!(text.contains("verifies = [\"REQ-001\"]"), "{text}");
    assert!(text.contains("risk = \"high\""), "{text}");
    assert!(text.contains("phase = \"OQ\""), "{text}");
    assert!(text.contains("Totals match."), "{text}");
    // Clearing everything drops the table.
    cx.update(|_, a| {
        panel.update(a, |p, cx| {
            p.edit(cx, |v| *v = rigel_model::Validation::default())
        })
    });
    elapse(cx, 3000);
    let text = std::fs::read_to_string(c.dir.join(&path)).unwrap();
    assert!(!text.contains("[validation]"), "{text}");
}

#[gpui::test]
fn requirements_are_added_edited_deleted_and_traced(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, cx) = open_app(cx, &c.dir);
    let path = new_manual(&view, cx);
    let reqs = cx.update(|_, a| a.new(|_| RequirementsView::new()));
    cx.update(|_, a| reqs.update(a, |r, cx| r.set_project(Some(c.dir.clone()), cx)));
    wait_until(cx, "the empty list", |c| {
        !reqs.read_with(c, |r, _| r.loading)
    });

    // Add REQ-001 through the form, as the Save button does.
    cx.update(|w, a| reqs.update(a, |r, cx| r.open_form(None, w, cx)));
    cx.update(|w, a| {
        reqs.update(a, |r, cx| {
            let f = r.form.as_ref().unwrap();
            assert_eq!(f.id.read(cx).value().as_ref(), "REQ-001");
            f.text
                .clone()
                .update(cx, |s, cx| s.set_value("Orders never repeat an id.", w, cx));
            r.save_form(cx);
        })
    });
    wait_until(cx, "REQ-001 listed", |c| {
        reqs.read_with(c, |r, _| r.data().reqs.len() == 1)
    });
    // Nothing verifies it yet.
    let status = reqs.read_with(cx, |r, _| r.data().trace.rows[0].status);
    assert_eq!(status, TraceStatus::Untested);

    // The manual step cites it (and an id that does not exist), then Refresh.
    let panel = view
        .read_with(cx, |v, cx| {
            v.active_live()
                .and_then(|l| l.manual.clone())
                .map(|m| m.read(cx).validation.clone())
        })
        .unwrap()
        .downcast::<ValidationPanel>()
        .ok()
        .unwrap();
    cx.update(|_, a| {
        panel.update(a, |p, cx| {
            p.edit(cx, |v| {
                add_id(v, "REQ-001");
                add_id(v, "REQ-404");
            })
        })
    });
    elapse(cx, 3000);
    cx.update(|_, a| reqs.update(a, |r, cx| r.reload(cx)));
    wait_until(cx, "the trace", |c| {
        reqs.read_with(c, |r, _| {
            !r.loading && r.data().trace.rows[0].status == TraceStatus::NotRun
        })
    });
    let (tests, problems) = reqs.read_with(cx, |r, _| {
        (
            r.data().trace.rows[0].tests.clone(),
            r.data()
                .trace
                .problems
                .iter()
                .map(|p| p.requirement.clone())
                .collect::<Vec<_>>(),
        )
    });
    assert_eq!(tests, std::slice::from_ref(&path));
    assert!(problems.contains(&"REQ-404".to_owned()), "{problems:?}");
    // The test can be opened: its place is a top-level folder and a path.
    let place = reqs.read_with(cx, |r, _| r.data().tests[&path].1.clone());
    assert_eq!(place.path, path);

    // Edit the text and the risk; the id stays.
    cx.update(|w, a| {
        reqs.update(a, |r, cx| {
            let req = r.data().reqs[0].clone();
            r.open_form(Some(&req), w, cx);
            let f = r.form.as_mut().unwrap();
            f.risk = Risk::High;
            f.text
                .clone()
                .update(cx, |s, cx| s.set_value("Orders are unique.", w, cx));
            r.save_form(cx);
        })
    });
    wait_until(cx, "the edit", |c| {
        reqs.read_with(c, |r, _| {
            r.data().reqs.first().is_some_and(|q| q.risk == Risk::High)
        })
    });
    let file = std::fs::read_to_string(c.dir.join("requirements.toml")).unwrap();
    assert!(file.contains("Orders are unique."), "{file}");
    assert!(file.contains("risk = \"high\""), "{file}");

    // Delete it.
    cx.update(|_, a| reqs.update(a, |r, cx| r.delete("REQ-001".into(), cx)));
    wait_until(cx, "the delete", |c| {
        reqs.read_with(c, |r, _| r.data().reqs.is_empty())
    });
    assert!(
        !std::fs::read_to_string(c.dir.join("requirements.toml"))
            .unwrap()
            .contains("REQ-001")
    );
}
