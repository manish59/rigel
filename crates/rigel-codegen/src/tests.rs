use std::path::PathBuf;

use rigel_engine::http::PreparedPart;
use rigel_engine::{PreparedBody, PreparedRequest};
use rigel_script::Header;

use crate::*;

fn h(k: &str, v: &str) -> Header {
    Header {
        key: k.into(),
        value: v.into(),
    }
}

fn json_req() -> PreparedRequest {
    PreparedRequest {
        method: "POST".into(),
        url: "https://api.example.com/v1/items?limit=10&q=a%20b".into(),
        headers: vec![
            h("Content-Type", "application/json"),
            h("Authorization", "Bearer tok123"),
            h("X-Trace", "it's \"quoted\""),
        ],
        body: PreparedBody::Bytes(
            "{\"name\": \"it's $HOME `id`\", \"note\": \"line1\\nline2 \u{00e9}\u{4e16} 100%\"}\n"
                .as_bytes()
                .to_vec()
                .into(),
        ),
    }
}

fn multipart_req() -> PreparedRequest {
    PreparedRequest {
        method: "POST".into(),
        url: "http://localhost:8080/upload".into(),
        headers: vec![h("X-Id", "7")],
        body: PreparedBody::Multipart(vec![
            PreparedPart {
                key: "title".into(),
                value: "hello \"world\" $x".as_bytes().to_vec().into(),
                ..PreparedPart::default()
            },
            PreparedPart {
                key: "file".into(),
                value: vec![1u8, 2, 3].into(),
                file_name: Some("data.bin".into()),
                ..PreparedPart::default()
            },
        ]),
    }
}

fn opts() -> CodegenOptions {
    CodegenOptions {
        follow_redirects: false,
        timeout_ms: Some(5000),
        ..CodegenOptions::default()
    }
}

fn snap_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots")
}

fn check(id: &str, case: &str, got: &str) {
    let path = snap_dir().join(format!("{id}.{case}.txt"));
    if std::env::var("RIGEL_UPDATE_SNAPSHOTS").is_ok() {
        std::fs::create_dir_all(snap_dir()).unwrap();
        std::fs::write(&path, got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("missing snapshot {}", path.display()));
    assert_eq!(got, want, "snapshot mismatch for {id}.{case}");
}

#[test]
fn snapshot_every_target() {
    assert!(targets().len() >= 20);
    for t in targets() {
        check(t.id, "json", &generate(&json_req(), t.target, &opts()));
        check(
            t.id,
            "multipart",
            &generate(&multipart_req(), t.target, &CodegenOptions::default()),
        );
    }
}

#[test]
fn ids_round_trip() {
    for t in targets() {
        assert_eq!(Target::from_id(t.id), Some(t.target));
        assert_eq!(t.target.info().id, t.id);
    }
    assert!(Target::from_id("nope").is_none());
}

#[test]
fn escaping_hostile_strings() {
    use esc::*;
    assert_eq!(sh("it's $x `y`"), "'it'\\''s $x `y`'");
    assert_eq!(ps("it's \u{2019}"), "'it''s \u{2019}\u{2019}'");
    assert_eq!(cmd("ab%c\\"), "\"ab%%c\\\\\"");
    assert!(cmd_safe("a & b") && !cmd_safe("a\"b") && !cmd_safe("a\nb"));
    assert_eq!(msvcrt("a\"b\\\"c"), "a\\\"b\\\\\\\"c");
    assert_eq!(dq("a\"\n\u{1}$", Ctl::U4, true), "\"a\\\"\\n\\u0001\\$\"");
    assert_eq!(dq("\u{1}", Ctl::UBrace, false), "\"\\u{1}\"");
    assert_eq!(sq("a\\b'c"), "'a\\\\b\\'c'");
}

#[test]
fn hostile_body_is_escaped_in_every_target() {
    let body = "q\" a' $x `c` %s \\ \n \u{1F600}";
    let req = PreparedRequest {
        method: "PUT".into(),
        url: "http://h/p".into(),
        headers: vec![],
        body: PreparedBody::Bytes(body.as_bytes().to_vec().into()),
    };
    for t in targets() {
        let out = generate(&req, t.target, &CodegenOptions::default());
        // No raw unescaped sequence may survive in double-quoted languages:
        // the literal text `q" a'` (quote unescaped) must never appear
        // except in single-quote based targets where `"` is fine.
        // cmd.exe cannot quote this body, so it is read from body.txt.
        assert!(
            out.contains('\u{1F600}') || t.id == "curl-cmd",
            "{}: unicode lost",
            t.id
        );
        assert!(
            !out.contains("q\" a' $x `c`") || sq_target(t.id),
            "{}",
            t.id
        );
    }
}

fn sq_target(id: &str) -> bool {
    matches!(
        id,
        "curl"
            | "curl-powershell"
            | "httpie"
            | "wget"
            | "php-curl"
            | "php-guzzle"
            | "ruby-net-http"
            | "powershell-restmethod"
    )
}

#[test]
fn options_apply() {
    let req = json_req();
    let o = CodegenOptions {
        indent: Indent::Tab,
        follow_redirects: true,
        timeout_ms: Some(1500),
        trim_body: true,
        include_auto_headers: false,
    };
    let curl = generate(&req, Target::CurlBash, &o);
    assert!(curl.contains("--location"));
    assert!(curl.contains("--max-time 1.5"));
    assert!(curl.contains("\n\t--header"));
    assert!(
        curl.contains("}'"),
        "trimmed body ends at the brace: {curl}"
    );

    let mut req2 = json_req();
    req2.headers.push(h("Content-Length", "10"));
    req2.headers.push(h("Host", "x"));
    let out = generate(&req2, Target::CurlBash, &o);
    assert!(!out.contains("Content-Length") && !out.contains("Host"));
    let out = generate(&req2, Target::CurlBash, &CodegenOptions::default());
    assert!(out.contains("Content-Length") && out.contains("Host"));
}

#[test]
fn binary_and_empty_bodies() {
    let mut req = json_req();
    req.body = PreparedBody::Bytes(vec![0xff, 0xfe, 0x00].into());
    assert!(generate(&req, Target::CurlBash, &CodegenOptions::default()).contains("@body.bin"));
    assert!(
        generate(&req, Target::PythonRequests, &CodegenOptions::default()).contains("body.bin")
    );
    req.body = PreparedBody::None;
    req.method = "GET".into();
    let out = generate(&req, Target::CurlBash, &CodegenOptions::default());
    assert!(!out.contains("--request") && !out.contains("--data"));
}

#[test]
fn part_content_types_are_emitted() {
    let mut r = multipart_req();
    if let PreparedBody::Multipart(parts) = &mut r.body {
        parts[0].content_type = Some("application/json".into());
        parts[1].content_type = Some("image/png".into());
    }
    let o = CodegenOptions::default();
    let curl = generate(&r, Target::CurlBash, &o);
    assert!(curl.contains(";type=application/json"), "{curl}");
    assert!(curl.contains(";type=image/png"), "{curl}");
    for id in ["nodejs-fetch", "python-http", "rust-reqwest"] {
        if let Some(t) = Target::from_id(id) {
            let code = generate(&r, t, &o);
            assert!(code.contains("application/json"), "{id}: {code}");
            assert!(code.contains("image/png"), "{id}: {code}");
        }
    }
}

#[test]
fn python_httpx_uses_its_own_keywords() {
    let code = generate(&json_req(), Target::PythonHttpx, &opts());
    assert!(
        code.contains("content=payload") && !code.contains("data="),
        "{code}"
    );
    assert!(
        !code.contains("follow_redirects"),
        "off is the default: {code}"
    );
    let follow = generate(&json_req(), Target::PythonHttpx, &CodegenOptions::default());
    assert!(follow.contains("follow_redirects=True"), "{follow}");
}

#[test]
fn elixir_req_covers_the_request_and_never_interpolates() {
    let mut req = json_req();
    req.headers.push(h("X-Eval", "#{System.halt()}"));
    let code = generate(&req, Target::ElixirReq, &opts());
    for want in [
        "method: :post",
        "limit=10",
        r#"{"Authorization", "Bearer tok123"}"#,
        r#""\#{System.halt()}""#,
        "body: ",
        "redirect: false",
        "receive_timeout: 5000",
    ] {
        assert!(code.contains(want), "missing {want}: {code}");
    }
}
