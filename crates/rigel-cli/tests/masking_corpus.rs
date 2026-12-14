//! Secret masking with awkward values (RIGEL-AUDIT-030): every output of
//! `rigel run` (console, every reporter, run history, stored responses and
//! the HAR export) must hide a secret in its raw form and in every encoding a
//! request, a server echo or a script can give it: JSON-escaped,
//! percent-encoded, form-encoded, HTML-escaped and Basic-auth base64.

use std::path::Path;
use std::process::Command;

use base64::Engine as _;
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{
    Auth, Body, CollectionMeta, Environment, KeyValue, Request, Script, ScriptLang, Scripts,
    Variable,
};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Secret values whose encoded forms differ from the raw text.
const CORPUS: &[(&str, &str)] = &[
    // `/`, `+`, `=`, `%`, `"`, `'` and `@`: JSON and percent forms differ.
    ("punct", "p@ss/w+rd=%2F\"q'"),
    // Non-ASCII: `ü` escapes and multi-byte percent forms.
    ("unicode", "ünïcödé-sécret"),
    // HTML-escaped forms differ (`&amp;`, `&lt;`, `&quot;`, `&#39;`).
    ("html", "tok<&>\"x'9z"),
    // Spaces: `+` in forms, `%20` in URLs.
    ("spaces", "pass word+1 x"),
    // Backslashes double in JSON.
    ("backslash", "back\\slash\\tok99"),
    // A short value (the shortest the maskers accept).
    ("short", "k3y!"),
];

/// Percent-encode every byte except `keep` ones (uppercase hex).
fn pct(s: &str, keep: &[u8], space: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || keep.contains(&b) {
            out.push(b as char);
        } else if b == b' ' {
            out.push_str(space);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// JSON string contents with non-ASCII as `\uXXXX` (Python's `ensure_ascii`).
fn json_ascii(s: &str) -> String {
    let mut out = String::new();
    for c in json_inner(s).chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

fn json_inner(s: &str) -> String {
    let q = serde_json::to_string(s).unwrap();
    q[1..q.len() - 1].to_owned()
}

fn html(s: &str, apos: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', apos)
}

/// Every form of `secret` an output could hold, plus the forms the server
/// actually received (`wire`), named for the failure message.
pub fn forms(secret: &str, wire: &[String]) -> Vec<(String, String)> {
    let unreserved = b"-_.~";
    let mut out = vec![
        ("raw".to_owned(), secret.to_owned()),
        ("json".to_owned(), json_inner(secret)),
        (
            "json-slash".to_owned(),
            json_inner(secret).replace('/', "\\/"),
        ),
        ("json-ascii".to_owned(), json_ascii(secret)),
        ("pct".to_owned(), pct(secret, unreserved, "%20")),
        ("form".to_owned(), pct(secret, b"-_.*", "+")),
        (
            "encodeURIComponent".to_owned(),
            pct(secret, b"-_.!~*'()", "%20"),
        ),
        ("html".to_owned(), html(secret, "&#39;")),
        ("html-x27".to_owned(), html(secret, "&#x27;")),
        (
            "basic".to_owned(),
            base64::engine::general_purpose::STANDARD.encode(format!("user:{secret}")),
        ),
    ];
    for (i, w) in wire.iter().enumerate() {
        out.push((format!("wire#{i}"), w.clone()));
    }
    out.sort();
    out.dedup_by(|a, b| a.1 == b.1);
    out
}

/// `(output, form)` pairs where a form of the secret appears.
pub fn leaks(outputs: &[(String, String)], forms: &[(String, String)]) -> Vec<String> {
    let mut out = vec![];
    for (name, text) in outputs {
        for (form, value) in forms {
            if value.len() >= 4 && text.contains(value.as_str()) {
                out.push(format!("{name}: {form} form {value:?}"));
            }
        }
    }
    out
}

fn project(dir: &Path, base: &str) {
    save_collection_meta(
        dir,
        &CollectionMeta {
            git: Default::default(),
            network: Default::default(),
            name: "Corpus".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    rigel_model::project::save_project(
        dir,
        &rigel_model::project::ProjectMeta {
            name: "Corpus".into(),
            environment: Some("ci".into()),
            ..Default::default()
        },
    )
    .unwrap();
    rigel_model::fs::save_environment(
        dir,
        &Environment {
            name: "ci".into(),
            color: None,
            variables: vec![Variable {
                description: Default::default(),
                key: "token".into(),
                value: String::new(),
                secret: true,
                enabled: true,
            }],
            hosts: Default::default(),
        },
    )
    .unwrap();
    let script = Some(Script {
        lang: ScriptLang::Js,
        code: "const t = pm.variables.get('token');\n\
               console.log('token is ' + t);\n\
               console.log('enc ' + encodeURIComponent(t));\n\
               console.log('json ' + JSON.stringify({ t }));\n\
               pm.test('leaky ' + t, () => { throw new Error('boom ' + t); });"
            .into(),
    });
    // Query string, Basic auth and a JSON body.
    let mut a = Request::new("a", "POST", format!("{base}/echo?k={{{{token}}}}&u=1"));
    a.auth = Auth::Basic {
        username: "user".into(),
        password: "{{token}}".into(),
    };
    a.body = Body::Json {
        text: "{\"k\": \"{{token}}\"}".into(),
    };
    a.scripts.tests = script.clone();
    save_request(&dir.join("a.req.toml"), &a).unwrap();
    // A form body.
    let mut b = Request::new("b", "POST", format!("{base}/echo"));
    b.body = Body::FormUrlencoded {
        fields: vec![KeyValue::new("k", "{{token}}")],
    };
    b.scripts.tests = script;
    save_request(&dir.join("b.req.toml"), &b).unwrap();
}

/// A hostile API: echoes the URL, the Authorization header, the decoded
/// query value and the body back, in JSON and in a header.
async fn echo_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|r: &wiremock::Request| {
            let auth = r
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let k: String = r
                .url
                .query_pairs()
                .find(|(n, _)| n == "k")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            let body = String::from_utf8_lossy(&r.body).into_owned();
            ResponseTemplate::new(200)
                .insert_header("x-echo-url", r.url.as_str())
                .set_body_json(serde_json::json!({
                    "url": r.url.as_str(),
                    "authorization": auth,
                    "k": k,
                    "body": body,
                }))
        })
        .mount(&server)
        .await;
    server
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// Forms of the secret the server received: the raw query value, the
/// Authorization value and the bodies.
async fn wire_forms(server: &MockServer, secret: &str) -> Vec<String> {
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 2, "both requests were sent");
    let mut wire = vec![];
    for r in &reqs {
        // The whole query value as sent (a raw `&` in the secret splits it).
        if let Some(v) = r
            .url
            .query()
            .and_then(|q| q.strip_prefix("k="))
            .and_then(|q| q.strip_suffix("&u=1"))
        {
            wire.push(v.to_owned());
        }
        let body = String::from_utf8_lossy(&r.body).into_owned();
        if let Some(v) = body.strip_prefix("k=") {
            wire.push(v.to_owned());
        }
    }
    // The secret really reached the server (the test is not vacuous).
    // (Values are substituted into the URL as is, so the query is checked
    // through its wire form only.)
    let a = reqs.iter().find(|r| r.url.query().is_some()).unwrap();
    let auth = a.headers.get("authorization").unwrap().to_str().unwrap();
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("user:{secret}"));
    assert_eq!(auth, format!("Basic {basic}"));
    wire
}

/// Run the corpus through `rigel run` and collect every leak.
async fn run_case(label: &str, secret: &'static str) -> Vec<String> {
    let server = echo_server().await;
    let dir = tempfile::tempdir().unwrap();
    project(dir.path(), &server.uri());
    let p = |n: &str| dir.path().join(n).display().to_string();
    let mut args: Vec<String> = [
        "run",
        &p(""),
        "--no-interactive",
        "--trust",
        "-r",
        "cli",
        "-r",
        "json",
        "-r",
        "junit",
        "-r",
        "markdown",
        "-r",
        "html",
        "--history",
        "--save-results",
        "--save-responses",
        "all",
        "-v",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for (flag, file) in [
        ("--report-json", "r.json"),
        ("--report-junit", "r.xml"),
        ("--report-markdown", "r.md"),
        ("--report-html", "r.html"),
        ("--har", "out.har"),
    ] {
        args.push(flag.into());
        args.push(p(file));
    }
    let out = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_rigel"))
            .args(&args)
            .env("RIGEL_SECRET_TOKEN", secret)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stdout.contains("token is"),
        "{label}: ran:\n{stdout}\n{stderr}"
    );
    let wire = wire_forms(&server, secret).await;

    let mut outputs = vec![("stdout".to_owned(), stdout), ("stderr".to_owned(), stderr)];
    for n in ["r.json", "r.xml", "r.md", "r.html", "out.har"] {
        outputs.push((n.to_owned(), std::fs::read_to_string(p(n)).unwrap()));
    }
    let rigel_dir = dir.path().join(".rigel");
    let mut stored = 0;
    for f in walk(&rigel_dir) {
        let name = f.strip_prefix(dir.path()).unwrap().display().to_string();
        if name.ends_with(rigel_engine::run_store::responses::RESPONSES_FILE) {
            let id = f.parent().unwrap().file_name().unwrap().to_str().unwrap();
            let rs = rigel_engine::run_store::responses::load_responses(dir.path(), id).unwrap();
            stored += rs.iter().filter(|r| r.body.is_some()).count();
            outputs.push((name, serde_json::to_string(&rs).unwrap()));
            // The decoded body strings too (a JSON-escaped form decodes to raw).
            for r in rs {
                outputs.push((format!("{id} body"), r.body.unwrap_or_default()));
            }
        } else {
            let text = String::from_utf8_lossy(&std::fs::read(&f).unwrap()).into_owned();
            outputs.push((name, text));
        }
    }
    assert_eq!(
        stored,
        2,
        "{label}: response bodies were stored: {:?}",
        walk(&rigel_dir)
    );
    leaks(&outputs, &forms(secret, &wire))
        .into_iter()
        .map(|l| format!("[{label}] {l}"))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn awkward_secrets_never_reach_any_run_output() {
    let mut all = vec![];
    for (label, secret) in CORPUS {
        all.extend(run_case(label, secret).await);
    }
    assert!(all.is_empty(), "leaks:\n{}", all.join("\n"));
}
