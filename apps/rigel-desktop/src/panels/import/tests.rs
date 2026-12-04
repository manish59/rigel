//! Window test for the import view: an undetected file shows a visible error with
//! "Import as" retries, and a big collection imports with progress shown.

use gpui::{TestAppContext, VisualTestContext};

use super::ImportView;
use super::logic::Source;

fn settle(view: &gpui::Entity<ImportView>, vcx: &mut VisualTestContext) {
    // Up to 30 s: a big import on a loaded CI machine takes several seconds; a real hang
    // still fails.
    for _ in 0..3000 {
        vcx.run_until_parked();
        if !view.read_with(vcx, |v, _| v.busy) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("import view stayed busy");
}

#[gpui::test]
async fn undetected_input_shows_error_and_retry_as_postman_works(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, false);
    });
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().to_path_buf();
    let (view, vcx) = cx.add_window_view(|window, cx| ImportView::new(target, window, cx));

    // A Postman collection without the schema URL is not auto-detected.
    let text = r#"{"info":{"name":"No schema"},"item":[{"name":"Ping","request":{"method":"GET","url":"https://x.test/ping"}}]}"#;
    view.update(vcx, |v, cx| v.set_source(Source::Text(text.into()), cx));
    settle(&view, vcx);
    view.read_with(vcx, |v, _| {
        assert!(v.status_err, "error must be flagged, got {:?}", v.status);
        assert!(v.plan.is_none());
    });

    // "Import as Postman" re-reads it with the format forced.
    view.update(vcx, |v, cx| v.retry_as("postman", cx));
    settle(&view, vcx);
    view.read_with(vcx, |v, _| {
        assert!(!v.status_err, "{:?}", v.status);
        let (_, plan) = v.plan.as_ref().expect("plan after retry");
        assert_eq!(plan.requests, 1);
    });
}

#[gpui::test]
async fn large_collection_previews_and_imports(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, false);
    });
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().to_path_buf();
    let (view, vcx) = cx.add_window_view(|window, cx| ImportView::new(target.clone(), window, cx));

    // 500 requests across 25 folders, with `info` last (as in Stripe's collection).
    let folders: Vec<String> = (0..25)
        .map(|f| {
            let reqs: Vec<String> = (0..20)
                .map(|r| format!(r#"{{"name":"R{f}-{r}","request":{{"method":"POST","url":"https://api.example.com/v1/{f}/{r}","body":{{"mode":"urlencoded","urlencoded":[{{"key":"a","value":"{{{{x}}}}"}}]}}}}}}"#))
                .collect();
            format!(r#"{{"name":"F{f}","item":[{}]}}"#, reqs.join(","))
        })
        .collect();
    let text = format!(
        r#"{{"item":[{}],"info":{{"name":"Big","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"}}}}"#,
        folders.join(",")
    );
    let file = dir.path().join("big.json");
    std::fs::write(&file, text).unwrap();
    view.update(vcx, |v, cx| v.set_source(Source::File(file), cx));
    settle(&view, vcx);
    view.read_with(vcx, |v, _| {
        let (_, plan) = v.plan.as_ref().unwrap_or_else(|| panic!("{:?}", v.status));
        assert_eq!(plan.requests, 500);
    });
    view.update(vcx, |v, cx| v.commit(cx));
    view.read_with(vcx, |v, _| {
        assert!(v.status.as_deref().unwrap_or("").contains("Importing 500"))
    });
    settle(&view, vcx);
    let written = walk(&target.join("big"));
    assert_eq!(written, 500);
}

fn walk(p: &std::path::Path) -> usize {
    std::fs::read_dir(p)
        .unwrap()
        .flatten()
        .map(|e| {
            let p = e.path();
            if p.is_dir() {
                walk(&p)
            } else {
                usize::from(p.to_string_lossy().ends_with(".req.toml"))
            }
        })
        .sum()
}
