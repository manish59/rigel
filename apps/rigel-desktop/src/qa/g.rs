//! QA cases, suite G: scripts, tests and workspace trust (see `docs/qa/cases/G.md`).

use gpui::AsyncWindowContext;

use super::{Case, Outcome, Qa, sleep};

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        (
            "G1.1",
            "Pre-request script sets a variable the URL uses",
            g1_1
        ),
        ("G1.2", "console.log shows in the Console", g1_2),
        ("G2.1", "Passing and failing tests in the Tests view", g2_1),
        (
            "G2.2",
            "A script error is reported, the request still runs",
            g2_2
        ),
        ("G6.1", "An endless loop is stopped by the sandbox", g6_1),
        (
            "G7.1",
            "Untrusted folder runs no scripts until trusted",
            g7_1
        ),
    ]
}

/// A new tab on `{{base_url}}/echo` (with `?who={{qa_who}}` when the script sets
/// `qa_who`), Scripts panel, phase `which` ("script-pre" or
/// "script-post") selected, `code` typed into the editor.
async fn script_tab(q: &mut Qa, cx: &mut AsyncWindowContext, which: &str, code: &str) {
    q.open_collection(cx).await;
    super::c::new_tab(q, cx).await;
    let url = if code.contains("qa_who") {
        "{{base_url}}/echo?who={{qa_who}}"
    } else {
        "{{base_url}}/echo"
    };
    q.set_url(cx, url).await;
    q.key(cx, "escape");
    q.panel(cx, "scripts").await;
    q.click(cx, which).await;
    // New scripts start in Python (the default script language setting): these cases
    // type JavaScript, so pick it from the language menu first.
    q.click(cx, "script-lang").await;
    q.click(cx, "script-lang-item-1").await;
    q.type_in_editor(cx, code).await;
}

fn tests_of(o: &Outcome) -> Vec<(String, bool)> {
    match o {
        Outcome::Response { tests, .. } => tests.clone(),
        _ => vec![],
    }
}

async fn g1_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    script_tab(
        q,
        cx,
        "script-pre",
        "pm.variables.set(\"qa_who\", \"from-script\");\n",
    )
    .await;
    q.shot(cx, "pre-script").await;
    let o = q.send(cx).await;
    q.contains("the URL used the script's value", o.body(), "from-script");
}

async fn g1_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    script_tab(q, cx, "script-pre", "console.log(\"qa-hello-console\");\n").await;
    let _ = q.send(cx).await;
    q.key(cx, "cmd-alt-c");
    sleep(cx, 400).await;
    let shown = q.shown(cx, "console-clear").await;
    q.check("⌥⌘C opens the Console", shown);
    q.shot(cx, "console").await;
}

async fn g2_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    script_tab(
        q,
        cx,
        "script-post",
        "pm.test(\"status is 200\", () => pm.response.to.have.status(200));\npm.test(\"wants 201 (fails)\", () => pm.response.to.have.status(201));\n",
    )
    .await;
    q.shot(cx, "tests-script").await;
    let o = q.send(cx).await;
    let t = tests_of(&o);
    q.eq(
        "one test passes, one fails",
        t,
        vec![
            ("status is 200".to_owned(), true),
            ("wants 201 (fails)".to_owned(), false),
        ],
    );
    if q.click(cx, "Tests").await {
        q.shot(cx, "tests-view").await;
    }
}

async fn g2_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    script_tab(q, cx, "script-post", "this is not javascript (\n").await;
    let o = q.send(cx).await;
    q.check(
        format!("the request still got its response ({o:?})"),
        matches!(o, Outcome::Response { status: 200, .. }),
    );
    q.shot(cx, "script-error").await;
}

async fn g6_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    script_tab(q, cx, "script-pre", "while (true) {}\n").await;
    let started = std::time::Instant::now();
    let o = q.send(cx).await;
    let secs = started.elapsed().as_secs();
    q.check(
        format!("the send ends within 30 s ({secs} s, {o:?})"),
        !matches!(o, Outcome::None) && secs < 30,
    );
    q.shot(cx, "loop-stopped").await;
}

async fn g7_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    // A copy at a path nobody trusted.
    let copy = q.scratch().join("untrusted");
    super::a::copy_dir(&q.collection(), &copy);
    q.open_dir(cx, copy).await;
    q.open(cx, "01-public/01-health.req.toml").await;
    let shown = q.shown(cx, "trust-btn").await;
    q.check("the trust banner offers to trust", shown);
    q.shot(cx, "untrusted").await;
    let o = q.send(cx).await;
    q.eq("no script tests ran", tests_of(&o).len(), 0);
    if q.click(cx, "trust-btn").await {
        sleep(cx, 400).await;
        let o = q.send(cx).await;
        q.check(
            format!("after trusting, the tests run ({:?})", tests_of(&o)),
            !tests_of(&o).is_empty() && tests_of(&o).iter().all(|t| t.1),
        );
        q.shot(cx, "trusted").await;
    }
}
