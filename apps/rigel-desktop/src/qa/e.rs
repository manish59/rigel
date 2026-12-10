//! QA cases, suite E: variables and environments (see `docs/qa/cases/E.md`).

use gpui::AsyncWindowContext;

use super::{Case, Qa};

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        (
            "E1.1",
            "Switch environment: always one picked, local resolves",
            e1_1
        ),
        ("E1.2", "Environment editor opens from the title bar", e1_2),
        (
            "E2.1",
            "Unresolved variable is reported before sending",
            e2_1
        ),
        ("E2.2", "Resolved value preview under the URL", e2_2),
        (
            "E3.1",
            "Dynamic variables ($guid, $randomInt, $timestamp)",
            e3_1
        ),
    ]
}

async fn e1_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/01-health.req.toml").await;
    q.click(cx, "env-switch").await;
    // A project always has an environment picked (ADR 0030): the picker has no
    // "No environment" row, and `local` is the one picked.
    let none = q.shown(cx, "env-0").await;
    q.check("the picker has no No environment row", !none);
    let active = q
        .read(cx, |v, _| {
            v.ws.as_ref().and_then(|w| {
                w.active_env
                    .and_then(|i| w.envs.get(i))
                    .map(|e| e.name.clone())
            })
        })
        .flatten();
    q.eq("the picked environment", active.as_deref(), Some("local"));
    q.shot(cx, "picker").await;
    // `local` is the only environment of the test project: the first row.
    q.click(cx, "env-1").await;
    let o = q.send(cx).await;
    q.expect_status(&o, 200);
    q.shot(cx, "local").await;
}

async fn e1_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.click(cx, "env-switch").await;
    q.shot(cx, "picker").await;
    if q.click(cx, "env-edit").await {
        let shown = q.shown(cx, "env-col-0").await;
        q.check("the environment editor shows its environment column", shown);
        let rows = q.shown(cx, "var-on-0").await;
        q.check("the variables of local are listed", rows);
        q.shot(cx, "editor").await;
    }
}

async fn e2_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    super::c::new_tab(q, cx).await;
    q.set_url(cx, "{{nope_host}}/x").await;
    q.key(cx, "escape");
    let o = q.send(cx).await;
    q.contains(
        "the error names the variable",
        &format!("{o:?}").to_lowercase(),
        "nope_host",
    );
    q.shot(cx, "unresolved").await;
}

async fn e2_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/01-health.req.toml").await;
    let shown = q.shown(cx, "var-chip-0").await;
    q.check("the resolved {{base_url}} chip is shown", shown);
    if shown {
        q.click(cx, "var-chip-0").await;
        q.shot(cx, "var-popover").await;
        q.key(cx, "escape");
    }
}

async fn e3_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    super::c::new_tab(q, cx).await;
    q.set_url(
        cx,
        "{{base_url}}/echo?id={{$guid}}&n={{$randomInt}}&t={{$timestamp}}",
    )
    .await;
    q.key(cx, "escape");
    let o = q.send(cx).await;
    q.expect_status(&o, 200);
    let e: serde_json::Value = serde_json::from_str(o.body()).unwrap_or_default();
    let get = |k: &str| {
        let v = &e["query"][k];
        v.as_str()
            .or_else(|| v.get(0).and_then(|x| x.as_str()))
            .unwrap_or("")
            .to_owned()
    };
    let (id, n, t) = (get("id"), get("n"), get("t"));
    q.check(
        format!("$guid is a UUID ({id})"),
        id.len() == 36 && id.matches('-').count() == 4,
    );
    q.check(
        format!("$randomInt is a number ({n})"),
        n.parse::<u64>().is_ok(),
    );
    q.check(
        format!("$timestamp is a number ({t})"),
        t.parse::<u64>().is_ok(),
    );
    q.shot(cx, "dynamic").await;
}
