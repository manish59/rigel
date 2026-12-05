//! QA cases, suite F: responses (see `docs/qa/cases/F.md`).

use gpui::AsyncWindowContext;

use super::{Case, Outcome, Qa};

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        (
            "F1.1",
            "Response views: Pretty, Tree, Raw, Headers, Cookies, Tests, Timeline",
            f1_1
        ),
        ("F1.2", "Status, time and size in the response bar", f1_2),
        ("F2.1", "Connection refused is shown as an error", f2_1),
        ("F2.2", "Timeout is shown as an error", f2_2),
        ("F3.1", "Find in the response", f3_1),
    ]
}

async fn f1_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/14-cookies-set.req.toml").await;
    let o = q.send(cx).await;
    q.expect_status(&o, 200);
    for view in [
        "Pretty", "Tree", "Raw", "Headers", "Cookies", "Tests", "Timeline",
    ] {
        if !q.shown(cx, view).await {
            q.fail(format!("UI: the {view} view tab is not shown"));
            continue;
        }
        q.click(cx, view).await;
        q.shot(cx, &view.to_lowercase()).await;
    }
}

async fn f1_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/10-delay.req.toml").await;
    let o = q.send(cx).await;
    q.expect_status(&o, 200);
    let shown = q
        .read(cx, |v, cx| {
            v.active_live().and_then(|l| match l.resp.read(cx).state() {
                crate::exec::RespState::Done(r) => Some((r.status, r.time_ms, r.size)),
                _ => None,
            })
        })
        .flatten();
    q.check(
        format!("status, time >= 300 ms and size are known ({shown:?})"),
        matches!(shown, Some((200, t, s)) if t >= 300 && s > 0),
    );
    q.shot(cx, "timing").await;
}

async fn f2_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    super::c::new_tab(q, cx).await;
    // Port 9 (discard) is closed on a developer machine.
    q.set_url(cx, "http://127.0.0.1:9/").await;
    q.key(cx, "escape");
    let o = q.send(cx).await;
    q.check(
        format!("an error, not a response ({o:?})"),
        matches!(o, Outcome::Error(_)),
    );
    q.shot(cx, "refused").await;
    if q.shown(cx, "resp-error-details").await {
        q.click(cx, "resp-error-details").await;
        q.shot(cx, "details").await;
    }
}

async fn f2_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    super::c::new_tab(q, cx).await;
    q.set_url(cx, "{{base_url}}/delay/3000").await;
    q.key(cx, "escape");
    q.panel(cx, "settings").await;
    q.fill_nth(cx, "request-panel", 0, "400").await;
    q.key(cx, "enter");
    let o = q.send(cx).await;
    q.check(
        format!("a timeout error ({o:?})"),
        matches!(&o, Outcome::Error(e) if e.to_lowercase().contains("time")),
    );
    q.shot(cx, "timeout").await;
}

async fn f3_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/02-echo-post-json.req.toml").await;
    let o = q.send(cx).await;
    q.expect_status(&o, 200);
    if q.click(cx, "resp-find").await {
        q.type_text(cx, "trace");
        q.shot(cx, "find").await;
        q.click(cx, "find-next").await;
        q.click(cx, "find-close").await;
    }
}
