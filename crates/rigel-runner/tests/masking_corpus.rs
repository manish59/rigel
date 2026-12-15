//! Secret masking with awkward values (RIGEL-AUDIT-030): a runner job's log
//! lines, summary and uploaded reports (JSON, JUnit, HTML) never hold a job
//! secret in its raw form or any encoding of it (JSON-escaped,
//! percent-encoded, form-encoded, XML/HTML-escaped, Basic-auth base64).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use base64::Engine as _;
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, Body, CollectionMeta, KeyValue, Request, Script, ScriptLang, Scripts};
use rigel_runner::ExecConfig;
use rigel_runner::exec::{Job, execute};
use serde_json::json;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// `(label, value)`: secret values whose encoded forms differ from the raw text.
const CORPUS: &[(&str, &str)] = &[
    ("punct", "p@ss/w+rd=%2F\"q'"),
    ("unicode", "ünïcödé-sécret"),
    ("html", "tok<&>\"x'9z"),
    ("spaces", "pass word+1 x"),
    ("backslash", "back\\slash\\tok99"),
    ("short", "k3y!"),
];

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

fn json_inner(s: &str) -> String {
    let q = serde_json::to_string(s).unwrap();
    q[1..q.len() - 1].to_owned()
}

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

fn html(s: &str, apos: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', apos)
}

fn forms(secret: &str, wire: &[String]) -> Vec<(String, String)> {
    let mut out = vec![
        ("raw".to_owned(), secret.to_owned()),
        ("json".to_owned(), json_inner(secret)),
        (
            "json-slash".to_owned(),
            json_inner(secret).replace('/', "\\/"),
        ),
        ("json-ascii".to_owned(), json_ascii(secret)),
        ("pct".to_owned(), pct(secret, b"-_.~", "%20")),
        ("form".to_owned(), pct(secret, b"-_.*", "+")),
        (
            "encodeURIComponent".to_owned(),
            pct(secret, b"-_.!~*'()", "%20"),
        ),
        ("html".to_owned(), html(secret, "&#39;")),
        ("html-x27".to_owned(), html(secret, "&#x27;")),
        ("xml-apos".to_owned(), html(secret, "&apos;")),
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

fn leaks(outputs: &[(String, String)], forms: &[(String, String)]) -> Vec<String> {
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

/// The collection as a runner bundle (`{"files": {path: text}}`).
fn bundle(base: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    save_collection_meta(
        dir.path(),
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
        dir.path(),
        &rigel_model::project::ProjectMeta {
            name: "Corpus".into(),
            ..Default::default()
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
    let mut a = Request::new("a", "POST", format!("{base}/echo?k={{{{token}}}}&u=1"));
    a.auth = Auth::Basic {
        username: "user".into(),
        password: "{{token}}".into(),
    };
    a.body = Body::Json {
        text: "{\"k\": \"{{token}}\"}".into(),
    };
    a.scripts.tests = script.clone();
    save_request(&dir.path().join("a.req.toml"), &a).unwrap();
    let mut b = Request::new("b", "POST", format!("{base}/echo"));
    b.body = Body::FormUrlencoded {
        fields: vec![KeyValue::new("k", "{{token}}")],
    };
    b.scripts.tests = script;
    save_request(&dir.path().join("b.req.toml"), &b).unwrap();
    let mut files = BTreeMap::new();
    for e in std::fs::read_dir(dir.path()).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.path().is_file() {
            files.insert(name, std::fs::read_to_string(e.path()).unwrap());
        }
    }
    serde_json::to_vec(&json!({ "files": files })).unwrap()
}

async fn run_case(label: &str, secret: &str) -> Vec<String> {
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
            ResponseTemplate::new(200).set_body_json(json!({
                "url": r.url.as_str(),
                "authorization": auth,
                "k": k,
                "body": String::from_utf8_lossy(&r.body),
            }))
        })
        .mount(&server)
        .await;
    let job: Job = serde_json::from_value(json!({
        "id": "00000000-0000-0000-0000-000000000030",
        "attempt": 1,
        "snapshot": "x",
        "secrets": {"token": secret},
        "deadline_secs": 60,
        "trusted": true,
        "location_label": "test",
    }))
    .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = execute(
        &job,
        &bundle(&server.uri()),
        &ExecConfig::default(),
        tx,
        Arc::new(AtomicBool::new(false)),
    )
    .await;

    let reqs = server.received_requests().await.unwrap();
    assert_eq!(
        reqs.len(),
        2,
        "{label}: both requests were sent: {:?}",
        outcome.error
    );
    let mut wire = vec![];
    let mut sent = false;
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
        sent |= r.headers.get("authorization").is_some_and(|v| {
            v.as_bytes()
                == format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(format!("user:{secret}"))
                )
                .as_bytes()
        });
        if let Some(v) = String::from_utf8_lossy(&r.body).strip_prefix("k=") {
            wire.push(v.to_owned());
        }
    }
    assert!(sent, "{label}: the secret was not sent");

    let mut outputs = vec![];
    let mut log = String::new();
    while let Ok(l) = rx.try_recv() {
        log.push_str(&l);
        log.push('\n');
    }
    assert!(log.contains("leaky"), "{label}: scripts ran:\n{log}");
    outputs.push(("log".to_owned(), log));
    outputs.push((
        "error".to_owned(),
        outcome.error.clone().unwrap_or_default(),
    ));
    outputs.push((
        "summary".to_owned(),
        outcome
            .summary
            .as_ref()
            .map(|s| s.to_string())
            .unwrap_or_default(),
    ));
    for a in &outcome.artifacts {
        let data = base64::engine::general_purpose::STANDARD
            .decode(&a.data_b64)
            .unwrap();
        outputs.push((a.name.clone(), String::from_utf8_lossy(&data).into_owned()));
    }
    assert_eq!(outcome.artifacts.len(), 3, "{label}: reports uploaded");
    leaks(&outputs, &forms(secret, &wire))
        .into_iter()
        .map(|l| format!("[{label}] {l}"))
        .collect()
}

#[tokio::test]
async fn awkward_secrets_never_leave_the_runner() {
    let mut all = vec![];
    for (label, secret) in CORPUS {
        all.extend(run_case(label, secret).await);
    }
    assert!(all.is_empty(), "leaks:\n{}", all.join("\n"));
}
