//! "All different" checks (`distinct_from_vars`, `all_distinct_vars`) run through the MCP
//! authoring round trip and fail closed.

mod common;

use common::{Fixture, TestClient};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

fn no() -> TestClient {
    TestClient { elicit: None }
}

async fn ids(f: &Fixture, values: [u32; 4]) {
    for (i, v) in values.iter().enumerate() {
        Mock::given(method("GET"))
            .and(path(format!("/order/{i}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": v})))
            .mount(&f.api)
            .await;
    }
}

fn steps(last: serde_json::Value) -> serde_json::Value {
    let mut steps: Vec<serde_json::Value> = (0..4)
        .map(|i| {
            json!({"type": "http", "name": format!("order {i}"),
                   "url": format!("{{{{base_url}}}}/order/{i}"),
                   "save": [{"var": format!("id{i}"), "path": "id"}]})
        })
        .collect();
    steps.push(json!({"type": "http", "name": "all different",
                      "url": "{{base_url}}/order/0", "expect": [last]}));
    json!(steps)
}

async fn run_flow(f: &Fixture, folder: &str, last: serde_json::Value) -> serde_json::Value {
    let mut s = f.connect(no()).await;
    let v = s
        .call_json(
            "create_cross_test",
            json!({"folder": folder, "steps": steps(last)}),
        )
        .await;
    assert_eq!(v["written"], true, "{v}");
    s.call_json("run", json!({"path": folder, "env": "dev"}))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn all_distinct_vars_passes_for_different_ids_and_fails_for_a_repeat() {
    let f = Fixture::new().await;
    ids(&f, [1, 2, 3, 4]).await;
    let ok = run_flow(
        &f,
        "distinct-ok",
        json!({"all_distinct_vars": ["id0", "id1", "id2", "id3"]}),
    )
    .await;
    assert_eq!(ok["ok"], true, "{ok:#}");

    let f = Fixture::new().await;
    ids(&f, [1, 2, 2, 4]).await;
    let bad = run_flow(
        &f,
        "distinct-bad",
        json!({"all_distinct_vars": ["id0", "id1", "id2", "id3"]}),
    )
    .await;
    assert_eq!(bad["ok"], false, "{bad:#}");
    assert!(
        bad.to_string().contains("same value as an earlier one"),
        "{bad:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_variable_that_is_never_saved_fails_the_check_instead_of_passing() {
    let f = Fixture::new().await;
    ids(&f, [1, 2, 3, 4]).await;
    let mut s = f.connect(no()).await;
    // Authoring refuses a name no earlier step saves.
    let (t, err) = s
        .call(
            "create_cross_test",
            json!({"folder": "ghost", "steps": steps(json!({"all_distinct_vars": ["id0", "nope"]}))}),
        )
        .await;
    assert!(
        err || t.contains("nope"),
        "an unknown variable must be reported: {t}"
    );
    assert!(t.contains("nope"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn distinct_from_vars_needs_the_field_and_every_variable() {
    let f = Fixture::new().await;
    ids(&f, [1, 2, 3, 4]).await;
    // id3's value (4) differs from id0..id2: passes.
    let mut s = f.connect(no()).await;
    let mut st = steps(json!({"path": "id", "distinct_from_vars": ["id0", "id1", "id2"]}));
    st[4]["url"] = json!("{{base_url}}/order/3");
    let v = s
        .call_json("create_cross_test", json!({"folder": "df-ok", "steps": st}))
        .await;
    assert_eq!(v["written"], true, "{v}");
    let r = s
        .call_json("run", json!({"path": "df-ok", "env": "dev"}))
        .await;
    assert_eq!(r["ok"], true, "{r:#}");

    // Same value as id1 (order/1): fails.
    let mut st = steps(json!({"path": "id", "distinct_from_vars": ["id0", "id1"]}));
    st[4]["url"] = json!("{{base_url}}/order/1");
    s.call_json(
        "create_cross_test",
        json!({"folder": "df-bad", "steps": st}),
    )
    .await;
    let r = s
        .call_json("run", json!({"path": "df-bad", "env": "dev"}))
        .await;
    assert_eq!(r["ok"], false, "{r:#}");

    // The field is missing from the response: fails (fail closed).
    let mut st = steps(json!({"path": "no_such_field", "distinct_from_vars": ["id0"]}));
    st[4]["url"] = json!("{{base_url}}/order/3");
    s.call_json(
        "create_cross_test",
        json!({"folder": "df-missing", "steps": st}),
    )
    .await;
    let r = s
        .call_json("run", json!({"path": "df-missing", "env": "dev"}))
        .await;
    assert_eq!(r["ok"], false, "{r:#}");
}
