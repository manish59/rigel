//! The project tree (ADR 0035): every top-level folder of a project in one sidebar tree,
//! no view switch and no prompt, the filter across folders, an empty project, the bulk
//! Postman import, project and request exports.

use std::path::{Path, PathBuf};

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::{open_app, open_view, wait_until};
use crate::app::AppView;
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
    .unwrap_or_else(|| panic!("no row {label} of folder {i}"))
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
        assert_eq!(v.ws.as_ref().unwrap().root, a, "the first folder opens");
        assert_eq!(v.ws_request_total(), 5);
        assert!(matches!(v.wsh.items[0], WsItem::Coll(0)));
        assert!(
            v.wsh.items.iter().any(|it| matches!(it, WsItem::Live(_))),
            "the open folder's rows show under its node"
        );
    });
    redraw(cx);
    assert!(cx.debug_bounds("ws-coll-0").is_some());
    assert!(cx.debug_bounds("ws-coll-1").is_some());
    assert!(
        cx.debug_bounds("sb-view").is_none(),
        "no Project | Folder switch"
    );
    assert!(cx.debug_bounds("ws-empty").is_none(), "no empty hint");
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

/// Alpha has an unsaved draft; clicking a request of Beta makes Beta current (the
/// project's environments in the picker, its request in a tab next to Alpha's), with no
/// prompt; back in Alpha the draft is still there and the file on disk untouched.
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
        assert!(v.ws_mode(), "still the project tree");
        let folders: Vec<PathBuf> = v.tabs.iter().filter_map(|t| t.folder.clone()).collect();
        assert_eq!(
            folders,
            [a.clone(), b.clone()],
            "tabs of both folders stay open"
        );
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

/// A new project with no top-level folder opens on an empty tree with a hint; New
/// request makes the first folder (`collections/api`) and opens the request in it.
#[gpui::test]
fn an_empty_project_opens_and_new_request_makes_the_first_folder(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    crate::test_project::make(t.path());
    let root = rigel_model::portable::canonicalize(t.path()).unwrap();
    let (view, cx) = app(cx, false);
    let r = root.clone();
    cx.update(|window, app| view.update(app, |v, cx| v.open_workspace(r, window, cx)));
    wait_until(cx, "the empty project", |c| {
        view.read_with(c, |v, _| v.opening.is_none() && v.ws_mode())
    });
    view.read_with(cx, |v, _| {
        assert!(!v.has_folder(), "no top-level folder yet");
        assert_eq!(v.wsh.view.as_ref().map_or(0, |w| w.members.len()), 0);
        assert!(v.toast.as_deref().is_none_or(|t| !t.contains("collection")));
    });
    redraw(cx);
    assert!(cx.debug_bounds("ws-empty").is_some(), "the hint shows");
    assert!(
        cx.debug_bounds("open-card").is_none(),
        "no 'no folder here' card"
    );
    click(cx, "ws-empty-request");
    wait_until(cx, "the first folder", |c| {
        view.read_with(c, |v, _| v.has_folder() && !v.tabs.is_empty())
    });
    assert!(root.join("collections/api/rigel.toml").is_file());
    view.read_with(cx, |v, _| {
        assert_eq!(v.wsh.view.as_ref().map_or(0, |w| w.members.len()), 1);
        let api = rigel_model::portable::canonicalize(&root.join("collections/api")).unwrap();
        assert_eq!(v.ws.as_ref().unwrap().root, api);
    });
}

/// Many top-level folders: one tree, no prompt; Run on a folder's menu targets that
/// folder; its Settings… opens the folder settings.
#[gpui::test]
fn many_folders_one_tree_run_and_settings(cx: &mut TestAppContext) {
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
    assert_eq!(
        view.read_with(cx, |v, _| v
            .wsh
            .view
            .as_ref()
            .map_or(0, |w| w.members.len())),
        16
    );
    redraw(cx);
    assert!(
        cx.debug_bounds("ws-coll-15").is_some(),
        "every folder is drawn"
    );
    let labels: Vec<String> = view.read_with(cx, |v, _| {
        crate::ws_view::coll_menu_items(2, v)
            .into_iter()
            .map(|(l, _, _)| l)
            .collect()
    });
    assert!(labels.iter().any(|l| l == "Settings…"), "{labels:?}");
    assert!(labels.iter().any(|l| l == "Run folder…"), "{labels:?}");
    assert!(
        labels
            .iter()
            .all(|l| !l.to_lowercase().contains("collection")),
        "{labels:?}"
    );
    let project: Vec<String> = crate::ws_view::project_menu_items()
        .into_iter()
        .map(|(l, _, _)| l)
        .collect();
    assert!(project.iter().any(|l| l == "Run project…"), "{project:?}");
    // Settings… of the third folder: it becomes current and its settings open.
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.run_ws_act(crate::ws_view::WsAct::Settings(2), window, cx)
        })
    });
    wait_until(cx, "the folder settings", |c| {
        view.read_with(c, |v, _| {
            v.tools.open == Some(crate::panels::host::Tool::Settings)
        })
    });
    view.read_with(cx, |v, _| {
        let w = v.wsh.view.as_ref().unwrap();
        assert_eq!(
            v.ws.as_ref().unwrap().root,
            w.members[2].root,
            "the folder is current"
        );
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
        assert_eq!(colls, 1, "only folders with matches");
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
        "three folders previewed"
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
    assert!(toast.contains("Imported 3 folders"), "{toast}");
    assert!(
        toast.contains("Staging") && toast.contains("shared by every folder"),
        "{toast}"
    );
}

/// A project that is itself its only folder: the tree shows that one folder; no switch.
#[gpui::test]
fn a_project_that_is_one_folder(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let a = coll(&t.path().join("alpha"), "Alpha", "alpha", 2);
    crate::test_project::make(&a);
    let (view, cx) = open_app(cx, &a);
    redraw(cx);
    view.read_with(cx, |v, _| {
        assert!(v.ws_mode());
        assert!(v.has_folder());
        assert_eq!(v.wsh.view.as_ref().map_or(0, |w| w.members.len()), 1);
    });
    assert!(cx.debug_bounds("sb-view").is_none());
    assert!(cx.debug_bounds("ws-empty").is_none());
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

/// BUG-023: hiding a folder says so and offers Undo in the toast; Undo brings it back.
#[gpui::test]
fn hide_from_the_tree_can_be_undone_from_the_toast(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let (folder, _a, _b) = two(t.path());
    let (view, cx) = app(cx, false);
    open_workspace(&view, cx, &folder);
    view.update(cx, |v, cx| v.ws_hide(1, cx));
    cx.run_until_parked();
    assert_eq!(coll_names(&view, cx), ["Alpha"]);
    assert_eq!(
        view.read_with(cx, |v, _| v.toast.clone()).as_deref(),
        Some("Beta hidden from the tree")
    );
    click(cx, "toast-undo-hide");
    wait_until(cx, "Beta back in the tree", |c| {
        view.read_with(c, |v, _| {
            v.wsh.view.as_ref().is_some_and(|w| w.members.len() == 2)
        })
    });
    assert_eq!(coll_names(&view, cx), ["Alpha", "Beta"]);
    assert_eq!(view.read_with(cx, |v, _| v.ws_hidden_count()), 0);
}

/// BUG-023: hidden folders are listed and come back one at a time.
#[gpui::test]
fn hidden_folders_list_shows_one_folder_at_a_time(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    for n in ["a", "b", "c"] {
        coll(&t.path().join(n), &n.to_uppercase(), n, 1);
    }
    let folder = rigel_model::portable::canonicalize(t.path()).unwrap();
    let (view, cx) = app(cx, false);
    open_workspace(&view, cx, &folder);
    view.update(cx, |v, cx| v.ws_hide(1, cx));
    view.update(cx, |v, cx| v.ws_hide(1, cx));
    cx.run_until_parked();
    assert_eq!(coll_names(&view, cx), ["A"]);
    assert_eq!(view.read_with(cx, |v, _| v.ws_hidden_count()), 2);
    // The header's eye shows them in the tree, dimmed, each with Show.
    click(cx, "ws-reveal-hidden");
    redraw(cx);
    let hidden_rows = |view: &Entity<AppView>, cx: &mut VisualTestContext| {
        view.read_with(cx, |v, _| {
            v.wsh
                .items
                .iter()
                .enumerate()
                .filter(|(_, it)| matches!(it, WsItem::Hidden(_)))
                .map(|(ix, _)| ix)
                .collect::<Vec<_>>()
        })
    };
    let rows = hidden_rows(&view, cx);
    assert_eq!(rows.len(), 2, "both hidden folders are listed in the tree");
    click(cx, &format!("ws-unhide-{}", rows[0]));
    wait_until(cx, "one folder back", |c| {
        view.read_with(c, |v, _| {
            v.wsh.view.as_ref().is_some_and(|w| w.members.len() == 2)
        })
    });
    assert_eq!(view.read_with(cx, |v, _| v.ws_hidden_count()), 1);
    redraw(cx);
    assert_eq!(hidden_rows(&view, cx).len(), 1, "the other stays listed");
    // The eye again stops showing them; the bottom chip shows them too.
    click(cx, "ws-reveal-hidden");
    assert!(hidden_rows(&view, cx).is_empty());
    click(cx, "ws-show-hidden");
    assert_eq!(hidden_rows(&view, cx).len(), 1);
    let last = hidden_rows(&view, cx)[0];
    click(cx, &format!("ws-unhide-{last}"));
    wait_until(cx, "every folder back", |c| {
        view.read_with(c, |v, _| v.ws_hidden_count() == 0)
    });
    assert!(
        !view.read_with(cx, |v, _| v.wsh.reveal_hidden),
        "nothing left to show"
    );
}

/// BUG-023: an Undo offered for one project is void in another; Escape closes the list.
#[gpui::test]
fn undo_is_void_in_another_project_and_escape_closes_the_list(cx: &mut TestAppContext) {
    let t = tempfile::tempdir().unwrap();
    let (folder, _a, _b) = two(t.path());
    let (view, cx) = app(cx, false);
    open_workspace(&view, cx, &folder);
    view.update(cx, |v, cx| v.ws_hide(1, cx));
    redraw(cx);
    assert!(cx.debug_bounds("toast-undo-hide").is_some(), "Undo shows");
    view.update(cx, |v, cx| {
        v.wsh.undo_hide.as_mut().unwrap().project = PathBuf::from("/elsewhere");
        cx.notify();
    });
    assert!(
        view.update(cx, |v, cx| v.hide_undo_link(cx).is_none()),
        "no Undo for another project"
    );
    view.update(cx, |v, cx| v.open_hidden_folders(cx));
    redraw(cx);
    assert!(cx.debug_bounds("hidden-folders").is_some());
    cx.update(|window, app| view.update(app, |v, _| window.focus(&v.focus)));
    redraw(cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        !view.read_with(cx, |v, _| v.wsh.hidden_list),
        "Escape closes the list"
    );
}

/// BUG-015: a sheet's size is kept under a stable key (not its title), within the minimum.
#[gpui::test]
fn tool_sizes_use_a_stable_key_and_respect_the_minimum(cx: &mut TestAppContext) {
    use crate::panels::host::{ResizeDrag, Tool};
    let (view, cx) = app(cx, false);
    let r = ResizeDrag {
        tool: Tool::NetCheck,
        grab: (true, true),
        drawer: false,
    };
    view.update(cx, |v, _| {
        // The pointer on the window's center asks for a zero-size sheet: the minimum wins.
        v.resize_tool_to(r, (680.0, 430.0), (1360.0, 860.0));
        let sizes = &v.settings.tool_sizes;
        assert!(sizes.contains_key("NetCheck"), "{sizes:?}");
        assert!(
            sizes.keys().all(|k| !k.contains(' ')),
            "keys are ids, not titles"
        );
        let (w, h) = sizes["NetCheck"];
        assert!(w >= crate::window_size::MIN_SHEET.0 - 0.01);
        assert!(h >= crate::window_size::MIN_SHEET.1 - 0.01);
    });
}

/// BUG-015: dragging a drawer's edge beyond where it is widens it (the drag follows the
/// pointer outside the drawer), a plain click on the grip changes nothing.
#[gpui::test]
fn dragging_a_drawer_edge_widens_it_and_a_click_does_nothing(cx: &mut TestAppContext) {
    use crate::panels::host::Tool;
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, point, px};
    let (view, cx) = app(cx, false);
    cx.update(|window, app| view.update(app, |v, cx| v.toggle_tool(Tool::History, window, cx)));
    redraw(cx);
    let grip = cx
        .debug_bounds("tool-grip-l")
        .expect("the drawer has a grip");
    let start = grip.center();
    // A click without movement: no size is stored, the drawer stays open.
    cx.simulate_click(start, Modifiers::none());
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(v.settings.tool_sizes.is_empty());
        assert_eq!(v.tools.open, Some(Tool::History));
    });
    // Drag left: the pointer leaves the drawer, the drawer keeps following it.
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: start,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    let mut x = start.x;
    for _ in 0..12 {
        x -= px(30.);
        cx.simulate_event(MouseMoveEvent {
            position: point(x, start.y),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::none(),
        });
    }
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: point(x, start.y),
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    cx.run_until_parked();
    let w = view.read_with(cx, |v, _| v.settings.tool_sizes.get("History").copied());
    let (w, _) = w.expect("the drag stored a size");
    let scale = crate::theme::ui_scale();
    let vw = f32::from(cx.update(|w, _| w.viewport_size().width));
    let expected = (vw - f32::from(x)) / scale;
    assert!(w > 400.0, "wider than the default 400: {w}");
    assert!(
        (w - expected).abs() < 40.0,
        "{w} follows the pointer ({expected})"
    );
}
