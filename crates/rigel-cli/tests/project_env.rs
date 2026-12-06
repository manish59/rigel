//! ADR 0030 from the command line: `rigel env list/copy/use/check` and the selected
//! environment used by `rigel run` without `-e`.

use std::path::Path;
use std::process::{Command, Output};

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A project with `local` (selected; `base_url` = `base`) and `staging` environments and one
/// request that uses `base_url` and `tenant`, as `<tmp>/shop`.
fn fixture(base: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("shop");
    let w = |rel: &str, text: &str| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    w(
        "rigel-project.toml",
        "name = \"Shop\"\nid = \"shop-test\"\nenvironment = \"local\"\n",
    );
    w("rigel.toml", "name = \"Shop\"\nformat = 1\n");
    w(
        "environments/local.toml",
        &format!(
            "name = \"local\"\n[[variables]]\nkey = \"base_url\"\nvalue = \"{base}\"\n\
             [[variables]]\nkey = \"tenant\"\nvalue = \"t1\"\n"
        ),
    );
    w(
        "environments/staging.toml",
        "name = \"staging\"\ncolor = \"yellow\"\n[[variables]]\nkey = \"base_url\"\n\
         value = \"http://127.0.0.1:1\"\n[[variables]]\nkey = \"tenant\"\nvalue = \"t2\"\n",
    );
    w(
        "ping.req.toml",
        "name = \"ping\"\nmethod = \"GET\"\nurl = \"{{base_url}}/ping/{{tenant}}\"\n\
         [scripts.tests]\ncode = \"pm.test('ok', () => pm.response.to.have.status(200));\"\n",
    );
    (t, root)
}

fn rigel(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rigel"))
        .current_dir(dir)
        .args(args)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env_remove("HTTP_PROXY")
        .env_remove("http_proxy")
        .env("RIGEL_TRUST_FILE", dir.parent().unwrap().join("trust.toml"))
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn json(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("not JSON ({e}): {}", text(o)))
}

#[tokio::test(flavor = "multi_thread")]
async fn run_without_e_uses_the_selected_environment() {
    let server = MockServer::start().await;
    for tenant in ["t1", "t9"] {
        Mock::given(method("GET"))
            .and(path(format!("/ping/{tenant}")))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
    }
    let (_t, root) = fixture(&server.uri());
    let r = root.clone();
    let out = tokio::task::spawn_blocking(move || {
        let plain = rigel(&r, &["run", ".", "--trust", "--no-interactive"]);
        // `--env-var` replaces an environment value for the run.
        let over = rigel(
            &r,
            &[
                "run",
                ".",
                "--trust",
                "--no-interactive",
                "--env-var",
                "tenant=t9",
            ],
        );
        // `-e` picks another environment (staging is not reachable: the test fails).
        let staging = rigel(
            &r,
            &["run", ".", "--trust", "--no-interactive", "-e", "staging"],
        );
        (plain, over, staging)
    })
    .await
    .unwrap();
    assert_eq!(out.0.status.code(), Some(0), "{}", text(&out.0));
    assert_eq!(out.1.status.code(), Some(0), "{}", text(&out.1));
    assert_ne!(out.2.status.code(), Some(0), "{}", text(&out.2));
}

#[test]
fn a_folder_outside_a_project_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("loose");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("rigel.toml"), "name = \"Loose\"\nformat = 1\n").unwrap();
    let o = rigel(&root, &["run", ".", "--trust", "--no-interactive"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("rigel new project"), "{}", text(&o));
}

#[test]
fn env_list_copy_use_and_check() {
    let (_t, root) = fixture("http://127.0.0.1:1");

    let o = rigel(&root, &["--json", "env", "list"]);
    assert!(o.status.success(), "{}", text(&o));
    let rows = json(&o)["data"]["environments"].clone();
    let names: Vec<&str> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["local", "staging"]);
    assert_eq!(rows[0]["selected"], true);

    // Keys only: values blank, the new file in the shared folder.
    let o = rigel(&root, &["--json", "env", "copy", "staging", "qa"]);
    assert!(o.status.success(), "{}", text(&o));
    let qa = rigel_model::fs::load_environment(&root.join("environments/qa.toml")).unwrap();
    assert_eq!(qa.name, "qa");
    assert!(qa.variables.iter().all(|v| v.value.is_empty()));
    let o = rigel(&root, &["env", "copy", "staging", "qa"]);
    assert!(!o.status.success(), "an existing name is refused");

    let o = rigel(&root, &["env", "use", "qa"]);
    assert!(o.status.success(), "{}", text(&o));
    let meta = rigel_model::project::load_project(&root).unwrap();
    assert_eq!(meta.environment.as_deref(), Some("qa"));
    let o = rigel(&root, &["env", "use", "nope"]);
    assert!(!o.status.success());

    // The selected, empty `qa` misses base_url: exit 1, the key named.
    let o = rigel(&root, &["--json", "env", "check", "--no-keychain"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let doc = json(&o);
    assert_eq!(doc["data"]["environment"], "qa");
    let missing: Vec<&str> = doc["data"]["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect();
    assert!(missing.contains(&"base_url"), "{missing:?}");
    // `local` has every value the requests use.
    let o = rigel(&root, &["env", "check", "local", "--no-keychain"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
}
