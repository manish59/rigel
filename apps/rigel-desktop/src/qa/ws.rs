//! QA cases of the workspace view (ADR 0029), listed in suites A, B and M: open a folder
//! as a workspace, switch collections from it, the view toggle and the large-workspace
//! banner, the filter across collections, the bulk Postman import, and exports without
//! credentials.
//!
//! Every user step is a click or typing on the drawn window. The OS dialogs (folder
//! picker, "Change…", the export destination) are fed the path they would answer through
//! the same call the answer makes, as in suite M.

use std::path::{Path, PathBuf};

use gpui::AsyncWindowContext;

use super::Qa;
use crate::app::RowKind;
use crate::open_ui::OpenState;
use crate::ws_view::WsItem;

/// A collection folder `dir` named `name` with one request.
fn tiny(dir: &Path, name: &str) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(
        dir.join("rigel.toml"),
        format!("name = \"{name}\"\nformat = 1\n"),
    );
    let _ = std::fs::write(
        dir.join("ping.req.toml"),
        "name = \"Ping\"\nseq = 1\nmethod = \"GET\"\nurl = \"{{base}}/health\"\n",
    );
}

/// Three copies of the test collection in `<scratch>/<sub>`.
fn three(q: &Qa, sub: &str) -> PathBuf {
    let parent = q.scratch().join(sub);
    for name in ["shop-api", "billing-api", "auth-api"] {
        super::a::copy_dir(&q.collection(), &parent.join(name));
    }
    parent
}

/// Open `folder` (the OS folder dialog's answer) and click "Open all as workspace".
async fn open_as_workspace(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    folder: PathBuf,
    members: usize,
) -> bool {
    q.act(cx, move |v, w, cx| v.open_workspace(folder, w, cx));
    if !q
        .wait(cx, "the make-a-project question", 20, |v, _| {
            matches!(v.opening, Some(OpenState::NoProject { .. }))
        })
        .await
    {
        return false;
    }
    if !q.click(cx, "open-create-project").await {
        return false;
    }
    loaded(q, cx, members).await
}

/// Wait until the workspace view shows `members` collections, all indexed.
async fn loaded(q: &mut Qa, cx: &mut AsyncWindowContext, members: usize) -> bool {
    q.wait(cx, "the workspace view", 30, move |v, _| {
        v.opening.is_none()
            && v.ws_mode()
            && v.wsh.view.as_ref().is_some_and(|w| {
                w.members.len() == members
                    && w.members.iter().all(|m| {
                        m.tree.is_some() || v.ws.as_ref().is_some_and(|x| x.root == m.root)
                    })
            })
    })
    .await
}

/// The first line of collection `m` that is a request (`Some((item, path))`), or its
/// first folder (`None` in the path) when no request shows yet.
fn first_line(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    m: usize,
) -> Option<(usize, Option<String>)> {
    q.read(cx, move |v, _| {
        let mut folder = None;
        for (i, it) in v.wsh.items.iter().enumerate() {
            if let WsItem::Row(c, r) = it
                && *c == m
            {
                match r.kind {
                    RowKind::Folder { .. } => {
                        folder.get_or_insert((i, None));
                    }
                    _ => return Some((i, Some(r.path.to_string()))),
                }
            }
        }
        folder
    })
    .flatten()
}

/// A2.5: Open folder → "Open all 3 as workspace": every collection is a node; a request
/// of another collection opens it (with its environments and a title-bar tab).
pub async fn a2_5(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let parent = three(q, "workspace");
    if !open_as_workspace(q, cx, parent, 3).await {
        return;
    }
    let toggle = q.shown(cx, "sb-view").await;
    q.check("the Workspace | Collection toggle is shown", toggle);
    q.shot(cx, "workspace").await;
    let first = q
        .read(cx, |v, _| v.ws.as_ref().map(|w| w.root.clone()))
        .flatten();
    // Collapse the open collection: every collection node is in view.
    q.click(cx, "ws-coll-0").await;
    for i in 0..3 {
        let shown = q.shown(cx, &format!("ws-coll-{i}")).await;
        q.check(format!("collection node {i} is shown"), shown);
    }
    q.shot(cx, "collapsed").await;
    // Expand the second one.
    q.click(cx, "ws-coll-1").await;
    let mut line = first_line(q, cx, 1);
    if let Some((i, None)) = line {
        q.click(cx, &format!("ws-row-{i}")).await;
        line = first_line(q, cx, 1);
    }
    let Some((i, Some(path))) = line else {
        q.fail("no request under the second collection");
        return;
    };
    q.shot(cx, "expanded").await;
    let target = q
        .read(cx, |v, _| {
            v.wsh.view.as_ref().map(|w| w.members[1].root.clone())
        })
        .flatten();
    q.click(cx, &format!("ws-row-{i}")).await;
    let t = target.clone();
    let p = path.clone();
    let ok = q
        .wait(cx, "the second collection to open", 30, move |v, _| {
            v.opening.is_none()
                && v.ws.as_ref().map(|w| &w.root) == t.as_ref()
                && v.tabs
                    .get(v.active)
                    .is_some_and(|tab| tab.src.as_deref() == Some(p.as_str()))
        })
        .await;
    q.check("the request of the other collection opened in it", ok);
    let (mode, tabs, envs) = q
        .read(cx, |v, _| {
            (
                v.ws_mode(),
                v.settings.open_collections.len(),
                v.ws.as_ref().map_or(0, |w| w.envs.len()),
            )
        })
        .unwrap_or_default();
    q.check("still the workspace view", mode);
    q.check(
        format!("both collections have a title-bar tab ({tabs})"),
        tabs >= 2,
    );
    q.check("its environments are in the picker", envs > 0);
    q.check("a different collection is open", first != target);
    q.shot(cx, "switched").await;
}

/// A2.6: 16 collections: the large-workspace banner; Keep, then the toggle both ways.
pub async fn a2_6(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let parent = q.scratch().join("large");
    for i in 0..16 {
        tiny(
            &parent.join(format!("c{i:02}")),
            &format!("Collection {i:02}"),
        );
    }
    if !open_as_workspace(q, cx, parent.clone(), 16).await {
        return;
    }
    let banner = q.shown(cx, "ws-large").await;
    q.check("the large-workspace banner shows", banner);
    for b in ["ws-large-switch", "ws-large-keep", "ws-large-never"] {
        let shown = q.shown(cx, b).await;
        q.check(format!("banner button {b} is shown"), shown);
    }
    q.shot(cx, "banner").await;
    q.click(cx, "ws-large-keep").await;
    let kept = q
        .read(cx, |v, _| v.ws_mode() && !v.ws_large_prompt())
        .unwrap_or(false);
    q.check("Keep workspace view: the banner goes, the view stays", kept);
    q.click(cx, "sb-view-coll").await;
    let coll = q.read(cx, |v, _| !v.ws_mode()).unwrap_or(false);
    q.check("Collection: one collection in the sidebar", coll);
    q.shot(cx, "collection-view").await;
    q.click(cx, "sb-view-ws").await;
    let back = q
        .read(cx, |v, _| v.ws_mode() && !v.ws_large_prompt())
        .unwrap_or(false);
    q.check("Workspace again, and the banner is not asked twice", back);
    q.shot(cx, "toggle").await;
}

/// B1.7: the filter finds requests in every collection of the workspace.
pub async fn b1_7(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let parent = q.scratch().join("filter");
    tiny(&parent.join("alpha"), "Alpha");
    let beta = parent.join("beta");
    tiny(&beta, "Beta");
    let _ = std::fs::write(
        beta.join("orders.req.toml"),
        "name = \"List orders\"\nseq = 2\nmethod = \"GET\"\nurl = \"{{base}}/orders\"\n",
    );
    if !open_as_workspace(q, cx, parent, 2).await {
        return;
    }
    let filter = q.read(cx, |v, _| v.filter.clone());
    q.fill(cx, filter.clone(), "orders").await;
    let found = q
        .wait(cx, "the match in Beta", 10, |v, _| {
            v.wsh
                .items
                .iter()
                .any(|it| matches!(it, WsItem::Row(_, r) if r.label.as_ref() == "List orders"))
        })
        .await;
    q.check("a request of a collection that is not open is found", found);
    let nodes = q
        .read(cx, |v, _| {
            v.wsh
                .items
                .iter()
                .filter(|it| matches!(it, WsItem::Coll(_)))
                .count()
        })
        .unwrap_or(0);
    q.eq("only collections with matches show", nodes, 1);
    q.shot(cx, "filtered").await;
    q.fill(cx, filter.clone(), "ping").await;
    let both = q
        .wait(cx, "matches in both", 10, |v, _| {
            v.wsh
                .items
                .iter()
                .filter(|it| matches!(it, WsItem::Coll(_)))
                .count()
                == 2
        })
        .await;
    q.check("a request in both collections shows under both", both);
    q.fill(cx, filter, "").await;
}

/// M1.22: a Postman "Export data" folder (3 collections, 2 environments, globals):
/// preview, Import, the workspace opens.
pub async fn m1_22(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if !q.click(cx, "w-import").await {
        return;
    }
    if !q
        .wait(cx, "the import dialog", 5, |v, _| {
            v.tools.qa_import().is_some()
        })
        .await
    {
        return;
    }
    q.point_at(cx, "imp-dir").await;
    let dump = q.data("import/postman-export");
    let Some(imp) = q.read(cx, |v, _| v.tools.qa_import()).flatten() else {
        return;
    };
    // The OS folder picker's answer.
    let _ = cx.update(|_, app| imp.update(app, |i, cx| i.qa_pick(dump, cx)));
    let preview = q
        .wait(cx, "the bulk preview", 15, |v, _| {
            matches!(
                v.wsh.bulk.as_ref().map(|b| &b.state),
                Some(crate::bulk_import::BulkState::Preview(_))
            )
        })
        .await;
    if !preview {
        return;
    }
    for i in 0..3 {
        let shown = q.shown(cx, &format!("bulk-row-{i}")).await;
        q.check(format!("collection {i} is in the preview"), shown);
    }
    let into = q.scratch().join("imported");
    // "Change…" is an OS folder picker.
    q.act(cx, move |v, _, cx| v.bulk_set_into(into, cx));
    q.shot(cx, "preview").await;
    q.click(cx, "bulk-import-go").await;
    if !loaded(q, cx, 3).await {
        return;
    }
    let toast = q
        .read(cx, |v, _| v.toast.clone())
        .flatten()
        .unwrap_or_default();
    q.contains(
        "the toast counts the collections",
        &toast,
        "Imported 3 collections",
    );
    q.contains(
        "the toast says where environments went",
        &toast,
        "shared by every collection",
    );
    let shop = rigel_model::fs::load_collection(&q.scratch().join("imported/shop-api"));
    match shop {
        Ok(c) => {
            let envs: Vec<String> = c.environments.iter().map(|e| e.name.clone()).collect();
            q.eq(
                "Shop API environments",
                envs,
                vec!["Shop local".into(), "Staging".into()],
            );
            q.check(
                "globals are in its environments",
                c.environments
                    .iter()
                    .all(|e| e.variables.iter().any(|v| v.key == "tenant")),
            );
        }
        Err(e) => q.fail(format!("shop-api was not written: {e}")),
    }
    q.shot(cx, "workspace").await;
}

/// Every file under `dir`, read.
fn all_text(dir: &Path) -> String {
    let mut out = String::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.push_str(&all_text(&p));
        } else {
            out.push_str(&std::fs::read_to_string(&p).unwrap_or_default());
        }
    }
    out
}

/// M2.8: Export workspace (header button) and Export request… (context menu): the files
/// hold no password, token or username; the bundle imports back.
pub async fn m2_8(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let parent = q.scratch().join("export-ws");
    tiny(&parent.join("alpha"), "Alpha");
    tiny(&parent.join("beta"), "Beta");
    let _ = std::fs::write(
        parent.join("alpha/login.req.toml"),
        "name = \"Login\"\nseq = 2\nmethod = \"POST\"\nurl = \"{{base}}/login\"\n\n[auth]\ntype = \"basic\"\nusername = \"qa-alice\"\npassword = \"qa-s3cr3t\"\n",
    );
    if !open_as_workspace(q, cx, parent, 2).await {
        return;
    }
    q.click(cx, "ws-export").await;
    let open = q
        .wait(cx, "the export dialog", 5, |v, _| v.wsh.export.is_some())
        .await;
    if !open {
        return;
    }
    q.shot(cx, "workspace-dialog").await;
    let out = q.scratch().join("exported");
    let _ = std::fs::create_dir_all(&out);
    // The OS folder dialog's answer.
    let o = out.clone();
    q.act(cx, move |v, _, cx| v.export_to(o, cx));
    q.wait(cx, "the workspace export", 20, |v, _| {
        v.wsh.export.is_none()
    })
    .await;
    let text = all_text(&out);
    q.check(
        "one export per collection",
        text.contains("Ping") && text.contains("Login"),
    );
    q.check(
        "no username or password in any file",
        !text.contains("qa-alice") && !text.contains("qa-s3cr3t"),
    );
    let dump = std::fs::read_dir(&out)
        .into_iter()
        .flatten()
        .flatten()
        .next()
        .map(|e| e.path().join(crate::ws_export::DUMP_FILE));
    let back = dump
        .filter(|d| d.is_file())
        .and_then(|d| rigel_import::postman_bulk::load(&[d]).ok())
        .map(|s| s.collections.len());
    q.eq("the bundle imports back", back, Some(2));

    // Export request…: right-click Login, the menu item, Postman, Export.
    let key = q.row_key(cx, "login.req.toml");
    if !q
        .context(cx, &key, "Export request", Some("request-menu"))
        .await
    {
        return;
    }
    if !q
        .wait(cx, "the request export dialog", 5, |v, _| {
            v.wsh.export.is_some()
        })
        .await
    {
        return;
    }
    q.click(cx, "wx-format-1").await;
    q.shot(cx, "request-dialog").await;
    let file = q.scratch().join("login.postman_collection.json");
    let f = file.clone();
    // The OS save dialog's answer.
    q.act(cx, move |v, _, cx| v.export_to(f, cx));
    q.wait(cx, "the request export", 10, |v, _| v.wsh.export.is_none())
        .await;
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    q.check("the request was exported", text.contains("Login"));
    q.check(
        "no username or password in it",
        !text.contains("qa-alice") && !text.contains("qa-s3cr3t"),
    );
}
