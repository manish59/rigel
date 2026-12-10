//! QA cases, suite B: collections, sidebar, tabs, saving (see `docs/qa/cases/B.md`).
//!
//! Every user step is a click, right-click, drag or key press on the drawn window.

use gpui::AsyncWindowContext;

use super::{Case, Qa, sleep};
use crate::app::{Confirm, RowKind};

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        ("B1.1", "Sidebar: new request of every kind", b1_1),
        ("B1.2", "Sidebar: new folder, nested three deep", b1_2),
        ("B1.3", "Sidebar: rename a request and a folder", b1_3),
        ("B1.4", "Sidebar: duplicate and delete", b1_4),
        ("B1.5", "Sidebar: drag to reorder and into a folder", b1_5),
        ("B1.6", "Sidebar: filter", b1_6),
        (
            "B1.7",
            "Workspace view: the filter searches every folder",
            super::ws::b1_7
        ),
        ("B2.1", "Tabs: open, pin, reorder, close others", b2_1),
        ("B2.2", "Tabs: unsaved marker, save, save as", b2_2),
        ("B2.3", "Tabs: closing an unsaved tab asks first", b2_3),
        (
            "B3.1",
            "Session restore after quit: tabs, drafts, folder",
            b3_1
        ),
        ("B4.1", "Folder settings: every tab", b4_1),
        ("B4.2", "Folder settings", b4_2),
        ("B5.1", "Request docs (Markdown)", b5_1),
    ]
}

/// Type into the inline rename field and press Enter.
async fn rename_to(q: &mut Qa, cx: &mut AsyncWindowContext, name: &str) -> bool {
    let ok = q
        .wait(cx, "the rename field", 10, |v, _| v.rename.is_some())
        .await;
    if !ok {
        return false;
    }
    let input = q
        .read(cx, |v, _| v.rename.as_ref().map(|r| r.input.clone()))
        .flatten();
    q.fill(cx, input, name).await;
    q.key(cx, "enter");
    sleep(cx, 400).await;
    true
}

fn files_in(q: &Qa, rel: &str) -> usize {
    std::fs::read_dir(q.collection().join(rel))
        .map(|d| d.count())
        .unwrap_or(0)
}

async fn b1_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    use crate::panels::protocols::picker::CHOICES;
    q.open_collection(cx).await;
    q.click(cx, "sb-new-req").await;
    let open = q
        .read(cx, |v, _| v.tools.protocols.picker.is_some())
        .unwrap_or(false);
    q.check("+ Req opens the type picker", open);
    q.shot(cx, "type-picker").await;
    q.key(cx, "escape");
    sleep(cx, 150).await;
    for (i, choice) in CHOICES.iter().enumerate() {
        let before = q.read(cx, |v, _| v.tabs.len()).unwrap_or(0);
        q.click(cx, "sb-new-req").await;
        q.click(cx, &format!("pick-type-{i}")).await;
        let c = *choice;
        let ok = q
            .wait(cx, &format!("a tab for {c:?}"), 10, move |v, _| {
                v.tabs.len() > before
            })
            .await;
        if !ok {
            continue;
        }
        // Accept the suggested name.
        if q.read(cx, |v, _| v.rename.is_some()).unwrap_or(false) {
            q.key(cx, "enter");
            sleep(cx, 200).await;
        }
        let (src, method) = q
            .read(cx, |v, _| {
                v.tabs
                    .get(v.active)
                    .map(|t| (t.src.clone(), t.method.clone()))
            })
            .flatten()
            .unwrap_or_default();
        q.check(
            format!("{c:?} was saved as an item ({src:?}, badge {method})"),
            src.is_some(),
        );
        if i < 3 || i == CHOICES.len() - 1 {
            q.shot(cx, &format!("kind-{}", method.to_lowercase())).await;
        }
    }
}

async fn b1_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let mut parent = String::new();
    for name in ["level one", "level two", "level three"] {
        if parent.is_empty() {
            q.click(cx, "sb-new-folder").await;
        } else {
            let k = q.row_key(cx, &parent);
            q.context(cx, &k, "New folder", None).await;
        }
        // Renaming moves the directory to the new name's slug (BUG-010): find the folder
        // again by its display name.
        q.wait(cx, "the rename field", 10, |v, _| v.rename.is_some())
            .await;
        rename_to(q, cx, name).await;
        let n2 = name.to_owned();
        q.wait(cx, &format!("folder {name}"), 10, move |v, _| {
            v.rows.iter().any(|r| r.label.as_ref() == n2.as_str())
        })
        .await;
        let n3 = name.to_owned();
        let rel = q
            .read(cx, move |v, _| {
                v.rows
                    .iter()
                    .find(|r| r.label.as_ref() == n3.as_str())
                    .map(|r| r.path.to_string())
            })
            .flatten()
            .unwrap_or_default();
        q.check(
            format!("{rel} is a folder on disk"),
            !rel.is_empty() && q.collection().join(&rel).is_dir(),
        );
        parent = rel;
    }
    // A request in the deepest folder.
    let k = q.row_key(cx, &parent);
    q.context(cx, &k, "New request", Some("folder-menu")).await;
    rename_to(q, cx, "deep request").await;
    let deep = std::fs::read_dir(q.collection().join(&parent))
        .map(|d| {
            d.flatten()
                .any(|e| e.file_name().to_string_lossy().ends_with(".req.toml"))
        })
        .unwrap_or(false);
    q.check("a request exists three folders deep", deep);
    let depth = q
        .read(cx, |v, _| v.rows.iter().map(|r| r.depth).max())
        .flatten()
        .unwrap_or(0);
    q.check(format!("the sidebar shows depth 3 ({depth})"), depth >= 3);
    q.shot(cx, "nested").await;
}

async fn b1_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let req = "01-public/01-health.req.toml";
    let k = q.reveal_row(cx, req).await;
    q.context(cx, &k, "Rename", Some("row-menu")).await;
    q.shot(cx, "renaming").await;
    rename_to(q, cx, "Health check").await;
    // The file follows the name: `<slug>.req.toml` (BUG-010).
    let text = std::fs::read_to_string(q.collection().join("01-public/health-check.req.toml"))
        .unwrap_or_default();
    q.contains("the request file has the new name", &text, "Health check");
    // A folder.
    let k = q.row_key(cx, "04-errors");
    q.context(cx, &k, "Rename", None).await;
    rename_to(q, cx, "Error cases").await;
    let meta =
        std::fs::read_to_string(q.collection().join("error-cases/folder.toml")).unwrap_or_default();
    q.contains("folder.toml has the new name", &meta, "Error cases");
    // An empty name is refused (the old name stays).
    let k = q.row_key(cx, "02-crud");
    q.context(cx, &k, "Rename", None).await;
    rename_to(q, cx, "").await;
    q.check(
        "02-crud still exists",
        q.collection().join("02-crud").is_dir(),
    );
    // Escape cancels.
    let k = q.row_key(cx, "02-crud");
    q.context(cx, &k, "Rename", None).await;
    q.wait(cx, "the rename field", 5, |v, _| v.rename.is_some())
        .await;
    q.type_text(cx, "zzz");
    q.key(cx, "escape");
    sleep(cx, 300).await;
    let none = q.read(cx, |v, _| v.rename.is_none()).unwrap_or(false);
    q.check("Escape ends the rename", none);
    q.shot(cx, "renamed").await;
}

async fn b1_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let req = "01-public/09-status-418.req.toml";
    let k = q.reveal_row(cx, req).await;
    let n0 = files_in(q, "01-public");
    q.context(cx, &k, "Duplicate", None).await;
    sleep(cx, 500).await;
    q.eq(
        "one more file after Duplicate",
        files_in(q, "01-public"),
        n0 + 1,
    );
    q.shot(cx, "duplicated").await;
    // Delete asks first; Cancel keeps it.
    let k = q.row_key(cx, req);
    q.context(cx, &k, "Delete", None).await;
    let asked = q
        .read(cx, |v, _| matches!(v.confirm, Some(Confirm::Delete { .. })))
        .unwrap_or(false);
    q.check("Delete asks for confirmation", asked);
    q.shot(cx, "confirm-delete").await;
    q.click(cx, "confirm-cancel").await;
    q.check("Cancel keeps the file", q.collection().join(req).exists());
    let k = q.row_key(cx, req);
    q.context(cx, &k, "Delete", None).await;
    q.click(cx, "confirm-ok").await;
    let p = q.collection().join(req);
    q.wait(cx, "the file to be deleted", 10, move |_, _| !p.exists())
        .await;
    // A folder with its requests.
    let k = q.row_key(cx, "04-errors");
    q.context(cx, &k, "Delete", None).await;
    q.click(cx, "confirm-ok").await;
    let p = q.collection().join("04-errors");
    q.wait(cx, "the folder to be deleted", 10, move |_, _| !p.exists())
        .await;
    q.shot(cx, "deleted").await;
}

async fn b1_5(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let from = q
        .reveal_row(cx, "01-public/03-echo-put-form.req.toml")
        .await;
    let to = q.row_key(cx, "01-public/01-health.req.toml");
    q.drag(cx, &from, &to).await;
    sleep(cx, 600).await;
    let first = q
        .read(cx, |v, _| {
            v.rows
                .iter()
                .find(|r| r.depth == 1 && r.path.starts_with("01-public/"))
                .map(|r| r.path.to_string())
        })
        .flatten()
        .unwrap_or_default();
    q.contains(
        "dropping 03 on 01 puts it first",
        &first,
        "03-echo-put-form",
    );
    // Move: drop a request onto another folder.
    let from = q.row_key(cx, "01-public/09-status-418.req.toml");
    let to = q.row_key(cx, "02-crud");
    q.drag(cx, &from, &to).await;
    sleep(cx, 600).await;
    q.check(
        "the request moved into 02-crud",
        q.collection()
            .join("02-crud/09-status-418.req.toml")
            .exists(),
    );
    q.shot(cx, "reordered").await;
}

fn request_labels(q: &mut Qa, cx: &mut AsyncWindowContext) -> Vec<String> {
    q.read(cx, |v, _| {
        v.rows
            .iter()
            .filter(|r| !matches!(r.kind, RowKind::Folder { .. }))
            .map(|r| r.label.to_string())
            .collect()
    })
    .unwrap_or_default()
}

/// The sidebar filter matches letters in order (fuzzy), like the palette.
fn fuzzy(text: &str, q: &str) -> bool {
    let mut it = text.chars();
    q.chars().all(|c| it.any(|t| t == c))
}

async fn b1_6(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let filter = q.read(cx, |v, _| v.filter.clone());
    q.fill(cx, filter.clone(), "oauth").await;
    q.wait(cx, "the filter result", 10, |v, _| {
        !v.filter_pending() && v.filtering.matches.is_some()
    })
    .await;
    let labels = request_labels(q, cx);
    q.check(
        format!("only matching requests show ({labels:?})"),
        !labels.is_empty() && labels.iter().all(|l| fuzzy(&l.to_lowercase(), "oauth")),
    );
    // Requests whose name (or URL) contains "oauth" come first; letter-by-letter
    // matches such as "Digest (MD5, qop=auth)" after them.
    let exact = q
        .read(cx, |v, _| {
            v.filtering.matches.as_ref().map_or(0, |(_, m)| m.exact)
        })
        .unwrap_or(0);
    let named = labels
        .iter()
        .take_while(|l| l.to_lowercase().contains("oauth"))
        .count();
    let digest = labels
        .iter()
        .position(|l| l.contains("Digest (MD5, qop=auth)"));
    q.check(
        format!("OAuth requests are listed before the fuzzy matches ({exact} exact: {labels:?})"),
        exact > 0
            && named > 0
            && digest.is_some_and(|d| d >= exact)
            && labels[exact..]
                .iter()
                .all(|l| !l.to_lowercase().contains("oauth")),
    );
    q.shot(cx, "filtered").await;
    q.fill(cx, filter.clone(), "zzzz-nothing").await;
    sleep(cx, 400).await;
    let n = request_labels(q, cx).len();
    q.eq("no rows for a query without matches", n, 0);
    q.shot(cx, "no-match").await;
    q.fill(cx, filter, "").await;
}

async fn b2_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    for r in [
        "01-public/01-health.req.toml",
        "01-public/02-echo-post-json.req.toml",
        "01-public/09-status-418.req.toml",
        "03-auth/01-basic.req.toml",
    ] {
        q.open(cx, r).await;
    }
    let n = q.read(cx, |v, _| v.tabs.len()).unwrap_or(0);
    q.eq("four tabs", n, 4);
    q.shot(cx, "four-tabs").await;
    // Pin the third: it moves to the left.
    let id3 = q.read(cx, |v, _| v.tabs[2].id).unwrap_or(0);
    q.context(cx, "tab-2", "Pin tab", Some("tab-menu")).await;
    let first = q.read(cx, |v, _| (v.tabs[0].id, v.tabs[0].pinned));
    q.eq("the pinned tab is first", first, Some((id3, true)));
    // Drag the last tab onto the second.
    let a = q.read(cx, |v, _| v.tabs[3].id).unwrap_or(0);
    q.drag(cx, "tab-3", "tab-1").await;
    let second = q.read(cx, |v, _| v.tabs[1].id);
    q.eq("drag-reorder moved the tab", second, Some(a));
    q.shot(cx, "pinned-reordered").await;
    // Close others keeps the pinned tab and the target.
    q.context(cx, "tab-1", "Close other tabs", None).await;
    let left: Vec<(u64, bool)> = q
        .read(cx, |v, _| v.tabs.iter().map(|t| (t.id, t.pinned)).collect())
        .unwrap_or_default();
    q.check(
        format!("close others leaves the pinned tab and this one ({left:?})"),
        left.len() == 2 && left.iter().any(|t| t.0 == id3) && left.iter().any(|t| t.0 == a),
    );
    q.shot(cx, "closed-others").await;
}

async fn b2_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let rel = "01-public/11-headers.req.toml";
    q.open(cx, rel).await;
    q.set_url(cx, "{{base_url}}/headers?edited=1").await;
    q.key(cx, "escape");
    let dirty = q
        .read(cx, |v, _| v.tabs.get(v.active).map(|t| t.dirty))
        .flatten();
    q.eq("an edit marks the tab unsaved", dirty, Some(true));
    q.shot(cx, "unsaved-marker").await;
    q.key(cx, "cmd-s");
    sleep(cx, 400).await;
    let text = std::fs::read_to_string(q.collection().join(rel)).unwrap_or_default();
    q.contains("Save wrote the file", &text, "key = \"edited\"");
    // Save as: a new file in a new folder; the tab follows it.
    q.key(cx, "cmd-shift-s");
    let ok = q
        .wait(cx, "the Save as dialog", 5, |v, _| {
            matches!(v.confirm, Some(Confirm::SaveAs { .. }))
        })
        .await;
    if ok {
        let input = q
            .read(cx, |v, _| match &v.confirm {
                Some(Confirm::SaveAs { input, .. }) => Some(input.clone()),
                _ => None,
            })
            .flatten();
        q.fill(cx, input, "copies/Headers copy").await;
        q.shot(cx, "save-as").await;
        q.click(cx, "confirm-ok").await;
        sleep(cx, 500).await;
    }
    let src = q
        .read(cx, |v, _| v.tabs.get(v.active).and_then(|t| t.src.clone()))
        .flatten()
        .unwrap_or_default();
    q.check(
        format!("the tab now points at the copy ({src})"),
        src.starts_with("copies/") && q.collection().join(&src).is_file(),
    );
    // A name that leaves the collection is refused.
    q.key(cx, "cmd-shift-s");
    q.wait(cx, "the Save as dialog again", 5, |v, _| {
        matches!(v.confirm, Some(Confirm::SaveAs { .. }))
    })
    .await;
    let input = q
        .read(cx, |v, _| match &v.confirm {
            Some(Confirm::SaveAs { input, .. }) => Some(input.clone()),
            _ => None,
        })
        .flatten();
    q.fill(cx, input, "../evil").await;
    q.click(cx, "confirm-ok").await;
    sleep(cx, 300).await;
    q.check(
        "../evil is refused",
        !q.collection().join("../evil.req.toml").exists(),
    );
    q.shot(cx, "saved-as").await;
}

async fn b2_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/01-health.req.toml").await;
    q.set_url(cx, "{{base_url}}/health?unsaved=1").await;
    q.key(cx, "escape");
    q.click(cx, "close-0").await;
    let asked = q
        .read(cx, |v, _| {
            matches!(v.confirm, Some(Confirm::CloseDirty { .. }))
        })
        .unwrap_or(false);
    q.check("closing an unsaved tab asks", asked);
    q.shot(cx, "confirm-close").await;
    q.click(cx, "confirm-cancel").await;
    let n = q.read(cx, |v, _| v.tabs.len()).unwrap_or(0);
    q.eq("Cancel keeps the tab", n, 1);
}

async fn b3_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if q.phase == 1 {
        q.open_collection(cx).await;
        q.open(cx, "01-public/01-health.req.toml").await;
        q.open(cx, "03-auth/03-bearer.req.toml").await;
        q.set_url(cx, "{{base_url}}/auth/bearer/me?draft=1").await;
        q.key(cx, "escape");
        q.open(cx, "02-crud/01-list.req.toml").await;
        q.shot(cx, "before-quit").await;
        q.relaunch();
        return;
    }
    q.wait(cx, "the project to reopen", 20, |v, _| {
        v.ws.is_some() && v.opening.is_none()
    })
    .await;
    q.wait(cx, "three tabs", 10, |v, _| v.tabs.len() == 3).await;
    let active = q
        .read(cx, |v, _| v.tabs.get(v.active).and_then(|t| t.src.clone()))
        .flatten();
    q.eq(
        "the active tab is the same",
        active.as_deref(),
        Some("02-crud/01-list.req.toml"),
    );
    // Edits are saved to their file after 2 s (autosave, on by default): the edit survives
    // either way, as a draft or in the file. Its tab is open again.
    let draft = q
        .read(cx, |v, _| {
            v.tabs
                .iter()
                .any(|t| t.src.as_deref() == Some("03-auth/03-bearer.req.toml"))
        })
        .unwrap_or(false);
    q.check("the edited request's tab came back", draft);
    let k = q.tab_key(cx, "03-auth/03-bearer.req.toml");
    q.click(cx, &k).await;
    let url = q
        .request(cx)
        .map(|r| crate::model::compose_url(&r.url, &r.params))
        .unwrap_or_default();
    q.contains("the draft keeps the edit", &url, "draft=1");
    q.shot(cx, "restored").await;
}

async fn b4_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    // The top-level folder keeps the settings (ADR 0035): its gear in the tree. The header
    // gear is "Project settings" (a name dialog).
    q.click(cx, "ws-coll-settings-0").await;
    let ok = q
        .wait(cx, "the settings sheet", 10, |v, _| {
            v.tools.qa_coll_settings().is_some()
        })
        .await;
    if !ok {
        return;
    }
    let titles = q
        .read(cx, |v, cx| {
            v.tools.qa_coll_settings().map(|s| s.read(cx).tab_titles())
        })
        .flatten()
        .unwrap_or_default();
    q.check(
        format!("folder settings tabs ({titles:?})"),
        ["Overview", "Auth", "Scripts", "Fixtures", "Network"]
            .iter()
            .all(|t| titles.contains(t)),
    );
    for (i, t) in titles.iter().enumerate() {
        q.click(cx, &format!("cs-tab-{i}")).await;
        q.shot(
            cx,
            &format!("tab-{}", t.to_lowercase().replace([' ', '/'], "")),
        )
        .await;
    }
}

async fn b4_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let k = q.row_key(cx, "03-auth");
    q.context(cx, &k, "Settings", None).await;
    let ok = q
        .wait(cx, "the folder settings sheet", 10, |v, _| {
            v.tools.qa_coll_settings().is_some()
        })
        .await;
    if ok {
        let titles = q
            .read(cx, |v, cx| {
                v.tools.qa_coll_settings().map(|s| s.read(cx).tab_titles())
            })
            .flatten()
            .unwrap_or_default();
        q.eq(
            "folder settings tabs",
            titles,
            vec!["Overview", "Auth", "Scripts", "Setup / teardown"],
        );
        q.click(cx, "cs-tab-1").await;
        q.shot(cx, "folder-auth").await;
    }
}

async fn b5_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/02-echo-post-json.req.toml").await;
    q.panel(cx, "docs").await;
    q.shot(cx, "docs-empty").await;
    // The docs editor is the app's own code editor: click it and type.
    // Docs open in Preview when there are some: switch to Edit, go to the end, type.
    q.click(cx, "docs-edit").await;
    let typed = q.click(cx, "docs-editor").await;
    if typed {
        q.key(cx, "cmd-down");
        q.type_text(
            cx,
            "\n# Create an echo\n\nSends **JSON** and checks the echo.\n",
        );
        sleep(cx, 300).await;
    }
    q.shot(cx, "docs").await;
    q.key(cx, "cmd-s");
    sleep(cx, 400).await;
    let text = std::fs::read_to_string(q.collection().join("01-public/02-echo-post-json.req.toml"))
        .unwrap_or_default();
    q.contains("docs are saved with the request", &text, "Create an echo");
}
