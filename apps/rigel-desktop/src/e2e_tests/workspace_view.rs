//! Workspace view (ADR 0029): a folder of collections in one sidebar, the Workspace |
//! Collection toggle, the large-workspace prompt, the filter across collections, the
//! bulk Postman import, workspace and request exports. A single collection opens
//! exactly as before.

use std::path::{Path, PathBuf};

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::{open_app, open_view, wait_until};
use crate::app::AppView;
use crate::model::SidebarView;
use crate::ws_view::WsItem;

/// A collection `name` in `dir` with `reqs` requests (`<prefix> <n>`).
fn coll(dir: &Path, name: &str, prefix: &str, reqs: usize) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("rigel.toml"),
        format!("name = \"{name}\"\nformat = 1\n"),
    )
    .unwrap();
    for i in 0..reqs {
        std::fs::write(
            dir.join(format!("{prefix}-{i}.req.toml")),
            format!(
                "name = \"{prefix} {i}\"\nseq = {}\nmethod = \"GET\"\nurl = \"http://127.0.0.1:9/{prefix}/{i}\"\n",
                i + 1
            ),
        )
        .unwrap();
    }
    rigel_model::portable::canonicalize(dir).unwrap()
}

/// A folder (not yet a project) with Alpha (2 requests) and Beta (3 requests), and the
/// environments "dev" and "prod" its project will share (ADR 0030: "Create project here"
/// keeps them).
fn two(t: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let a = coll(&t.join("alpha"), "Alpha", "alpha", 2);
    let b = coll(&t.join("beta"), "Beta", "beta", 3);
    std::fs::create_dir_all(t.join("environments")).unwrap();
    for (env, base) in [("dev", "b"), ("prod", "c")] {
        std::fs::write(
            t.join(format!("environments/{env}.toml")),
            format!("name = \"{env}\"\n\n[[variables]]\nkey = \"base\"\nvalue = \"{base}\"\n"),
        )
        .unwrap();
    }
    (rigel_model::portable::canonicalize(t).unwrap(), a, b)
}

/// A window with no collection; `keep` persists settings and sessions.
fn app(cx: &mut TestAppContext, keep: bool) -> (Entity<AppView>, &mut VisualTestContext) {
    if keep {
        let _ = std::fs::remove_file(crate::model::settings_path());
    }
    open_view(cx, move |window, cx| AppView::new(window, cx, None, !keep))
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, id: &str) {
    redraw(cx);
    // `debug_bounds` takes a static id; tests leak a few short strings.
    let id: &'static str = Box::leak(id.to_owned().into_boxed_str());
    let b = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} is not drawn"));
    cx.simulate_click(b.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// Open `folder` with Open project…, then "Make this a project" (ADR 0033).
fn open_workspace(view: &Entity<AppView>, cx: &mut VisualTestContext, folder: &Path) {
    let f = folder.to_owned();
    cx.update(|window, app| view.update(app, |v, cx| v.open_workspace(f, window, cx)));
    wait_until(cx, "the make-a-project question", |c| {
        view.read_with(c, |v, _| {
            matches!(v.opening, Some(crate::open_ui::OpenState::NoProject { .. }))
        })
    });
    click(cx, "open-create-project");
    loaded(view, cx);
}

/// Wait until the workspace view shows and every collection is indexed.
fn loaded(view: &Entity<AppView>, cx: &mut VisualTestContext) {
    wait_until(cx, "the workspace view", |c| {
        view.read_with(c, |v, _| {
            v.opening.is_none()
                && v.ws_mode()
                && v.wsh.view.as_ref().is_some_and(|w| {
                    w.members.iter().all(|m| {
                        m.tree.is_some() || v.ws.as_ref().is_some_and(|x| x.root == m.root)
                    })
                })
        })
    });
}

fn coll_names(view: &Entity<AppView>, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |v, _| {
        v.wsh
            .view
            .as_ref()
            .map(|w| w.members.iter().map(|m| m.name.clone()).collect())
            .unwrap_or_default()
    })
}

/// The drawn line of request `label` of member `i` (index into the workspace items).
fn foreign_row(view: &Entity<AppView>, cx: &mut VisualTestContext, i: usize, label: &str) -> usize {
    view.read_with(cx, |v, _| {
        v.wsh
            .items
            .iter()
            .position(|it| matches!(it, WsItem::Row(m, r) if *m == i && r.label == label))
    })
    .unwrap_or_else(|| panic!("no row {label} of collection {i}"))
}

fn member_ix(view: &Entity<AppView>, cx: &mut VisualTestContext, root: &Path) -> usize {
    view.read_with(cx, |v, _| v.wsh.view.as_ref().and_then(|w| w.member(root)))
        .expect("a member")
}

/// Open folder → "Open all as workspace": one sidebar with every collection (name and
/// request count), the first one open and its rows under its node.
#[gpui::test]
fn opening_a_workspace_shows_every_collection(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let (folder, a, b) = two(t.path());
    let (view, cx) = app(cx, false);
    open_workspace(&view, cx, &folder);
    assert_eq!(coll_names(&view, cx), ["Alpha", "Beta"]);
    view.read_with(cx, |v, _| {
        assert_eq!(v.ws.as_ref().unwrap().root, a, "the first collection opens");
        assert_eq!(v.ws_request_total(), 5);
        assert!(matches!(v.wsh.items[0], WsItem::Coll(0)));
        assert!(
            v.wsh.items.iter().any(|it| matches!(it, WsItem::Live(_))),
            "the open collection's rows show under its node"
        );
        assert!(!v.ws_large_prompt(), "a small workspace is not large");
    });
    redraw(cx);
    assert!(cx.debug_bounds("ws-coll-0").is_some());
    assert!(cx.debug_bounds("ws-coll-1").is_some());
    assert!(cx.debug_bounds("sb-view-ws").is_some(), "the toggle shows");
    // Expanding Beta lists its requests (from its own index, no switch).
    click(cx, "ws-coll-1");
    let ix = foreign_row(&view, cx, 1, "beta 2");
    assert!(ix > 0);
    assert_eq!(
        view.read_with(cx, |v, _| v.ws.as_ref().unwrap().root.clone()),
        a
    );
    let _ = b;
}

/// Alpha has an unsaved draft; clicking a request of Beta opens Beta (the project's
/// environments in the picker, its request in a tab, a title-bar tab), with no prompt;
/// back in Alpha the draft is still there and the file on disk untouched.
#[gpui::test]
fn a_request_of_another_collection_switches_and_keeps_drafts(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let (folder, a, b) = two(t.path());
    let (view, cx) = app(cx, true);
    open_workspace(&view, cx, &folder);
    let rel_a = "alpha-0.req.toml".to_owned();
    let r = rel_a.clone();
    cx.update(|window, app| view.update(app, |v, cx| v.open_request(&r, window, cx)));
    let edited = "http://127.0.0.1:9/edited-in-alpha";
    view.update(cx, |v, cx| {
        let draft = v.tabs[0].live.as_ref().unwrap().draft.clone();
        draft.update(cx, |d, cx| d.set_url_text(edited, cx));
    });
    cx.run_until_parked();
    let on_disk = std::fs::read_to_string(a.join(&rel_a)).unwrap();

    let bi = member_ix(&view, cx, &b);
    click(cx, &format!("ws-coll-{bi}"));
    let ix = foreign_row(&view, cx, bi, "beta 1");
    click(cx, &format!("ws-row-{ix}"));
    assert!(view.read_with(cx, |v, _| v.confirm.is_none()), "no prompt");
    wait_until(cx, "Beta's request", |c| {
        view.read_with(c, |v, _| {
            v.opening.is_none()
                && v.ws.as_ref().is_some_and(|w| w.root == b)
                && v.tabs
                    .get(v.active)
                    .is_some_and(|t| t.src.as_deref() == Some("beta-1.req.toml"))
        })
    });
    view.read_with(cx, |v, _| {
        let envs: Vec<&str> =
            v.ws.as_ref()
                .unwrap()
                .envs
                .iter()
                .map(|e| e.name.as_str())
                .collect();
        assert_eq!(envs, ["dev", "prod"], "Beta has the project's environments");
        assert!(v.ws_mode(), "still the workspace view");
        let tabs: Vec<PathBuf> = v
            .settings
            .open_collections
            .iter()
            .map(|c| c.path.clone())
            .collect();
        assert_eq!(tabs, [a.clone(), b.clone()], "title-bar tabs follow");
        assert_eq!(v.coll_active(), Some(1));
    });
    redraw(cx);
    click(cx, "env-switch");
    assert!(
        cx.debug_bounds("env-2").is_some(),
        "the picker lists the project's two environments"
    );
    cx.simulate_keystrokes("escape");

    // Back to Alpha through its node's request: the draft comes back.
    let ai = member_ix(&view, cx, &a);
    let ix = foreign_row(&view, cx, ai, "alpha 0");
    click(cx, &format!("ws-row-{ix}"));
    wait_until(cx, "Alpha again", |c| {
        view.read_with(c, |v, _| {
            v.opening.is_none() && v.ws.as_ref().is_some_and(|w| w.root == a)
        })
    });
    view.read_with(cx, |v, cx| {
        let t = v
            .tabs
            .iter()
            .find(|t| t.src.as_deref() == Some(rel_a.as_str()))
            .unwrap();
        assert!(t.dirty, "still unsaved");
        let url = match (&t.live, &t.pending) {
            (Some(l), _) => l.draft.read(cx).request.url.clone(),
            (None, Some(p)) => p.url.clone(),
            _ => String::new(),
        };
        assert_eq!(url, edited);
    });
    assert_eq!(std::fs::read_to_string(a.join(&rel_a)).unwrap(), on_disk);
    let _ = std::fs::remove_file(crate::model::settings_path());
}

/// The toggle switches views and is remembered for the workspace folder.
#[gpui::test]
fn the_toggle_switches_views(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let (folder, _, _) = two(t.path());
    let (view, cx) = app(cx, false);
    open_workspace(&view, cx, &folder);
    click(cx, "sb-view-coll");
    view.read_with(cx, |v, _| {
        assert!(!v.ws_mode());
        assert!(v.wsh.items.is_empty());
        let p = v
            .settings
            .projects
            .iter()
            .find(|w| w.path == folder)
            .unwrap();
        assert_eq!(p.view, SidebarView::Collection);
    });
    // (gpui keeps debug bounds of earlier frames: absence is checked on the state.)
    assert!(
        view.read_with(cx, |v, _| v.in_workspace()),
        "the toggle stays"
    );
    click(cx, "sb-view-ws");
    assert!(view.read_with(cx, |v, _| v.ws_mode()));
}

/// More than 15 collections: the banner shows; each of its three buttons does what it
/// says and the answer is remembered.
#[gpui::test]
fn the_large_workspace_banner(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    for i in 0..16 {
        coll(
            &t.path().join(format!("c{i:02}")),
            &format!("C{i:02}"),
            "r",
            1,
        );
    }
    let folder = rigel_model::portable::canonicalize(t.path()).unwrap();
    let (view, cx) = app(cx, false);
    open_workspace(&view, cx, &folder);
    assert!(view.read_with(cx, |v, _| v.ws_large_prompt()));
    redraw(cx);
    assert!(cx.debug_bounds("ws-large").is_some());

    click(cx, "ws-large-switch");
    view.read_with(cx, |v, _| {
        assert!(!v.ws_mode(), "Switch: Collection view");
        assert!(!v.ws_large_prompt());
    });

    // Ask again (as for a new workspace), then Keep.
    let reset = |v: &mut AppView| {
        if let Some(p) = v.settings.projects.iter_mut().find(|w| w.path == folder) {
            p.large_answered = false;
            p.view = SidebarView::Workspace;
        }
    };
    view.update(cx, |v, cx| {
        reset(v);
        v.rebuild_rows(cx);
    });
    click(cx, "ws-large-keep");
    view.read_with(cx, |v, _| {
        assert!(v.ws_mode(), "Keep: Workspace view");
        assert!(!v.ws_large_prompt());
    });

    view.update(cx, |v, cx| {
        reset(v);
        v.rebuild_rows(cx);
    });
    click(cx, "ws-large-never");
    view.read_with(cx, |v, _| {
        assert!(v.ws_mode());
        assert!(!v.settings.ask_large_workspace, "never asks again");
        assert!(!v.ws_large_prompt());
    });
}

/// The filter searches every collection; matches show under their collection's name.
#[gpui::test]
fn the_filter_searches_every_collection(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let (folder, _, _) = two(t.path());
    let (view, cx) = app(cx, false);
    open_workspace(&view, cx, &folder);
    let set = |q: &'static str, view: &Entity<AppView>, cx: &mut VisualTestContext| {
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.filter.update(cx, |s, cx| s.set_value(q, window, cx))
            })
        });
        cx.run_until_parked();
    };
    set("beta 2", &view, cx);
    wait_until(cx, "Beta's match", |c| {
        view.read_with(c, |v, _| {
            v.wsh
                .items
                .iter()
                .any(|it| matches!(it, WsItem::Row(_, r) if r.label == "beta 2"))
        })
    });
    view.read_with(cx, |v, _| {
        // Alpha has no match: only Beta's node and its match.
        let colls = v
            .wsh
            .items
            .iter()
            .filter(|it| matches!(it, WsItem::Coll(_)))
            .count();
        assert_eq!(colls, 1, "only collections with matches");
        assert!(matches!(v.wsh.items[0], WsItem::Coll(1)));
    });
    // A query in both: both nodes.
    set("http", &view, cx);
    wait_until(cx, "matches in both", |c| {
        view.read_with(c, |v, _| {
            v.wsh
                .items
                .iter()
                .filter(|it| matches!(it, WsItem::Coll(_)))
                .count()
                == 2
        })
    });
    set("", &view, cx);
    assert!(view.read_with(cx, |v, _| !v.wsh.items.is_empty()));
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/rigel-import/tests/fixtures/postman-export")
}

/// A Postman export with 3 collections, 2 environments and globals: preview, Import,
/// then the workspace opens in Workspace view with each environment where it is used.
#[gpui::test]
fn bulk_postman_import_opens_a_workspace(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let into = t.path().join("imported");
    let (view, cx) = app(cx, false);
    cx.update(|window, app| {
        view.update(app, |v, cx| v.open_bulk_import(vec![fixture()], window, cx))
    });
    wait_until(cx, "the preview", |c| {
        view.read_with(c, |v, _| {
            matches!(
                v.wsh.bulk.as_ref().map(|b| &b.state),
                Some(crate::bulk_import::BulkState::Preview(_))
            )
        })
    });
    view.update(cx, |v, cx| v.bulk_set_into(into.clone(), cx));
    redraw(cx);
    assert!(
        cx.debug_bounds("bulk-row-2").is_some(),
        "three collections previewed"
    );
    click(cx, "bulk-import-go");
    loaded(&view, cx);
    let mut names = coll_names(&view, cx);
    names.sort();
    assert_eq!(names, ["Billing API", "Health checks", "Shop API"]);
    // ADR 0030: the import is a project; collections under collections/, shared
    // environments holding the collection variables.
    let shop = rigel_model::fs::load_collection(&into.join("collections/shop-api")).unwrap();
    let envs: Vec<&str> = shop.environments.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(envs, ["Shop local", "Staging"]);
    assert!(
        shop.environments
            .iter()
            .all(|e| e.variables.iter().any(|v| v.key == "tenant"))
    );
    let billing = rigel_model::fs::load_collection(&into.join("collections/billing-api")).unwrap();
    assert_eq!(billing.environments.len(), 2);
    let toast = view
        .read_with(cx, |v, _| v.toast.clone())
        .unwrap_or_default();
    assert!(toast.contains("Imported 3 collections"), "{toast}");
    assert!(
        toast.contains("Staging") && toast.contains("shared by every collection"),
        "{toast}"
    );
}

/// Opening one collection: Collection view exactly as before (no toggle, no banner,
/// no workspace lines).
#[gpui::test]
fn a_single_collection_is_unchanged(cx: &mut TestAppContext) {
    // A collection that is its own project (ADR 0030: a collection below a project root
    // shows in Project view).
    let t = tempfile::tempdir().unwrap();
    let a = coll(&t.path().join("alpha"), "Alpha", "alpha", 2);
    crate::test_project::make(&a);
    let (view, cx) = open_app(cx, &a);
    redraw(cx);
    view.read_with(cx, |v, _| {
        assert!(v.wsh.view.is_none());
        assert!(!v.ws_mode());
        assert!(v.wsh.items.is_empty());
        assert!(!v.ws_large_prompt());
        assert!(!v.in_workspace());
    });
    assert!(cx.debug_bounds("sb-view").is_none());
    assert!(cx.debug_bounds("ws-large").is_none());
    assert!(cx.debug_bounds("ws-coll-0").is_none());
}

/// Export workspace (header button) and Export request… (context menu): files written,
/// no credential in them.
#[gpui::test]
fn workspace_and_request_exports(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let (folder, a, _) = two(t.path());
    std::fs::write(
        a.join("alpha-0.req.toml"),
        "name = \"alpha 0\"\nseq = 1\nmethod = \"GET\"\nurl = \"http://127.0.0.1:9/a\"\n\n[auth]\ntype = \"basic\"\nusername = \"alice-the-user\"\npassword = \"s3cr3t-pass\"\n",
    )
    .unwrap();
    let (view, cx) = app(cx, false);
    open_workspace(&view, cx, &folder);
    click(cx, "ws-export");
    assert!(view.read_with(cx, |v, _| v.wsh.export.is_some()));
    redraw(cx);
    assert!(
        cx.debug_bounds("wx-format-6").is_some(),
        "seven workspace formats"
    );
    let out = t.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    view.update(cx, |v, cx| v.export_to(out.clone(), cx));
    wait_until(cx, "the export", |c| {
        view.read_with(c, |v, _| v.wsh.export.is_none())
    });
    let dir = std::fs::read_dir(&out)
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    assert!(dir.join(crate::ws_export::DUMP_FILE).is_file());
    let all: String = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| std::fs::read_to_string(e.path()).unwrap_or_default())
        .collect();
    assert!(all.contains("alpha 0") && all.contains("beta 2"));
    assert!(!all.contains("s3cr3t-pass") && !all.contains("alice-the-user"));

    // Export request… from the request's context menu.
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            let items = crate::chrome::menu_items(
                &crate::app::MenuTarget::Row {
                    path: "alpha-0.req.toml".into(),
                    is_folder: false,
                },
                v,
            );
            let (_, act, _) = items
                .into_iter()
                .find(|(l, _, _)| l.starts_with("Export request"))
                .expect("Export request… in the menu");
            v.run_act(act, window, cx);
        })
    });
    click(cx, "wx-format-1");
    let file = t.path().join("one.postman_collection.json");
    view.update(cx, |v, cx| v.export_to(file.clone(), cx));
    wait_until(cx, "the request export", |c| {
        view.read_with(c, |v, _| v.wsh.export.is_none())
    });
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("alpha 0"));
    assert!(!text.contains("s3cr3t-pass") && !text.contains("alice-the-user"));
}

/// Scale (opt-in): 30 collections × 500 requests. Every collection indexes in the
/// background; rebuilding the workspace lines and filtering stay fast on the UI thread.
/// `cargo test --release -p rigel-desktop workspace_view::scale -- --ignored --nocapture`
#[gpui::test]
#[ignore = "scale test: 15k requests on disk"]
fn scale_30_collections_by_500_requests(cx: &mut TestAppContext) {
    use std::time::Instant;
    let t = tempfile::tempdir().unwrap();
    let t0 = Instant::now();
    for i in 0..30 {
        coll(
            &t.path().join(format!("c{i:02}")),
            &format!("Coll {i:02}"),
            "req",
            500,
        );
    }
    println!("generated in {:.1} s", t0.elapsed().as_secs_f64());
    let folder = rigel_model::portable::canonicalize(t.path()).unwrap();
    let (view, cx) = app(cx, false);
    let t0 = Instant::now();
    open_workspace(&view, cx, &folder);
    println!("all 30 indexed in {:.1} s", t0.elapsed().as_secs_f64());
    assert_eq!(view.read_with(cx, |v, _| v.ws_request_total()), 15_000);
    // Expand everything, then time the UI-thread work.
    view.update(cx, |v, cx| {
        if let Some(w) = &mut v.wsh.view {
            let roots: Vec<PathBuf> = w.members.iter().map(|m| m.root.clone()).collect();
            w.open.extend(roots);
        }
        v.rebuild_rows(cx);
    });
    let t0 = Instant::now();
    view.update(cx, |v, cx| v.rebuild_rows(cx));
    let rebuild = t0.elapsed();
    let lines = view.read_with(cx, |v, _| v.wsh.items.len());
    println!(
        "rebuild of {lines} lines: {:.2} ms",
        rebuild.as_secs_f64() * 1000.0
    );
    assert!(lines > 15_000);
    let t0 = Instant::now();
    redraw(cx);
    println!("one frame: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);
    let t0 = Instant::now();
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.filter
                .update(cx, |s, cx| s.set_value("req 49", window, cx))
        })
    });
    wait_until(cx, "the filter", |c| {
        view.read_with(c, |v, _| {
            v.wsh
                .items
                .iter()
                .filter(|i| matches!(i, WsItem::Coll(_)))
                .count()
                == 30
        })
    });
    println!(
        "filter across 15k: {:.1} ms",
        t0.elapsed().as_secs_f64() * 1000.0
    );
    assert!(rebuild.as_millis() < 250, "rebuild took {rebuild:?}");
}
