//! Run history against a real HTTP target: stored responses, masking, caps,
//! run-to-run diff with ignore rules, and baselines.

use std::path::Path;

use rigel_engine::run_store::responses::{
    ResponseMode, ResponseSettings, load_responses, responses_path,
};
use rigel_engine::run_store::{self, RunInfo, RunWriter, baseline, diff};
use rigel_engine::{RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{
    Auth, CollectionMeta, Environment, KeyValue, Request, Script, ScriptLang, Scripts, Variable,
};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SECRET: &str = "SUPERSECRET-KEY-98765";

fn write_collection(root: &Path, extra: &[(&str, &str)]) {
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "History".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    let mut users = Request::new("users", "GET", "{{base}}/users");
    users.seq = 1;
    users.headers = vec![KeyValue::new("X-Api-Key", "{{api_key}}")];
    save_request(&root.join("users.req.toml"), &users).unwrap();
    for (i, (name, p)) in extra.iter().enumerate() {
        let mut r = Request::new(*name, "GET", format!("{{{{base}}}}{p}"));
        r.seq = 2 + i as u32;
        if *name == "failing" {
            r.scripts.tests = Some(Script {
                lang: ScriptLang::Js,
                code: "pm.test('ok', () => pm.response.to.have.status(200));".into(),
            });
        }
        save_request(&root.join(format!("{name}.req.toml")), &r).unwrap();
    }
}

fn env(base: &str) -> Environment {
    Environment {
        color: Default::default(),
        name: "test".into(),
        variables: vec![
            Variable {
                key: "base".into(),
                value: base.into(),
                enabled: true,
                ..Default::default()
            },
            Variable {
                key: "api_key".into(),
                value: SECRET.into(),
                secret: true,
                enabled: true,
                ..Default::default()
            },
        ],
        hosts: Default::default(),
    }
}

async fn mount_users(server: &MockServer, second_name: &str, created: &str) {
    Mock::given(method("GET"))
        .and(path("/users"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("X-Echo-Key", SECRET)
                .insert_header("Set-Cookie", format!("sid={created}; Path=/").as_str())
                .insert_header("X-Request-Id", created)
                .set_body_json(json!({
                    "createdAt": created,
                    "echo": SECRET,
                    "items": [
                        {"id": 1, "name": "ada"},
                        {"id": 2, "name": second_name},
                    ],
                })),
        )
        .mount(server)
        .await;
}

async fn record(root: &Path, base: &str, settings: ResponseSettings) -> String {
    let collection = rigel_model::fs::load_collection(root).unwrap();
    let mut w = RunWriter::begin(root, Some("Smoke"), vec![]).unwrap();
    let opts = RunOptions {
        environment: Some(env(base)),
        base_dir: root.to_owned(),
        responses: w.response_sink(settings),
        ..Default::default()
    };
    let (summary, runtime) = Runner::default()
        .run_full(&collection, &opts, |r| w.push(r))
        .await;
    let info = RunInfo {
        config: Some(rigel_model::RunConfig::named("Smoke")),
        environment: opts.environment.clone(),
        source: "test".into(),
        secrets: runtime.secrets,
        ..RunInfo::default()
    };
    w.finish(&summary, &info).unwrap().id
}

/// Every file of a record, raw and (for `.zst`) decompressed.
fn record_text(root: &Path, id: &str) -> Vec<(String, Vec<u8>)> {
    let dir = run_store::runs_dir(root).join(id);
    let mut out = vec![];
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        let raw = std::fs::read(&p).unwrap();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if name.ends_with(".zst") {
            out.push((
                format!("{name} (decompressed)"),
                zstd::decode_all(raw.as_slice()).unwrap(),
            ));
        }
        out.push((name, raw));
    }
    out
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

#[tokio::test]
async fn two_runs_diff_ignore_rules_masking_and_baseline() {
    let server = MockServer::start().await;
    let dir = project_dir();
    let root = dir.path();
    write_collection(root, &[]);
    std::fs::create_dir_all(root.join("runs")).unwrap();
    std::fs::write(root.join("runs/diff.toml"), "ignore = [\"$.createdAt\"]\n").unwrap();

    mount_users(&server, "grace", "t1").await;
    let a = record(root, &server.uri(), ResponseSettings::default()).await;
    server.reset().await;
    mount_users(&server, "GRACE", "t2").await;
    let b = record(root, &server.uri(), ResponseSettings::default()).await;
    assert_ne!(a, b);

    // The secret (request header, echoed in a response header and the body)
    // never reaches disk, compressed or not.
    for id in [&a, &b] {
        for (name, bytes) in record_text(root, id) {
            assert!(
                !contains(&bytes, SECRET),
                "{name} of {id} leaked the secret"
            );
        }
    }
    let stored = load_responses(root, &b).unwrap();
    assert_eq!(stored.len(), 1);
    let r = &stored[0];
    assert_eq!(r.status, Some(200));
    assert!(r.stored);
    assert_eq!(r.header("x-echo-key"), Some("***"));
    assert_eq!(r.header("set-cookie"), Some("sid=***; Path=/"));
    assert!(r.body.as_deref().unwrap().contains("\"echo\":\"***\""));

    // The diff shows the changed field, not the ignored one or volatile headers.
    let d = diff::diff_runs(root, &a, &b).unwrap();
    assert_eq!(d.differing(), 1);
    let req = &d.requests[0];
    assert_eq!(req.key.path, "users.req.toml");
    assert!(req.headers.is_empty(), "{:?}", req.headers);
    let paths: Vec<_> = req.body.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, ["$.items[id=2].name"]);
    assert_eq!(req.body[0].old, Some(json!("grace")));
    assert_eq!(req.body[0].new, Some(json!("GRACE")));

    // Without the rule, createdAt shows up too.
    let d = diff::diff_runs_with(root, &a, &b, &Default::default()).unwrap();
    assert_eq!(d.requests[0].body.len(), 2);

    // Baseline: pin A; the next run is diffed against it on finish.
    assert!(baseline::baseline_for(root, Some("Smoke")).is_none());
    assert_eq!(baseline::pin_baseline(root, &a).unwrap(), "Smoke");
    assert_eq!(baseline::baseline_for(root, Some("Smoke")), Some(a.clone()));
    assert!(baseline::is_baseline(root, &a));
    let c = record(root, &server.uri(), ResponseSettings::default()).await;
    let check = run_store::read_baseline_check(root, &c).unwrap();
    assert_eq!(check.baseline, a);
    assert_eq!(check.differing, 1);
    let full = baseline::diff_against_baseline(root, &c).unwrap().unwrap();
    assert_eq!(full.differing(), 1);
    // Re-pinning moves the baseline; the same server state then matches.
    baseline::pin_baseline(root, &c).unwrap();
    let e = record(root, &server.uri(), ResponseSettings::default()).await;
    assert_eq!(
        run_store::read_baseline_check(root, &e).unwrap().differing,
        0
    );

    // Retention never prunes the pinned run.
    run_store::prune(
        root,
        run_store::Retention {
            keep_last: Some(1),
            max_age_days: None,
        },
        run_store::now_ms(),
    )
    .unwrap();
    let left = run_store::list_ids(root);
    assert!(left.contains(&c) && left.contains(&e), "{left:?}");
    assert!(baseline::unpin_baseline(root, Some("Smoke")).unwrap());
    assert!(baseline::baseline_for(root, Some("Smoke")).is_none());
}

#[tokio::test]
async fn caps_binary_and_failures_only() {
    let server = MockServer::start().await;
    mount_users(&server, "grace", "t1").await;
    Mock::given(method("GET"))
        .and(path("/big"))
        .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(3000)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/bin"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0u8, 159, 146, 150, 255]))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/fail"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;
    let dir = project_dir();
    let root = dir.path();
    write_collection(
        root,
        &[
            ("big", "/big"),
            ("bin", "/bin"),
            ("big2", "/big"),
            ("failing", "/fail"),
        ],
    );

    let settings = ResponseSettings {
        mode: ResponseMode::All,
        request_cap: 1000,
        run_cap: 1500,
    };
    let id = record(root, &server.uri(), settings).await;
    let stored = load_responses(root, &id).unwrap();
    let by = |p: &str| {
        stored
            .iter()
            .find(|r| r.path == format!("{p}.req.toml"))
            .unwrap()
    };
    // `users` (~120 bytes) fits; `big` is cut at the request cap.
    let big = by("big");
    assert!(big.truncated);
    assert_eq!(big.body.as_ref().unwrap().len(), 1000);
    assert_eq!(big.size, 3000);
    let bin = by("bin");
    assert!(bin.binary && bin.body.is_none() && bin.hash.is_some());
    assert_eq!(bin.size, 5);
    // The run cap is spent: later bodies keep only hash and size.
    let big2 = by("big2");
    assert!(big2.omitted && big2.body.is_none());
    assert_eq!(by("failing").body.as_deref(), Some("boom"));

    // Failures only: passing requests keep status but no headers or body.
    let settings = ResponseSettings {
        mode: ResponseMode::Failures,
        ..ResponseSettings::default()
    };
    let id = record(root, &server.uri(), settings).await;
    let stored = load_responses(root, &id).unwrap();
    let by = |p: &str| {
        stored
            .iter()
            .find(|r| r.path == format!("{p}.req.toml"))
            .unwrap()
    };
    assert!(!by("users").stored && by("users").headers.is_empty());
    assert_eq!(by("users").status, Some(200));
    assert!(by("failing").stored && by("failing").failed);

    // Off: no file at all, and diff explains why.
    let settings = ResponseSettings {
        mode: ResponseMode::Off,
        ..ResponseSettings::default()
    };
    let off = record(root, &server.uri(), settings).await;
    assert!(!responses_path(root, &off).exists());
    let err = diff::diff_runs(root, &id, &off).unwrap_err();
    assert!(err.to_string().contains("no stored responses"), "{err}");
    assert!(baseline::pin_baseline(root, &off).is_err());
}

/// A temporary folder that is a Rigel project (bare `rigel-project.toml`; ADR 0030), so
/// collections saved in it load.
fn project_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    rigel_model::project::save_project(
        dir.path(),
        &rigel_model::project::ProjectMeta {
            name: "t".into(),
            id: "t".into(),
            ..Default::default()
        },
    )
    .unwrap();
    dir
}
