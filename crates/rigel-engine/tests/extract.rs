//! `[[extract]]` rules: login -> token extracted -> next request uses {{token}}.

use std::path::Path;

use rigel_engine::{RunOptions, Runner};
use rigel_model::fs::{load_collection, save_collection_meta, save_request};
use rigel_model::{
    Auth, CollectionMeta, Extract, ExtractFrom, KeyValue, Request, Script, ScriptLang,
};
use rigel_script::TestStatus;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection(dir: &Path, url: &str, with_rules: bool) -> rigel_model::Collection {
    save_collection_meta(
        dir,
        &CollectionMeta {
            git: Default::default(),
            network: Default::default(),
            name: "Extract".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Default::default(),
        },
    )
    .unwrap();
    let mut login = Request::new("Login", "POST", format!("{url}/login"));
    login.seq = 1;
    login.auth = Auth::None;
    if with_rules {
        login.extract = vec![
            Extract {
                name: "token".into(),
                from: ExtractFrom::Json,
                path: "data.token".into(),
            },
            Extract {
                name: "trace".into(),
                from: ExtractFrom::Header,
                path: "x-trace".into(),
            },
        ];
    }
    // The tests script already sees the extracted variable.
    login.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.test('token visible to tests', () => pm.expect(pm.environment.get('token')).to.equal('S3CRET'));".into(),
    });
    save_request(&dir.join("a.req.toml"), &login).unwrap();
    let mut me = Request::new("Me", "GET", format!("{url}/me"));
    me.seq = 2;
    me.auth = Auth::None;
    me.headers = vec![KeyValue::new("Authorization", "Bearer {{token}}")];
    save_request(&dir.join("b.req.toml"), &me).unwrap();
    load_collection(dir).unwrap()
}

async fn server() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-trace", "t-9")
                .set_body_string(r#"{"data":{"token":"S3CRET"}}"#),
        )
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/me"))
        .and(header("authorization", "Bearer S3CRET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/me"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&s)
        .await;
    s
}

#[tokio::test]
async fn extracted_token_is_used_by_the_next_request() {
    let s = server().await;
    let dir = project_dir();
    let c = collection(dir.path(), &s.uri(), true);
    let o = RunOptions {
        base_dir: dir.path().to_path_buf(),
        ..Default::default()
    };
    let sum = Runner::default().run(&c, &o, |_| {}).await;
    let me = sum.results.iter().find(|r| r.name == "Me").expect("Me ran");
    assert_eq!(me.status, Some(200), "{me:?}");
    assert_eq!(sum.variables.environment["token"], "S3CRET");
    assert_eq!(sum.variables.environment["trace"], "t-9");
    let login = sum.results.iter().find(|r| r.name == "Login").unwrap();
    assert!(login.tests.iter().all(|t| t.status == TestStatus::Passed));
}

#[tokio::test]
async fn without_rules_the_next_request_is_unauthorized() {
    let s = server().await;
    let dir = project_dir();
    let c = collection(dir.path(), &s.uri(), false);
    let o = RunOptions {
        base_dir: dir.path().to_path_buf(),
        ..Default::default()
    };
    let sum = Runner::default().run(&c, &o, |_| {}).await;
    let me = sum.results.iter().find(|r| r.name == "Me").unwrap();
    assert_eq!(me.status, Some(401));
}

fn first_request(dir: &Path) -> Request {
    let c = load_collection(dir).unwrap();
    c.flatten().first().expect("one request").1.request.clone()
}

#[test]
fn old_files_load_and_rules_round_trip() {
    let dir = project_dir();
    let p = dir.path().join("x.req.toml");
    save_collection_meta(
        dir.path(),
        &CollectionMeta {
            git: Default::default(),
            network: Default::default(),
            name: "C".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Default::default(),
        },
    )
    .unwrap();
    std::fs::write(&p, "name = \"Old\"\nmethod = \"GET\"\nurl = \"http://x\"\n").unwrap();
    let mut r = first_request(dir.path());
    assert!(r.extract.is_empty());
    r.extract = vec![Extract {
        name: "id".into(),
        from: ExtractFrom::Regex,
        path: "id=(\\d+)".into(),
    }];
    save_request(&p, &r).unwrap();
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(text.contains("[[extract]]"), "{text}");
    assert!(text.contains("from = \"regex\""), "{text}");
    assert_eq!(first_request(dir.path()).extract, r.extract);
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
