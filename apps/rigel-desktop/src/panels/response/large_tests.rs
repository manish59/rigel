//! Large responses (BUG-012): mapped documents, first page then background
//! index, binary bodies, background tabs dropping their documents, and the
//! memory budget of repeated 30 MB sends through the desktop exec path.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use bytes::Bytes;
use gpui::TestAppContext;

use super::ResponseView;
use crate::exec::{Body, Resp, RespState};
use crate::json::{ByteSource, Doc, Mode};

fn resp(body: Body, ct: &str) -> Arc<Resp> {
    Arc::new(Resp {
        status: 200,
        status_text: "OK".into(),
        size: body.len() as u64,
        time_ms: 1,
        ready_doc: Default::default(),
        headers: vec![("content-type".into(), ct.into())],
        body,
        tests: vec![],
        console: vec![],
        visualizer: None,
        timeline: None,
        vars: None,
        sent: None,
    })
}

/// Minified JSON of about `bytes` bytes.
fn minified(bytes: usize) -> Vec<u8> {
    let mut s = String::from("{\"items\":[");
    let mut i = 0;
    while s.len() < bytes {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!("{{\"id\":{i},\"name\":\"item-{i}\"}}"));
        i += 1;
    }
    s.push_str("]}");
    s.into_bytes()
}

#[test]
fn large_documents_share_their_bytes_or_a_mapped_pretty_copy() {
    let scratch = tempfile::tempdir().unwrap();
    let done = AtomicU64::new(0);
    // Plain text: indexed where it is, never copied.
    let text: Arc<dyn ByteSource> = Arc::new(Bytes::from("a\nb\nc\n".repeat(1000)));
    let d = Doc::build_shared(text, Mode::Auto, scratch.path(), &done)
        .unwrap()
        .unwrap();
    assert!(d.text.is_shared());
    assert_eq!(d.line_count(), 3000);
    // Minified JSON: pretty-printed into a mapped scratch file, deleted with the doc.
    let src: Arc<dyn ByteSource> = Arc::new(Bytes::from(minified(200_000)));
    let d = Doc::build_shared(src.clone(), Mode::Json, scratch.path(), &done)
        .unwrap()
        .unwrap();
    assert!(d.text.is_shared() && d.is_json);
    assert_eq!(
        d.text.as_bytes(),
        &crate::json::prettify(src.bytes()).unwrap()[..]
    );
    assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 1);
    assert!(!d.find_all("item-4242", 10).is_empty());
    drop(d);
    assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 0);
    // Not UTF-8: no text document (shown as binary).
    let bin: Arc<dyn ByteSource> = Arc::new(Bytes::from_static(&[0x50, 0x4b, 0xff, 0xfe, 0]));
    assert!(
        Doc::build_shared(bin, Mode::Auto, scratch.path(), &done)
            .unwrap()
            .is_none()
    );
}

#[test]
fn first_page_of_a_cut_json_body_is_indented() {
    let body = minified(10_000);
    let d = Doc::build_preview(&body[..3001], true);
    assert!(d.is_json);
    assert!(d.line_count() > 50, "{}", d.line_count());
    assert!(d.line(0).starts_with('{'));
    // A multi-byte character cut at the end is dropped, not mangled.
    let d = Doc::build_preview("héllo wörld".as_bytes().split_at(9).0, false);
    assert_eq!(d.line(0), "héllo w");
}

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, true);
    });
}

fn wait_for(
    view: &gpui::Entity<ResponseView>,
    vcx: &mut gpui::VisualTestContext,
    f: impl Fn(&ResponseView) -> bool,
) {
    for _ in 0..500 {
        vcx.run_until_parked();
        if view.read_with(vcx, |v, _| f(v)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("timed out");
}

#[gpui::test]
async fn large_body_shows_a_first_page_then_the_whole_document(cx: &mut TestAppContext) {
    init(cx);
    let body = minified(3 * 1024 * 1024);
    let expect = crate::json::prettify(&body).unwrap();
    let r = resp(Body::from(Bytes::from(body)), "application/json");
    let (view, vcx) = cx.add_window_view(|_, _| ResponseView::new());
    view.update(vcx, |v, cx| v.set_state(RespState::Done(r), cx));
    // At once: a first page, padded to the estimated size, while indexing.
    view.read_with(vcx, |v, cx| {
        assert!(v.indexing.is_some());
        let pv = v.pretty.as_ref().unwrap().read(cx);
        assert!(pv.pending().is_some());
        assert!(pv.doc().line_count() > 100);
        assert!(
            pv.rows() > pv.doc().line_count() * 10,
            "scrollbar sized for the whole body"
        );
    });
    wait_for(&view, vcx, |v| v.doc.is_some());
    view.read_with(vcx, |v, cx| {
        let d = v.doc.as_ref().unwrap();
        assert!(
            d.text.is_shared(),
            "the pretty text is a mapped file, not memory"
        );
        assert_eq!(d.text.as_bytes(), &expect[..]);
        let pv = v.pretty.as_ref().unwrap().read(cx);
        assert!(pv.pending().is_none());
        assert_eq!(pv.doc().line_count(), d.line_count());
    });
}

#[gpui::test]
async fn background_tab_drops_its_document_and_rebuilds_when_shown(cx: &mut TestAppContext) {
    init(cx);
    let r = resp(
        Body::from(Bytes::from_static(br#"{"a": [1, 2, 3]}"#)),
        "application/json",
    );
    let (view, vcx) = cx.add_window_view(|_, _| ResponseView::new());
    view.update(vcx, |v, cx| v.set_state(RespState::Done(r.clone()), cx));
    view.read_with(vcx, |v, _| assert!(v.holds_documents()));
    let weak = view.read_with(vcx, |v, _| Arc::downgrade(v.doc.as_ref().unwrap()));
    view.update(vcx, |v, cx| v.set_visible(false, cx));
    vcx.run_until_parked();
    view.read_with(vcx, |v, _| {
        assert!(!v.holds_documents());
        // The response itself stays (status, headers, body handle).
        assert!(v.response().is_some());
    });
    // A background index job may still hold the document for a moment on a loaded
    // machine; it lets go when it finishes.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while weak.upgrade().is_some() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
        vcx.run_until_parked();
    }
    assert!(weak.upgrade().is_none(), "the document is freed");
    view.update(vcx, |v, cx| {
        v.set_visible(true, cx);
        v.ensure_doc(cx);
    });
    view.read_with(vcx, |v, _| {
        assert_eq!(v.doc.as_ref().unwrap().line_count(), 7);
    });
}

#[gpui::test]
async fn binary_body_is_never_decoded(cx: &mut TestAppContext) {
    init(cx);
    let mut zip = b"PK\x03\x04".to_vec();
    zip.extend((0..5000u32).map(|i| (i % 251) as u8));
    let r = resp(Body::from(Bytes::from(zip)), "application/zip");
    let (view, vcx) = cx.add_window_view(|_, _| ResponseView::new());
    view.update(vcx, |v, cx| v.set_state(RespState::Done(r), cx));
    vcx.run_until_parked();
    view.read_with(vcx, |v, _| {
        assert!(v.binary);
        assert!(!v.holds_documents());
    });
    // Raw does not decode it either.
    view.update(vcx, |v, cx| v.set_view(super::RView::Raw, cx));
    vcx.run_until_parked();
    view.read_with(vcx, |v, _| assert!(v.raw.is_none()));
}

/// Serves `size` bytes of minified JSON per request, generated as it is
/// sent (the server holds no body), slowed to `chunks` writes.
async fn json_server(size: usize) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // Fixed-width records so the length is known up front.
    let rec = |i: usize| format!("{{\"id\":{i:09},\"name\":\"item\"}}");
    let rec_len = rec(0).len();
    let n = (size - 12) / (rec_len + 1);
    let total = "{\"items\":[".len() + n * rec_len + (n - 1) + "]}".len();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let _ = sock.read(&mut buf).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {total}\r\nconnection: close\r\n\r\n{{\"items\":["
                );
                if sock.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                let mut chunk = String::with_capacity(70_000);
                for i in 0..n {
                    if i > 0 {
                        chunk.push(',');
                    }
                    chunk.push_str(&rec(i));
                    if chunk.len() >= 64 * 1024 {
                        if sock.write_all(chunk.as_bytes()).await.is_err() {
                            return;
                        }
                        chunk.clear();
                    }
                }
                chunk.push_str("]}");
                let _ = sock.write_all(chunk.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    format!("http://{addr}/big")
}

/// Bytes a response holds in memory (a mapped body holds none).
fn resp_heap(r: &Resp) -> u64 {
    let body = if r.body.is_mapped() { 0 } else { r.body.len() };
    let headers: usize = r.headers.iter().map(|(k, v)| k.len() + v.len()).sum();
    (body + headers) as u64
}

/// Bytes a document holds in memory (a mapped text holds none).
fn doc_heap(d: &Doc) -> u64 {
    let text = if d.text.is_shared() { 0 } else { d.text.len() };
    (text + d.starts.len() * 4) as u64
}

/// BUG-012 budget: 5 requests returning 30 MB each, sent 3 times through the
/// desktop exec path (spooling, network log, response view document of the
/// visible tab). Everything the app keeps afterwards must stay under 150 MB.
#[test]
fn five_30mb_responses_sent_three_times_stay_under_the_memory_budget() {
    const MB: u64 = 1024 * 1024;
    let spool = tempfile::tempdir().unwrap();
    crate::exec::set_spool(spool.path().to_path_buf(), crate::exec::SPOOL_THRESHOLD);
    let logdir = tempfile::tempdir().unwrap();
    let log = crate::panels::netlog::service::NetLog::open(
        logdir.path().join("netlog"),
        rigel_engine::netlog::store::Limits::default(),
    );
    let rt = crate::exec::runtime();
    let urls: Vec<String> = (0..5)
        .map(|_| rt.block_on(json_server(30 * MB as usize)))
        .collect();
    // The app's log is the process-wide sink (other tests send nothing large).
    let sink: Arc<dyn rigel_engine::netlog::Sink> = log.clone();
    rigel_engine::netlog::set_global_sink(Some(sink));
    let footprint_before = crate::sys::footprint_mb();
    let env = crate::exec::Env {
        client: rigel_engine::HttpClient::new(None),
        tokens: Default::default(),
        vars: Default::default(),
        base_dir: spool.path().to_path_buf(),
        inherited_auth: rigel_model::Auth::None,
        allowed_outside_files: Default::default(),
        collection: None,
        path: String::new(),
        run_scripts: true,
        trust: rigel_engine::Trust::Full,
        environment: None,
        guard: None,
        secret_resolver: None,
        capture: None,
        seed: None,
        netlog_key: None,
    };
    let mut tabs: Vec<Option<Arc<Resp>>> = vec![None; 5];
    for _round in 0..3 {
        for (i, url) in urls.iter().enumerate() {
            let req = rigel_model::Request::new("Big", "GET", url.clone());
            let mut env = env.clone();
            env.netlog_key = Some(format!("big-{i}"));
            let r = rt
                .block_on(crate::exec::execute_with(env, req, true, None))
                .unwrap_or_else(|f| panic!("{}", f.message));
            assert!(r.body.is_mapped(), "a 30 MB body is spooled");
            assert_eq!(r.size, r.body.len() as u64);
            assert!(r.size > 29 * MB);
            // The tab shows the new response; the old one (and its file) goes.
            tabs[i] = Some(Arc::new(r));
        }
    }
    // The visible tab indexes its body (mapped pretty copy + line index).
    let visible = tabs[4].clone().unwrap();
    let done = AtomicU64::new(0);
    let doc = Doc::build_shared(
        visible.body.source(),
        Mode::Json,
        &crate::exec::spool_dir(),
        &done,
    )
    .unwrap()
    .unwrap();
    let tabs_heap: u64 = tabs.iter().flatten().map(|r| resp_heap(r)).sum();
    let log_heap = log.memory_used();
    let retained = tabs_heap + log_heap + doc_heap(&doc);
    let footprint_after = crate::sys::footprint_mb();
    rigel_engine::netlog::set_global_sink(None);
    eprintln!(
        "BUG-012 budget: tabs {} KB, network log {} KB ({} entries), visible doc {} KB \
         ({} lines); retained {:.1} MB; footprint {:.0} -> {:.0} MB (whole test process)",
        tabs_heap / 1024,
        log_heap / 1024,
        log.with(|s| s.len()),
        doc_heap(&doc) / 1024,
        doc.line_count(),
        retained as f64 / MB as f64,
        footprint_before,
        footprint_after
    );
    assert!(retained < 150 * MB, "retained {retained} bytes");
    assert!(
        log_heap <= 24 * MB + 15 * 256 * 1024 * 2,
        "network log {log_heap}"
    );
    // Only the 5 live responses keep spool files (plus the visible pretty copy).
    let files = std::fs::read_dir(spool.path()).unwrap().count();
    assert_eq!(files, 6, "spool files");
    drop(doc);
    drop(visible);
    tabs.clear();
    assert_eq!(std::fs::read_dir(spool.path()).unwrap().count(), 0);
}
