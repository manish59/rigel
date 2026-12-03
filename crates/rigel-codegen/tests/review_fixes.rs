//! Regression tests for review findings in the snippet generators.

use rigel_codegen::{CodegenOptions, Target, generate, targets};
use rigel_engine::http::PreparedPart;
use rigel_engine::{PreparedBody, PreparedRequest};
use rigel_script::Header;

fn h(k: &str, v: &str) -> Header {
    Header {
        key: k.into(),
        value: v.into(),
    }
}

fn req(method: &str, url: &str, headers: Vec<Header>, body: PreparedBody) -> PreparedRequest {
    PreparedRequest {
        method: method.into(),
        url: url.into(),
        headers,
        body,
    }
}

fn text(s: &str) -> PreparedBody {
    PreparedBody::Bytes(s.as_bytes().to_vec().into())
}

/// Every argument line of a cmd snippet must have balanced quotes (a `"`
/// that is not an escaped literal toggles cmd's quote state) and no raw
/// newline may sit inside a quoted argument.
fn cmd_quotes_ok(out: &str) -> bool {
    let mut in_q = false;
    for line in out.lines() {
        let t = line.trim();
        if t.starts_with("REM ") {
            continue;
        }
        for c in t.chars() {
            if c == '"' {
                in_q = !in_q;
            }
        }
        if in_q {
            return false; // newline reached inside quotes
        }
    }
    true
}

#[test]
fn cmd_never_leaves_metacharacters_outside_quotes() {
    let o = CodegenOptions::default();
    let cases = [
        "a\" & calc.exe & \"",
        "x\" | calc | \"",
        "line1\r\nline2",
        "line1\nline2",
        "%PATH%",
        "!var!",
        "plain & value",
    ];
    for v in cases {
        for r in [
            req(
                "GET",
                "https://x.test/",
                vec![h("X-A", v)],
                PreparedBody::None,
            ),
            req("POST", "https://x.test/", vec![], text(v)),
            req(
                "GET",
                &format!("https://x.test/?q={v}"),
                vec![],
                PreparedBody::None,
            ),
        ] {
            let out = generate(&r, Target::CurlCmd, &o);
            assert!(cmd_quotes_ok(&out), "{v:?}:\n{out}");
            assert!(
                !out.contains("\" & calc.exe"),
                "{v:?} breaks out of quotes:\n{out}"
            );
            // A value containing a newline must not appear verbatim.
            assert!(
                !out.contains("line1\r\nline2") && !out.contains("line1\nline2"),
                "{v:?}:\n{out}"
            );
        }
    }
}

#[test]
fn curl_multipart_key_cannot_inject_file_upload() {
    let r = req(
        "POST",
        "https://x.test/a",
        vec![],
        PreparedBody::Multipart(vec![PreparedPart {
            key: "x=@/etc/passwd;dummy".into(),
            value: Vec::new().into(),
            file_name: Some("report.pdf".into()),
            ..PreparedPart::default()
        }]),
    );
    let o = CodegenOptions::default();
    for t in [Target::CurlBash, Target::CurlCmd, Target::CurlPowerShell] {
        let out = generate(&r, t, &o);
        assert!(!out.contains("=@/etc/passwd"), "{t:?}:\n{out}");
    }
    let out = generate(&r, Target::Httpie, &o);
    assert!(!out.contains("=@/etc/passwd"), "{out}");
    // HTTPie file path is escaped too.
    let r = req(
        "POST",
        "https://x.test/a",
        vec![],
        PreparedBody::Multipart(vec![PreparedPart {
            key: "f".into(),
            value: Vec::new().into(),
            file_name: Some("a;type=text/x=b".into()),
            ..PreparedPart::default()
        }]),
    );
    let out = generate(&r, Target::Httpie, &o);
    assert!(out.contains("a\\;type\\=text/x\\=b"), "{out}");
}

#[test]
fn curl_powershell_escapes_embedded_quotes() {
    let r = req(
        "GET",
        "https://x.test/",
        vec![h("X-A", "a\" -o C:\\x.bat \"b")],
        PreparedBody::None,
    );
    let out = generate(&r, Target::CurlPowerShell, &CodegenOptions::default());
    assert!(out.contains("a\\\" -o C:\\x.bat \\\"b"), "{out}");
}

#[test]
fn dash_urls_are_not_options() {
    let r = req("GET", "-o/tmp/pwned", vec![], PreparedBody::None);
    let o = CodegenOptions::default();
    let curl = generate(&r, Target::CurlBash, &o);
    assert!(curl.contains("--url '-o/tmp/pwned'"), "{curl}");
    let wget = generate(&r, Target::Wget, &o);
    assert!(wget.contains("-- '-o/tmp/pwned'"), "{wget}");
    let httpie = generate(&r, Target::Httpie, &o);
    assert!(httpie.contains("-- '-o/tmp/pwned'"), "{httpie}");
}

#[test]
fn powershell_uses_literal_path() {
    let r = req(
        "POST",
        "https://x.test/",
        vec![],
        PreparedBody::Multipart(vec![PreparedPart {
            key: "f".into(),
            value: vec![1u8].into(),
            file_name: Some("a[1].bin".into()),
            ..PreparedPart::default()
        }]),
    );
    let out = generate(&r, Target::PowershellRestmethod, &CodegenOptions::default());
    assert!(out.contains("Get-Item -LiteralPath 'a[1].bin'"), "{out}");
}

#[test]
fn no_target_panics_on_nasty_input() {
    let nasty = [
        "aaaaaaa\u{e9}",
        "aaaaaaaé",
        "\u{0}\u{1}\"'`$\\%\r\n",
        "日本語",
        "{%}",
        "",
        "a=@b;c<d\"e",
    ];
    let o = CodegenOptions::default();
    for n in nasty {
        let bodies = [
            PreparedBody::None,
            text(n),
            PreparedBody::Bytes(vec![0xff, 0xfe].into()),
            PreparedBody::Multipart(vec![
                PreparedPart {
                    key: n.into(),
                    value: n.as_bytes().to_vec().into(),
                    file_name: None,
                    ..PreparedPart::default()
                },
                PreparedPart {
                    key: n.into(),
                    value: vec![1].into(),
                    file_name: Some(n.into()),
                    ..PreparedPart::default()
                },
            ]),
        ];
        for b in bodies {
            let r = req("POST", n, vec![h(n, n), h(&format!("Content-{n}"), n)], b);
            for t in targets() {
                let t = t.target;
                let res = std::panic::catch_unwind(|| generate(&r, t, &o));
                assert!(res.is_ok(), "{t:?} panicked on {n:?}");
            }
        }
    }
}
