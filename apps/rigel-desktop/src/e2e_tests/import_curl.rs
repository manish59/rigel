//! Pasting cURL commands into Import with a collection open adds them to that
//! collection as new tabs; the request already open stays (user report: the second
//! paste replaced the first).

use gpui::TestAppContext;

use super::{Collection, open_app, wait_until};
use crate::panels::host::Tool;
use crate::panels::import::logic::Source;

fn paste_curl(
    view: &gpui::Entity<crate::app::AppView>,
    vcx: &mut gpui::VisualTestContext,
    curl: &str,
) {
    view.update_in(vcx, |v, window, cx| v.toggle_tool(Tool::Import, window, cx));
    let imp = view.read_with(vcx, |v, _| v.import_view().expect("import dialog open"));
    imp.update(vcx, |i, cx| i.set_source(Source::Text(curl.into()), cx));
    wait_until(vcx, "the cURL preview", |c| {
        imp.read_with(c, |i, _| i.can_add())
    });
    imp.update(vcx, |i, cx| i.commit(cx));
    wait_until(vcx, "the dialog to close", |c| {
        view.read_with(c, |v, _| v.import_view().is_none())
    });
}

#[gpui::test]
async fn two_pasted_curls_both_stay_open_in_the_collection(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    c.request("Existing", "GET", "/x", "", "");
    let (view, vcx) = open_app(cx, &c.dir);
    let root = view.read_with(vcx, |v, _| v.ws.as_ref().unwrap().root.clone());

    paste_curl(&view, vcx, "curl https://api.example.test/users");
    paste_curl(
        &view,
        vcx,
        "curl -X POST https://api.example.test/orders -H 'Content-Type: application/json' -d '{\"a\":1}'",
    );

    view.read_with(vcx, |v, _| {
        // Same collection; both pasted requests open as tabs, the second active.
        assert_eq!(
            v.ws.as_ref().unwrap().root,
            root,
            "the collection was replaced"
        );
        let srcs: Vec<String> = v.tabs.iter().filter_map(|t| t.src.clone()).collect();
        assert_eq!(v.tabs.len(), srcs.len(), "pasted requests are saved files");
        let methods: Vec<&str> = v.tabs.iter().map(|t| t.method.as_str()).collect();
        assert!(methods.len() >= 2, "both pasted requests open: {methods:?}");
        assert_eq!(
            v.tabs[v.active].method, "POST",
            "the second paste is active"
        );
        assert!(
            methods.iter().rev().nth(1) == Some(&"GET"),
            "the first paste is still open: {methods:?}"
        );
    });
    // Written into the open collection, not a new folder next to it.
    let files = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".req.toml"))
        .count();
    assert_eq!(files, 3);
}

/// In a project whose root is also the open collection, imported collections go into the
/// project's `collections/` folder, not next to the project (owner report).
#[gpui::test]
async fn imports_land_in_the_projects_collections_folder(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (view, vcx) = open_app(cx, &c.dir);
    // Tests run ephemeral (imports go to a scratch folder); this checks a real session.
    view.update(vcx, |v, _| v.ephemeral = false);
    view.update_in(vcx, |v, window, cx| v.toggle_tool(Tool::Import, window, cx));
    let imp = view.read_with(vcx, |v, _| v.import_view().expect("import dialog open"));
    let target = imp.read_with(vcx, |i, _| i.target().to_path_buf());
    let project = std::path::absolute(&c.dir).unwrap();
    assert_eq!(
        std::fs::canonicalize(target.parent().unwrap()).unwrap(),
        std::fs::canonicalize(&project).unwrap()
    );
    assert_eq!(target.file_name().unwrap(), "collections");
}
