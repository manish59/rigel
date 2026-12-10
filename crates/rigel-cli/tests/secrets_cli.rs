//! `rigel run` / `rigel secrets` with external references (via the `env://` provider, so
//! no network is needed): values reach the request but never the console or reports.

use std::path::Path;
use std::process::Command;

use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{
    Auth, CollectionMeta, Environment, Request, Script, ScriptLang, Scripts, Variable,
};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const VALUE: &str = "tok-env-9f8e7d6c";

fn collection(dir: &Path, base: &str, reference: &str) {
    save_collection_meta(
        dir,
        &CollectionMeta {
            git: Default::default(),
            network: Default::default(),
            name: "Refs".into(),
            format: 1,
            description: None,
            auth: Auth::Bearer {
                token: "{{token}}".into(),
            },
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    rigel_model::project::save_project(
        dir,
        &rigel_model::project::ProjectMeta {
            name: "Test".into(),
            environment: Some("refs".into()),
            ..Default::default()
        },
    )
    .unwrap();
    rigel_model::fs::save_environment(
        dir,
        &Environment {
            name: "refs".into(),
            color: None,
            variables: vec![Variable {
                description: Default::default(),
                key: "token".into(),
                value: String::new(),
                secret: true,
                enabled: true,
                ..Default::default()
            }],
            hosts: Default::default(),
        },
    )
    .unwrap();
    // Saving blanks secret values; references are written the way a user would.
    let f = dir.join("environments/refs.toml");
    let t = std::fs::read_to_string(&f).unwrap();
    assert!(t.contains("value = \"\""), "{t}");
    std::fs::write(
        &f,
        t.replace("value = \"\"", &format!("value = \"{reference}\"")),
    )
    .unwrap();

    let mut r = Request::new("me", "GET", format!("{base}/me"));
    r.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: "console.log('token is ' + pm.variables.get('token'));\n\
               pm.test('leaky ' + pm.variables.get('token'), () => { throw new Error('boom ' + pm.variables.get('token')); });"
            .into(),
    });
    save_request(&dir.join("me.req.toml"), &r).unwrap();
}

async fn rigel(args: Vec<String>, envs: Vec<(&'static str, &'static str)>) -> std::process::Output {
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_rigel"))
            .args(&args)
            .envs(envs)
            .output()
            .unwrap()
    })
    .await
    .unwrap()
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

fn s(x: &str) -> String {
    x.to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn run_resolves_and_masks_console_and_reports() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/me"))
        .and(header("authorization", format!("Bearer {VALUE}").as_str()))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &server.uri(), "env://RIGEL_CLI_TEST_TOKEN");
    let report = dir.path().join("report.json");
    let out = rigel(
        vec![
            s("run"),
            dir.path().display().to_string(),
            s("--no-interactive"),
            s("--trust"),
            s("-r"),
            s("cli"),
            s("-r"),
            s("json"),
            s("-r"),
            s("markdown"),
            s("-r"),
            s("html"),
            s("--history"),
            s("--report-json"),
            report.display().to_string(),
            s("--report-markdown"),
            dir.path().join("r.md").display().to_string(),
            s("--report-html"),
            dir.path().join("r.html").display().to_string(),
            s("-v"),
        ],
        vec![("RIGEL_CLI_TEST_TOKEN", VALUE)],
    )
    .await;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("token is"),
        "console line kept:\n{stdout}\n{stderr}"
    );
    let mut hist = String::new();
    for e in walk(&dir.path().join(".rigel")) {
        hist.push_str(&String::from_utf8_lossy(&std::fs::read(e).unwrap()));
    }
    assert!(!hist.is_empty(), "history was recorded");
    assert!(!hist.contains(VALUE), "history leaked the secret");
    for (name, text) in [
        ("stdout", stdout.to_string()),
        ("stderr", stderr.to_string()),
        ("json", std::fs::read_to_string(&report).unwrap()),
        (
            "md",
            std::fs::read_to_string(dir.path().join("r.md")).unwrap(),
        ),
        (
            "html",
            std::fs::read_to_string(dir.path().join("r.html")).unwrap(),
        ),
    ] {
        assert!(!text.contains(VALUE), "{name} leaked the secret:\n{text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn run_failure_names_the_reference_not_a_value() {
    let dir = tempfile::tempdir().unwrap();
    collection(
        dir.path(),
        "http://127.0.0.1:1",
        "env://RIGEL_CLI_TEST_UNSET_X",
    );
    let out = rigel(
        vec![
            s("run"),
            dir.path().display().to_string(),
            s("--no-interactive"),
        ],
        vec![],
    )
    .await;
    assert!(!out.status.success());
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("env://RIGEL_CLI_TEST_UNSET_X"), "{all}");
}

#[tokio::test(flavor = "multi_thread")]
async fn secrets_get_masks_and_check_verifies() {
    let out = rigel(
        vec![s("secrets"), s("get"), s("env://RIGEL_CLI_TEST_TOKEN")],
        vec![("RIGEL_CLI_TEST_TOKEN", VALUE)],
    )
    .await;
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("[REDACTED]") && !text.contains(VALUE),
        "{text}"
    );
    // --reveal refuses to print outside a terminal.
    let out = rigel(
        vec![
            s("secrets"),
            s("get"),
            s("env://RIGEL_CLI_TEST_TOKEN"),
            s("--reveal"),
        ],
        vec![("RIGEL_CLI_TEST_TOKEN", VALUE)],
    )
    .await;
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains(VALUE));

    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), "http://x", "env://RIGEL_CLI_TEST_TOKEN");
    let dir_s = dir.path().display().to_string();
    let ok = rigel(
        vec![s("secrets"), s("check"), dir_s.clone()],
        vec![("RIGEL_CLI_TEST_TOKEN", VALUE)],
    )
    .await;
    let t = String::from_utf8_lossy(&ok.stdout);
    assert!(
        ok.status.success() && t.contains("ok") && !t.contains(VALUE),
        "{t}"
    );
    let bad = rigel(vec![s("secrets"), s("check"), dir_s], vec![]).await;
    let t = String::from_utf8_lossy(&bad.stdout);
    assert!(!bad.status.success() && t.contains("FAIL"), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn untrusted_run_refuses_references() {
    let dir = tempfile::tempdir().unwrap();
    collection(
        dir.path(),
        "http://127.0.0.1:1",
        "env://RIGEL_CLI_TEST_TOKEN",
    );
    let out = rigel(
        vec![
            s("run"),
            dir.path().display().to_string(),
            s("--no-interactive"),
        ],
        vec![
            ("RIGEL_CLI_TEST_TOKEN", VALUE),
            ("RIGEL_TRUST_FILE", "/nonexistent/rigel-trust"),
        ],
    )
    .await;
    assert!(!out.status.success());
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("not trusted") && !all.contains(VALUE), "{all}");
}

#[tokio::test(flavor = "multi_thread")]
async fn send_resolves_references_masks_output_and_refuses_untrusted() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/me"))
        .and(header("authorization", format!("Bearer {VALUE}").as_str()))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-echo", VALUE)
                .set_body_string(format!("{{\"echo\":\"{VALUE}\"}}")),
        )
        .expect(2)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    collection(dir.path(), &server.uri(), "env://RIGEL_CLI_TEST_TOKEN");
    let f = dir.path().join("me.req.toml").display().to_string();
    let env = vec![("RIGEL_CLI_TEST_TOKEN", VALUE)];

    // Trusted, no scripts: the reference resolves (the mock only matches the real value).
    let out = rigel(
        vec![
            s("send"),
            f.clone(),
            s("--trust"),
            s("--no-scripts"),
            s("--verbose"),
            s("--json"),
        ],
        env.clone(),
    )
    .await;
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{all}");
    assert!(all.contains("\"status\": 200"), "{all}");
    assert!(!all.contains(VALUE), "send leaked the secret:\n{all}");

    // Plain (non-JSON) output masks body and headers too.
    let out = rigel(
        vec![
            s("send"),
            f.clone(),
            s("--trust"),
            s("--no-scripts"),
            s("--verbose"),
        ],
        env.clone(),
    )
    .await;
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{all}");
    assert!(!all.contains(VALUE), "send leaked the secret:\n{all}");
    assert!(all.contains("x-echo"), "{all}");

    // Untrusted collection: references are not fetched; the send is refused.
    let out = rigel(vec![s("send"), f, s("--no-interactive")], env).await;
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains(VALUE));
}

/// A plain `secret = true` variable (no vault reference), filled from `RIGEL_SECRET_<KEY>`,
/// is masked in the console and every report too, not only resolved references.
#[tokio::test(flavor = "multi_thread")]
async fn plain_secret_variables_are_masked_in_console_and_reports() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/me"))
        .and(header("authorization", format!("Bearer {VALUE}").as_str()))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    // An empty reference keeps the saved value blank: the value comes from the environment.
    collection(dir.path(), &server.uri(), "");
    let report = |n: &str| dir.path().join(n).display().to_string();
    let out = rigel(
        vec![
            s("run"),
            dir.path().display().to_string(),
            s("--no-interactive"),
            s("--trust"),
            s("-r"),
            s("cli"),
            s("-r"),
            s("json"),
            s("-r"),
            s("junit"),
            s("-r"),
            s("markdown"),
            s("-r"),
            s("html"),
            s("--report-json"),
            report("r.json"),
            s("--report-junit"),
            report("r.xml"),
            s("--report-markdown"),
            report("r.md"),
            s("--report-html"),
            report("r.html"),
            s("-v"),
        ],
        vec![("RIGEL_SECRET_TOKEN", VALUE)],
    )
    .await;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stdout.contains("token is"),
        "console line kept:\n{stdout}\n{stderr}"
    );
    let mut outputs = vec![("stdout", stdout), ("stderr", stderr)];
    for n in ["r.json", "r.xml", "r.md", "r.html"] {
        outputs.push((n, std::fs::read_to_string(report(n)).unwrap()));
    }
    for (name, text) in outputs {
        assert!(!text.contains(VALUE), "{name} leaked the secret:\n{text}");
    }
}
