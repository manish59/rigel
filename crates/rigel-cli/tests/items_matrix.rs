//! Saved non-HTTP items and choice-variable matrix runs through `rigel run`.

use std::path::Path;
use std::process::{Command, Output};

use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{
    Auth, CollectionMeta, Request, RequestKind, Script, ScriptLang, Scripts, Variable,
    WebsocketSpec,
};
use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn rigel(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rigel"))
        .current_dir(dir)
        .args(["run", ".", "--trust"])
        .args(args)
        .output()
        .unwrap()
}

/// A collection in its own project whose selected environment `local` holds `vars`.
fn collection(dir: &Path, vars: Vec<Variable>) {
    let meta = CollectionMeta {
        name: "M".into(),
        format: 1,
        description: None,
        auth: Auth::None,
        scripts: Scripts::default(),
        network: Default::default(),
        git: Default::default(),
    };
    save_collection_meta(dir, &meta).unwrap();
    rigel_model::project::save_project(
        dir,
        &rigel_model::project::ProjectMeta {
            name: "M".into(),
            environment: Some("local".into()),
            ..Default::default()
        },
    )
    .unwrap();
    rigel_model::fs::save_environment(
        dir,
        &rigel_model::Environment {
            name: "local".into(),
            color: None,
            variables: vars,
            hosts: Default::default(),
        },
    )
    .unwrap();
}

fn tests(code: &str) -> Scripts {
    Scripts {
        tests: Some(Script {
            lang: ScriptLang::Js,
            code: code.into(),
        }),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sse_item_runs_with_tests_and_a_timeline_step() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/events"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "event: tick\ndata: {\"n\":1}\n\nevent: tick\ndata: {\"n\":2}\n\n",
            "text/event-stream",
        ))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), vec![]);
    let mut r = Request::of_kind("events", RequestKind::Sse);
    r.websocket = Some(WebsocketSpec {
        url: format!("{}/events", server.uri()),
        collect_secs: Some(2),
        expect_messages: Some(2),
        ..Default::default()
    });
    r.scripts = tests(
        r#"
        pm.test("two events", () => pm.expect(pm.response.messages.length).to.equal(2));
        pm.test("payload", () => pm.expect(pm.response.messages[1].json.n).to.equal(2));
    "#,
    );
    save_request(&dir.path().join("events.req.toml"), &r).unwrap();
    let dir_path = dir.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || {
        rigel(
            &dir_path,
            &[
                "--no-interactive",
                "--reporters",
                "json",
                "--report-json",
                "r.json",
            ],
        )
    })
    .await
    .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
        std::fs::read_to_string(dir.path().join("r.json")).unwrap_or_default()
    );
    let report: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("r.json")).unwrap()).unwrap();
    let item = &report["results"][0];
    assert_eq!(item["name"], "events");
    assert_eq!(item["steps"][0]["kind"], "sse");
    assert_eq!(item["tests"].as_array().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn matrix_runs_once_per_value_and_groups_results() {
    let server = MockServer::start().await;
    for stage in ["dev", "staging"] {
        Mock::given(method("GET"))
            .and(path(format!("/{stage}")))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
    }
    let dir = tempfile::tempdir().unwrap();
    collection(
        dir.path(),
        vec![
            Variable {
                key: "base".into(),
                value: server.uri(),
                ..Default::default()
            },
            Variable {
                key: "stage".into(),
                value: "dev".into(),
                choices: vec!["dev".into(), "staging".into(), "prod".into()],
                multi: true,
                ..Default::default()
            },
        ],
    );
    let mut r = Request::new("ping", "GET", "{{base}}/{{stage}}");
    r.scripts = tests("pm.test('ok', () => pm.response.to.have.status(200));");
    save_request(&dir.path().join("ping.req.toml"), &r).unwrap();
    let dir_path = dir.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || {
        rigel(
            &dir_path,
            &["--var", "stage=dev,staging", "--no-interactive", "--json"],
        )
    })
    .await
    .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let groups = v["data"]["matrix"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["vars"]["stage"], "dev");
    assert_eq!(groups[1]["vars"]["stage"], "staging");
    assert_eq!(groups[1]["ok"], true);
    // wiremock verifies `expect(1)` for each path when the server drops.
}

#[test]
fn matrix_warns_about_values_outside_the_choices_and_bare_var_uses_the_selection() {
    let dir = tempfile::tempdir().unwrap();
    collection(
        dir.path(),
        vec![Variable {
            key: "stage".into(),
            value: "a,b".into(),
            choices: vec!["a".into(), "b".into()],
            multi: true,
            ..Default::default()
        }],
    );
    let mut r = Request::new("skipper", "GET", "http://127.0.0.1:1/");
    r.scripts.pre_request = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.execution.skipRequest();".into(),
    });
    save_request(&dir.path().join("s.req.toml"), &r).unwrap();
    let out = rigel(
        dir.path(),
        &["--var", "stage", "--no-interactive", "--json"],
    );
    assert_eq!(out.status.code(), Some(0));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["data"]["matrix"].as_array().unwrap().len(), 2);
    let out = rigel(
        dir.path(),
        &["--var", "stage=a,zzz", "--no-interactive", "--json"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["warnings"]
            .to_string()
            .contains("`zzz` is not one of its choices")
            || stderr.contains("`zzz` is not one of its choices"),
        "{stderr} {v}"
    );
}
