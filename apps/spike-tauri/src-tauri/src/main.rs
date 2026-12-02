//! Rigel GUI spike: Tauri 2 shell. The webview owns rendering; Rust owns
//! HTTP (rigel-engine), pretty-printing, line indexing and the benchmark helpers.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use rigel_engine::HttpClient;
use rigel_engine::http::{prepare, script_view};
use rigel_model::{Auth, Item, Request, fs::load_collection};
use rigel_script::VariableScopes;
use serde::Serialize;
use sysinfo::{Pid, ProcessesToUpdate, System};
use tauri::{Manager, State, ipc::Response};

/// A response body held on the Rust side: pretty text plus line start offsets.
struct Doc {
    text: String,
    starts: Vec<u32>,
}

impl Doc {
    fn new(text: String) -> Self {
        let mut starts = Vec::with_capacity(text.len() / 24 + 1);
        starts.push(0u32);
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                starts.push((i + 1) as u32);
            }
        }
        Doc { text, starts }
    }
    fn lines(&self) -> usize {
        self.starts.len()
    }
}

struct AppState {
    started: Instant,
    baseline_webkit: HashSet<u32>,
    http: HttpClient,
    docs: RwLock<HashMap<u32, Arc<Doc>>>,
    pending_bench: Mutex<Option<String>>,
    sys: Mutex<System>,
    bench: bool,
}

#[derive(Serialize)]
struct TreeNode {
    kind: &'static str,
    name: String,
    method: String,
    url: String,
    children: Vec<TreeNode>,
}

fn node_from_items(items: &[Item]) -> Vec<TreeNode> {
    items
        .iter()
        .map(|i| match i {
            Item::Folder(f) => TreeNode {
                kind: "folder",
                name: f.name.clone(),
                method: String::new(),
                url: String::new(),
                children: node_from_items(&f.items),
            },
            Item::Request(r) => req_node(&r.request.name, &r.request.method, &r.request.url),
        })
        .collect()
}

fn req_node(name: &str, method: &str, url: &str) -> TreeNode {
    TreeNode {
        kind: "request",
        name: name.into(),
        method: method.into(),
        url: url.into(),
        children: vec![],
    }
}

fn folder(name: &str, children: Vec<TreeNode>) -> TreeNode {
    TreeNode {
        kind: "folder",
        name: name.into(),
        method: String::new(),
        url: String::new(),
        children,
    }
}

#[tauri::command]
fn load_tree() -> (String, Vec<TreeNode>) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../examples/spike-collection");
    if let Ok(c) = load_collection(&dir) {
        return (c.meta.name.clone(), node_from_items(&c.root.items));
    }
    (
        "Spike (in-memory)".into(),
        vec![
            folder(
                "Users",
                vec![
                    req_node("GET list", "GET", "https://httpbin.org/json"),
                    req_node("POST new", "POST", "https://httpbin.org/post"),
                ],
            ),
            folder(
                "Auth",
                vec![req_node("Login", "POST", "https://httpbin.org/anything/login")],
            ),
        ],
    )
}

#[derive(Serialize)]
struct SendResult {
    status: u16,
    status_text: String,
    size: usize,
    time_ms: u64,
    lines: usize,
    error: Option<String>,
}

fn pretty(bytes: &[u8]) -> String {
    // Stream-transcode (no intermediate Value tree): low peak memory, key order preserved.
    let mut out = Vec::with_capacity(bytes.len() * 2);
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let mut ser = serde_json::Serializer::pretty(&mut out);
    if serde_transcode::transcode(&mut de, &mut ser).is_ok() && de.end().is_ok() {
        String::from_utf8(out).unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned())
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn store_doc(state: &AppState, tab: u32, body: Vec<u8>) -> usize {
    let doc = Doc::new(pretty(&body));
    let n = doc.lines();
    if let Ok(mut m) = state.docs.write() {
        m.insert(tab, Arc::new(doc));
    }
    n
}

#[tauri::command]
async fn send_request(
    state: State<'_, Arc<AppState>>,
    tab: u32,
    method: String,
    url: String,
) -> Result<SendResult, String> {
    let st = state.inner().clone();
    let req = Request::new("adhoc", method, url);
    let view = script_view(&req);
    let prepared = prepare(
        &req,
        &view,
        &Auth::None,
        &VariableScopes::default(),
        std::path::Path::new("."),
    )
    .map_err(|e| e.to_string())?;
    match st.http.send(&prepared, &req.settings).await {
        Ok(resp) => {
            let size = resp.body.len();
            let body = resp.body.to_vec();
            let st2 = st.clone();
            // pretty-print and index off the async/UI threads
            let lines = tokio::task::spawn_blocking(move || store_doc(&st2, tab, body))
                .await
                .map_err(|e| e.to_string())?;
            Ok(SendResult {
                status: resp.status,
                status_text: resp.status_text,
                size,
                time_ms: resp.timing.total_ms,
                lines,
                error: None,
            })
        }
        Err(e) => Ok(SendResult {
            status: 0,
            status_text: String::new(),
            size: 0,
            time_ms: 0,
            lines: 0,
            error: Some(e.to_string()),
        }),
    }
}

/// Return lines [start, start+count) joined by '\n' as raw bytes (no JSON escaping).
#[tauri::command]
async fn get_lines(
    state: State<'_, Arc<AppState>>,
    tab: u32,
    start: usize,
    count: usize,
) -> Result<Response, String> {
    Ok(get_lines_inner(&state, tab, start, count))
}

fn get_lines_inner(state: &AppState, tab: u32, start: usize, count: usize) -> Response {
    let doc = state.docs.read().ok().and_then(|m| m.get(&tab).cloned());
    let Some(doc) = doc else {
        return Response::new(Vec::<u8>::new());
    };
    let n = doc.lines();
    if start >= n {
        return Response::new(Vec::<u8>::new());
    }
    let end = (start + count).min(n);
    let a = doc.starts[start] as usize;
    let mut b = if end < n {
        doc.starts[end] as usize
    } else {
        doc.text.len()
    };
    if b > a && doc.text.as_bytes()[b - 1] == b'\n' {
        b -= 1;
    }
    Response::new(doc.text.as_bytes()[a..b].to_vec())
}

#[tauri::command]
fn log(msg: String) {
    if std::env::var_os("RIGEL_LOG").is_some() {
        eprintln!("[js] {msg}");
    }
}

#[tauri::command]
fn is_bench(state: State<'_, Arc<AppState>>) -> bool {
    state.bench
}

#[tauri::command]
fn first_frame(state: State<'_, Arc<AppState>>) -> f64 {
    state.started.elapsed().as_secs_f64() * 1000.0
}

// ---------------------------------------------------------------- bench helpers

/// Deterministic compact JSON array of objects with nested fields.
fn gen_records(n: usize) -> String {
    let mut s = String::with_capacity(n * 420);
    s.push('[');
    let mut x: u64 = 0x9E3779B97F4A7C15;
    for i in 0..n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"id\":{i},\"uuid\":\"{:016x}-{:04x}\",\"name\":\"User {i}\",\"email\":\"user{i}@example.com\",\"active\":{},\"score\":{:.3},\
\"tags\":[\"alpha\",\"beta\",\"t{}\"],\"address\":{{\"street\":\"{} Main St\",\"city\":\"City{}\",\"geo\":{{\"lat\":{:.5},\"lng\":{:.5}}}}},\
\"history\":[{{\"ts\":{},\"event\":\"login\"}},{{\"ts\":{},\"event\":\"update\"}}]}}",
            x,
            x & 0xffff,
            i % 2 == 0,
            (x % 100000) as f64 / 1000.0,
            x % 97,
            x % 9999,
            x % 500,
            ((x >> 8) % 18000) as f64 / 100.0 - 90.0,
            ((x >> 20) % 36000) as f64 / 100.0 - 180.0,
            1_700_000_000 + (x % 1_000_000),
            1_700_000_000 + (x % 1_000_000) + 3600,
        ));
    }
    s.push(']');
    s
}

#[tauri::command]
async fn bench_generate(state: State<'_, Arc<AppState>>) -> Result<usize, String> {
    // calibrated so the pretty-printed document is ~50 MB
    let body = gen_records(98_000);
    let n = body.len();
    *state.pending_bench.lock().unwrap() = Some(body);
    Ok(n)
}

/// Ingest the generated body exactly like a response body: parse, pretty-print, index.
#[tauri::command]
async fn bench_load(state: State<'_, Arc<AppState>>, tab: u32) -> Result<(usize, usize), String> {
    let st = state.inner().clone();
    let body = st
        .pending_bench
        .lock()
        .map_err(|e| e.to_string())?
        .take()
        .ok_or("no body")?;
    tokio::task::spawn_blocking(move || {
        let doc = Doc::new(pretty(body.as_bytes()));
        let r = (doc.lines(), doc.text.len());
        if let Ok(mut m) = st.docs.write() {
            m.insert(tab, Arc::new(doc));
        }
        r
    })
    .await
    .map_err(|e| e.to_string())
}

fn is_webkit_name(n: &str) -> bool {
    n.contains("WebKit") || n.contains("WebContent")
}

/// App process + descendants + (macOS) WebKit XPC helpers spawned after launch.
fn tree_pids(sys: &System, me: u32, baseline: &HashSet<u32>) -> Vec<u32> {
    let mut set: HashSet<u32> = HashSet::new();
    set.insert(me);
    loop {
        let before = set.len();
        for (pid, p) in sys.processes() {
            if let Some(pp) = p.parent() {
                if set.contains(&pp.as_u32()) {
                    set.insert(pid.as_u32());
                }
            }
        }
        if set.len() == before {
            break;
        }
    }
    for (pid, p) in sys.processes() {
        let id = pid.as_u32();
        if !baseline.contains(&id) && is_webkit_name(&p.name().to_string_lossy()) {
            set.insert(id);
        }
    }
    set.into_iter().collect()
}

fn webkit_set(sys: &System) -> HashSet<u32> {
    sys.processes()
        .iter()
        .filter(|(_, p)| is_webkit_name(&p.name().to_string_lossy()))
        .map(|(pid, _)| pid.as_u32())
        .collect()
}

#[derive(Serialize)]
struct Mem {
    main_mb: f64,
    total_mb: f64,
    procs: Vec<(String, f64)>,
}

#[tauri::command]
async fn bench_mem(state: State<'_, Arc<AppState>>) -> Result<Mem, String> {
    let mut sys = state.sys.lock().unwrap();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let me = std::process::id();
    let pids = tree_pids(&sys, me, &state.baseline_webkit);
    let mut total = 0.0;
    let mut main = 0.0;
    let mut procs = vec![];
    for pid in pids {
        if let Some(p) = sys.process(Pid::from_u32(pid)) {
            let mb = p.memory() as f64 / 1048576.0;
            total += mb;
            if pid == me {
                main = mb;
            }
            procs.push((p.name().to_string_lossy().into_owned(), mb));
        }
    }
    Ok(Mem {
        main_mb: main,
        total_mb: total,
        procs,
    })
}

#[tauri::command]
async fn idle_begin(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let mut sys = state.sys.lock().unwrap();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    Ok(())
}

/// CPU% (100 = one full core) since `idle_begin`: (main only, whole tree).
#[tauri::command]
async fn idle_end(state: State<'_, Arc<AppState>>) -> Result<(f64, f64), String> {
    let mut sys = state.sys.lock().unwrap();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let me = std::process::id();
    let mut main = 0.0;
    let mut total = 0.0;
    for pid in tree_pids(&sys, me, &state.baseline_webkit) {
        if let Some(p) = sys.process(Pid::from_u32(pid)) {
            let c = p.cpu_usage() as f64;
            total += c;
            if pid == me {
                main = c;
            }
        }
    }
    Ok((main, total))
}

/// Tiny in-process HTTP/1.1 server returning a ~100 KB JSON body after a short delay.
async fn serve(listener: tokio::net::TcpListener) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let body = Arc::new(gen_records(250));
    loop {
        let Ok((mut sock, _)) = listener.accept().await else {
            continue;
        };
        let body = body.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            let mut got = Vec::new();
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => got.extend_from_slice(&buf[..n]),
                }
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(body.as_bytes()).await;
            let _ = sock.shutdown().await;
        });
    }
}

/// 20 concurrent requests per round through rigel-engine, several rounds. Returns ok count.
#[tauri::command]
async fn bench_requests(state: State<'_, Arc<AppState>>, rounds: usize) -> Result<usize, String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let server = tokio::spawn(serve(listener));
    let mut ok = 0;
    for _ in 0..rounds {
        let mut hs = vec![];
        for i in 0..20 {
            let http = state.http.clone();
            let req = Request::new("b", "GET", format!("http://127.0.0.1:{port}/r/{i}"));
            hs.push(tokio::spawn(async move {
                let view = script_view(&req);
                let p = prepare(
                    &req,
                    &view,
                    &Auth::None,
                    &VariableScopes::default(),
                    std::path::Path::new("."),
                )
                .map_err(|e| e.to_string())?;
                http.send(&p, &req.settings).await.map_err(|e| e.to_string())
            }));
        }
        for h in hs {
            if let Ok(Ok(r)) = h.await {
                if r.status == 200 {
                    ok += 1;
                }
            }
        }
    }
    server.abort();
    Ok(ok)
}

#[tauri::command]
fn bench_finish(json: String) {
    let exe_mb = std::env::current_exe()
        .and_then(std::fs::metadata)
        .map(|m| m.len() as f64 / 1048576.0)
        .unwrap_or(0.0);
    let json = json.replace("\"binary_mb\":0", &format!("\"binary_mb\":{exe_mb:.2}"));
    println!("{json}");
    std::process::exit(0);
}

fn main() {
    let started = Instant::now();
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let baseline_webkit = webkit_set(&sys);
    let bench = std::env::args().any(|a| a == "--bench");
    let state = Arc::new(AppState {
        started,
        baseline_webkit,
        http: HttpClient::default(),
        docs: RwLock::new(HashMap::new()),
        pending_bench: Mutex::new(None),
        sys: Mutex::new(sys),
        bench,
    });
    tauri::Builder::default()
        .manage(state)
        .setup(|app| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_focus();
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_tree,
            send_request,
            get_lines,
            log,
            is_bench,
            first_frame,
            bench_generate,
            bench_load,
            bench_mem,
            idle_begin,
            idle_end,
            bench_requests,
            bench_finish
        ])
        .run(tauri::generate_context!())
        .expect("tauri run");
}
