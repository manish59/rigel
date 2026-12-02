//! Benchmarks on a ~50 MB document. Run in release mode:
//! `cargo test --release -p rigel-app-core --test editor_bench -- --ignored --nocapture`

use rigel_app_core::editor::*;
use std::time::{Duration, Instant};

fn pretty_json(target: usize) -> String {
    let mut s = String::with_capacity(target + 1024);
    s.push_str("[\n");
    let mut i = 0usize;
    while s.len() < target {
        // One object per line; every 10th carries the replace marker.
        if i.is_multiple_of(10) {
            s.push_str(&format!(
                "  {{\"id\": {i}, \"name\": \"item-{i}\", \"v\": 1.5, \"m\": \"@@\"}},\n"
            ));
        } else {
            s.push_str(&format!(
                "  {{\"id\": {i}, \"name\": \"item-{i}\", \"v\": 1.5}},\n"
            ));
        }
        i += 1;
    }
    s.push_str("  null\n]\n");
    s
}

fn minified_json(target: usize) -> String {
    let mut s = String::with_capacity(target + 1024);
    s.push('[');
    let mut i = 0usize;
    while s.len() < target {
        s.push_str(&format!("{{\"id\":{i},\"name\":\"item-{i}\",\"v\":1.5}},"));
        i += 1;
    }
    s.push_str("null]");
    s
}

fn time<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let t = Instant::now();
    let r = f();
    (r, t.elapsed())
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn check(name: &str, budget_ms: f64, got: Duration) {
    let verdict = if ms(got) < budget_ms { "ok" } else { "MISS" };
    println!(
        "{name:<44} budget {budget_ms:>7.1} ms   measured {:>9.3} ms   {verdict}",
        ms(got)
    );
    if !cfg!(debug_assertions) {
        assert!(ms(got) < budget_ms, "{name} missed its budget");
    }
}

#[test]
#[ignore]
fn editor_benchmarks_50mb() {
    let text = pretty_json(50 * 1024 * 1024);
    println!(
        "document: {:.1} MB, {} lines",
        text.len() as f64 / 1e6,
        text.matches('\n').count()
    );

    // 1. Build the buffer + line index (best of 3).
    let mut best = Duration::MAX;
    let mut buf = Buffer::new();
    for _ in 0..3 {
        let (b, d) = time(|| Buffer::from_str(&text));
        best = best.min(d);
        buf = b;
    }
    check("line index build (50 MB)", 150.0, best);
    let lines = buf.len_lines();

    // 2. Insert a char mid-document (median of 200, includes undo bookkeeping).
    let mut doc = Document::from_buffer(buf.clone());
    doc.set_manual_clock(0);
    let mid = doc.buffer().len_chars() / 2;
    doc.set_selections(Selections::single(Selection::caret(mid)));
    let mut samples = Vec::new();
    for k in 0..200u64 {
        doc.set_manual_clock(k);
        let (_, d) = time(|| doc.insert("x"));
        samples.push(d);
    }
    samples.sort();
    check("insert 1 char mid-document (median)", 1.0, samples[100]);
    let worst = *samples.last().unwrap();
    println!("{:<44} worst of 200: {:.3} ms", "", ms(worst));

    // 3. First 1,000 matches.
    let q = FindQuery::new("item-", FindOptions::default(), None).unwrap();
    let (m, d) = time(|| q.first_matches(&buf, 1000));
    assert_eq!(m.len(), 1000);
    check("find first 1,000 matches", 20.0, d);
    let (m, d) = time(|| q.first_matches(&Buffer::from_str("zzz"), 10));
    assert!(m.is_empty());
    let _ = d;
    // Informational: next match from the middle, case-insensitive regex.
    let qr = FindQuery::new(
        "ITEM-\\d+99999\\b",
        FindOptions {
            regex: true,
            match_case: false,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    let (m, d) = time(|| qr.next(&buf, mid, true));
    println!(
        "{:<44} info: sparse regex find-next {:.1} ms (found={})",
        "",
        ms(d),
        m.is_some()
    );
    // Informational: full count via resumable cursor.
    let (n, d) = time(|| q.cursor(&buf).finish(&buf).unwrap());
    println!(
        "{:<44} info: count {} matches in {:.0} ms (chunked)",
        "",
        n,
        ms(d)
    );

    // 4. Replace-all of 100k matches, one undo step.
    let mut doc2 = Document::from_buffer(buf.clone());
    let q2 = FindQuery::new("@@", FindOptions::default(), None).unwrap();
    let (n, d) = time(|| doc2.replace_all(&q2, "REPLACED"));
    assert!(n >= 100_000, "{n}");
    assert_eq!(doc2.history().undo_len(), 1);
    check(&format!("replace-all {n} matches"), 1000.0, d);
    let (_, du) = time(|| doc2.undo());
    println!("{:<44} info: undo of replace-all {:.3} ms", "", ms(du));

    // 5. Beautify 50 MB of minified JSON (end to end through the Document).
    let min = minified_json(50 * 1024 * 1024);
    let mut doc3 = Document::new(&min);
    let (r, d) = time(|| doc3.beautify(Language::Json, Indent::Spaces(2)));
    r.unwrap();
    check("beautify 50 MB minified JSON", 1500.0, d);
    let (_, d) = time(|| doc3.minify(Language::Json).unwrap());
    println!("{:<44} info: minify back {:.0} ms", "", ms(d));

    // 6. Tokenize the visible 60 lines in the middle (JSON; stateless jump).
    let mut h = Highlighter::new(Language::Json);
    let mut s = Vec::new();
    for k in 0..200 {
        let start = lines / 2 + k * 7;
        let (r, d) = time(|| h.tokenize_range(&buf, start..start + 60));
        assert_eq!(r.len(), 60);
        s.push(d);
    }
    s.sort();
    check("tokenize visible 60 lines (JSON, median)", 1.0, s[100]);

    // Informational: stateful languages after a cold jump, fold build, path_at.
    let mut hj = Highlighter::new(Language::JavaScript);
    let (_, d) = time(|| hj.tokenize_range(&buf, lines / 2..lines / 2 + 60));
    println!(
        "{:<44} info: JS cold jump to line {} (prefix scan) {:.0} ms",
        "",
        lines / 2,
        ms(d)
    );
    let (_, d) = time(|| hj.tokenize_range(&buf, lines / 2 + 100..lines / 2 + 160));
    println!("{:<44} info: JS next 60 lines (warm) {:.3} ms", "", ms(d));
    let (idx, d) = time(|| FoldIndex::build(&buf, Language::Json));
    println!(
        "{:<44} info: fold index build {:.0} ms ({} ranges)",
        "",
        ms(d),
        idx.all().len()
    );
    let (_, d) = time(|| idx.fold_ranges(lines / 2..lines / 2 + 60).len());
    println!("{:<44} info: fold_ranges(60 visible) {:.4} ms", "", ms(d));
    let (p, d) = time(|| jsonpath::path_at(&buf, buf.len_chars() / 2));
    println!("{:<44} info: path_at middle {:.0} ms -> {p}", "", ms(d));
    let (o, d) = time(|| jsonpath::filter(&text, "$[?(@.id == 4242)].name").unwrap());
    println!(
        "{:<44} info: JSONPath filter over 50 MB {:.0} ms (count {})",
        "",
        ms(d),
        o.count
    );
}
