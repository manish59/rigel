//! A manual step (ADR 0041) is never sent: the runner reports it as skipped, not failed.

use rigel_engine::{RunOptions, Runner};
use rigel_model::{
    Auth, Collection, CollectionMeta, Folder, Item, Request, RequestItem, RequestKind, Scripts,
};

#[tokio::test]
async fn manual_step_is_skipped_not_failed() {
    let mut r = Request::of_kind("Check dashboard", RequestKind::Manual);
    r.instructions = Some("1. Look at it.".into());
    let c = Collection {
        meta: CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "P".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
        root: Folder {
            name: "P".into(),
            seq: 0,
            path: String::new(),
            auth: Auth::Inherit,
            scripts: Scripts::default(),
            items: vec![Item::Request(RequestItem {
                path: "a.manual.toml".into(),
                request: r,
            })],
        },
        environments: vec![],
    };
    let s = Runner::default()
        .run(&c, &RunOptions::default(), |_| {})
        .await;
    assert_eq!(s.results.len(), 1);
    assert!(s.results[0].skipped);
    assert!(!s.results[0].failed());
    assert_eq!(s.results[0].status_text, "manual — not run");
    assert_eq!(s.stats.requests_failed, 0);
}
