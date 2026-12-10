//! QA cases, suite A: first run and app shell (see `docs/qa/cases/A.md`).
//!
//! Every user step is a click or key press on the drawn window (`Qa::click`, `Qa::fill`,
//! `Qa::key`). Direct calls are only used where the real UI is the operating system's (the
//! folder picker, the menu bar) and are marked as such.

use gpui::AsyncWindowContext;

use super::{Case, Qa, sleep};
use crate::open_ui::OpenState;

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        ("A1.1", "Welcome screen on first run", a1_1),
        ("A1.2", "Just start: a scratch request sends", a1_2),
        ("A1.3", "New collection: create and open", a1_3),
        ("A1.4", "New collection: empty name is refused", a1_4),
        (
            "A1.5",
            "Templates picker: every template creates and opens",
            a1_5
        ),
        ("A1.6", "Open recent from the welcome screen", a1_6),
        ("A2.1", "Open folder: one collection", a2_1),
        (
            "A2.2",
            "Open folder: several collections show a chooser",
            a2_2
        ),
        ("A2.3", "Open folder: empty folder says so", a2_3),
        ("A2.4", "Open folder: missing folder shows an error", a2_4),
        (
            "A2.5",
            "Workspace view: open all as workspace, switch from a request",
            super::ws::a2_5
        ),
        (
            "A2.6",
            "Workspace view: large-workspace banner and the view toggle",
            super::ws::a2_6
        ),
        (
            "A3.1",
            "Project menu: open three, switch, drafts survive, close",
            a3_1
        ),
        ("A3.2", "Project menu: opens and Escape closes it", a3_2),
        ("A3.3", "Open collections: restart restores them", a3_3),
        (
            "A3.4",
            "Open collections: next/previous by keyboard, palette and tooltip",
            a3_4
        ),
        (
            "A4.1",
            "Title bar: environment picker, theme, layout, palette (wide)",
            a4_1
        ),
        ("A4.2", "Title bar at a narrow width", a4_2),
        ("A5.1", "Command palette: filter and run a command", a5_1),
        (
            "A5.2",
            "Shortcuts: send, save, new tab, close tab, next/prev tab",
            a5_2
        ),
        ("A6.1", "Theme light/dark and zoom, persisted", a6_1),
        ("A7.1", "About window", a7_1),
        ("A7.2", "App settings: every section", a7_2),
        ("A8.1", "Report a problem: scrubbed preview", a8_1),
        ("A8.2", "Crash banner on the next launch", a8_2),
    ]
}

async fn a1_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let welcome = q.read(cx, |v, _| v.ws.is_none() && v.tabs.is_empty());
    q.check("no collection is open on first run", welcome == Some(true));
    for key in [
        "w-new",
        "w-scratch",
        "w-git",
        "w-open",
        "w-import",
        "w-clone",
    ] {
        let shown = q.shown(cx, key).await;
        q.check(format!("welcome action {key} is shown"), shown);
    }
    q.shot(cx, "welcome").await;
}

async fn a1_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.click(cx, "w-scratch").await;
    q.wait(cx, "the scratch collection with a blank tab", 15, |v, _| {
        v.is_scratch() && !v.tabs.is_empty()
    })
    .await;
    q.shot(cx, "scratch-tab").await;
    let url = format!("{}/health", q.base_url());
    q.set_url(cx, &url).await;
    let o = q.send(cx).await;
    q.expect_status(&o, 200);
    q.contains("body", o.body(), "\"ok\"");
    q.shot(cx, "scratch-sent").await;
}

/// Welcome → "New collection…", type the name. The location comes from the OS folder
/// picker ("Choose…"): it is set to this case's scratch folder instead.
async fn new_dialog(q: &mut Qa, cx: &mut AsyncWindowContext, button: &str, name: &str) -> bool {
    if !q.click(cx, button).await {
        return false;
    }
    let ok = q
        .wait(cx, "the New collection dialog", 5, |v, _| {
            v.welcome.new_collection.is_some()
        })
        .await;
    let parent = q.scratch();
    q.act(cx, move |v, _, _| {
        if let Some(d) = v.welcome.new_collection.as_mut() {
            d.parent = parent;
        }
    });
    let input = q
        .read(cx, |v, _| {
            v.welcome.new_collection.as_ref().map(|d| d.name.clone())
        })
        .flatten();
    ok && q.fill(cx, input, name).await
}

async fn a1_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    new_dialog(q, cx, "w-new", "QA Shop").await;
    q.shot(cx, "dialog").await;
    q.click(cx, "nc-create").await;
    q.wait(cx, "the new collection to open", 20, |v, _| {
        v.opening.is_none()
            && v.ws.as_ref().is_some_and(|w| {
                w.root
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("qa"))
            })
    })
    .await;
    let root = q
        .read(cx, |v, _| v.ws.as_ref().map(|w| w.root.clone()))
        .flatten();
    q.check(
        "rigel.toml was written",
        root.as_ref()
            .is_some_and(|r| r.join("rigel.toml").is_file()),
    );
    let tabs = q.read(cx, |v, _| v.tabs.len()).unwrap_or(0);
    q.check("a blank request tab is open", tabs >= 1);
    q.shot(cx, "created").await;
}

async fn a1_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    new_dialog(q, cx, "w-new", "").await;
    q.click(cx, "nc-create").await;
    sleep(cx, 200).await;
    let err = q
        .read(cx, |v, _| {
            v.welcome
                .new_collection
                .as_ref()
                .and_then(|d| d.error.clone())
        })
        .flatten()
        .unwrap_or_default();
    q.contains("error under the name", &err, "Give the collection a name");
    let none = q.read(cx, |v, _| v.ws.is_none()) == Some(true);
    q.check("nothing opened", none);
    q.shot(cx, "empty-name").await;
    q.click(cx, "nc-cancel").await;
    let closed = q.read(cx, |v, _| v.welcome.new_collection.is_none()) == Some(true);
    q.check("Cancel closes the dialog", closed);
}

async fn a1_5(q: &mut Qa, cx: &mut AsyncWindowContext) {
    use rigel_workspace::scaffold::{Template, templates::STARTERS};
    q.eq("number of starter templates", STARTERS.len(), 12);
    let all = Template::all();
    for (n, t) in STARTERS.iter().enumerate() {
        let name = format!("QA template {}", t.id);
        let ix = all
            .iter()
            .position(|x| *x == Template::Starter(t.id))
            .unwrap_or(0);
        // New project… has the template picker (ADR 0033).
        if !new_dialog(q, cx, "w-new", "x").await {
            continue;
        }
        q.click(cx, &format!("nc-tpl-{ix}")).await;
        let input = q
            .read(cx, |v, _| {
                v.welcome.new_collection.as_ref().map(|d| d.name.clone())
            })
            .flatten();
        q.fill(cx, input, &name).await;
        if n == 0 {
            q.shot(cx, "picker").await;
        }
        let id = t.id;
        let picked = q
            .read(cx, |v, _| {
                v.welcome
                    .new_collection
                    .as_ref()
                    .is_some_and(|d| d.template == Template::Starter(id))
            })
            .unwrap_or(false);
        q.check(format!("clicking the {id} card picks it"), picked);
        q.click(cx, "nc-create").await;
        let ok = q
            .wait(cx, &format!("template {id} to open"), 20, |v, _| {
                v.welcome.new_collection.is_none()
                    && v.opening.is_none()
                    && v.ws.as_ref().is_some_and(|w| {
                        w.root
                            .file_name()
                            .is_some_and(|n| n.to_string_lossy().contains(id))
                    })
            })
            .await;
        if ok {
            let items = q
                .read(cx, |v, _| v.ws.as_ref().map(|w| w.tree.len()))
                .flatten()
                .unwrap_or(0);
            q.check(format!("template {id} has items ({items})"), items > 0);
            if n == 0 {
                q.shot(cx, "first-template").await;
            }
        }
        // Back to the welcome screen: the project menu's x on the open collection.
        let open = q
            .read(cx, |v, _| v.settings.open_collections.len())
            .unwrap_or(0);
        if open > 0 {
            q.click(cx, "proj-switch").await;
            q.click(cx, &format!("coll-close-{}", open - 1)).await;
        }
        q.wait(cx, "the welcome screen", 10, |v, _| v.ws.is_none())
            .await;
    }
}

async fn a1_6(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.click(cx, "proj-switch").await;
    q.click(cx, "proj-close").await;
    q.wait(cx, "the welcome screen", 10, |v, _| v.ws.is_none())
        .await;
    let recent = q
        .read(cx, |v, _| v.settings.recent.clone())
        .unwrap_or_default();
    let want = q.collection();
    let ix = recent.iter().position(|p| super::same(p, &want));
    q.check(
        "the collection is listed under Recent workspaces",
        ix.is_some(),
    );
    q.shot(cx, "recent").await;
    if let Some(i) = ix {
        q.click(cx, &format!("recent-{i}")).await;
        q.wait(cx, "the recent collection to open", 20, |v, _| {
            v.ws.is_some() && v.opening.is_none()
        })
        .await;
        q.shot(cx, "reopened").await;
    }
}

async fn a2_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let rows = q.read(cx, |v, _| v.rows.len()).unwrap_or(0);
    q.check(
        format!("the sidebar lists the folders ({rows} rows)"),
        rows >= 4,
    );
    let env = q
        .read(cx, |v, _| v.ws.as_ref().and_then(|w| w.active_env))
        .flatten();
    q.check("environment local is picked", env.is_some());
    q.open(cx, "01-public/01-health.req.toml").await;
    q.shot(cx, "opened").await;
}

/// Copy a folder tree (test data setup).
pub fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    let _ = std::fs::create_dir_all(to);
    for e in std::fs::read_dir(from).into_iter().flatten().flatten() {
        let p = e.path();
        let t = to.join(e.file_name());
        if p.is_dir() {
            copy_dir(&p, &t);
        } else {
            let _ = std::fs::copy(&p, &t);
        }
    }
}

/// "Open folder…" on `dir` (the OS picker's answer).
fn open_folder(q: &mut Qa, cx: &mut AsyncWindowContext, dir: std::path::PathBuf) {
    q.act(cx, move |v, w, cx| v.open_workspace(dir, w, cx));
}

async fn a2_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let parent = q.scratch().join("several");
    for name in ["shop-api", "billing-api", "auth-api"] {
        copy_dir(&q.collection(), &parent.join(name));
    }
    open_folder(q, cx, parent.clone());
    q.wait(cx, "the chooser", 20, |v, _| {
        matches!(v.opening, Some(OpenState::Choose { .. }))
    })
    .await;
    let found: Vec<std::path::PathBuf> = q
        .read(cx, |v, _| match &v.opening {
            Some(OpenState::Choose { found, .. }) => found.iter().map(|f| f.root.clone()).collect(),
            _ => vec![],
        })
        .unwrap_or_default();
    q.eq("collections offered", found.len(), 3);
    q.shot(cx, "chooser").await;
    if let Some(i) = found.iter().position(|r| r.ends_with("billing-api")) {
        q.click(cx, &format!("open-choice-{i}")).await;
        q.wait(cx, "billing-api to open", 20, |v, _| {
            v.opening.is_none()
                && v.ws
                    .as_ref()
                    .is_some_and(|w| w.root.ends_with("billing-api"))
        })
        .await;
        q.shot(cx, "picked").await;
    }
}

async fn a2_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let empty = q.scratch().join("empty-folder");
    let _ = std::fs::create_dir_all(&empty);
    open_folder(q, cx, empty);
    q.wait(cx, "the no-collection message", 20, |v, _| {
        matches!(v.opening, Some(OpenState::NoCollection { .. }))
    })
    .await;
    let none = q.read(cx, |v, _| v.ws.is_none()) == Some(true);
    q.check("nothing opened", none);
    q.shot(cx, "no-collection").await;
    let offered = q.shown(cx, "open-create-here").await;
    q.check("it offers to create a collection here", offered);
}

async fn a2_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let missing = q.scratch().join("does-not-exist");
    open_folder(q, cx, missing);
    q.wait(cx, "the error card", 20, |v, _| {
        matches!(v.opening, Some(OpenState::Failed { .. }))
    })
    .await;
    q.shot(cx, "missing").await;
    q.click(cx, "open-dismiss").await;
    let still = q
        .read(cx, |v, _| v.ws.as_ref().map(|w| w.root.clone()))
        .flatten();
    let want = q.collection();
    q.check(
        "Dismiss keeps the open collection",
        still.is_some_and(|r| super::same(&r, &want)),
    );
}

/// Three copies of the test collection, opened one after the other.
async fn three(q: &mut Qa, cx: &mut AsyncWindowContext) -> Vec<std::path::PathBuf> {
    let base = q.scratch().join("three");
    let mut roots = Vec::new();
    for name in ["orders", "payments", "users"] {
        let d = base.join(name);
        copy_dir(&q.collection(), &d);
        let _ = std::fs::write(
            d.join("rigel.toml"),
            format!("name = \"{name}\"\nformat = 1\n"),
        );
        q.open_dir(cx, d.clone()).await;
        roots.push(d);
    }
    roots
}

async fn wait_root(q: &mut Qa, cx: &mut AsyncWindowContext, name: &str) -> bool {
    let n = name.to_owned();
    q.wait(cx, &format!("{name} to open"), 15, move |v, _| {
        v.opening.is_none() && v.ws.as_ref().is_some_and(|w| w.root.ends_with(&n))
    })
    .await
}

async fn a3_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    three(q, cx).await;
    let n = q
        .read(cx, |v, _| v.settings.open_collections.len())
        .unwrap_or(0);
    q.eq("open collections", n, 3);
    // A draft in "users" (the open one).
    q.open(cx, "01-public/01-health.req.toml").await;
    q.set_url(cx, "{{base_url}}/health?draft=kept").await;
    q.shot(cx, "three-tabs").await;
    q.click(cx, "proj-switch").await;
    q.shot(cx, "project-menu").await;
    q.click(cx, "coll-tab-0").await;
    wait_root(q, cx, "orders").await;
    q.shot(cx, "switched").await;
    q.click(cx, "proj-switch").await;
    q.click(cx, "coll-tab-2").await;
    wait_root(q, cx, "users").await;
    q.wait(cx, "the draft tab to come back", 10, |v, _| {
        v.tabs.iter().any(|t| t.dirty)
    })
    .await;
    let k = q.tab_key(cx, "01-public/01-health.req.toml");
    q.click(cx, &k).await;
    let url = q
        .request(cx)
        .map(|r| crate::model::compose_url(&r.url, &r.params));
    q.check(
        format!("the unsaved draft survived switching ({url:?})"),
        url.as_deref().is_some_and(|u| u.contains("draft=kept")),
    );
    q.shot(cx, "draft-kept").await;
    // Close "payments" (not the open one) with its x in the project menu.
    q.click(cx, "proj-switch").await;
    q.click(cx, "coll-close-1").await;
    sleep(cx, 300).await;
    let n = q
        .read(cx, |v, _| v.settings.open_collections.len())
        .unwrap_or(0);
    q.eq("open collections after closing one", n, 2);
    q.shot(cx, "closed-one").await;
}

async fn a3_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    three(q, cx).await;
    // "users" (the last opened) is active: ⌃⌘] wraps to "orders", then "payments".
    for (keys, want) in [
        ("ctrl-cmd-]", "orders"),
        ("ctrl-cmd-]", "payments"),
        ("ctrl-cmd-[", "orders"),
        ("ctrl-cmd-[", "users"),
    ] {
        q.key(cx, keys);
        let ok = wait_root(q, cx, want).await;
        q.check(format!("{keys} switches to {want}"), ok);
    }
    q.shot(cx, "switched-by-keys").await;
    // The keys work while a text field has focus (the sidebar filter).
    let filter = q.read(cx, |v, _| v.filter.clone());
    if let Some(f) = filter {
        let key = Qa::input_key(&f);
        q.click(cx, &key).await;
    }
    q.key(cx, "ctrl-cmd-]");
    let ok = wait_root(q, cx, "orders").await;
    q.check("the shortcut works from the sidebar filter", ok);
    // The palette lists both commands with their keys.
    q.key(cx, "cmd-k");
    if q.wait(cx, "the palette", 5, |v, _| v.palette.is_some())
        .await
    {
        q.type_text(cx, "collection");
        sleep(cx, 300).await;
        q.shot(cx, "palette-keys").await;
        q.key(cx, "escape");
        sleep(cx, 200).await;
    }
    for (title, keys) in [
        ("Next collection", "ctrl-secondary-]"),
        ("Previous collection", "ctrl-secondary-["),
    ] {
        let shown = crate::palette::COMMANDS
            .iter()
            .find(|c| c.title == title)
            .map(|c| c.keys);
        q.eq(&format!("palette keys of {title}"), shown, Some(keys));
    }
    // The project switcher's tooltip names the keys.
    q.point_at(cx, "proj-switch").await;
    sleep(cx, 900).await;
    q.shot(cx, "tab-tooltip").await;
}

async fn a3_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    three(q, cx).await;
    q.click(cx, "proj-switch").await;
    let open = q.read(cx, |v, _| v.colls.menu_open).unwrap_or(false);
    q.check("the project name opens the menu", open);
    q.shot(cx, "project-menu").await;
    q.key(cx, "escape");
    sleep(cx, 150).await;
    let closed = q.read(cx, |v, _| !v.colls.menu_open).unwrap_or(false);
    q.check("Escape closes the menu", closed);
}

async fn a3_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if q.phase == 1 {
        three(q, cx).await;
        q.click(cx, "proj-switch").await;
        q.click(cx, "coll-tab-1").await;
        wait_root(q, cx, "payments").await;
        q.open(cx, "03-auth/01-basic.req.toml").await;
        q.shot(cx, "before-quit").await;
        q.relaunch();
        return;
    }
    // Phase 2: a fresh process with the same settings restores by itself.
    wait_root(q, cx, "payments").await;
    let n = q
        .read(cx, |v, _| v.settings.open_collections.len())
        .unwrap_or(0);
    q.eq("open collections after restart", n, 3);
    q.wait(cx, "the request tab to come back", 10, |v, _| {
        v.tabs
            .iter()
            .any(|t| t.src.as_deref() == Some("03-auth/01-basic.req.toml"))
    })
    .await;
    q.shot(cx, "restored").await;
}

async fn a4_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/01-health.req.toml").await;
    q.shot(cx, "title-bar").await;
    q.click(cx, "env-switch").await;
    let open = q.read(cx, |v, _| v.env_open).unwrap_or(false);
    q.check("the environment button opens the picker", open);
    q.shot(cx, "env-picker").await;
    q.click(cx, "env-0").await;
    let none = q
        .read(cx, |v, _| v.ws.as_ref().map(|w| w.active_env))
        .flatten()
        .flatten();
    q.eq("No environment picked", none, None);
    q.pick_env(cx, "local").await;
    let before = q.read(cx, |v, _| v.settings.theme).unwrap_or_default();
    q.click(cx, "theme-toggle").await;
    let after = q.read(cx, |v, _| v.settings.theme).unwrap_or_default();
    q.check("the theme button changes the theme", before != after);
    q.shot(cx, "theme-cycled").await;
    // Cycle back to light (System → Light → Dark → System).
    for _ in 0..3 {
        if q.read(cx, |v, _| v.settings.theme) == Some(crate::model::ThemeMode::Light) {
            break;
        }
        q.click(cx, "theme-toggle").await;
    }
    let split = q.read(cx, |v, _| v.settings.split_vertical);
    q.click(cx, "layout-toggle").await;
    let split2 = q.read(cx, |v, _| v.settings.split_vertical);
    q.check("the layout button flips the split", split != split2);
    q.shot(cx, "layout-toggled").await;
    q.click(cx, "layout-toggle").await;
    q.click(cx, "open-palette").await;
    let pal = q.read(cx, |v, _| v.palette.is_some()) == Some(true);
    q.check("the search button opens the palette", pal);
    q.shot(cx, "search").await;
}

async fn a4_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/01-health.req.toml").await;
    q.resize(cx, 800., 600.);
    sleep(cx, 500).await;
    q.shot(cx, "narrow").await;
    for key in [
        "env-switch",
        "theme-toggle",
        "layout-toggle",
        "open-palette",
        "send",
    ] {
        q.point_at(cx, key).await;
    }
    q.click(cx, "env-switch").await;
    q.shot(cx, "narrow-env-picker").await;
    q.key(cx, "escape");
    q.resize(cx, super::WINDOW.0, super::WINDOW.1);
}

async fn a5_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.key(cx, "cmd-k");
    let ok = q
        .wait(cx, "the palette (cmd-k)", 5, |v, _| v.palette.is_some())
        .await;
    if !ok {
        return;
    }
    q.type_text(cx, "toggle layout");
    sleep(cx, 300).await;
    q.shot(cx, "filtered").await;
    let split = q.read(cx, |v, _| v.settings.split_vertical);
    q.key(cx, "enter");
    sleep(cx, 300).await;
    let split2 = q.read(cx, |v, _| v.settings.split_vertical);
    q.check("enter ran the command (layout flipped)", split != split2);
    let closed = q.read(cx, |v, _| v.palette.is_none()) == Some(true);
    q.check("the palette closed", closed);
    // Escape closes it without running anything.
    q.key(cx, "cmd-k");
    q.wait(cx, "the palette again", 5, |v, _| v.palette.is_some())
        .await;
    q.key(cx, "escape");
    sleep(cx, 200).await;
    let closed = q.read(cx, |v, _| v.palette.is_none()) == Some(true);
    q.check("Escape closes the palette", closed);
}

async fn a5_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/01-health.req.toml").await;
    // Send
    let before = q.read(cx, |v, _| v.history.len()).unwrap_or(0);
    q.key(cx, "cmd-enter");
    q.wait(cx, "cmd-enter to send", 15, move |v, _| {
        v.history.len() > before
    })
    .await;
    let o = q.wait_outcome(cx).await;
    q.expect_status(&o, 200);
    // New request (in a collection: the type picker or a new item)
    let n = q.read(cx, |v, _| v.tabs.len()).unwrap_or(0);
    q.key(cx, "cmd-n");
    sleep(cx, 400).await;
    let picker = q
        .read(cx, |v, _| v.tools.protocols.picker.is_some())
        .unwrap_or(false);
    if picker {
        q.shot(cx, "new-request-picker").await;
        q.key(cx, "escape");
        sleep(cx, 150).await;
    }
    let n2 = q.read(cx, |v, _| v.tabs.len()).unwrap_or(0);
    q.check(
        format!("cmd-n opened a new tab or the type picker ({n} -> {n2})"),
        n2 > n || picker,
    );
    // Next / previous tab
    q.open(cx, "01-public/09-status-418.req.toml").await;
    let a = q.read(cx, |v, _| v.active).unwrap_or(0);
    q.key(cx, "ctrl-tab");
    sleep(cx, 200).await;
    let b = q.read(cx, |v, _| v.active).unwrap_or(0);
    q.check("ctrl-tab moved to another tab", a != b);
    q.key(cx, "ctrl-shift-tab");
    sleep(cx, 200).await;
    let c = q.read(cx, |v, _| v.active).unwrap_or(0);
    q.eq("ctrl-shift-tab came back", c, a);
    // Save: edit, cmd-s, the file has the change.
    q.set_url(cx, "{{base_url}}/status/418?saved=1").await;
    q.key(cx, "escape");
    q.key(cx, "cmd-s");
    sleep(cx, 500).await;
    let text = std::fs::read_to_string(q.collection().join("01-public/09-status-418.req.toml"))
        .unwrap_or_default();
    q.contains("cmd-s saved the file", &text, "saved");
    let dirty = q
        .read(cx, |v, _| v.tabs.get(v.active).map(|t| t.dirty))
        .flatten();
    q.eq("the tab is clean after saving", dirty, Some(false));
    // Close tab
    let n3 = q.read(cx, |v, _| v.tabs.len()).unwrap_or(0);
    q.key(cx, "cmd-w");
    sleep(cx, 300).await;
    let n4 = q.read(cx, |v, _| v.tabs.len()).unwrap_or(0);
    q.check(format!("cmd-w closed the tab ({n3} -> {n4})"), n4 < n3);
    q.shot(cx, "after-shortcuts").await;
}

async fn a6_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    use crate::model::ThemeMode;
    q.open_collection(cx).await;
    q.open(cx, "01-public/02-echo-post-json.req.toml").await;
    q.panel(cx, "body").await;
    // Light → Dark with the title-bar button.
    q.click(cx, "theme-toggle").await;
    let dark = q.read(cx, |v, _| v.settings.theme);
    q.eq("Light → Dark", dark, Some(ThemeMode::Dark));
    q.shot(cx, "dark").await;
    q.click(cx, "theme-toggle").await;
    q.click(cx, "theme-toggle").await;
    let light = q.read(cx, |v, _| v.settings.theme);
    q.eq("Dark → System → Light", light, Some(ThemeMode::Light));
    q.shot(cx, "light").await;
    let e0 = q.read(cx, |v, _| v.settings.editor_px).unwrap_or_default();
    q.key(cx, "cmd-=");
    q.key(cx, "cmd-=");
    sleep(cx, 200).await;
    let e1 = q.read(cx, |v, _| v.settings.editor_px).unwrap_or_default();
    q.check(format!("cmd-= zooms the editor ({e0} -> {e1})"), e1 > e0);
    q.shot(cx, "editor-zoomed").await;
    q.key(cx, "cmd--");
    sleep(cx, 100).await;
    let e2 = q.read(cx, |v, _| v.settings.editor_px).unwrap_or_default();
    q.check(format!("cmd-- zooms out ({e1} -> {e2})"), e2 < e1);
    q.key(cx, "cmd-0");
    sleep(cx, 100).await;
    let e3 = q.read(cx, |v, _| v.settings.editor_px).unwrap_or_default();
    q.eq("cmd-0 resets the editor zoom", e3, e0);
    let u0 = q.read(cx, |v, _| v.settings.ui_scale).unwrap_or_default();
    q.key(cx, "cmd-shift-=");
    sleep(cx, 200).await;
    let u1 = q.read(cx, |v, _| v.settings.ui_scale).unwrap_or_default();
    q.check(
        format!("cmd-shift-= makes the UI larger ({u0} -> {u1})"),
        u1 > u0,
    );
    q.shot(cx, "ui-larger").await;
    q.key(cx, "cmd-shift--");
    sleep(cx, 200).await;
    let u2 = q.read(cx, |v, _| v.settings.ui_scale).unwrap_or_default();
    q.check(
        format!("cmd-shift-- makes it smaller ({u1} -> {u2})"),
        u2 < u1,
    );
    // Persisted: the settings file has the theme and zoom.
    sleep(cx, 300).await;
    let text = std::fs::read_to_string(crate::model::settings_path()).unwrap_or_default();
    q.contains(
        "the settings file keeps the theme",
        &text,
        "theme = \"light\"",
    );
    q.contains("the settings file keeps the zoom", &text, "ui_scale");
}

async fn a7_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    // Rigel → About Rigel is in the OS menu bar: dispatch the menu item's action.
    q.action(cx, Box::new(crate::actions::ShowAbout));
    let ok = q
        .wait(cx, "the About window", 5, |v, _| v.about.is_some())
        .await;
    if !ok {
        return;
    }
    for key in [
        "about-copy",
        "about-release-notes",
        "about-github",
        "about-close",
    ] {
        let shown = q.shown(cx, key).await;
        q.check(format!("About shows {key}"), shown);
    }
    q.shot(cx, "about").await;
    q.click(cx, "about-close").await;
    let closed = q.read(cx, |v, _| v.about.is_none()) == Some(true);
    q.check("Close closes About", closed);
}

async fn a7_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    use crate::panels::host::Tool;
    q.open_collection(cx).await;
    q.key(cx, "cmd-,");
    let ok = q
        .wait(cx, "App settings", 5, |v, _| {
            v.tools.open == Some(Tool::AppSettings)
        })
        .await;
    if !ok {
        return;
    }
    let names = [
        "appearance",
        "network",
        "security",
        "requests",
        "scripting",
        "updates",
    ];
    for (i, name) in names.iter().enumerate() {
        q.click(cx, &format!("set-nav-{i}")).await;
        q.shot(cx, &format!("section-{name}")).await;
    }
}

async fn a8_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    // Help → Report a Problem… is in the OS menu bar: dispatch the menu item's action.
    q.action(cx, Box::new(crate::actions::ReportProblem));
    let ok = q
        .wait(cx, "the report sheet", 5, |v, _| v.report.sheet.is_some())
        .await;
    if !ok {
        return;
    }
    q.shot(cx, "report").await;
    let preview = q
        .read(cx, |v, cx| {
            v.report.sheet.as_ref().map(|s| s.read(cx).preview_text())
        })
        .flatten()
        .unwrap_or_default();
    q.check("the preview has diagnostics", !preview.is_empty());
    let home = std::env::var("HOME").unwrap_or_default();
    q.check(
        "the preview does not contain the home folder path",
        home.len() < 3 || !preview.contains(&home),
    );
    q.click(cx, "report-cancel").await;
    let closed = q.read(cx, |v, _| v.report.sheet.is_none()) == Some(true);
    q.check("Cancel closes the sheet", closed);
}

async fn a8_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if q.phase == 1 {
        // Setup: a crash report from "the previous run".
        let dir = crate::paths::data_dir().join("diagnostics");
        crate::panels::report::seed_demo_crash(&dir);
        q.relaunch();
        return;
    }
    let shown = q.shown(cx, "crash-report").await;
    q.check("the crash banner shows on the next launch", shown);
    q.shot(cx, "crash-banner").await;
    q.click(cx, "crash-dismiss").await;
    let gone = q.read(cx, |v, _| v.report.crash.is_none()).unwrap_or(false);
    q.check("Dismiss removes the banner", gone);
}
