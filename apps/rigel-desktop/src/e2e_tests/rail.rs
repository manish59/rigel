//! Navigation rail (ADR 0032): the rail switches the sidebar sections and collapses the
//! sidebar on the active item, opens tools and the Rigel settings, and the Collections
//! section lists every collection of the project in one tree, from which a request of any
//! collection opens.

use std::path::{Path, PathBuf};

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::{open_view, wait_until};
use crate::app::AppView;
use crate::panels::host::Tool;
use crate::rail::Section;
use crate::ws_view::WsItem;

/// A project "Shop" with collections `orders` and `payments` under `collections/` (one
/// request "Ping" each) and environments `local` and `staging`. Returns the project root
/// and both collection roots (canonical).
fn shop() -> (PathBuf, PathBuf, PathBuf) {
    let d = tempfile::tempdir().unwrap().keep();
    rigel_model::project::create_project(&d, "Shop").unwrap();
    std::fs::write(
        d.join("environments/staging.toml"),
        "name = \"staging\"\n\n[[variables]]\nkey = \"base\"\nvalue = \"http://127.0.0.1:9\"\n",
    )
    .unwrap();
    let mut roots = Vec::new();
    for c in ["orders", "payments"] {
        let r = d.join("collections").join(c);
        std::fs::create_dir_all(&r).unwrap();
        std::fs::write(r.join("rigel.toml"), format!("name = \"{c}\"\n")).unwrap();
        std::fs::write(
            r.join("ping.req.toml"),
            format!("name = \"Ping {c}\"\nmethod = \"GET\"\nurl = \"http://127.0.0.1:9/{c}\"\n"),
        )
        .unwrap();
        roots.push(rigel_model::portable::canonicalize(&r).unwrap());
    }
    (d, roots.remove(0), roots.remove(0))
}

fn welcome(cx: &mut TestAppContext) -> (Entity<AppView>, &mut VisualTestContext) {
    open_view(cx, |window, cx| AppView::new(window, cx, None, true))
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, id: &str) {
    redraw(cx);
    let id: &'static str = Box::leak(id.to_owned().into_boxed_str());
    let b = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} is not drawn"));
    cx.simulate_click(b.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// Open collection `root` and wait until the project tree lists every collection, indexed.
fn open_project(view: &Entity<AppView>, cx: &mut VisualTestContext, root: &Path, n: usize) {
    let r = root.to_owned();
    cx.update(|window, app| view.update(app, |v, cx| v.open_workspace(r, window, cx)));
    let want = root.to_owned();
    wait_until(cx, "the project tree", |c| {
        view.read_with(c, |v, _| {
            v.opening.is_none()
                && v.ws.as_ref().is_some_and(|w| w.root == want)
                && v.ws_mode()
                && v.wsh.view.as_ref().is_some_and(|w| {
                    w.members.len() == n
                        && w.members.iter().all(|m| {
                            m.tree.is_some() || v.ws.as_ref().is_some_and(|x| x.root == m.root)
                        })
                })
        })
    });
}

fn section(view: &Entity<AppView>, cx: &mut VisualTestContext) -> (Section, bool) {
    view.read_with(cx, |v, _| (v.nav.section, v.sidebar_open))
}

/// Each section item shows its section; clicking the active one collapses the sidebar,
/// clicking it again brings it back; the shortcuts show a section and never collapse.
#[gpui::test]
fn rail_switches_sections_and_the_active_item_collapses(cx: &mut TestAppContext) {
    let (_d, orders, _) = shop();
    let (view, cx) = welcome(cx);
    redraw(cx);
    assert!(
        cx.debug_bounds("rail").is_none(),
        "no rail on the welcome screen"
    );
    open_project(&view, cx, &orders, 2);
    assert_eq!(section(&view, cx), (Section::Collections, true));
    redraw(cx);
    for id in [
        "rail",
        "rail-collections",
        "rail-environments",
        "rail-connections",
        "rail-history",
        "rail-runs",
        "rail-requirements",
        "rail-load",
        "rail-mocks",
        "rail-more",
        "rail-settings",
    ] {
        assert!(cx.debug_bounds(id).is_some(), "{id} drawn");
    }
    // The sidebar sits right of the rail.
    let rail = cx.debug_bounds("rail").unwrap();
    let coll = cx.debug_bounds("ws-coll-0").expect("the tree");
    assert!(coll.left() >= rail.right());

    click(cx, "rail-environments");
    assert_eq!(section(&view, cx), (Section::Environments, true));
    assert!(cx.debug_bounds("nav-env-0").is_some(), "local listed");
    assert!(cx.debug_bounds("nav-env-1").is_some(), "staging listed");
    // A click on an environment selects it for the project.
    click(cx, "nav-env-1");
    let env = view.read_with(cx, |v, _| {
        let w = v.ws.as_ref().unwrap();
        w.active_env.map(|i| w.envs[i].name.clone())
    });
    assert_eq!(env.as_deref(), Some("staging"));

    // The active item again: the sidebar collapses; once more: it comes back.
    click(cx, "rail-environments");
    assert_eq!(section(&view, cx), (Section::Environments, false));
    redraw(cx);
    click(cx, "rail-environments");
    assert_eq!(section(&view, cx), (Section::Environments, true));

    // Connections is a sidebar section like the others: it never opens a window.
    click(cx, "rail-connections");
    assert_eq!(section(&view, cx), (Section::Connections, true));
    assert_eq!(view.read_with(cx, |v, _| v.tools.open), None);
    redraw(cx);
    click(cx, "rail-connections");
    assert_eq!(section(&view, cx), (Section::Connections, false));
    click(cx, "rail-history");
    assert_eq!(section(&view, cx).0, Section::History);
    // History lists what was sent; a click reopens it in a new tab.
    view.update(cx, |v, cx| {
        v.history.push(
            1,
            rigel_app_core::state::history::Source::User,
            rigel_model::Request::new("Sent", "DELETE", "http://127.0.0.1:9/sent"),
            "http://127.0.0.1:9/sent".into(),
            None,
            None,
        );
        cx.notify();
    });
    let tabs = view.read_with(cx, |v, _| v.tabs.len());
    click(cx, "nav-hist-0");
    view.read_with(cx, |v, _| {
        assert_eq!(v.tabs.len(), tabs + 1);
        assert_eq!(v.tabs[v.active].method, "DELETE");
    });

    // ⌘B still toggles; the shortcuts show a section (and never collapse it).
    cx.update(|w, a| view.update(a, |v, _| w.focus(&v.focus)));
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-b"
    } else {
        "ctrl-b"
    });
    assert!(!section(&view, cx).1, "⌘B hides the sidebar");
    let keys = crate::actions::SECTION_KEYS;
    let ks = |k: &str| {
        k.replace(
            "secondary",
            if cfg!(target_os = "macos") {
                "cmd"
            } else {
                "ctrl"
            },
        )
    };
    cx.simulate_keystrokes(&ks(keys[0]));
    assert_eq!(section(&view, cx), (Section::Collections, true));
    cx.simulate_keystrokes(&ks(keys[0]));
    assert_eq!(
        section(&view, cx),
        (Section::Collections, true),
        "no collapse"
    );
    cx.simulate_keystrokes(&ks(keys[1]));
    assert_eq!(section(&view, cx), (Section::Environments, true));
}

/// Runs, Requirements, Load tests and Mocks open their tool windows (a second click closes); More lists
/// the other tools and opens one; Settings opens the Rigel settings.
#[gpui::test]
fn rail_opens_tools_and_rigel_settings(cx: &mut TestAppContext) {
    let (_d, orders, _) = shop();
    let (view, cx) = welcome(cx);
    open_project(&view, cx, &orders, 2);
    let open = |view: &Entity<AppView>, cx: &mut VisualTestContext| {
        view.read_with(cx, |v, _| v.tools.open)
    };
    click(cx, "rail-runs");
    assert_eq!(open(&view, cx), Some(Tool::Runs));
    click(cx, "rail-runs");
    assert_eq!(open(&view, cx), None, "the active tool closes");
    click(cx, "rail-requirements");
    assert_eq!(open(&view, cx), Some(Tool::Requirements));
    click(cx, "rail-requirements");
    assert_eq!(open(&view, cx), None);
    // View > Requirements & Traceability dispatches the same toggle.
    let view_menu = crate::menus()
        .into_iter()
        .find(|m| m.name == "View")
        .expect("View menu");
    assert!(view_menu.items.iter().any(|i| matches!(
        i,
        gpui::MenuItem::Action { name, action, .. }
            if name.as_ref() == "Requirements & Traceability"
                && action
                    .as_any()
                    .downcast_ref::<crate::actions::ToggleRequirements>()
                    .is_some()
    )));
    cx.update(|w, a| view.update(a, |v, _| w.focus(&v.focus)));
    cx.dispatch_action(crate::actions::ToggleRequirements);
    assert_eq!(open(&view, cx), Some(Tool::Requirements));
    view.update(cx, |v, cx| {
        v.close_tool(cx);
    });
    click(cx, "rail-mocks");
    assert_eq!(open(&view, cx), Some(Tool::Mock));
    view.update(cx, |v, cx| {
        v.close_tool(cx);
    });

    click(cx, "rail-more");
    assert!(view.read_with(cx, |v, _| v.nav.more_open));
    redraw(cx);
    for (_, id, ..) in crate::rail::MORE_ITEMS {
        assert!(cx.debug_bounds(id).is_some(), "{id} in More");
    }
    // Escape closes the menu.
    cx.update(|w, a| view.update(a, |v, _| w.focus(&v.focus)));
    cx.simulate_keystrokes("escape");
    assert!(view.read_with(cx, |v, _| !v.nav.more_open));
    click(cx, "rail-more");
    click(cx, "more-database");
    assert_eq!(open(&view, cx), Some(Tool::Database));
    assert!(
        view.read_with(cx, |v, _| !v.nav.more_open),
        "the menu closed"
    );
    view.update(cx, |v, cx| {
        v.close_tool(cx);
    });

    click(cx, "rail-settings");
    assert_eq!(open(&view, cx), Some(Tool::AppSettings));
    // The sidebar section is unchanged by tools.
    assert_eq!(section(&view, cx), (Section::Collections, true));
}

/// The Collections section lists every collection of the project as a top-level node;
/// a request of the second collection opens from the tree (the editor switches to it
/// transparently); the gear opens the active collection's settings, and another
/// collection's settings switch to it first.
#[gpui::test]
fn the_tree_lists_every_collection_and_opens_a_request_of_another(cx: &mut TestAppContext) {
    let (_d, orders, payments) = shop();
    let (view, cx) = welcome(cx);
    open_project(&view, cx, &orders, 2);
    let names = view.read_with(cx, |v, _| {
        v.wsh
            .view
            .as_ref()
            .unwrap()
            .members
            .iter()
            .map(|m| m.name.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(names, ["orders", "payments"]);
    redraw(cx);
    assert!(cx.debug_bounds("ws-coll-0").is_some());
    assert!(cx.debug_bounds("ws-coll-1").is_some());
    assert!(cx.debug_bounds("coll-strip").is_none(), "no title-bar tabs");
    assert!(cx.debug_bounds("proj-switch").is_some(), "the project name");

    // Gear of the open collection: its settings.
    click(cx, "ws-coll-settings-0");
    assert_eq!(
        view.read_with(cx, |v, _| v.tools.open),
        Some(Tool::Settings)
    );
    view.update(cx, |v, cx| {
        v.close_tool(cx);
    });

    // Expand payments and click its request.
    let pi = view.read_with(cx, |v, _| {
        v.wsh.view.as_ref().unwrap().member(&payments).unwrap()
    });
    click(cx, &format!("ws-coll-{pi}"));
    let ix = view.read_with(cx, |v, _| {
        v.wsh
            .items
            .iter()
            .position(
                |it| matches!(it, WsItem::Row(m, r) if *m == pi && r.label == "Ping payments"),
            )
            .expect("payments' request listed")
    });
    click(cx, &format!("ws-row-{ix}"));
    wait_until(cx, "payments' request", |c| {
        view.read_with(c, |v, _| {
            v.opening.is_none()
                && v.ws.as_ref().is_some_and(|w| w.root == payments)
                && v.tabs
                    .get(v.active)
                    .is_some_and(|t| t.src.as_deref() == Some("ping.req.toml"))
        })
    });
    view.read_with(cx, |v, _| {
        assert!(v.ws_mode(), "still the one project tree");
        assert_eq!(v.nav.section, Section::Collections);
    });

    // Settings of the other collection (orders): it opens first, then its settings.
    let oi = view.read_with(cx, |v, _| {
        v.wsh.view.as_ref().unwrap().member(&orders).unwrap()
    });
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.run_ws_act(crate::ws_view::WsAct::Settings(oi), window, cx)
        })
    });
    wait_until(cx, "orders' settings", |c| {
        view.read_with(c, |v, _| {
            v.opening.is_none()
                && v.ws.as_ref().is_some_and(|w| w.root == orders)
                && v.tools.open == Some(Tool::Settings)
        })
    });
}

/// Two projects used, the app restarted: the project open at quit opens again, and the
/// other one can still be opened from the recent projects (user report, 2026-12-14).
#[gpui::test]
fn after_a_restart_the_other_project_still_opens(cx: &mut TestAppContext) {
    let (a, a_orders, _) = shop();
    let b = tempfile::tempdir().unwrap().keep();
    rigel_model::project::create_project(&b, "Billing").unwrap();
    let b_coll = b.join("collections").join("invoices");
    std::fs::create_dir_all(&b_coll).unwrap();
    std::fs::write(b_coll.join("rigel.toml"), "name = \"invoices\"\n").unwrap();
    let b_coll = rigel_model::portable::canonicalize(&b_coll).unwrap();
    let _ = std::fs::remove_file(crate::model::settings_path());

    // First run: A, then B.
    let (view, vcx) = open_view(cx, |window, cx| AppView::new(window, cx, None, false));
    open_project(&view, vcx, &a_orders, 2);
    open_project(&view, vcx, &b_coll, 1);
    let recents = view.read_with(vcx, |v, _| v.settings.recent_projects.clone());
    assert_eq!(recents.len(), 2, "both projects are recent: {recents:?}");

    // Restart: a new window reads the saved settings and reopens B.
    let (view, vcx) = open_view(cx, |window, cx| AppView::new(window, cx, None, false));
    vcx.update(|window, app| view.update(app, |v, cx| v.restore_last_project(window, cx)));
    let b_root = rigel_model::portable::canonicalize(&b).unwrap();
    wait_until(vcx, "B reopened", |c| {
        view.read_with(c, |v, _| {
            v.opening.is_none()
                && v.ws.as_ref().is_some_and(|w| {
                    rigel_model::portable::canonicalize(&w.project.project_root)
                        .ok()
                        .as_ref()
                        == Some(&b_root)
                })
        })
    });
    let recents = view.read_with(vcx, |v, _| v.settings.recent_projects.clone());
    assert_eq!(
        recents.len(),
        2,
        "both projects still recent after restart: {recents:?}"
    );

    // Switch to A from the project menu.
    click(vcx, "proj-switch");
    click(vcx, "coll-recent-0");
    let a_root = rigel_model::portable::canonicalize(&a).unwrap();
    wait_until(vcx, "A opened from the recent projects", |c| {
        view.read_with(c, |v, _| {
            v.opening.is_none()
                && v.ws.as_ref().is_some_and(|w| {
                    rigel_model::portable::canonicalize(&w.project.project_root)
                        .ok()
                        .as_ref()
                        == Some(&a_root)
                })
        })
    });
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), &dest).unwrap();
        }
    }
}

/// A collection copied (in the file manager) from project B into project A: after a
/// restart both projects still open, and each from the other (user report, 2026-12-14).
#[gpui::test]
fn a_collection_copied_into_another_project_keeps_both_projects_openable(cx: &mut TestAppContext) {
    let mk = |name: &str, coll: &str| {
        let d = tempfile::tempdir().unwrap().keep();
        rigel_model::project::create_project(&d, name).unwrap();
        let c = d.join("collections").join(coll);
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join("rigel.toml"), format!("name = \"{coll}\"\n")).unwrap();
        std::fs::write(
            c.join("ping.req.toml"),
            "name = \"Ping\"\nmethod = \"GET\"\nurl = \"http://127.0.0.1:9/\"\n",
        )
        .unwrap();
        let canon = rigel_model::portable::canonicalize(&d).unwrap();
        (canon.clone(), canon.join("collections").join(coll))
    };
    let (a, a_coll) = mk("Alpha", "a");
    let (b, b_coll) = mk("Beta", "b");
    let _ = std::fs::remove_file(crate::model::settings_path());

    let root_is = |v: &AppView, want: &Path| {
        v.opening.is_none()
            && v.ws.as_ref().is_some_and(|w| {
                rigel_model::portable::canonicalize(&w.project.project_root)
                    .ok()
                    .as_deref()
                    == Some(want)
            })
    };
    let (view, vcx) = open_view(cx, |window, cx| AppView::new(window, cx, None, false));
    open_project(&view, vcx, &b_coll, 1);
    open_project(&view, vcx, &a_coll, 1);
    // Copy collection b into project A while A is open.
    copy_dir(&b_coll, &a.join("collections").join("b"));

    // Restart: A reopens; B must open from the project menu.
    let (view, vcx) = open_view(cx, |window, cx| AppView::new(window, cx, None, false));
    vcx.update(|window, app| view.update(app, |v, cx| v.restore_last_project(window, cx)));
    wait_until(vcx, "A reopened", |c| {
        view.read_with(c, |v, _| root_is(v, &a))
    });
    let recents = view.read_with(vcx, |v, _| v.settings.recent_projects.clone());
    assert!(recents.iter().any(|r| r == &b), "B is recent: {recents:?}");
    click(vcx, "proj-switch");
    click(vcx, "coll-recent-0");
    wait_until(vcx, "B opened", |c| {
        view.read_with(c, |v, _| root_is(v, &b))
    });
    click(vcx, "proj-switch");
    click(vcx, "coll-recent-0");
    wait_until(vcx, "A opened again", |c| {
        view.read_with(c, |v, _| root_is(v, &a))
    });
}
