//! `send_item_stage`: scripts around a live protocol item.

use std::sync::Arc;

use rigel_engine::{HttpClient, ItemStage, SendOptions, send_item_stage};
use rigel_model::fs::save_collection_meta;
use rigel_model::{Collection, CollectionMeta, Request, RequestKind, Script, ScriptLang};
use rigel_script::{Engines, TestStatus};

fn js(code: &str) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Js,
        code: code.into(),
    })
}

fn collection(dir: &std::path::Path) -> Collection {
    save_collection_meta(
        dir,
        &CollectionMeta {
            network: Default::default(),
            name: "c".into(),
            format: 1,
            description: None,
            auth: Default::default(),
            scripts: Default::default(),
            git: Default::default(),
        },
    )
    .unwrap();
    rigel_model::fs::load_collection(dir).unwrap()
}

fn item() -> Request {
    let mut r = Request::new("ws", "GET", "ws://127.0.0.1:1/never");
    r.kind = RequestKind::Websocket;
    r.scripts.pre_request = js("pm.test('pre ran', () => {});");
    r.scripts.tests =
        js("pm.test('got two', () => pm.expect(pm.response.json().messages.length).to.equal(2));");
    r
}

#[tokio::test]
async fn post_runs_tests_on_received_messages_without_connecting() {
    let dir = project_dir();
    let out = send_item_stage(
        &HttpClient::new(None),
        &Arc::new(Engines::default()),
        &collection(dir.path()),
        "ws.req.toml",
        &item(),
        &SendOptions::default(),
        ItemStage::Post {
            body: serde_json::json!({"messages": [{"data": "a"}, {"data": "b"}]}),
            summary: "2 messages".into(),
        },
    )
    .await
    .unwrap();
    assert!(out.result.error.is_none(), "{:?}", out.result.error);
    let names: Vec<_> = out.result.tests.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["got two"], "pre scripts must not run in Post");
    assert_eq!(out.result.tests[0].status, TestStatus::Passed);
}

#[tokio::test]
async fn pre_runs_only_pre_scripts() {
    let dir = project_dir();
    let out = send_item_stage(
        &HttpClient::new(None),
        &Arc::new(Engines::default()),
        &collection(dir.path()),
        "ws.req.toml",
        &item(),
        &SendOptions::default(),
        ItemStage::Pre,
    )
    .await
    .unwrap();
    assert!(out.result.error.is_none(), "{:?}", out.result.error);
    let names: Vec<_> = out.result.tests.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["pre ran"]);
}

/// A temporary folder that is a Rigel project (bare `rigel-project.toml`; ADR 0030), so
/// collections saved in it load.
fn project_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    rigel_model::project::save_project(
        dir.path(),
        &rigel_model::project::ProjectMeta {
            name: "t".into(),
            id: "t".into(),
            ..Default::default()
        },
    )
    .unwrap();
    dir
}
