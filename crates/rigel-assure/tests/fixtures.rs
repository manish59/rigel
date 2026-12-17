//! Folder fixtures (ADR 0048): a declared mock starts for a run on loopback, a stateful fault
//! (`@1`) applies again after a reset or a restart, unknown keys and conflicts refuse the plan.
//! Loopback only; no other network.

use std::io::{Read, Write};
use std::path::Path;

use rigel_assure::fixtures::{FixtureSet, plan};

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A free loopback port (bound, then released).
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A project with a mock collection and a test collection whose `flow` folder starts it.
fn project(root: &Path, port: u16) -> std::path::PathBuf {
    write(root, "rigel-project.toml", "name = \"P\"\n");
    write(root, "environments/local.toml", "name = \"local\"\n");
    write(root, "mocks/api/rigel.toml", "name = \"Mock\"\n");
    write(
        root,
        "mocks/api/items.req.toml",
        "name = \"Items\"\nmethod = \"GET\"\nurl = \"{{base_url}}/items\"\n\n[[examples]]\nname = \"ok\"\nstatus = 200\nbody = '{\"items\": [1, 2]}'\ncontent_type = \"application/json\"\n",
    );
    write(root, "collections/t/rigel.toml", "name = \"T\"\n");
    write(
        root,
        "collections/t/flow/folder.toml",
        &format!(
            "name = \"Login flow\"\n\n[[fixtures]]\nkind = \"mock\"\nsource = \"mocks/api\"\nport = {port}\nfaults = [\"GET /items=status:429@1\"]\n"
        ),
    );
    write(
        root,
        "collections/t/flow/list.req.toml",
        "name = \"List\"\nmethod = \"GET\"\nurl = \"{{base_url}}/items\"\n",
    );
    root.join("collections/t")
}

/// Status code of `GET path` on the loopback port (a fresh connection each time).
async fn status(port: u16, path: &str) -> u16 {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out.split(' ').nth(1).unwrap_or("0").parse().unwrap_or(0)
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_mock_starts_resets_and_restarts_fresh() {
    let d = tempfile::tempdir().unwrap();
    let port = free_port();
    let coll = project(d.path(), port);

    // The folder's fixtures, and the same from the whole collection or an item path.
    let p = plan(&coll, Some("flow")).unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].folder, "flow");
    assert_eq!(plan(&coll, None).unwrap(), p);
    assert_eq!(plan(&coll, Some("flow/list.req.toml")).unwrap(), p);
    assert_eq!(plan(&coll, Some("Login flow")).unwrap(), p);

    let mut set = FixtureSet::start(&coll, p.clone()).await.unwrap();
    let info = set.describe();
    assert_eq!(info[0].address, format!("http://127.0.0.1:{port}"));
    assert!(info[0].line().contains("mock mocks/api"));
    assert_eq!(
        set.run_values(),
        vec![(
            "rigel_mock_base".to_owned(),
            format!("http://127.0.0.1:{port}")
        )]
    );
    // The throttle answers 429 once, then the saved example.
    assert_eq!(status(port, "/items").await, 429);
    assert_eq!(status(port, "/items").await, 200);
    // A reset brings the fault back without a restart.
    set.reset();
    assert_eq!(status(port, "/items").await, 429);
    assert_eq!(status(port, "/items").await, 200);
    set.stop().await;

    // Stopped: the port is free, and a new start is fresh again.
    let mut again = FixtureSet::start(&coll, p).await.unwrap();
    assert_eq!(status(port, "/items").await, 429);
    again.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_fixtures_refuse_the_plan_and_start_nothing() {
    let d = tempfile::tempdir().unwrap();
    let port = free_port();
    let coll = project(d.path(), port);
    // An unknown key (a program to run) is refused.
    write(
        d.path(),
        "collections/t/flow/folder.toml",
        &format!(
            "[[fixtures]]\nkind = \"mock\"\nsource = \"mocks/api\"\nport = {port}\ncommand = \"sh -c x\"\n"
        ),
    );
    let e = plan(&coll, None).unwrap_err();
    assert!(e.contains("unknown key `command`"), "{e}");
    // Not a known kind.
    write(
        d.path(),
        "collections/t/flow/folder.toml",
        "[[fixtures]]\nkind = \"program\"\n",
    );
    assert!(
        plan(&coll, None)
            .unwrap_err()
            .contains("unknown fixture kind")
    );
    // A source outside the project.
    write(
        d.path(),
        "collections/t/flow/folder.toml",
        &format!("[[fixtures]]\nkind = \"mock\"\nsource = \"../x\"\nport = {port}\n"),
    );
    assert!(
        plan(&coll, None)
            .unwrap_err()
            .contains("inside the project")
    );
    // Two different mocks on one port.
    write(
        d.path(),
        "collections/t/flow/folder.toml",
        &format!("[[fixtures]]\nkind = \"mock\"\nsource = \"mocks/api\"\nport = {port}\n"),
    );
    write(
        d.path(),
        "collections/t/other/folder.toml",
        &format!(
            "[[fixtures]]\nkind = \"mock\"\nsource = \"mocks/api\"\nport = {port}\nfaults = [\"*=drop\"]\n"
        ),
    );
    assert!(plan(&coll, None).unwrap_err().contains("both start"));
    // A folder without fixtures plans nothing, and an occupied port fails to start cleanly.
    std::fs::remove_file(d.path().join("collections/t/other/folder.toml")).unwrap();
    let busy = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    let e = FixtureSet::start(&coll, plan(&coll, None).unwrap())
        .await
        .unwrap_err();
    assert!(e.contains("cannot listen"), "{e}");
    drop(busy);
}

/// A protocol run starts the collection's fixtures, lists them as setup in the evidence, and
/// stops them after: the throttle's 429 is consumed by the step's retry-free first call, so
/// the step that expects it passes on every run (fresh state each time).
#[tokio::test(flavor = "multi_thread")]
async fn protocol_runs_start_fixtures_and_record_them_as_setup() {
    use rigel_assure::protocol::{ProtocolOptions, StepResult, run_protocol};
    let d = tempfile::tempdir().unwrap();
    let port = free_port();
    let root = d.path().join("proj");
    let _coll = project(&root, port);
    write(
        &root,
        "environments/local.toml",
        &format!(
            "name = \"local\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"http://127.0.0.1:{port}\"\n"
        ),
    );
    write(
        &root,
        "requirements.toml",
        "[[requirement]]\nid = \"REQ-1\"\ntext = \"The API throttles the first call.\"\nrisk = \"high\"\n",
    );
    write(
        &root,
        "collections/t/flow/list.req.toml",
        "name = \"List\"\nmethod = \"GET\"\nurl = \"{{base_url}}/items\"\n\n\
         [scripts.tests]\ncode = \"pm.test('throttled', () => pm.response.to.have.status(429));\"\n\n\
         [validation]\nverifies = [\"REQ-1\"]\nphase = \"OQ\"\nexpected = \"429 on the first call\"\n",
    );
    for _ in 0..2 {
        let mut o = ProtocolOptions::new(&root, "Ada Tester");
        o.trust = rigel_engine::Trust::Full;
        o.environment = Some("local".into());
        o.out = Some(d.path().join(format!("ev-{}", free_port())));
        let run = run_protocol(o).await.unwrap();
        let ev = &run.evidence;
        assert_eq!(ev.steps[0].result, StepResult::Pass, "{:?}", ev.steps[0]);
        let setup = &ev.setup[0];
        assert_eq!(setup.path, "collections/t/flow/folder.toml");
        assert!(
            setup.detail.contains("fixture mock mocks/api")
                && setup.detail.contains("stopped after the run"),
            "{setup:?}"
        );
    }
    // Stopped after the run: the port is free.
    std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
}

/// Status and body of `GET path` (a fresh connection).
async fn get(port: u16, path: &str) -> (u16, String) {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        let code = out.split(' ').nth(1).unwrap_or("0").parse().unwrap_or(0);
        let body = out.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
        (code, body)
    })
    .await
    .unwrap()
}

/// The ADR 0048 reference scenario's external system (examples/agent-parity/start) loads as a
/// fixture mock, pages by cursor and throttles once: the automated half of the release check.
#[tokio::test(flavor = "multi_thread")]
async fn agent_parity_reference_mock_serves_pages_and_throttles() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/agent-parity/start/mocks/runs-api");
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    write(root, "rigel-project.toml", "name = \"Runs\"\n");
    for e in std::fs::read_dir(&src).unwrap().flatten() {
        let text = std::fs::read_to_string(e.path()).unwrap();
        write(
            root,
            &format!("mocks/runs-api/{}", e.file_name().to_string_lossy()),
            &text,
        );
    }
    let port = free_port();
    write(root, "collections/v/rigel.toml", "name = \"v\"\n");
    write(
        root,
        "collections/v/oq/folder.toml",
        &format!(
            "[[fixtures]]\nkind = \"mock\"\nsource = \"mocks/runs-api\"\nport = {port}\nfaults = [\"GET /runs=status:429@1\"]\n"
        ),
    );
    let coll = root.join("collections/v");
    let mut set = FixtureSet::start(&coll, plan(&coll, Some("oq")).unwrap())
        .await
        .unwrap();
    assert_eq!(get(port, "/runs").await.0, 429);
    let (code, page1) = get(port, "/runs").await;
    assert_eq!(code, 200);
    assert!(
        page1.contains("\"continuationToken\": \"2026-12-03.1\""),
        "{page1}"
    );
    let (code, page2) = get(port, "/runs?continuationToken=2026-12-03.1").await;
    assert!(code == 200 && page2.contains("r-3"), "{page2}");
    let (code, one) = get(port, "/runs/r-1").await;
    assert!(code == 200 && one.contains("\"checks\": 12"), "{one}");
    assert_eq!(get(port, "/health").await.0, 200);
    set.stop().await;
    // The cursor the scenario uses is not a credential to the literal-secret check.
    assert!(rigel_secretscan_free("continuationToken", "2026-12-03.1"));
}

fn rigel_secretscan_free(key: &str, value: &str) -> bool {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "rigel-project.toml", "name = \"p\"\n");
    write(d.path(), "environments/local.toml", "name = \"local\"\n");
    write(d.path(), "collections/c/rigel.toml", "name = \"c\"\n");
    write(
        d.path(),
        "collections/c/x.req.toml",
        &format!(
            "name = \"x\"\nmethod = \"GET\"\nurl = \"http://h/runs\"\n\n[[params]]\nkey = \"{key}\"\nvalue = \"{value}\"\n"
        ),
    );
    let r = rigel_workspace::validate::validate(d.path());
    !r.problems.iter().any(|p| p.code == "secret")
}
