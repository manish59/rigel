//! Budget benchmark. Run with:
//! `cargo test -p rigel-workspace --release --test bench_fast_open -- --ignored --nocapture`

mod common;

use std::time::{Duration, Instant};

use rigel_model::fs::load_collection;
use rigel_workspace::*;
use tempfile::tempdir;

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

fn time<T>(runs: usize, mut f: impl FnMut() -> T) -> Duration {
    let samples: Vec<Duration> = (0..runs)
        .map(|_| {
            let t = Instant::now();
            std::hint::black_box(f());
            t.elapsed()
        })
        .collect();
    median(samples)
}

fn row(name: &str, budget_ms: f64, got: Duration) {
    let ms = got.as_secs_f64() * 1e3;
    let verdict = if ms < budget_ms { "ok" } else { "MISSED" };
    println!("| {name:<52} | < {budget_ms:>5.0} ms | {ms:>8.2} ms | {verdict} |");
}

#[test]
#[ignore]
fn fast_open_budgets() {
    let ws = tempdir().unwrap();
    let state = tempdir().unwrap();
    let root = ws.path();
    common::generate(root, 100, 100);

    // Warm the page cache.
    let reference = load_collection(root).unwrap();
    let seq = time(5, || load_collection(root).unwrap());
    let par = time(9, || load_collection_parallel(root).unwrap());
    assert_eq!(reference, load_collection_parallel(root).unwrap());

    let cache = state.path().join("cache");
    let nocache = root.join("rigel.toml").join("x"); // unwritable: isolates the scan from the fsync
    let build = time(9, || WorkspaceIndex::open(root, &nocache).unwrap());
    let (built, _) = WorkspaceIndex::open(root, &cache).unwrap();
    let idx_save = time(5, || built.save(&cache).unwrap());
    let idx_load = time(15, || {
        let (i, f) = WorkspaceIndex::open(root, &cache).unwrap();
        assert_eq!(f, Freshness::Cached);
        i
    });
    let reval = time(9, || {
        let (_, d) = built.revalidate(root).unwrap();
        assert_eq!(d.parsed, 0);
        d
    });

    // Session: 50 tabs, a third of them with drafts; 3 of them with responses.
    let responses = ResponseCache::new(state.path().join("responses"), 1 << 30);
    let big_body: Vec<u8> = (0..50 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let big_ref = responses
        .put(
            &ResponseMeta {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                elapsed_us: 1000,
                size: 0,
            },
            &big_body,
        )
        .unwrap();
    let reqs = built.requests();
    let tabs: Vec<TabState> = (0..50)
        .map(|i| {
            let path = reqs[i * 97].path.clone();
            TabState {
                draft: (i % 3 == 0).then(|| common::realistic_request(1, i)),
                request_path: Some(path),
                collection: 0,
                file_hash: None,
                scroll: (0.0, i as f32),
                response: (i < 3).then(|| big_ref.clone()),
            }
        })
        .collect();
    let session = SessionState {
        collections: vec![root.to_owned()],
        tabs,
        active: Some(7),
        ..SessionState::default()
    };
    let spath = state.path().join("session.bin");
    save_session(&spath, &session).unwrap();
    let restore = time(25, || load_session(&spath));
    assert_eq!(load_session(&spath), session);

    // Open a restored tab with a 50 MB cached response.
    let tab_path = root.join(session.tabs[0].request_path.clone().unwrap());
    let open_tab = time(25, || {
        let r = load_request(&tab_path).unwrap();
        let resp = responses.get(&big_ref).unwrap();
        assert_eq!(resp.body().len(), big_body.len());
        // Touch the first page, as a viewer would.
        std::hint::black_box((r, resp.body()[0]))
    });

    // Whole startup path: index (cached) + session restore + active tab.
    let startup = time(15, || {
        let (i, _) = WorkspaceIndex::open(root, &cache).unwrap();
        let s = load_session(&spath);
        let r = load_request(&tab_path).unwrap();
        let resp = responses.get(&big_ref).unwrap();
        std::hint::black_box((i, s, r, resp.body()[0]))
    });

    println!("\n10,000 requests / 100 folders, 50 tabs, warm cache, median runs");
    println!(
        "| {:<52} | {:>10} | {:>11} |    |",
        "Operation", "Budget", "Measured"
    );
    row("sequential load_collection (reference)", f64::INFINITY, seq);
    row("full parallel parse, no index", 100.0, par);
    row(
        "index build from scratch (parallel scan, no cache)",
        f64::INFINITY,
        build,
    );
    row(
        "  of which: index serialize + atomic write",
        f64::INFINITY,
        idx_save,
    );
    row("workspace index load (warm)", 20.0, idx_load);
    row("background re-validation of 10k files", 150.0, reval);
    row("restore session state (50 tabs)", 10.0, restore);
    row(
        "open restored tab (parse + map 50 MB response)",
        5.0,
        open_tab,
    );
    row("app open: index + session + active tab", 150.0, startup);
    let size = std::fs::read_dir(&cache)
        .unwrap()
        .flatten()
        .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
        .sum::<u64>();
    println!("index file: {} KiB", size / 1024);
}
