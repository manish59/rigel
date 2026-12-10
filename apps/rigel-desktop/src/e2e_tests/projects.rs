//! Projects (ADR 0030): one environment picker for every collection of a project, the
//! choice saved in `rigel-project.toml`, "Create project here", and the missing-values
//! question before Send and before a run.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_testkit::fixture::Fixture;

use super::{open_view, send, wait_until};
use crate::app::AppView;
use crate::open_ui::OpenState;

/// A project at a temp dir with collections `a` and `b` (one request each, `{{base}}` and
/// `{{user}}`) and environments `local` and `staging`.
fn project(base: &str) -> (PathBuf, PathBuf, PathBuf) {
    let d = tempfile::tempdir().unwrap().keep();
    rigel_model::project::create_project(&d, "Shop").unwrap();
    for (name, env, user) in [("local", base, "me"), ("staging", base, "")] {
        std::fs::write(
            d.join(format!("environments/{name}.toml")),
            format!(
                "name = \"{name}\"\n\n[[variables]]\nkey = \"base\"\nvalue = \"{env}\"\n\n\
                 [[variables]]\nkey = \"user\"\nvalue = \"{user}\"\n"
            ),
        )
        .unwrap();
    }
    let mut roots = Vec::new();
    for c in ["a", "b"] {
        let r = d.join(c);
        std::fs::create_dir_all(&r).unwrap();
        std::fs::write(r.join("rigel.toml"), format!("name = \"{c}\"\n")).unwrap();
        std::fs::write(
            r.join("ping.req.toml"),
            "name = \"Ping\"\nmethod = \"GET\"\nurl = \"{{base}}/echo?u={{user}}\"\n",
        )
        .unwrap();
        roots.push(rigel_model::portable::canonicalize(&r).unwrap());
    }
    (d, roots.remove(0), roots.remove(0))
}

fn welcome(cx: &mut TestAppContext) -> (Entity<AppView>, &mut VisualTestContext) {
    open_view(cx, |window, cx| AppView::new(window, cx, None, true))
}

fn open(view: &Entity<AppView>, cx: &mut VisualTestContext, dir: &Path) {
    let d = dir.to_path_buf();
    cx.update(|window, app| view.update(app, |v, cx| v.open_workspace(d, window, cx)));
    let want = rigel_model::portable::canonicalize(dir).unwrap();
    wait_until(cx, "the collection", |c| {
        view.read_with(c, |v, _| {
            v.ws.as_ref().is_some_and(|w| w.root == want) && v.opening.is_none()
        })
    });
}

fn active(view: &Entity<AppView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |v, _| {
        v.ws.as_ref()
            .and_then(|w| w.active_env.and_then(|i| w.envs.get(i)))
            .map(|e| e.name.clone())
    })
}

#[gpui::test]
fn one_picker_switches_every_collection_and_is_saved(cx: &mut TestAppContext) {
    let (dir, a, b) = project("http://127.0.0.1:9");
    let (view, cx) = welcome(cx);
    open(&view, cx, &a);
    // The project's selection (`local`, written by create_project) is applied on open.
    assert_eq!(active(&view, cx).as_deref(), Some("local"));
    let envs = view.read_with(cx, |v, _| {
        v.ws.as_ref()
            .unwrap()
            .envs
            .iter()
            .map(|e| e.name.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(envs, ["local", "staging"], "the project's environments");
    let ix = envs.iter().position(|e| e == "staging");
    view.update(cx, |v, cx| v.set_env(ix, cx));
    // Clearing is refused in a project.
    view.update(cx, |v, cx| v.set_env(None, cx));
    assert_eq!(active(&view, cx).as_deref(), Some("staging"));
    wait_until(cx, "the selection in rigel-project.toml", |_| {
        rigel_model::project::load_project(&dir)
            .ok()
            .and_then(|m| m.environment)
            .as_deref()
            == Some("staging")
    });
    // The other collection of the project opens on the same environment.
    open(&view, cx, &b);
    assert_eq!(active(&view, cx).as_deref(), Some("staging"));
}

#[gpui::test]
fn folder_of_collections_asks_to_become_a_project(cx: &mut TestAppContext) {
    let d = tempfile::tempdir().unwrap();
    for c in ["orders", "signup"] {
        let r = d.path().join(c);
        std::fs::create_dir_all(&r).unwrap();
        std::fs::write(r.join("rigel.toml"), format!("name = \"{c}\"\n")).unwrap();
    }
    let (view, cx) = welcome(cx);
    let p = d.path().to_path_buf();
    cx.update(|window, app| view.update(app, |v, cx| v.open_workspace(p, window, cx)));
    wait_until(cx, "Make this a project?", |c| {
        view.read_with(c, |v, _| {
            matches!(
                v.opening,
                Some(OpenState::NoProject {
                    collection: false,
                    ..
                })
            )
        })
    });
    let root = view.read_with(cx, |v, _| match &v.opening {
        Some(OpenState::NoProject { root, .. }) => root.clone(),
        _ => unreachable!(),
    });
    cx.update(|window, app| view.update(app, |v, cx| v.make_project(root, window, cx)));
    wait_until(cx, "a collection of the new project", |c| {
        view.read_with(c, |v, _| v.ws.is_some() && v.opening.is_none())
    });
    assert!(d.path().join(rigel_model::project::PROJECT_FILE).is_file());
    assert!(
        d.path().join("orders/rigel.toml").is_file(),
        "nothing moved"
    );
    assert_eq!(active(&view, cx).as_deref(), Some("local"));
    // The default environment: green, `base_url`, selected (ADR 0033).
    let local =
        rigel_model::fs::load_environment(&d.path().join("environments/local.toml")).unwrap();
    assert_eq!(local.color.as_deref(), Some("green"));
    assert_eq!(
        local.variables[0].value,
        rigel_model::project::DEFAULT_BASE_URL
    );
    // Opening the folder again goes straight in: it is a project now.
    view.update(cx, |v, _| v.ws = None);
    let p = d.path().to_path_buf();
    cx.update(|window, app| view.update(app, |v, cx| v.open_workspace(p, window, cx)));
    wait_until(cx, "the project", |c| {
        view.read_with(c, |v, _| v.ws.is_some() && v.opening.is_none())
    });
}

#[gpui::test]
fn send_asks_when_the_environment_leaves_a_value_empty(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let (_dir, a, _b) = project(&app.url());
    let (view, cx) = welcome(cx);
    open(&view, cx, &a);
    // `local` has every value: no question.
    let _ = send(&view, cx, "ping.req.toml").response();
    assert_eq!(app.requests().len(), 1);
    // `staging` leaves `user` empty: Send asks first and nothing goes out.
    view.update(cx, |v, cx| v.set_env(Some(1), cx));
    cx.update(|window, app| view.update(app, |v, cx| v.send(window, cx)));
    cx.run_until_parked();
    let asked = view.read_with(cx, |v, _| v.env_panel.missing_send.clone());
    assert_eq!(
        asked.as_deref(),
        Some("staging is missing `user`. Fill them or send anyway?")
    );
    assert_eq!(app.requests().len(), 1, "not sent");
    // A run value fills it: no question.
    view.update(cx, |v, _| {
        v.env_panel.missing_send = None;
        let ws = v.ws.as_mut().unwrap();
        crate::panels::extract::upsert(&mut ws.run, "user", "run-me");
    });
    let _ = send(&view, cx, "ping.req.toml").response();
    assert_eq!(app.requests().len(), 2);
    // "Send anyway" sends with the value empty.
    view.update(cx, |v, _| v.ws.as_mut().unwrap().run.clear());
    cx.update(|window, app| view.update(app, |v, cx| v.send(window, cx)));
    cx.run_until_parked();
    assert!(view.read_with(cx, |v, _| v.env_panel.missing_send.is_some()));
    view.update(cx, |v, _| {
        v.env_panel.missing_send = None;
        v.env_panel.bypass_missing = true;
    });
    let _ = send(&view, cx, "ping.req.toml").response();
    assert_eq!(app.requests().len(), 3);
}

#[gpui::test]
fn run_asks_when_the_environment_leaves_a_value_empty(cx: &mut TestAppContext) {
    use crate::panels::runner::RunnerView;
    use crate::panels::runner::model::RunPhase;
    let app = Fixture::start();
    let (_dir, a, _b) = project(&app.url());
    let coll = Arc::new(rigel_model::fs::load_collection(&a).unwrap());
    let (view, cx) = open_view(cx, move |_, _| {
        RunnerView::new(coll, a, rigel_engine::Trust::Full, Some("staging".into()))
    });
    view.update(cx, |v, cx| {
        v.e2e_configure(None, Some("staging"), 1, 0, false, None);
        v.e2e_start(cx);
    });
    wait_until(cx, "the question", |c| {
        view.read_with(c, |v, _| v.e2e_missing().is_some())
    });
    assert_eq!(
        view.read_with(cx, |v, _| v.e2e_missing()).as_deref(),
        Some("staging is missing `user`. Fill them or run anyway?")
    );
    assert!(app.requests().is_empty(), "nothing ran");
    view.update(cx, |v, cx| v.e2e_run_anyway(cx));
    wait_until(cx, "the run", |c| {
        view.read_with(c, |v, _| {
            !matches!(v.e2e_state().phase, RunPhase::Running | RunPhase::Idle)
        })
    });
    assert_eq!(app.requests().len(), 1);
}
