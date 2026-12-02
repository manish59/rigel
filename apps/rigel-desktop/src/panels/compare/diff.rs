//! Pure diff logic for the compare sheet: line diff (Myers), JSON structural
//! diff with paths, header diff and request diff. No gpui here.

use std::collections::HashMap;

use rigel_model::{KeyValue, Request};
use serde_json::Value;

/// Edit kind of one diff row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// Line present on both sides.
    Equal,
    /// Line only in the left text.
    Del,
    /// Line only in the right text.
    Ins,
}

/// One row of a line diff. Indices are 0-based line numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    /// Edit kind.
    pub op: Op,
    /// Line index in the left text (`Equal`, `Del`).
    pub a: u32,
    /// Line index in the right text (`Equal`, `Ins`).
    pub b: u32,
}

/// Edit-distance cap for Myers; beyond it the differing middle is reported
/// as a wholesale replace. Bounds time and memory on unrelated 5 MB bodies.
const MAX_D: usize = 1500;

/// Split into lines (no terminators). A trailing newline adds no empty line.
pub fn split_lines(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    let s = s.strip_suffix('\n').unwrap_or(s);
    s.split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

/// Line diff of two texts. Returns rows plus the split lines of each side.
#[cfg(test)]
pub fn diff_lines<'a>(a: &'a str, b: &'a str) -> (Vec<Row>, Vec<&'a str>, Vec<&'a str>) {
    let la = split_lines(a);
    let lb = split_lines(b);
    let rows = diff_slices(&la, &lb);
    (rows, la, lb)
}

/// Line diff over pre-split lines.
pub fn diff_slices<'a>(la: &[&'a str], lb: &[&'a str]) -> Vec<Row> {
    // Intern lines to u32 ids so comparisons are integer compares.
    let mut ids: HashMap<&'a str, u32> = HashMap::with_capacity(la.len() + lb.len());
    let mut intern = |l: &'a str| -> u32 {
        let n = ids.len() as u32;
        *ids.entry(l).or_insert(n)
    };
    let ia: Vec<u32> = la.iter().map(|l| intern(l)).collect();
    let ib: Vec<u32> = lb.iter().map(|l| intern(l)).collect();

    let mut pre = 0;
    while pre < ia.len() && pre < ib.len() && ia[pre] == ib[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < ia.len() - pre
        && suf < ib.len() - pre
        && ia[ia.len() - 1 - suf] == ib[ib.len() - 1 - suf]
    {
        suf += 1;
    }
    let ma = &ia[pre..ia.len() - suf];
    let mb = &ib[pre..ib.len() - suf];

    let mut rows = Vec::with_capacity(ia.len().max(ib.len()));
    for i in 0..pre {
        rows.push(Row {
            op: Op::Equal,
            a: i as u32,
            b: i as u32,
        });
    }
    myers(ma, mb, pre as u32, pre as u32, &mut rows);
    for k in 0..suf {
        rows.push(Row {
            op: Op::Equal,
            a: (ia.len() - suf + k) as u32,
            b: (ib.len() - suf + k) as u32,
        });
    }
    rows
}

/// Myers O(ND) diff on interned lines, appending rows offset by `oa`/`ob`.
fn myers(a: &[u32], b: &[u32], oa: u32, ob: u32, out: &mut Vec<Row>) {
    let (n, m) = (a.len() as isize, b.len() as isize);
    if n == 0 || m == 0 {
        push_replace(a.len(), b.len(), oa, ob, out);
        return;
    }
    let max = ((n + m) as usize).min(MAX_D);
    let off = max as isize + 1;
    let mut v = vec![0isize; 2 * max + 3];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found = None;
    'outer: for d in 0..=max as isize {
        // Only the live diagonal band is needed for backtracking.
        let lo = (off - d - 1).max(0) as usize;
        let hi = ((off + d + 2) as usize).min(v.len());
        trace.push(v[lo..hi].to_vec());
        let mut k = -d;
        while k <= d {
            let mut x =
                if k == -d || (k != d && v[(off + k - 1) as usize] < v[(off + k + 1) as usize]) {
                    v[(off + k + 1) as usize]
                } else {
                    v[(off + k - 1) as usize] + 1
                };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[(off + k) as usize] = x;
            if x >= n && y >= m {
                found = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }
    let Some(dfin) = found else {
        push_replace(a.len(), b.len(), oa, ob, out);
        return;
    };

    // Backtrack to the edit list (reverse order).
    let mut edits: Vec<Row> = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..=dfin).rev() {
        let lo = (off - d - 1).max(0);
        let at = |k: isize| trace[d as usize][(off + k - lo) as usize];
        let k = x - y;
        let prev_k = if k == -d || (k != d && at(k - 1) < at(k + 1)) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = at(prev_k);
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            edits.push(Row {
                op: Op::Equal,
                a: oa + x as u32,
                b: ob + y as u32,
            });
        }
        if d > 0 {
            if x == prev_x {
                y -= 1;
                edits.push(Row {
                    op: Op::Ins,
                    a: oa + x as u32,
                    b: ob + y as u32,
                });
            } else {
                x -= 1;
                edits.push(Row {
                    op: Op::Del,
                    a: oa + x as u32,
                    b: ob + y as u32,
                });
            }
        }
    }
    edits.reverse();
    out.extend(edits);
}

fn push_replace(na: usize, nb: usize, oa: u32, ob: u32, out: &mut Vec<Row>) {
    for i in 0..na {
        out.push(Row {
            op: Op::Del,
            a: oa + i as u32,
            b: 0,
        });
    }
    for j in 0..nb {
        out.push(Row {
            op: Op::Ins,
            a: 0,
            b: ob + j as u32,
        });
    }
}

// ---------------------------------------------------------------------------
// Structural diffs
// ---------------------------------------------------------------------------

/// Kind of a keyed change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Only on the right.
    Added,
    /// Only on the left.
    Removed,
    /// On both sides with different values.
    Changed,
}

/// One keyed change (JSON path, header name, param key, field name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Added, removed or changed.
    pub kind: Kind,
    /// JSON path (`$.a.b[0]`), header name or field name.
    pub path: String,
    /// Left value (empty when added).
    pub left: String,
    /// Right value (empty when removed).
    pub right: String,
}

fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 120 {
        let t: String = s.chars().take(117).collect();
        format!("{t}...")
    } else {
        s
    }
}

fn key_path(parent: &str, key: &str) -> String {
    let plain = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    if plain {
        format!("{parent}.{key}")
    } else {
        format!("{parent}[{}]", Value::String(key.to_owned()))
    }
}

/// Structural JSON diff with JSON paths. Arrays compare index by index.
pub fn diff_json(a: &Value, b: &Value) -> Vec<Change> {
    let mut out = Vec::new();
    walk("$", a, b, &mut out);
    out
}

fn walk(path: &str, a: &Value, b: &Value, out: &mut Vec<Change>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, va) in x {
                let p = key_path(path, k);
                match y.get(k) {
                    Some(vb) => walk(&p, va, vb, out),
                    None => out.push(Change {
                        kind: Kind::Removed,
                        path: p,
                        left: short(va),
                        right: String::new(),
                    }),
                }
            }
            for (k, vb) in y {
                if !x.contains_key(k) {
                    out.push(Change {
                        kind: Kind::Added,
                        path: key_path(path, k),
                        left: String::new(),
                        right: short(vb),
                    });
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for i in 0..x.len().max(y.len()) {
                let p = format!("{path}[{i}]");
                match (x.get(i), y.get(i)) {
                    (Some(va), Some(vb)) => walk(&p, va, vb, out),
                    (Some(va), None) => out.push(Change {
                        kind: Kind::Removed,
                        path: p,
                        left: short(va),
                        right: String::new(),
                    }),
                    (None, Some(vb)) => out.push(Change {
                        kind: Kind::Added,
                        path: p,
                        left: String::new(),
                        right: short(vb),
                    }),
                    (None, None) => {}
                }
            }
        }
        _ => {
            if a != b {
                out.push(Change {
                    kind: Kind::Changed,
                    path: path.to_owned(),
                    left: short(a),
                    right: short(b),
                });
            }
        }
    }
}

/// Parse both sides as JSON and diff them; `None` unless both parse.
pub fn diff_json_text(a: &[u8], b: &[u8]) -> Option<Vec<Change>> {
    let va: Value = serde_json::from_slice(a).ok()?;
    let vb: Value = serde_json::from_slice(b).ok()?;
    Some(diff_json(&va, &vb))
}

/// Diff header lists by case-insensitive name; repeated names compare joined.
pub fn diff_headers(a: &[(String, String)], b: &[(String, String)]) -> Vec<Change> {
    diff_pairs(
        a.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        b.iter().map(|(k, v)| (k.as_str(), v.as_str())),
    )
}

fn group<'a>(it: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<(String, String, String)> {
    // (lowercase key, display key, joined value) in first-seen order.
    let mut out: Vec<(String, String, String)> = Vec::new();
    for (k, v) in it {
        let lk = k.to_ascii_lowercase();
        match out.iter_mut().find(|e| e.0 == lk) {
            Some(e) => {
                e.2.push_str(", ");
                e.2.push_str(v);
            }
            None => out.push((lk, k.to_owned(), v.to_owned())),
        }
    }
    out
}

fn diff_pairs<'a>(
    a: impl Iterator<Item = (&'a str, &'a str)>,
    b: impl Iterator<Item = (&'a str, &'a str)>,
) -> Vec<Change> {
    let ga = group(a);
    let gb = group(b);
    let mut out = Vec::new();
    for (lk, name, va) in &ga {
        match gb.iter().find(|e| &e.0 == lk) {
            Some(e) if &e.2 != va => out.push(Change {
                kind: Kind::Changed,
                path: name.clone(),
                left: va.clone(),
                right: e.2.clone(),
            }),
            Some(_) => {}
            None => out.push(Change {
                kind: Kind::Removed,
                path: name.clone(),
                left: va.clone(),
                right: String::new(),
            }),
        }
    }
    for (lk, name, vb) in &gb {
        if !ga.iter().any(|e| &e.0 == lk) {
            out.push(Change {
                kind: Kind::Added,
                path: name.clone(),
                left: String::new(),
                right: vb.clone(),
            });
        }
    }
    out
}

/// A scalar field comparison (method, URL, body kind, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// Field label.
    pub name: &'static str,
    /// Left value.
    pub left: String,
    /// Right value.
    pub right: String,
}

impl Field {
    /// True when both sides match.
    pub fn same(&self) -> bool {
        self.left == self.right
    }
}

/// Result of comparing two requests.
#[derive(Debug, Clone, Default)]
pub struct RequestDiff {
    /// Method, URL, body kind, auth type.
    pub fields: Vec<Field>,
    /// Enabled query parameter changes.
    pub params: Vec<Change>,
    /// Enabled header changes.
    pub headers: Vec<Change>,
    /// Body line diff inputs (left text, right text).
    pub body: (String, String),
}

fn kv_pairs(kv: &[KeyValue]) -> impl Iterator<Item = (&str, &str)> {
    kv.iter()
        .filter(|k| k.enabled)
        .map(|k| (k.key.as_str(), k.value.as_str()))
}

fn variant_name(dbg: String) -> String {
    dbg.split([' ', '(', '{']).next().unwrap_or("").to_owned()
}

/// Body as comparable text.
pub fn body_text(r: &Request) -> String {
    use rigel_model::Body;
    match &r.body {
        Body::None => String::new(),
        Body::Raw { text, .. } | Body::Json { text } => text.clone(),
        Body::Graphql { query, variables } => {
            format!("{query}\n{}", variables.as_deref().unwrap_or(""))
        }
        Body::FormUrlencoded { fields } => kv_pairs(fields)
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n"),
        other => format!("{other:?}"),
    }
}

/// Compare two requests: method, URL, params, headers, body and auth type.
pub fn diff_requests(a: &Request, b: &Request) -> RequestDiff {
    let kind = |r: &Request| variant_name(format!("{:?}", r.body));
    let auth = |r: &Request| variant_name(format!("{:?}", r.auth));
    RequestDiff {
        fields: vec![
            Field {
                name: "Method",
                left: a.method.clone(),
                right: b.method.clone(),
            },
            Field {
                name: "URL",
                left: a.url.clone(),
                right: b.url.clone(),
            },
            Field {
                name: "Body type",
                left: kind(a),
                right: kind(b),
            },
            Field {
                name: "Auth type",
                left: auth(a),
                right: auth(b),
            },
        ],
        params: diff_pairs(kv_pairs(&a.params), kv_pairs(&b.params)),
        headers: diff_pairs(kv_pairs(&a.headers), kv_pairs(&b.headers)),
        body: (body_text(a), body_text(b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Apply rows to rebuild both sides; the strongest correctness check.
    fn check(a: &str, b: &str) -> Vec<Row> {
        let (rows, la, lb) = diff_lines(a, b);
        let mut ra = Vec::new();
        let mut rb = Vec::new();
        for r in &rows {
            match r.op {
                Op::Equal => {
                    assert_eq!(la[r.a as usize], lb[r.b as usize]);
                    ra.push(la[r.a as usize]);
                    rb.push(lb[r.b as usize]);
                }
                Op::Del => ra.push(la[r.a as usize]),
                Op::Ins => rb.push(lb[r.b as usize]),
            }
        }
        assert_eq!(ra, la);
        assert_eq!(rb, lb);
        rows
    }

    /// 5 MB diff budget: 1 s optimized, 10 s in (slow, contended) debug test builds.
    fn limit_ms() -> u128 {
        if cfg!(debug_assertions) {
            10_000
        } else {
            1_000
        }
    }

    fn count(rows: &[Row], op: Op) -> usize {
        rows.iter().filter(|r| r.op == op).count()
    }

    #[test]
    fn line_diff_basic() {
        let rows = check("a\nb\nc\n", "a\nc\nd\n");
        assert_eq!((count(&rows, Op::Del), count(&rows, Op::Ins)), (1, 1));
        assert_eq!(count(&rows, Op::Equal), 2);
        let rows = check("", "x\ny");
        assert_eq!(count(&rows, Op::Ins), 2);
        let rows = check("x\ny", "");
        assert_eq!(count(&rows, Op::Del), 2);
        let rows = check("same\n", "same\n");
        assert_eq!(count(&rows, Op::Equal), 1);
    }

    #[test]
    fn line_diff_is_minimal_classic() {
        // Myers' paper example: ABCABBA -> CBABAC has edit distance 5.
        let a = "A\nB\nC\nA\nB\nB\nA";
        let b = "C\nB\nA\nB\nA\nC";
        let rows = check(a, b);
        assert_eq!(count(&rows, Op::Del) + count(&rows, Op::Ins), 5);
    }

    #[test]
    fn line_diff_randomized_roundtrip() {
        let mut seed = 12345u64;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        for _ in 0..200 {
            let mk = |n: usize, next: &mut dyn FnMut() -> usize| {
                (0..n)
                    .map(|_| format!("l{}", next() % 6))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let (na, nb) = (next() % 30, next() % 30);
            let a = mk(na, &mut next);
            let b = mk(nb, &mut next);
            check(&a, &b);
        }
    }

    #[test]
    fn line_diff_5mb_is_fast() {
        // ~5 MB, 100k lines, 100 scattered edits.
        let mut a = String::with_capacity(5_500_000);
        let mut b = String::with_capacity(5_500_000);
        for i in 0..100_000 {
            let line = format!(
                "{{\"id\":{i},\"name\":\"item-{i}\",\"pad\":\"xxxxxxxxxxxxxxxxxxxxxxx\"}}\n"
            );
            a.push_str(&line);
            if i % 1000 == 500 {
                b.push_str(&format!("{{\"id\":{i},\"changed\":true}}\n"));
            } else {
                b.push_str(&line);
            }
        }
        assert!(a.len() > 5_000_000);
        let t = std::time::Instant::now();
        let (rows, _, _) = diff_lines(&a, &b);
        let el = t.elapsed();
        assert_eq!(rows.iter().filter(|r| r.op == Op::Del).count(), 100);
        assert!(el.as_millis() < limit_ms(), "took {el:?}");
    }

    #[test]
    fn line_diff_unrelated_5mb_is_bounded() {
        let a: String = (0..100_000)
            .map(|i| format!("a-line-{i}-pppppppppppppppppppppppp\n"))
            .collect();
        let b: String = (0..100_000)
            .map(|i| format!("b-line-{i}-qqqqqqqqqqqqqqqqqqqqqqqq\n"))
            .collect();
        let t = std::time::Instant::now();
        let (rows, _, _) = diff_lines(&a, &b);
        assert_eq!(rows.len(), 200_000);
        assert!(
            t.elapsed().as_millis() < limit_ms(),
            "took {:?}",
            t.elapsed()
        );
    }

    #[test]
    fn json_paths() {
        let a = json!({"a": 1, "b": {"c": [1, 2, 3], "d": "x"}, "gone": true});
        let b = json!({"a": 2, "b": {"c": [1, 5], "d": "x", "new": null}, "k y": 1});
        let ch = diff_json(&a, &b);
        let find = |p: &str| {
            ch.iter()
                .find(|c| c.path == p)
                .unwrap_or_else(|| panic!("{p}"))
        };
        assert_eq!(find("$.a").kind, Kind::Changed);
        assert_eq!(
            (find("$.a").left.as_str(), find("$.a").right.as_str()),
            ("1", "2")
        );
        assert_eq!(find("$.b.c[1]").kind, Kind::Changed);
        assert_eq!(find("$.b.c[2]").kind, Kind::Removed);
        assert_eq!(find("$.b.new").kind, Kind::Added);
        assert_eq!(find("$.gone").kind, Kind::Removed);
        assert_eq!(find("$[\"k y\"]").kind, Kind::Added);
        assert_eq!(ch.len(), 6);
        assert!(diff_json(&a, &a).is_empty());
    }

    #[test]
    fn json_text_requires_both_valid() {
        assert!(diff_json_text(b"{\"a\":1}", b"nope").is_none());
        assert_eq!(diff_json_text(b"[1]", b"[2]").unwrap().len(), 1);
    }

    #[test]
    fn header_diff() {
        let a = vec![
            ("Content-Type".to_owned(), "a".to_owned()),
            ("X-Old".to_owned(), "1".to_owned()),
            ("Set-Cookie".to_owned(), "a=1".to_owned()),
            ("Set-Cookie".to_owned(), "b=2".to_owned()),
        ];
        let b = vec![
            ("content-type".to_owned(), "b".to_owned()),
            ("X-New".to_owned(), "1".to_owned()),
            ("set-cookie".to_owned(), "a=1".to_owned()),
            ("set-cookie".to_owned(), "b=2".to_owned()),
        ];
        let d = diff_headers(&a, &b);
        assert_eq!(d.len(), 3);
        assert!(
            d.iter()
                .any(|c| c.kind == Kind::Changed && c.path == "Content-Type")
        );
        assert!(
            d.iter()
                .any(|c| c.kind == Kind::Removed && c.path == "X-Old")
        );
        assert!(d.iter().any(|c| c.kind == Kind::Added && c.path == "X-New"));
    }

    #[test]
    fn request_diff() {
        let mut a = Request::new("r", "GET", "http://x/a");
        a.method = "GET".into();
        a.url = "http://x/a".into();
        let mut b = a.clone();
        b.method = "POST".into();
        b.headers.push(KeyValue {
            key: "H".into(),
            value: "1".into(),
            enabled: true,
            description: None,
        });
        b.body = rigel_model::Body::Json { text: "{}".into() };
        let d = diff_requests(&a, &b);
        assert!(!d.fields[0].same());
        assert!(d.fields[1].same());
        assert_eq!(d.fields[2].right, "Json");
        assert_eq!(d.headers.len(), 1);
        assert_eq!(d.body.1, "{}");
    }
}
