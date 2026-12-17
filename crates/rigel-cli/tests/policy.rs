//! `rigel run --policy`, `RIGEL_POLICY`, `.rigel/policy.toml` discovery and
//! `rigel policy check|explain`.

use std::path::Path;
use std::process::{Command, Output};

use rigel_model::fs::{save_collection_meta, save_environment, save_request};
use rigel_model::{Auth, CollectionMeta, Environment, Request, Scripts, Variable};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection(dir: &Path, base: &str) {
    save_collection_meta(
        dir,
        &CollectionMeta {
            git: Default::default(),
            network: Default::default(),
            name: "Gov".into(),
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
            name: "Test".into(),
            ..Default::default()
        },
    )
    .unwrap();
    save_request(
        &dir.join("read.req.toml"),
        &Request::new("read", "GET", "{{base}}/read"),
    )
    .unwrap();
    save_request(
        &dir.join("write.req.toml"),
        &Request::new("write", "POST", "{{base}}/write"),
    )
    .unwrap();
    for name in ["prod", "dev"] {
        save_environment(
            dir,
            &Environment {
                color: Default::default(),
                name: name.into(),
                variables: vec![Variable {
                    description: Default::default(),
                    key: "base".into(),
                    value: base.into(),
                    secret: false,
                    enabled: true,
                }],
                hosts: Default::default(),
            },
        )
        .unwrap();
    }
}

async fn rigel(args: Vec<String>, envs: Vec<(String, String)>) -> Output {
    tokio::task::spawn_blocking(move || {
        rigel_isolated()
            .args(&args)
            .env_remove("RIGEL_POLICY")
            .env_remove("RIGEL_TRUST_POLICY_FILES")
            .envs(envs)
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

fn run_args(dir: &Path, extra: &[&str]) -> Vec<String> {
    let mut a = vec![
        "run".to_owned(),
        dir.display().to_string(),
        "--no-interactive".into(),
        "-r".into(),
        "cli".into(),
    ];
    a.extend(extra.iter().map(|s| (*s).to_owned()));
    a
}

async fn server() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .mount(&s)
        .await;
    s
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const PROD_RO: &str =
    "version = 1\n[[rule]]\nid = \"prod-ro\"\nenvs = [\"prod\"]\nread_only = true\n";

#[tokio::test(flavor = "multi_thread")]
async fn policy_denies_the_run_before_anything_is_sent() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &s.uri());
    let pol = dir.path().join("org.toml");
    write(&pol, PROD_RO);

    let out = rigel(
        run_args(
            dir.path(),
            &["-e", "prod", "--policy", pol.to_str().unwrap()],
        ),
        vec![],
    )
    .await;
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "{err}");
    assert!(err.contains("policy refused this run"), "{err}");
    assert!(err.contains("write.req.toml"), "{err}");
    assert!(err.contains("[rule org/prod-ro]"), "{err}");
    assert!(
        s.received_requests().await.unwrap().is_empty(),
        "nothing may be sent when the run is refused"
    );

    // The same policy does not touch another environment.
    let out = rigel(
        run_args(
            dir.path(),
            &["-e", "dev", "--policy", pol.to_str().unwrap()],
        ),
        vec![],
    )
    .await;
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(s.received_requests().await.unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn rigel_policy_env_var_applies() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &s.uri());
    let pol = dir.path().join("org.toml");
    write(&pol, PROD_RO);
    let out = rigel(
        run_args(dir.path(), &["-e", "prod"]),
        vec![("RIGEL_POLICY".into(), pol.display().to_string())],
    )
    .await;
    assert_eq!(
        out.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(s.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn private_network_policy_blocks_resolved_hosts_and_json_reports_exit_code() {
    let s = server().await; // 127.0.0.1
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &s.uri());
    let pol = dir.path().join("np.toml");
    write(
        &pol,
        "version = 1\n[[rule]]\nid = \"np\"\nno_private_networks = true\n",
    );
    let mut args = run_args(
        dir.path(),
        &["-e", "dev", "--policy", pol.to_str().unwrap()],
    );
    args.push("--json".into());
    let out = rigel(args, vec![]).await;
    assert_eq!(out.status.code(), Some(4));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(v["exit_code"], 4);
    assert!(v["error"]["message"].as_str().unwrap().contains("org/np"));
    assert!(s.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn send_time_guard_blocks_hosts_that_were_unknown_at_preflight() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), "unused");
    // A script decides the host at run time, so only the guard can see it.
    let mut r = Request::new("dyn", "GET", "{{dyn}}/x");
    r.scripts.pre_request = Some(rigel_model::Script {
        lang: rigel_model::ScriptLang::Js,
        code: format!("pm.variables.set('dyn', '{}');", s.uri()),
    });
    std::fs::remove_file(dir.path().join("write.req.toml")).unwrap();
    std::fs::remove_file(dir.path().join("read.req.toml")).unwrap();
    save_request(&dir.path().join("dyn.req.toml"), &r).unwrap();
    let pol = dir.path().join("np.toml");
    write(
        &pol,
        "version = 1\n[[rule]]\nid = \"np\"\nno_private_networks = true\n",
    );
    let out = rigel(
        run_args(dir.path(), &["--policy", pol.to_str().unwrap()]),
        vec![],
    )
    .await;
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("org/np"), "{text}");
    assert!(s.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn collection_policy_needs_trust_and_can_be_forbidden() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &s.uri());
    write(
        &dir.path().join(".rigel/policy.toml"),
        "version = 1\n[[rule]]\nid = \"local-ro\"\nread_only = true\n",
    );
    // Not trusted: ignored (with a note), the run goes through.
    let out = rigel(run_args(dir.path(), &["-e", "dev"]), vec![]).await;
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("not trusted"));

    // Trusted: it applies and can only restrict.
    let out = rigel(
        run_args(dir.path(), &["-e", "dev", "--trust-policy-files"]),
        vec![],
    )
    .await;
    assert_eq!(out.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&out.stderr).contains("local/local-ro"));
    let hits = s.received_requests().await.unwrap().len();
    assert_eq!(hits, 2, "only the first (untrusted) run sent requests");

    // Via the environment variable.
    let out = rigel(
        run_args(dir.path(), &["-e", "dev"]),
        vec![("RIGEL_TRUST_POLICY_FILES".into(), "1".into())],
    )
    .await;
    assert_eq!(out.status.code(), Some(4));

    // An org policy can forbid collection policies even when trusted.
    let org = dir.path().join("org.toml");
    write(
        &org,
        "version = 1\n[discovery]\ncollection_policy = false\n",
    );
    let out = rigel(
        run_args(
            dir.path(),
            &[
                "-e",
                "dev",
                "--trust-policy-files",
                "--policy",
                org.to_str().unwrap(),
            ],
        ),
        vec![],
    )
    .await;
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("forbidden"));
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_check_validates() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("good.toml");
    write(&good, PROD_RO);
    let out = rigel(
        vec!["policy".into(), "check".into(), good.display().to_string()],
        vec![],
    )
    .await;
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("ok (1 rule(s))"));

    for (name, text) in [
        ("v2.toml", "version = 2\n"),
        ("noversion.toml", "[[rule]]\nid=\"a\"\nconfirm=true\n"),
        (
            "noeffect.toml",
            "version = 1\n[[rule]]\nid=\"a\"\nenvs=[\"x\"]\n",
        ),
        (
            "typo.toml",
            "version = 1\n[[rule]]\nid=\"a\"\nconfirm=true\nrequire_tsl=true\n",
        ),
        (
            "cidr.toml",
            "version = 1\n[[rule]]\nid=\"a\"\ndeny_cidrs=[\"10.0.0.0/99\"]\n",
        ),
    ] {
        let f = dir.path().join(name);
        write(&f, text);
        let out = rigel(
            vec!["policy".into(), "check".into(), f.display().to_string()],
            vec![],
        )
        .await;
        assert_eq!(
            out.status.code(),
            Some(4),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_explain_lists_what_would_be_blocked() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &s.uri());
    let pol = dir.path().join("org.toml");
    write(
        &pol,
        &format!(
            "{PROD_RO}[[rule]]\nid = \"limits\"\nmax_timeout_ms = 3000\nrequire_openapi_validation = true\n"
        ),
    );
    let explain = |env: &str| {
        vec![
            "policy".to_owned(),
            "explain".into(),
            dir.path().display().to_string(),
            "--env".into(),
            env.into(),
            "--policy".into(),
            pol.display().to_string(),
        ]
    };
    let out = rigel(explain("prod"), vec![]).await;
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("BLOCK write.req.toml"), "{text}");
    assert!(text.contains("1 blocked"), "{text}");
    assert!(!text.contains("read.req.toml:"), "{text}");

    let out = rigel(explain("dev"), vec![]).await;
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("nothing would be blocked"), "{text}");
    assert!(text.contains("at most 3000 ms"), "{text}");
    assert!(text.contains("OpenAPI"), "{text}");
    assert!(
        s.received_requests().await.unwrap().is_empty(),
        "explain never sends"
    );
}

/// ADR 0047: under a production `read_only` rule a GraphQL query and a declared search POST
/// run, are reported as reads, and `policy check` / `explain` show the entry and the reasons.
#[tokio::test(flavor = "multi_thread")]
async fn reads_sent_as_post_pass_read_only() {
    let s = server().await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &s.uri());
    std::fs::remove_file(dir.path().join("write.req.toml")).unwrap();
    let mut gql = Request::new("gql", "POST", "{{base}}/graphql");
    gql.body = rigel_model::Body::Graphql {
        query: "query { viewer { id } }".into(),
        variables: None,
    };
    save_request(&dir.path().join("gql.req.toml"), &gql).unwrap();
    let mut search = Request::new("search", "POST", "{{base}}/logs/_search");
    search.body = rigel_model::Body::Json {
        text: "{\"query\": {\"match_all\": {}}}".into(),
    };
    save_request(&dir.path().join("search.req.toml"), &search).unwrap();
    let pol = dir.path().join("org.toml");
    write(
        &pol,
        &format!(
            "{PROD_RO}[[read_requests]]\nid = \"es-search\"\nmethods = [\"POST\"]\n\
             hosts = [\"127.0.0.1\"]\npaths = [\"/*/_search\"]\n"
        ),
    );
    let out = rigel(
        vec!["policy".into(), "check".into(), pol.display().to_string()],
        vec![],
    )
    .await;
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("1 read request(s)"), "{text}");
    assert!(text.contains("read request org/es-search"), "{text}");

    let explain = vec![
        "policy".to_owned(),
        "explain".into(),
        dir.path().display().to_string(),
        "--env".into(),
        "prod".into(),
        "--policy".into(),
        pol.display().to_string(),
    ];
    let out = rigel(explain, vec![]).await;
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(
        text.contains("READ gql.req.toml: allowed as a read (graphql:query)"),
        "{text}"
    );
    assert!(text.contains("(policy:org/es-search)"), "{text}");

    let out = rigel(
        run_args(
            dir.path(),
            &["-e", "prod", "--policy", pol.to_str().unwrap()],
        ),
        vec![],
    )
    .await;
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("allowed as reads"), "{err}");
    assert!(err.contains("graphql:query x1"), "{err}");
    assert!(err.contains("policy:org/es-search x1"), "{err}");
    assert_eq!(s.received_requests().await.unwrap().len(), 3);
}

/// `rigel` with config, data and cache directories of this test process only, so tests never
/// write to the developer's trust store, history or vault (RIGEL-AUDIT-053).
fn rigel_isolated() -> Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"));
    c
}
