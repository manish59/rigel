//! Large responses spooled to disk (BUG-012): round trip, scripts reading a
//! spooled body, the script limit, live progress with the first page before
//! the body is complete, and cancel mid-download leaving no file behind.

use std::sync::Arc;
use std::time::Duration;

use rigel_engine::spool::{Progress, SpoolConfig, Transfer};
use rigel_engine::{HttpClient, SendOptions, send_one};
use rigel_model::{Collection, Request, Script, ScriptLang};
use rigel_script::{Engines, TestStatus};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn collection() -> Collection {
    use rigel_model::{Auth, CollectionMeta, Folder, Scripts};
    Collection {
        meta: CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "t".into(),
            format: rigel_model::FORMAT_VERSION,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
        root: Folder {
            name: "t".into(),
            seq: 0,
            path: String::new(),
            auth: Auth::None,
            scripts: Scripts::default(),
            items: vec![],
        },
        environments: vec![],
    }
}

fn big_json(items: usize) -> String {
    let rows: Vec<String> = (0..items)
        .map(|i| format!(r#"{{"id":{i},"name":"item-{i}"}}"#))
        .collect();
    format!(r#"{{"items":[{}]}}"#, rows.join(","))
}

fn spool_in(dir: &std::path::Path, threshold: u64) -> Transfer {
    Transfer {
        spool: Some(Arc::new(SpoolConfig {
            dir: dir.to_path_buf(),
            threshold,
        })),
        progress: Some(Progress::new()),
    }
}

type Sent = Option<Result<rigel_engine::SendOutcome, String>>;

/// Send `req` the way the desktop does: on a blocking thread (the pipeline is
/// not `Send`), inside `t`, cancelled when `cancel` fires (the future drops).
fn spawn_send(
    req: Request,
    t: Transfer,
    cancel: tokio::sync::oneshot::Receiver<()>,
) -> tokio::task::JoinHandle<Sent> {
    let rt = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        rt.block_on(async move {
            let col = collection();
            let engines = Arc::new(Engines::default());
            let opts = SendOptions::default();
            let client = HttpClient::new(None);
            let fut =
                rigel_engine::spool::scope(t, send_one(&client, &engines, &col, "", &req, &opts));
            tokio::select! {
                r = fut => Some(r.map_err(|e| e.to_string())),
                _ = cancel => None,
            }
        })
    })
}

async fn send(req: Request, t: Transfer) -> rigel_engine::SendOutcome {
    let (_keep, rx) = tokio::sync::oneshot::channel();
    spawn_send(req, t, rx).await.unwrap().unwrap().unwrap()
}

fn files_in(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |d| d.count())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spooled_body_round_trips_and_scripts_read_it() {
    let server = MockServer::start().await;
    let body = big_json(20_000);
    Mock::given(method("GET"))
        .and(path("/big"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/json")
                .set_body_string(body.clone()),
        )
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let mut req = Request::new("Big", "GET", format!("{}/big", server.uri()));
    req.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: r#"pm.test("json", () => pm.expect(pm.response.json().items.length).to.eql(20000));
                 pm.test("text", () => pm.expect(pm.response.text().length > 600000).to.eql(true));"#
            .into(),
    });
    let t = spool_in(dir.path(), 64 * 1024);
    let progress = t.progress.clone().unwrap();
    let out = send(req, t).await;
    let resp = out.response.unwrap();
    let spool = resp.spool.clone().expect("spooled");
    assert_eq!(resp.size, body.len() as u64);
    assert_eq!(spool.size(), body.len() as u64);
    // Only the first page is in memory.
    assert_eq!(resp.body.len(), rigel_engine::spool::PREVIEW_BYTES);
    assert_eq!(&resp.body[..], &body.as_bytes()[..resp.body.len()]);
    assert_eq!(std::fs::read(spool.path()).unwrap(), body.as_bytes());
    assert_eq!(out.result.size, body.len() as u64);
    assert!(
        out.result
            .tests
            .iter()
            .all(|t| t.status == TestStatus::Passed),
        "{:?}",
        out.result.tests
    );
    assert_eq!(out.result.tests.len(), 2);
    let snap = progress.snapshot();
    assert_eq!(snap.received, body.len() as u64);
    assert_eq!(snap.expected, Some(body.len() as u64));
    // Dropping the response deletes the file.
    let p = spool.path().to_owned();
    drop(resp);
    drop(spool);
    assert!(!p.exists());
    assert_eq!(files_in(dir.path()), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn small_bodies_and_unscoped_sends_stay_in_memory() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(10_000)))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let req = Request::new("S", "GET", server.uri());
    let below = send(req.clone(), spool_in(dir.path(), 1 << 20)).await;
    let r = below.response.unwrap();
    assert!(r.spool.is_none());
    assert_eq!(r.body.len(), 10_000);
    // No scope: the CLI and the runner keep bodies in memory whatever their size.
    let plain = send(req, Transfer::default()).await.response.unwrap();
    assert!(plain.spool.is_none());
    assert_eq!(plain.body.len(), 10_000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_above_the_script_limit_says_so() {
    // Exercise the limit on the handle directly (a 64 MB body is too slow for a test).
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("y".repeat(200_000)))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let req = Request::new("S", "GET", server.uri());
    let out = send(req, spool_in(dir.path(), 1024)).await;
    let spool = out.response.unwrap().spool.unwrap();
    let err = spool.read(100_000).await.unwrap_err();
    assert!(err.contains("limit for scripts"), "{err}");
    assert_eq!(spool.read(200_000).await.unwrap().len(), 200_000);
}

/// A server that sends headers and a first chunk, then waits for `go` before
/// the rest (a slow 30-minute download, compressed in time).
async fn slow_server(
    first: Vec<u8>,
    rest: Vec<u8>,
    go: tokio::sync::oneshot::Receiver<()>,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
            first.len() + rest.len()
        );
        sock.write_all(head.as_bytes()).await.unwrap();
        sock.write_all(&first).await.unwrap();
        sock.flush().await.unwrap();
        if go.await.is_ok() {
            let _ = sock.write_all(&rest).await;
        }
        let _ = sock.shutdown().await;
    });
    format!("http://{addr}/slow")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_page_is_available_before_the_body_is_complete() {
    let body = big_json(30_000).into_bytes();
    let (first, rest) = body.split_at(100 * 1024);
    let (go, wait) = tokio::sync::oneshot::channel();
    let url = slow_server(first.to_vec(), rest.to_vec(), wait).await;
    let dir = tempfile::tempdir().unwrap();
    let t = spool_in(dir.path(), 32 * 1024);
    let progress = t.progress.clone().unwrap();
    let req = Request::new("Slow", "GET", url);
    let (cancel, on_cancel) = tokio::sync::oneshot::channel::<()>();
    let task = spawn_send(req, t, on_cancel);
    // Headers and the first page arrive while the rest is still held back.
    let head = loop {
        assert!(!task.is_finished(), "the send ended early");
        if let Some(h) = progress.head()
            && h.first.len() >= rigel_engine::spool::PREVIEW_BYTES
        {
            break h;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert_eq!(head.status, 200);
    assert_eq!(&head.first[..], &body[..head.first.len()]);
    let snap = progress.snapshot();
    assert!(snap.has_head);
    assert!(snap.received < body.len() as u64, "{snap:?}");
    assert_eq!(snap.expected, Some(body.len() as u64));
    assert!(!task.is_finished());
    go.send(()).unwrap();
    let out = task.await.unwrap().unwrap().unwrap();
    drop(cancel);
    let r = out.response.unwrap();
    assert_eq!(r.size, body.len() as u64);
    assert_eq!(progress.snapshot().received, body.len() as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_mid_download_leaves_no_spool_file() {
    let body = vec![b'z'; 300 * 1024];
    let (first, rest) = body.split_at(200 * 1024);
    let (_go, wait) = tokio::sync::oneshot::channel::<()>();
    let url = slow_server(first.to_vec(), rest.to_vec(), wait).await;
    let dir = tempfile::tempdir().unwrap();
    let t = spool_in(dir.path(), 32 * 1024);
    let progress = t.progress.clone().unwrap();
    let req = Request::new("Slow", "GET", url);
    let (cancel, on_cancel) = tokio::sync::oneshot::channel::<()>();
    let task = spawn_send(req, t, on_cancel);
    while progress.snapshot().received < 200 * 1024 {
        assert!(!task.is_finished(), "the send ended early");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // The partial body is on disk while downloading...
    assert_eq!(files_in(dir.path()), 1);
    // ...and gone once the send is cancelled (the desktop drops the future).
    cancel.send(()).unwrap();
    assert!(task.await.unwrap().is_none());
    assert_eq!(files_in(dir.path()), 0);
}
