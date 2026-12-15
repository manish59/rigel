//! Secret masking with awkward values (RIGEL-AUDIT-030), engine side: a run
//! record written by [`RunWriter`] with no caller-side masking (as the
//! desktop app writes it) never holds a secret in its raw form or any
//! encoding of it, in `summary.json`, the HTML and JUnit reports, the
//! snapshot or the stored responses.

use std::path::Path;

use base64::Engine as _;
use rigel_engine::run_store::responses::{ResponseSettings, secret_forms};
use rigel_engine::run_store::{self, RunInfo, RunWriter};
use rigel_engine::{RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{
    Auth, Body, CollectionMeta, Environment, KeyValue, Request, Script, ScriptLang, Scripts,
    Variable,
};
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

fn html(s: &str, apos: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', apos)
}

/// Forms checked independently of the masker's own list.
fn forms(secret: &str, wire: &[String]) -> Vec<(String, String)> {
    let mut out = vec![
        ("raw".to_owned(), secret.to_owned()),
        ("json".to_owned(), json_inner(secret)),
        ("pct".to_owned(), pct(secret, b"-_.~", "%20")),
        ("form".to_owned(), pct(secret, b"-_.*", "+")),
        (
            "encodeURIComponent".to_owned(),
            pct(secret, b"-_.!~*'()", "%20"),
        ),
        ("html".to_owned(), html(secret, "&#39;")),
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

fn project(root: &Path, base: &str) {
    rigel_model::project::save_project(
        root,
        &rigel_model::project::ProjectMeta {
            name: "t".into(),
            id: "t".into(),
            ..Default::default()
        },
    )
    .unwrap();
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "Corpus".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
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
    a.seq = 1;
    a.auth = Auth::Basic {
        username: "user".into(),
        password: "{{token}}".into(),
    };
    a.body = Body::Json {
        text: "{\"k\": \"{{token}}\"}".into(),
    };
    a.scripts.tests = script.clone();
    save_request(&root.join("a.req.toml"), &a).unwrap();
    let mut b = Request::new("b", "POST", format!("{base}/echo"));
    b.seq = 2;
    b.body = Body::FormUrlencoded {
        fields: vec![KeyValue::new("k", "{{token}}")],
    };
    b.scripts.tests = script;
    save_request(&root.join("b.req.toml"), &b).unwrap();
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
            ResponseTemplate::new(200)
                .insert_header("x-echo-url", r.url.as_str())
                .set_body_json(json!({
                    "url": r.url.as_str(),
                    "authorization": auth,
                    "k": k,
                    "body": String::from_utf8_lossy(&r.body),
                }))
        })
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project(root, &server.uri());
    let collection = rigel_model::fs::load_collection(root).unwrap();
    let env = Environment {
        color: Default::default(),
        name: "test".into(),
        variables: vec![Variable {
            key: "token".into(),
            value: secret.into(),
            secret: true,
            enabled: true,
            ..Default::default()
        }],
        hosts: Default::default(),
    };
    let mut w = RunWriter::begin(root, None, vec![]).unwrap();
    let opts = RunOptions {
        environment: Some(env),
        base_dir: root.to_owned(),
        responses: w.response_sink(ResponseSettings::default()),
        ..Default::default()
    };
    let (summary, runtime) = Runner::default()
        .run_full(&collection, &opts, |r| w.push(r))
        .await;
    let info = RunInfo {
        environment: opts.environment.clone(),
        source: "test".into(),
        secrets: runtime.secrets,
        ..RunInfo::default()
    };
    let id = w.finish(&summary, &info).unwrap().id;

    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 2, "{label}: both requests were sent");
    let mut wire = vec![];
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("user:{secret}"));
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
        sent |= r
            .headers
            .get("authorization")
            .is_some_and(|v| v.as_bytes() == format!("Basic {basic}").as_bytes());
        if let Some(v) = String::from_utf8_lossy(&r.body).strip_prefix("k=") {
            wire.push(v.to_owned());
        }
    }
    assert!(sent, "{label}: the secret was not sent");

    let mut outputs = vec![];
    let rec = run_store::runs_dir(root).join(&id);
    for e in std::fs::read_dir(&rec).unwrap() {
        let p = e.unwrap().path();
        let raw = std::fs::read(&p).unwrap();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let text = if name.ends_with(".zst") {
            zstd::decode_all(raw.as_slice()).unwrap()
        } else {
            raw
        };
        outputs.push((name, String::from_utf8_lossy(&text).into_owned()));
    }
    let summary_json = outputs
        .iter()
        .find(|(n, _)| n == "summary.json")
        .map(|(_, t)| t.clone())
        .unwrap();
    assert!(summary_json.contains("token is"), "{label}: scripts ran");
    // Decoded JSON strings too (a JSON-escaped form decodes to the raw one).
    for r in run_store::responses::load_responses(root, &id).unwrap() {
        outputs.push((format!("{} body", r.path), r.body.unwrap_or_default()));
    }
    let mut leaks = vec![];
    for (name, text) in &outputs {
        for (form, value) in forms(secret, &wire) {
            if value.len() >= 4 && text.contains(value.as_str()) {
                leaks.push(format!("[{label}] {name}: {form} form {value:?}"));
            }
        }
    }
    leaks
}

#[tokio::test]
async fn awkward_secrets_never_reach_a_run_record() {
    let mut all = vec![];
    for (label, secret) in CORPUS {
        all.extend(run_case(label, secret).await);
    }
    assert!(all.is_empty(), "leaks:\n{}", all.join("\n"));
}

/// The shared form list holds exactly what the `url` crate (and so the
/// engine and reqwest) puts in a URL query and path.
#[test]
fn shared_forms_cover_url_query_and_path_encoding() {
    for (_, secret) in CORPUS {
        let mut u = url::Url::parse("http://h/").unwrap();
        u.set_query(Some(&format!("k={secret}")));
        let q = u.query().unwrap().strip_prefix("k=").unwrap().to_owned();
        let forms = secret_forms(secret);
        assert!(
            forms.contains(&q),
            "{secret}: query form {q} not in {forms:?}"
        );
        if secret.contains('\\') {
            // In http URLs `\` is a path separator, not a character to encode.
            continue;
        }
        u.set_path(&format!("/{secret}"));
        let p = u.path().strip_prefix('/').unwrap().to_owned();
        assert!(
            forms.contains(&p),
            "{secret}: path form {p} not in {forms:?}"
        );
    }
}
