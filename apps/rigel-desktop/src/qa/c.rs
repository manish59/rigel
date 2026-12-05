//! QA cases, suite C: HTTP requests against `testenv/api-server` (see `docs/qa/cases/C.md`).

use gpui::AsyncWindowContext;

use super::{Case, Outcome, Qa, sleep};

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    let mut v = crate::qa_requests![
        (
            "C1.1",
            "GET (01 Health)",
            "01-public/01-health.req.toml",
            200
        ),
        (
            "C1.2",
            "POST JSON (02 Echo)",
            "01-public/02-echo-post-json.req.toml",
            200
        ),
        (
            "C1.3",
            "PUT urlencoded (03 Echo)",
            "01-public/03-echo-put-form.req.toml",
            200
        ),
        (
            "C1.4",
            "PATCH raw text (04 Echo)",
            "01-public/04-echo-patch-text.req.toml",
            200
        ),
        (
            "C1.5",
            "DELETE (05 Echo)",
            "01-public/05-echo-delete.req.toml",
            200
        ),
        (
            "C1.6",
            "OPTIONS (06 Echo)",
            "01-public/06-echo-options.req.toml",
            200
        ),
        (
            "C1.7",
            "HEAD (07 Echo)",
            "01-public/07-echo-head.req.toml",
            200
        ),
        (
            "C1.8",
            "Custom method PURGE (08 Echo)",
            "01-public/08-echo-custom-method.req.toml",
            200
        ),
        (
            "C1.9",
            "Any status code (09, 418)",
            "01-public/09-status-418.req.toml",
            418
        ),
        (
            "C4.6",
            "Multipart with a file (16 Upload)",
            "01-public/16-upload.req.toml",
            200
        ),
        (
            "C4.7",
            "Urlencoded form (17 Form)",
            "01-public/17-form.req.toml",
            200
        ),
        (
            "C5.1",
            "Redirects followed (12)",
            "01-public/12-redirect-follow.req.toml",
            200
        ),
        (
            "C5.2",
            "Redirects not followed (13)",
            "01-public/13-redirect-no-follow.req.toml",
            302
        ),
        (
            "C5.3",
            "Slow response within the timeout (10)",
            "01-public/10-delay.req.toml",
            200
        ),
        (
            "C5.8",
            "OpenAPI document (18)",
            "01-public/18-openapi.req.toml",
            200
        ),
    ];
    v.extend(crate::qa_cases![
        ("C1.10", "Method dropdown: every method on a new tab", c1_10),
        ("C1.11", "Custom method typed in the dropdown", c1_11),
        ("C1.12", "CRUD chain (02-crud, in order)", c1_12),
        ("C2.1", "Params: toggle a row, the URL follows", c2_1),
        (
            "C2.2",
            "Params: typing a query in the URL fills the table",
            c2_2
        ),
        ("C2.3", "Params: add a row by typing", c2_3),
        ("C3.1", "Headers: add, toggle, sent or not", c3_1),
        ("C3.2", "Headers: presets and auto headers", c3_2),
        ("C3.3", "Headers: bulk edit", c3_3),
        ("C4.1", "Body: none", c4_1),
        ("C4.2", "Body: JSON typed in the editor, beautify", c4_2),
        ("C4.3", "Body: raw text, XML and HTML", c4_3),
        ("C4.4", "Body: GraphQL query and variables", c4_4),
        ("C4.5", "Body: form-data and urlencoded rows typed", c4_5),
        ("C5.4", "Timeout shorter than the server delay fails", c5_4),
        ("C5.5", "Redirect setting toggled off", c5_5),
        (
            "C5.6",
            "Cookies set by one request go out with the next",
            c5_6
        ),
        ("C6.1", "Find and replace in the body editor", c6_1),
    ]);
    v
}

/// A new scratch tab in the open collection ("+" on the tab bar).
/// The raw-language chip of JSON.
fn json_chip() -> String {
    use rigel_app_core::state::body::RawLanguage;
    let i = RawLanguage::ALL
        .iter()
        .position(|l| *l == RawLanguage::Json)
        .unwrap_or(0);
    format!("body-lang-{i}")
}

pub(super) async fn new_tab(q: &mut Qa, cx: &mut AsyncWindowContext) -> bool {
    let n = q.read(cx, |v, _| v.tabs.len()).unwrap_or(0);
    q.click(cx, "tab-new").await;
    // In a collection "+" may show the type picker: HTTP is the first choice.
    if q.read(cx, |v, _| v.tools.protocols.picker.is_some())
        .unwrap_or(false)
    {
        q.click(cx, "pick-type-0").await;
        if q.read(cx, |v, _| v.rename.is_some()).unwrap_or(false) {
            q.key(cx, "enter");
        }
    }
    q.wait(cx, "a new tab", 5, move |v, _| v.tabs.len() > n)
        .await
}

fn echo_json(o: &Outcome) -> serde_json::Value {
    serde_json::from_str(o.body()).unwrap_or(serde_json::Value::Null)
}

async fn c1_10(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    new_tab(q, cx).await;
    q.set_url(cx, "{{base_url}}/echo").await;
    q.key(cx, "escape");
    for m in ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] {
        q.click(cx, "method").await;
        if m == "GET" {
            q.shot(cx, "method-menu").await;
        }
        q.click(cx, m).await;
        let got = q.request(cx).map(|r| r.method).unwrap_or_default();
        q.eq("the method the dropdown set", got.as_str(), m);
        let o = q.send(cx).await;
        q.expect_status(&o, 200);
        if m != "HEAD" {
            let echoed = echo_json(&o)["method"].as_str().unwrap_or("").to_owned();
            q.eq(&format!("{m}: the server saw"), echoed.as_str(), m);
        }
    }
    q.shot(cx, "options-sent").await;
}

async fn c1_11(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    new_tab(q, cx).await;
    q.set_url(cx, "{{base_url}}/echo").await;
    q.click(cx, "method").await;
    let input = q.read(cx, |v, _| v.method_input.clone());
    q.fill(cx, input, "purge").await;
    q.key(cx, "enter");
    let got = q.request(cx).map(|r| r.method).unwrap_or_default();
    q.eq("the custom method (upper-cased)", got.as_str(), "PURGE");
    let o = q.send(cx).await;
    let echoed = echo_json(&o)["method"].as_str().unwrap_or("").to_owned();
    q.eq("the server saw", echoed.as_str(), "PURGE");
    q.shot(cx, "purge").await;
}

async fn c1_12(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let steps = [
        ("02-crud/01-list.req.toml", 200),
        ("02-crud/02-create.req.toml", 201),
        ("02-crud/03-read.req.toml", 200),
        ("02-crud/04-not-modified.req.toml", 304),
        ("02-crud/05-replace.req.toml", 200),
        ("02-crud/06-patch.req.toml", 200),
        ("02-crud/07-search.req.toml", 200),
        ("02-crud/08-delete.req.toml", 204),
        ("02-crud/09-gone.req.toml", 404),
    ];
    for (i, (path, status)) in steps.iter().enumerate() {
        q.open(cx, path).await;
        let o = q.send(cx).await;
        q.expect_status(&o, *status);
        if i == 1 || i == 3 {
            q.shot(cx, &format!("step-{}", i + 1)).await;
        }
    }
}

async fn c2_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/02-echo-post-json.req.toml").await;
    q.panel(cx, "params").await;
    q.shot(cx, "params").await;
    // Turn off the second `tag`.
    q.click(cx, "param-on-1").await;
    let url = q
        .request(cx)
        .map(|r| crate::model::compose_url(&r.url, &r.params))
        .unwrap_or_default();
    q.check(
        format!("the URL dropped tag=b ({url})"),
        url.contains("tag=a") && !url.contains("tag=b") && url.contains("page=2"),
    );
    q.shot(cx, "toggled").await;
    let o = q.send(cx).await;
    let query = echo_json(&o)["query"].clone();
    q.check(
        format!("the server got tag=a only ({query})"),
        query.to_string().contains("\"a\"") && !query.to_string().contains("\"b\""),
    );
}

async fn c2_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    new_tab(q, cx).await;
    q.set_url(cx, "{{base_url}}/echo?color=blue&size=10").await;
    q.key(cx, "escape");
    q.panel(cx, "params").await;
    let params: Vec<(String, String)> = q
        .request(cx)
        .map(|r| {
            r.params
                .iter()
                .map(|p| (p.key.clone(), p.value.clone()))
                .collect()
        })
        .unwrap_or_default();
    q.eq(
        "the table rows",
        params,
        vec![
            ("color".to_owned(), "blue".to_owned()),
            ("size".to_owned(), "10".to_owned()),
        ],
    );
    q.shot(cx, "from-url").await;
    let o = q.send(cx).await;
    q.contains("echoed query", &echo_json(&o)["query"].to_string(), "blue");
}

async fn c2_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    new_tab(q, cx).await;
    q.set_url(cx, "{{base_url}}/echo").await;
    q.key(cx, "escape");
    q.panel(cx, "params").await;
    q.click(cx, "param-add").await;
    q.fill_nth(cx, "request-panel", 0, "lang").await;
    q.fill_nth(cx, "request-panel", 1, "en").await;
    q.key(cx, "escape");
    sleep(cx, 200).await;
    let url = q
        .request(cx)
        .map(|r| crate::model::compose_url(&r.url, &r.params))
        .unwrap_or_default();
    q.contains("the URL shows the new param", &url, "lang=en");
    q.shot(cx, "added").await;
    // Remove it again.
    q.click(cx, "param-del-0").await;
    let n = q.request(cx).map(|r| r.params.len()).unwrap_or(9);
    q.eq("params after ✕", n, 0);
}

async fn c3_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    new_tab(q, cx).await;
    q.set_url(cx, "{{base_url}}/headers").await;
    q.key(cx, "escape");
    q.panel(cx, "headers").await;
    q.click(cx, "hdr-add").await;
    q.fill_nth(cx, "request-panel", 0, "X-QA-Case").await;
    q.fill_nth(cx, "request-panel", 1, "C3.1").await;
    q.key(cx, "escape");
    q.shot(cx, "added").await;
    let o = q.send(cx).await;
    q.contains("the header was sent", &o.body().to_lowercase(), "x-qa-case");
    q.click(cx, "hdr-on-0").await;
    let o = q.send(cx).await;
    q.check(
        "a turned-off header is not sent",
        !o.body().to_lowercase().contains("x-qa-case"),
    );
    q.shot(cx, "toggled-off").await;
}

async fn c3_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    new_tab(q, cx).await;
    q.set_url(cx, "{{base_url}}/headers").await;
    q.key(cx, "escape");
    q.panel(cx, "headers").await;
    q.click(cx, "hdr-presets").await;
    q.shot(cx, "presets").await;
    q.click(cx, "hdr-preset-0").await;
    let n = q.request(cx).map(|r| r.headers.len()).unwrap_or(0);
    q.check(format!("a preset adds headers ({n})"), n > 0);
    let shown = q.shown(cx, "hdr-auto-head").await;
    q.check("the auto headers section is shown", shown);
    q.click(cx, "hdr-auto-head").await;
    q.shot(cx, "auto-headers").await;
}

async fn c3_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    new_tab(q, cx).await;
    q.set_url(cx, "{{base_url}}/headers").await;
    q.key(cx, "escape");
    q.panel(cx, "headers").await;
    q.click(cx, "hdr-bulk").await;
    q.fill_nth(cx, "request-panel", 0, "X-One: 1\nX-Two: 2")
        .await;
    q.shot(cx, "bulk").await;
    q.click(cx, "hdr-bulk").await;
    let keys: Vec<String> = q
        .request(cx)
        .map(|r| r.headers.iter().map(|h| h.key.clone()).collect())
        .unwrap_or_default();
    q.eq(
        "rows from bulk text",
        keys,
        vec!["X-One".into(), "X-Two".into()],
    );
    let o = q.send(cx).await;
    q.contains("both were sent", &o.body().to_lowercase(), "x-two");
}

/// Pick body mode `i` (none, form-data, urlencoded, raw, binary, GraphQL).
async fn body_mode(q: &mut Qa, cx: &mut AsyncWindowContext, i: usize) {
    q.panel(cx, "body").await;
    q.click(cx, &format!("body-mode-{i}")).await;
}

async fn echo_tab(q: &mut Qa, cx: &mut AsyncWindowContext, method: &str) {
    q.open_collection(cx).await;
    new_tab(q, cx).await;
    q.set_url(cx, "{{base_url}}/echo").await;
    q.key(cx, "escape");
    q.click(cx, "method").await;
    q.click(cx, method).await;
}

async fn c4_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    echo_tab(q, cx, "POST").await;
    body_mode(q, cx, 0).await;
    q.shot(cx, "none").await;
    let o = q.send(cx).await;
    let e = echo_json(&o);
    q.check(
        format!("no body was sent ({})", e["body"]),
        e["body"].as_str().unwrap_or("").is_empty(),
    );
}

async fn c4_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    echo_tab(q, cx, "POST").await;
    body_mode(q, cx, 3).await;
    q.click(cx, &json_chip()).await;
    q.type_in_editor(cx, "{\"name\":\"Ada\",\"tags\":[1,2]}")
        .await;
    q.click(cx, "body-beautify").await;
    let text = q
        .request(cx)
        .map(|r| match r.body {
            rigel_model::Body::Json { text } => text,
            other => format!("{other:?}"),
        })
        .unwrap_or_default();
    q.check(
        format!("Beautify formats the JSON ({text:?})"),
        text.contains("\n  \"name\": \"Ada\""),
    );
    q.shot(cx, "json").await;
    let o = q.send(cx).await;
    let e = echo_json(&o);
    q.eq(
        "the server parsed the JSON",
        e["json"]["name"].as_str(),
        Some("Ada"),
    );
    q.contains(
        "content type",
        &e["headers"].to_string().to_lowercase(),
        "application/json",
    );
}

async fn c4_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    echo_tab(q, cx, "POST").await;
    body_mode(q, cx, 3).await;
    // Raw languages in order: JSON, Text, XML, HTML, ... (RAW_LANGUAGES).
    use rigel_app_core::state::body::RawLanguage;
    for (i, l) in RawLanguage::ALL.iter().enumerate() {
        let (name, ct) = (l.label(), l.content_type());
        if !matches!(l, RawLanguage::Xml | RawLanguage::Text | RawLanguage::Html) {
            continue;
        }
        q.click(cx, &format!("body-lang-{i}")).await;
        let sample = match name {
            "XML" => "<a><b>1</b></a>",
            "HTML" => "<p>hi</p>",
            _ => "plain words",
        };
        q.type_in_editor(cx, sample).await;
        let o = q.send(cx).await;
        let e = echo_json(&o);
        q.eq(
            &format!("{name}: body echoed"),
            e["body"].as_str(),
            Some(sample),
        );
        if !ct.is_empty() {
            q.contains(
                &format!("{name}: content type"),
                &e["headers"].to_string().to_lowercase(),
                ct,
            );
        }
        if *l == RawLanguage::Xml {
            q.shot(cx, "xml").await;
        }
    }
}

async fn c4_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    echo_tab(q, cx, "POST").await;
    body_mode(q, cx, 5).await;
    q.shot(cx, "graphql").await;
    q.type_in_editor(cx, "query { me { id } }").await;
    let o = q.send(cx).await;
    let e = echo_json(&o);
    q.contains(
        "the server got a GraphQL JSON body",
        &e["json"].to_string(),
        "me { id }",
    );
}

async fn c4_5(q: &mut Qa, cx: &mut AsyncWindowContext) {
    echo_tab(q, cx, "POST").await;
    // urlencoded
    body_mode(q, cx, 2).await;
    q.click(cx, "body-add").await;
    q.fill_nth(cx, "body-table", 0, "city").await;
    q.fill_nth(cx, "body-table", 1, "Zürich & Co").await;
    q.key(cx, "escape");
    q.shot(cx, "urlencoded").await;
    let o = q.send(cx).await;
    q.eq(
        "urlencoded field decoded",
        echo_json(&o)["form"]["city"].as_str(),
        Some("Zürich & Co"),
    );
    // form-data (text part)
    body_mode(q, cx, 1).await;
    q.shot(cx, "form-data").await;
    let o = q.send(cx).await;
    q.contains(
        "multipart content type",
        &echo_json(&o)["headers"].to_string().to_lowercase(),
        "multipart/form-data",
    );
}

async fn c5_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    new_tab(q, cx).await;
    q.set_url(cx, "{{base_url}}/delay/3000").await;
    q.key(cx, "escape");
    q.panel(cx, "settings").await;
    q.shot(cx, "settings").await;
    // The timeout field is the first text field of the Settings panel.
    q.fill_nth(cx, "request-panel", 0, "500").await;
    q.key(cx, "enter");
    let o = q.send(cx).await;
    q.contains("the request times out", &o.error().to_lowercase(), "time");
    q.shot(cx, "timed-out").await;
}

async fn c5_5(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/12-redirect-follow.req.toml").await;
    q.panel(cx, "settings").await;
    q.click(cx, "set-redirects").await;
    q.shot(cx, "redirects-off").await;
    let o = q.send(cx).await;
    q.eq("the first hop is shown", o.status(), 302);
}

async fn c5_6(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    q.open(cx, "01-public/14-cookies-set.req.toml").await;
    let o = q.send(cx).await;
    q.expect_status(&o, 200);
    q.click(cx, "Cookies").await;
    q.shot(cx, "cookies-set").await;
    q.open(cx, "01-public/15-cookies-read.req.toml").await;
    let o = q.send(cx).await;
    q.expect_status(&o, 200);
    q.shot(cx, "cookies-read").await;
}

async fn c6_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    echo_tab(q, cx, "POST").await;
    body_mode(q, cx, 3).await;
    q.click(cx, &json_chip()).await;
    q.type_in_editor(cx, "{\"a\":\"cat\",\"b\":\"Cat\",\"c\":\"category\"}")
        .await;
    q.click(cx, "body-find").await;
    q.click(cx, "ed-repl").await;
    q.shot(cx, "find-open").await;
    let fields = q.inputs_in(cx, "request-panel").await;
    if let (Some(find), Some(repl)) = (fields.first().cloned(), fields.get(1).cloned()) {
        q.type_into(cx, &find, "cat").await;
        q.type_into(cx, &repl, "dog").await;
        q.shot(cx, "find-typed").await;
        if q.click(cx, "ed-repall").await {
            let text = q
                .request(cx)
                .map(|r| format!("{:?}", r.body))
                .unwrap_or_default();
            q.contains("replace all changed the text", &text, "dog");
        }
    } else {
        q.fail("UI: the find bar has no find / replace fields");
    }
}
