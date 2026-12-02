use std::collections::BTreeSet;

use rigel_app_core::state::draft::Table;
use rigel_app_core::state::headers::{PreviewInput, auto_headers};
use rigel_app_core::state::{AutoHeaderState, BodyMode, RawLanguage, RequestDraft};
use rigel_model::{ApiKeyLocation, Auth, Body, KeyValue, MultipartPart, Request};
use rigel_script::VariableScopes;

fn req() -> Request {
    Request::new("r", "POST", "https://api.example.com/v1/items")
}

#[test]
fn dirty_tracking_against_saved() {
    let mut d = RequestDraft::new(req());
    assert!(!d.is_dirty());
    d.set_method("PUT");
    assert!(d.is_dirty());
    d.set_method("POST");
    assert!(!d.is_dirty(), "reverting the edit makes it clean again");
    d.set_name("new");
    assert!(d.is_dirty());
    d.mark_saved();
    assert!(!d.is_dirty());
    d.set_name("x");
    d.revert();
    assert_eq!(d.request().name, "new");
    assert!(!d.is_dirty());
}

#[test]
fn rev_changes_on_every_edit() {
    let mut d = RequestDraft::new(req());
    let r0 = d.rev();
    d.add_row(Table::Headers, "A", "1");
    assert!(d.rev() > r0);
}

#[test]
fn body_mode_switching_loses_nothing() {
    let mut d = RequestDraft::new(req());
    d.switch_body_mode(BodyMode::Raw(RawLanguage::Json));
    d.set_body_text("{\"a\":1}".into());
    d.switch_body_mode(BodyMode::FormUrlencoded);
    d.add_row(Table::Form, "k", "v w");
    d.switch_body_mode(BodyMode::Graphql);
    d.set_graphql("{ me }".into(), Some("{}".into()));
    d.switch_body_mode(BodyMode::Multipart);
    d.edit_request(|r| {
        r.body = Body::Multipart {
            parts: vec![MultipartPart {
                key: "f".into(),
                value: "".into(),
                file: Some("a.bin".into()),
                enabled: true,
                ..MultipartPart::text("", "")
            }],
        }
    });
    d.switch_body_mode(BodyMode::Binary);
    d.switch_body_mode(BodyMode::None);
    assert!(d.request().body.is_none());

    d.switch_body_mode(BodyMode::Raw(RawLanguage::Json));
    assert_eq!(
        d.request().body,
        Body::Json {
            text: "{\"a\":1}".into()
        }
    );
    d.switch_body_mode(BodyMode::FormUrlencoded);
    assert_eq!(d.rows(Table::Form)[0].value, "v w");
    d.switch_body_mode(BodyMode::Graphql);
    assert!(
        matches!(&d.request().body, Body::Graphql { query, variables: Some(v) } if query == "{ me }" && v == "{}")
    );
    d.switch_body_mode(BodyMode::Multipart);
    assert!(
        matches!(&d.request().body, Body::Multipart { parts } if parts[0].file.as_deref() == Some("a.bin"))
    );
}

#[test]
fn raw_language_keeps_text_and_sets_content_type() {
    let mut d = RequestDraft::new(req());
    d.switch_body_mode(BodyMode::Raw(RawLanguage::Text));
    d.set_body_text("<a/>".into());
    for (lang, ct) in [
        (RawLanguage::Xml, Some("application/xml")),
        (RawLanguage::Html, Some("text/html")),
        (RawLanguage::JavaScript, Some("application/javascript")),
        (RawLanguage::Text, None),
    ] {
        d.set_raw_language(lang);
        assert_eq!(d.body_mode(), BodyMode::Raw(lang));
        match &d.request().body {
            Body::Raw { text, content_type } => {
                assert_eq!(text, "<a/>");
                assert_eq!(content_type.as_deref(), ct);
            }
            other => panic!("{other:?}"),
        }
    }
    d.set_raw_language(RawLanguage::Json);
    assert_eq!(
        d.request().body,
        Body::Json {
            text: "<a/>".into()
        }
    );
    assert_eq!(d.body_mode(), BodyMode::Raw(RawLanguage::Json));
}

#[test]
fn switching_raw_to_raw_via_mode_keeps_text() {
    let mut d = RequestDraft::new(req());
    d.switch_body_mode(BodyMode::Raw(RawLanguage::Json));
    d.set_body_text("x".into());
    d.switch_body_mode(BodyMode::Raw(RawLanguage::Xml));
    assert!(matches!(&d.request().body, Body::Raw { text, .. } if text == "x"));
}

#[test]
fn form_table_ops_only_in_form_mode() {
    let mut d = RequestDraft::new(req());
    assert_eq!(d.add_row(Table::Form, "a", "b"), None);
    d.switch_body_mode(BodyMode::FormUrlencoded);
    assert_eq!(d.add_row(Table::Form, "a", "b c"), Some(0));
    // Form values are decoded (not wire-normalized).
    assert_eq!(d.rows(Table::Form)[0].value, "b c");
    assert!(d.apply_bulk(Table::Form, "x: 1\n// y: 2"));
    assert_eq!(d.rows(Table::Form).len(), 2);
}

#[test]
fn headers_table_and_bulk() {
    let mut d = RequestDraft::new(req());
    d.apply_bulk(Table::Headers, "Accept: */*\n// X-Debug: 1");
    assert_eq!(d.request().headers.len(), 2);
    assert!(!d.request().headers[1].enabled);
    assert!(d.move_row(Table::Headers, 0, 1));
    assert_eq!(d.request().headers[0].key, "X-Debug");
    assert!(d.remove_row(Table::Headers, 0));
    assert!(!d.remove_row(Table::Headers, 5));
}

fn preview(
    r: &Request,
    auth: &Auth,
    disabled: &BTreeSet<String>,
) -> Vec<(String, String, AutoHeaderState)> {
    let vars = VariableScopes::default();
    auto_headers(&PreviewInput {
        request: r,
        auth,
        vars: &vars,
        cookies: None,
        disabled,
    })
    .into_iter()
    .map(|h| (h.name, h.value, h.state))
    .collect()
}

fn find<'a>(
    v: &'a [(String, String, AutoHeaderState)],
    name: &str,
) -> Option<&'a (String, String, AutoHeaderState)> {
    v.iter().find(|h| h.0.eq_ignore_ascii_case(name))
}

#[test]
fn auto_headers_json_body() {
    let mut r = req();
    r.body = Body::Json {
        text: "{\"a\": {{n}}}".into(),
    };
    let mut vars = VariableScopes::default();
    vars.environment.insert("n".into(), "12345".into());
    let h = auto_headers(&PreviewInput {
        request: &r,
        auth: &Auth::None,
        vars: &vars,
        cookies: Some("sid=1"),
        disabled: &BTreeSet::new(),
    });
    let get = |n: &str| h.iter().find(|x| x.name == n).map(|x| x.value.clone());
    assert_eq!(get("Host").as_deref(), Some("api.example.com"));
    assert_eq!(get("Content-Type").as_deref(), Some("application/json"));
    // `{"a": 12345}` is 12 bytes after interpolation.
    assert_eq!(get("Content-Length").as_deref(), Some("12"));
    assert!(get("User-Agent").unwrap().starts_with("Rigel/"));
    assert_eq!(get("Accept").as_deref(), Some("*/*"));
    assert_eq!(get("Cookie").as_deref(), Some("sid=1"));
}

#[test]
fn auto_headers_content_type_per_mode() {
    let mut r = req();
    let ct = |r: &Request| {
        find(&preview(r, &Auth::None, &BTreeSet::new()), "Content-Type").map(|h| h.1.clone())
    };
    assert_eq!(ct(&r), None);
    r.body = Body::FormUrlencoded {
        fields: vec![KeyValue::new("a", "b c")],
    };
    assert_eq!(ct(&r).as_deref(), Some("application/x-www-form-urlencoded"));
    let len = find(
        &preview(&r, &Auth::None, &BTreeSet::new()),
        "Content-Length",
    )
    .unwrap()
    .1
    .clone();
    assert_eq!(len, "a=b+c".len().to_string());
    r.body = Body::Multipart { parts: vec![] };
    assert!(
        ct(&r)
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
    r.body = Body::Raw {
        text: "x".into(),
        content_type: Some("application/xml".into()),
    };
    assert_eq!(ct(&r).as_deref(), Some("application/xml"));
    r.body = Body::Graphql {
        query: "{a}".into(),
        variables: None,
    };
    assert_eq!(ct(&r).as_deref(), Some("application/json"));
}

#[test]
fn auto_headers_mask_secrets() {
    let r = req();
    let basic = Auth::Basic {
        username: "u".into(),
        password: "hunter2".into(),
    };
    let h = preview(&r, &basic, &BTreeSet::new());
    let a = find(&h, "Authorization").unwrap();
    assert!(a.1.starts_with("Basic ") && !a.1.contains("hunter2") && !a.1.contains("dTpodW50ZXIy"));
    let bearer = Auth::Bearer {
        token: "tok123".into(),
    };
    let h = preview(&r, &bearer, &BTreeSet::new());
    assert!(!find(&h, "Authorization").unwrap().1.contains("tok123"));
    let key_hdr = Auth::ApiKey {
        key: "X-Api-Key".into(),
        value: "sekret".into(),
        location: ApiKeyLocation::Header,
    };
    let h = preview(&r, &key_hdr, &BTreeSet::new());
    assert!(!find(&h, "X-Api-Key").unwrap().1.contains("sekret"));
    let key_q = Auth::ApiKey {
        key: "k".into(),
        value: "v".into(),
        location: ApiKeyLocation::Query,
    };
    assert!(find(&preview(&r, &key_q, &BTreeSet::new()), "k").is_none());
}

#[test]
fn auto_headers_override_and_disable() {
    let mut d = RequestDraft::new(req());
    d.switch_body_mode(BodyMode::Raw(RawLanguage::Json));
    let vars = VariableScopes::default();
    let state = |d: &RequestDraft, n: &str| {
        d.auto_headers(None, &vars, None)
            .into_iter()
            .find(|h| h.name == n)
            .map(|h| h.state)
    };
    assert_eq!(state(&d, "Content-Type"), Some(AutoHeaderState::Active));
    d.add_row(Table::Headers, "content-type", "application/vnd.x+json");
    assert_eq!(state(&d, "Content-Type"), Some(AutoHeaderState::Overridden));
    d.set_row_enabled(Table::Headers, 0, false);
    assert_eq!(state(&d, "Content-Type"), Some(AutoHeaderState::Active));
    d.set_auto_header_disabled("Content-Type", true);
    assert_eq!(state(&d, "Content-Type"), Some(AutoHeaderState::Disabled));
    d.set_auto_header_disabled("content-type", false);
    assert_eq!(state(&d, "Content-Type"), Some(AutoHeaderState::Active));
}

#[test]
fn host_omits_default_port_and_userinfo() {
    let mut r = req();
    r.url = "https://user:pw@h.example:443/x".into();
    let h = preview(&r, &Auth::None, &BTreeSet::new());
    assert_eq!(find(&h, "Host").unwrap().1, "h.example");
    r.url = "http://h.example:8080/x".into();
    let h = preview(&r, &Auth::None, &BTreeSet::new());
    assert_eq!(find(&h, "Host").unwrap().1, "h.example:8080");
}

#[test]
fn extras_survive_into_parts_round_trip() {
    let mut d = RequestDraft::new(req());
    d.switch_body_mode(BodyMode::Raw(RawLanguage::Json));
    d.set_body_text("hi".into());
    d.switch_body_mode(BodyMode::FormUrlencoded);
    d.set_auto_header_disabled("Accept", true);
    let (saved, cur, extras) = d.clone().into_parts();
    let d2 = RequestDraft::from_parts(saved, cur, extras);
    let mut d2 = d2;
    d2.switch_body_mode(BodyMode::Raw(RawLanguage::Json));
    assert_eq!(d2.request().body, Body::Json { text: "hi".into() });
    assert!(d2.extras().disabled_auto_headers.contains("accept"));
}
