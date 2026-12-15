//! Secret masking with awkward values (RIGEL-AUDIT-030): what the model sees
//! from `run_request`, `get_response`, `run_collection` and `history`, and
//! what the server writes to its cache and history files, never holds a
//! secret in its raw form or any encoding of it (JSON-escaped,
//! percent-encoded, form-encoded, HTML-escaped, Basic-auth base64).

mod common;
use common::{Fixture, TestClient};
use rigel_model::fs::save_request;
use rigel_model::{Auth, Body, Environment, KeyValue, Request, Script, ScriptLang, Variable};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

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

/// Standard base64 with padding (no base64 crate in this crate's deps).
fn b64(data: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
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
        ("basic".to_owned(), b64(format!("user:{secret}").as_bytes())),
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

fn walk(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if let Ok(b) = std::fs::read(&p) {
            out.push((p.display().to_string(), String::from_utf8_lossy(&b).into()));
        }
    }
}

async fn run_case(label: &str, secret: &str) -> Vec<String> {
    let f = Fixture::new().await;
    // A hostile API: echoes the URL, the Authorization header, the decoded
    // query value and the body.
    Mock::given(method("POST"))
        .and(path("/corpus"))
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
            ResponseTemplate::new(200)
                .insert_header("x-echo-url", r.url.as_str())
                .set_body_json(json!({
                    "url": r.url.as_str(),
                    "authorization": auth,
                    "k": k,
                    "body": String::from_utf8_lossy(&r.body),
                }))
        })
        .mount(&f.api)
        .await;
    let key = format!("corpus_{label}");
    let env = format!("corpus-{label}");
    f.add_env(Environment {
        color: Default::default(),
        name: env.clone(),
        variables: vec![Variable {
            description: Default::default(),
            key: key.clone(),
            value: String::new(),
            secret: true,
            enabled: true,
        }],
        hosts: Default::default(),
    });
    // SAFETY: a key unique to this case, set before the server reads it.
    unsafe { std::env::set_var(format!("RIGEL_SECRET_{}", key.to_ascii_uppercase()), secret) };

    let script = Some(Script {
        lang: ScriptLang::Js,
        code: format!(
            "const t = pm.variables.get('{key}');\n\
             console.log('token is ' + t);\n\
             console.log('enc ' + encodeURIComponent(t));\n\
             console.log('json ' + JSON.stringify({{ t }}));\n\
             pm.test('leaky ' + t, () => {{ throw new Error('boom ' + t); }});"
        ),
    });
    std::fs::create_dir_all(f.root.join("corpus")).unwrap();
    let mut a = Request::new(
        "a",
        "POST",
        format!("{{{{base_url}}}}/corpus?k={{{{{key}}}}}&u=1"),
    );
    a.auth = Auth::Basic {
        username: "user".into(),
        password: format!("{{{{{key}}}}}"),
    };
    a.body = Body::Json {
        text: format!("{{\"k\": \"{{{{{key}}}}}\"}}"),
    };
    a.scripts.tests = script.clone();
    save_request(&f.root.join("corpus/a.req.toml"), &a).unwrap();
    let mut b = Request::new("b", "POST", "{{base_url}}/corpus");
    b.body = Body::FormUrlencoded {
        fields: vec![KeyValue::new("k", format!("{{{{{key}}}}}"))],
    };
    b.scripts.tests = script;
    save_request(&f.root.join("corpus/b.req.toml"), &b).unwrap();

    // POST sends need the person's allowance.
    let mut s = f.connect_writes(TestClient { elicit: None }).await;
    let mut outputs: Vec<(String, String)> = vec![];
    for p in ["corpus/a.req.toml", "corpus/b.req.toml"] {
        let (t, err) = s.call("run_request", json!({"path": p, "env": env})).await;
        assert!(!err, "{label}: {t}");
        outputs.push((format!("run_request {p}"), t.clone()));
        let v: serde_json::Value = serde_json::from_str(&t).unwrap();
        let id = v["response_id"].as_str().unwrap().to_owned();
        for (what, args) in [
            ("full", json!({"response_id": id})),
            ("headers", json!({"response_id": id, "headers": true})),
            ("grep", json!({"response_id": id, "grep": "k"})),
            ("jsonpath", json!({"response_id": id, "jsonpath": "$.k"})),
        ] {
            let (t, _) = s.call("get_response", args).await;
            outputs.push((format!("get_response {what} {p}"), t));
        }
    }
    let (t, _) = s
        .call("run_collection", json!({"folder": "corpus", "env": env}))
        .await;
    outputs.push(("run_collection".into(), t));
    let (t, _) = s.call("history", json!({})).await;
    outputs.push(("history".into(), t));

    // The secret really reached the server (the test is not vacuous).
    let reqs = f.api.received_requests().await.unwrap();
    let mut wire = vec![];
    let mut sent = false;
    for r in reqs.iter().filter(|r| r.url.path() == "/corpus") {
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
            v.as_bytes() == format!("Basic {}", b64(format!("user:{secret}").as_bytes())).as_bytes()
        });
        if let Some(v) = String::from_utf8_lossy(&r.body).strip_prefix("k=") {
            wire.push(v.to_owned());
        }
    }
    assert!(sent, "{label}: the secret was not sent");

    walk(f.dir.path(), &mut outputs);
    leaks(&outputs, &forms(secret, &wire))
        .into_iter()
        .map(|l| format!("[{label}] {l}"))
        .collect()
}

#[test]
fn b64_matches_rfc4648_vectors() {
    for (i, o) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(b64(i.as_bytes()), o);
    }
}

#[tokio::test]
async fn awkward_secrets_never_reach_the_model_or_disk() {
    let mut all = vec![];
    for (label, secret) in CORPUS {
        all.extend(run_case(label, secret).await);
    }
    assert!(all.is_empty(), "leaks:\n{}", all.join("\n"));
}
