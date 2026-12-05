//! Flat search index behind the sidebar tree.
//!
//! Built once per [`WorkspaceIndex`] (off the UI thread, at open and after each
//! revalidation) and shared through an `Arc`. Nodes are stored in display
//! (pre-)order with their parent and the end of their subtree, so:
//! - the filter scans one flat array of precomputed lowercase keys, never the
//!   tree, and can narrow the previous result when the query grows;
//! - visible rows come from the match set and the expansion state by skipping
//!   closed or empty subtrees, without walking or cloning the tree.

use std::collections::HashSet;

use gpui::SharedString;
use rigel_workspace::{IndexFolder, IndexItem, WorkspaceIndex};

use crate::app::{Row, RowKind};

/// No parent (a top-level node).
const NO_PARENT: u32 = u32::MAX;

/// A folder or request in display order.
pub struct Node {
    /// Nesting depth (top level is 0).
    pub depth: u32,
    /// Index of the parent folder node, or [`NO_PARENT`].
    parent: u32,
    /// One past the last node of this subtree.
    end: u32,
    /// Display name.
    pub label: SharedString,
    /// Collection-relative path.
    pub path: SharedString,
    /// Folder (with its direct child count) or request (with its badge).
    pub kind: NodeKind,
}

/// What a [`Node`] is.
pub enum NodeKind {
    /// A folder with this many direct children.
    Folder(usize),
    /// A request with its method badge.
    Req(SharedString),
}

/// Lowercase search keys of one request.
struct Key {
    node: u32,
    name: Box<str>,
    method: Box<str>,
    url: Box<str>,
}

/// The flat sidebar index.
#[derive(Default)]
pub struct TreeIndex {
    nodes: Vec<Node>,
    /// One entry per request, in display order.
    keys: Vec<Key>,
}

/// A normalized filter query: trimmed, lowercase, inner whitespace collapsed.
pub fn normalize_query(q: &str) -> String {
    q.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// How a request matches a query.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    /// The name, method or URL contains the query as typed (case-insensitive).
    Exact,
    /// Only the name's letters, in order (`oauth` in "qop=auth").
    Fuzzy,
}

/// How `q` (a [`normalize_query`] result) matches a request, if it does.
fn hit(q: &str, k: &Key) -> Option<Hit> {
    if k.name.contains(q) || k.method.contains(q) || k.url.contains(q) {
        Some(Hit::Exact)
    } else if crate::model::fuzzy(q, &k.name).is_some() {
        Some(Hit::Fuzzy)
    } else {
        None
    }
}

/// A filter result: matching requests (positions into the key list), exact substring
/// matches first in display order, then fuzzy-only matches in display order.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Matches {
    /// Exact matches, then fuzzy ones.
    pub ids: Vec<u32>,
    /// How many of `ids` are exact matches (the first ones).
    pub exact: usize,
}

impl Matches {
    /// Number of matching requests.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// No request matches.
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

impl TreeIndex {
    /// Flatten `index` (the root folder itself is not a node).
    pub fn build(index: &WorkspaceIndex) -> Self {
        Self::from_root(&index.root)
    }

    /// Flatten the items under `root`.
    pub fn from_root(root: &IndexFolder) -> Self {
        let mut t = TreeIndex::default();
        t.push_folder_items(root, 0, NO_PARENT);
        t
    }

    fn push_folder_items(&mut self, f: &IndexFolder, depth: u32, parent: u32) {
        for it in &f.items {
            let id = self.nodes.len() as u32;
            match it {
                IndexItem::Folder(sub) => {
                    self.nodes.push(Node {
                        depth,
                        parent,
                        end: id + 1,
                        label: sub.name.clone().into(),
                        path: sub.path.clone().into(),
                        kind: NodeKind::Folder(sub.items.len()),
                    });
                    self.push_folder_items(sub, depth + 1, id);
                    let end = self.nodes.len() as u32;
                    self.nodes[id as usize].end = end;
                }
                IndexItem::Request(r) => {
                    self.nodes.push(Node {
                        depth,
                        parent,
                        end: id + 1,
                        label: r.name.clone().into(),
                        path: r.path.clone().into(),
                        kind: NodeKind::Req(crate::proto_tab::badge_case(&r.method).into()),
                    });
                    self.keys.push(Key {
                        node: id,
                        name: r.name.to_lowercase().into(),
                        method: r.method.to_lowercase().into(),
                        url: r.url.to_lowercase().into(),
                    });
                }
            }
        }
    }

    /// Number of nodes (folders and requests).
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Number of requests (O(1), for per-frame use).
    pub fn request_count(&self) -> usize {
        self.keys.len()
    }

    /// Requests matching `q` (normalized, non-empty): exact substring matches of the
    /// name, method or URL first, then fuzzy name matches, each in display order. With
    /// `within` (the ids of the result for a query `q` extends), only those are checked:
    /// a longer query never matches more.
    pub fn filter(&self, q: &str, within: Option<&[u32]>) -> Matches {
        let mut exact = Vec::new();
        let mut fuzzy = Vec::new();
        let mut take = |k: u32| match self.keys.get(k as usize).and_then(|key| hit(q, key)) {
            Some(Hit::Exact) => exact.push(k),
            Some(Hit::Fuzzy) => fuzzy.push(k),
            None => {}
        };
        match within {
            Some(prev) => {
                let mut prev = prev.to_vec();
                // The previous result is ranked: back to display order first.
                prev.sort_unstable();
                prev.into_iter().for_each(&mut take);
            }
            None => (0..self.keys.len() as u32).for_each(&mut take),
        }
        let n = exact.len();
        exact.extend(fuzzy);
        Matches {
            ids: exact,
            exact: n,
        }
    }

    /// Visible rows: with no match set, the tree under `expanded`; with one, the exact
    /// matches with their folders (open), then the fuzzy-only matches with theirs.
    pub fn rows(&self, expanded: &HashSet<String>, matched: Option<&Matches>) -> Vec<Row> {
        let Some(m) = matched else {
            return self.tree_rows(expanded);
        };
        let split = m.exact.min(m.ids.len());
        let mut out = Vec::with_capacity(m.ids.len());
        self.match_rows(&m.ids[..split], &mut out);
        self.match_rows(&m.ids[split..], &mut out);
        out
    }

    fn tree_rows(&self, expanded: &HashSet<String>) -> Vec<Row> {
        let n = self.nodes.len();
        let mut out = Vec::new();
        let mut i = 0;
        while i < n {
            let node = &self.nodes[i];
            match &node.kind {
                NodeKind::Folder(count) => {
                    let open = expanded.contains(node.path.as_ref());
                    out.push(row(node, RowKind::folder(open, *count)));
                    i = if open { i + 1 } else { node.end as usize };
                }
                NodeKind::Req(m) => {
                    out.push(row(node, RowKind::req(m)));
                    i += 1;
                }
            }
        }
        out
    }

    /// Append the requests `matched` (ascending key positions) with every folder holding
    /// one of them (open), in display order.
    fn match_rows(&self, matched: &[u32], out: &mut Vec<Row>) {
        if matched.is_empty() {
            return;
        }
        let n = self.nodes.len();
        // Matches per node: 1 for a matching request, the number of matching
        // requests below for a folder.
        let mut counts = vec![0u32; n];
        for &k in matched {
            let Some(key) = self.keys.get(k as usize) else {
                continue;
            };
            let mut at = key.node;
            counts[at as usize] = 1;
            loop {
                at = self.nodes[at as usize].parent;
                if at == NO_PARENT {
                    break;
                }
                counts[at as usize] += 1;
            }
        }
        out.reserve(matched.len());
        let mut i = 0;
        while i < n {
            let node = &self.nodes[i];
            let c = counts[i];
            if c == 0 {
                i = node.end as usize;
                continue;
            }
            match &node.kind {
                NodeKind::Folder(_) => out.push(row(node, RowKind::folder(true, c as usize))),
                NodeKind::Req(m) => out.push(row(node, RowKind::req(m))),
            }
            i += 1;
        }
    }
}

fn row(n: &Node, kind: RowKind) -> Row {
    Row {
        depth: n.depth as usize,
        label: n.label.clone(),
        path: n.path.clone(),
        kind,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_workspace::IndexRequest;

    fn req(path: &str, name: &str, method: &str, url: &str) -> IndexItem {
        IndexItem::Request(IndexRequest {
            path: path.into(),
            name: name.into(),
            method: method.into(),
            url: url.into(),
            seq: 0,
            mtime_ns: 0,
            len: 0,
        })
    }

    fn folder(path: &str, items: Vec<IndexItem>) -> IndexItem {
        IndexItem::Folder(IndexFolder {
            name: path.rsplit('/').next().unwrap_or(path).into(),
            seq: 0,
            path: path.into(),
            items,
        })
    }

    fn index() -> IndexFolder {
        IndexFolder {
            name: String::new(),
            seq: 0,
            path: String::new(),
            items: vec![
                folder(
                    "a",
                    vec![
                        req(
                            "a/list.req.toml",
                            "List customers",
                            "GET",
                            "{{base}}/customers",
                        ),
                        folder(
                            "a/b",
                            vec![req("a/b/pay.req.toml", "Pay invoice", "POST", "/pay")],
                        ),
                    ],
                ),
                folder("empty", vec![]),
                req("top.req.toml", "Top", "DELETE", "/x"),
            ],
        }
    }

    fn labels(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| {
                let k = match &r.kind {
                    RowKind::Folder { open, count } => {
                        format!("[{}{count}]", if *open { "-" } else { "+" })
                    }
                    RowKind::Req { .. } => String::new(),
                };
                format!("{}{}{k}", " ".repeat(r.depth), r.label)
            })
            .collect()
    }

    #[test]
    fn rows_follow_expansion() {
        let t = TreeIndex::from_root(&index());
        let none = HashSet::new();
        assert_eq!(labels(&t.rows(&none, None)), ["a[+2]", "empty[+0]", "Top"]);
        let open: HashSet<String> = ["a".to_owned()].into();
        assert_eq!(
            labels(&t.rows(&open, None)),
            ["a[-2]", " List customers", " b[+1]", "empty[+0]", "Top"]
        );
    }

    #[test]
    fn filter_shows_matches_with_their_folders() {
        let t = TreeIndex::from_root(&index());
        let m = t.filter("pay", None);
        assert_eq!(
            labels(&t.rows(&HashSet::new(), Some(&m))),
            ["a[-1]", " b[-1]", "  Pay invoice"]
        );
        // Method and URL match too.
        assert_eq!(t.filter("delete", None).len(), 1);
        assert_eq!(t.filter("customers", None).len(), 1);
        assert!(t.filter("zzz", None).is_empty());
        let none = t.filter("zzz", None);
        assert!(t.rows(&HashSet::new(), Some(&none)).is_empty());
    }

    /// QA B1.6: `oauth` lists the OAuth requests (substring) before "Digest (MD5,
    /// qop=auth)" (letters in order only), each group in tree order.
    #[test]
    fn substring_matches_rank_before_fuzzy_ones() {
        let root = IndexFolder {
            name: String::new(),
            seq: 0,
            path: String::new(),
            items: vec![
                folder(
                    "auth",
                    vec![
                        req("auth/basic.req.toml", "Basic", "GET", "/basic"),
                        req(
                            "auth/digest.req.toml",
                            "Digest (MD5, qop=auth)",
                            "GET",
                            "/digest-auth",
                        ),
                        req(
                            "auth/cc.req.toml",
                            "OAuth2 client credentials",
                            "POST",
                            "/token",
                        ),
                    ],
                ),
                folder(
                    "flows",
                    vec![req(
                        "flows/pkce.req.toml",
                        "Authorize (PKCE)",
                        "GET",
                        "/oauth/authorize",
                    )],
                ),
                req("old.req.toml", "Old auth helper", "GET", "/old"),
            ],
        };
        let t = TreeIndex::from_root(&root);
        let m = t.filter("oauth", None);
        assert_eq!(m.exact, 2, "OAuth2 by name, PKCE by URL");
        assert_eq!(m.len(), 4, "Digest and Old auth helper match fuzzily");
        let rows: Vec<String> = t
            .rows(&HashSet::new(), Some(&m))
            .iter()
            .map(|r| r.path.to_string())
            .collect();
        assert_eq!(
            rows,
            [
                // Exact matches, in tree order, with their folders.
                "auth",
                "auth/cc.req.toml",
                "flows",
                "flows/pkce.req.toml",
                // Then fuzzy-only matches, in tree order, with theirs.
                "auth",
                "auth/digest.req.toml",
                "old.req.toml",
            ]
        );
        // Case-insensitive: the query is normalized to lower case.
        assert_eq!(t.filter(&normalize_query("OAUTH"), None), m);
        // Narrowing from a ranked result gives the same ranking as a full scan.
        let o = t.filter("oa", None);
        assert_eq!(t.filter("oauth", Some(&o.ids)), m);
        // Only exact matches: one group.
        let b = t.filter("basic", None);
        assert_eq!((b.exact, b.len()), (1, 1));
    }

    #[test]
    fn narrowing_matches_a_full_scan() {
        let t = TreeIndex::from_root(&index());
        let word = "customers";
        let mut prev: Option<Matches> = None;
        for n in 1..=word.len() {
            let q = &word[..n];
            let narrowed = t.filter(q, prev.as_ref().map(|m| m.ids.as_slice()));
            assert_eq!(narrowed, t.filter(q, None), "{q}");
            prev = Some(narrowed);
        }
    }

    #[test]
    fn normalizes_queries() {
        assert_eq!(normalize_query("  Inv   PAY "), "inv pay");
    }

    /// The sidebar algorithm this index replaced (a tree walk that matched
    /// every request once per ancestor and copied every label), kept as the
    /// reference for results and timings.
    fn tree_walk_rows(root: &IndexFolder, open: &HashSet<String>, q: &str) -> Vec<(usize, String)> {
        // Pass 1: exact substring matches; pass 2: fuzzy-only matches.
        fn exact(q: &str, r: &IndexRequest) -> bool {
            r.name.to_lowercase().contains(q)
                || r.method.to_lowercase().contains(q)
                || r.url.to_lowercase().contains(q)
        }
        fn m(q: &str, pass: u8, r: &IndexRequest) -> bool {
            match pass {
                1 => exact(q, r),
                _ => !exact(q, r) && crate::model::fuzzy(q, &r.name).is_some(),
            }
        }
        fn has(q: &str, pass: u8, f: &IndexFolder) -> bool {
            f.items.iter().any(|i| match i {
                IndexItem::Request(r) => m(q, pass, r),
                IndexItem::Folder(s) => has(q, pass, s),
            })
        }
        fn walk(
            f: &IndexFolder,
            d: usize,
            open: &HashSet<String>,
            q: &str,
            pass: u8,
            out: &mut Vec<(usize, String)>,
        ) {
            for it in &f.items {
                match it {
                    IndexItem::Folder(s) => {
                        if !q.is_empty() && !has(q, pass, s) {
                            continue;
                        }
                        out.push((d, s.path.clone()));
                        if !q.is_empty() || open.contains(&s.path) {
                            walk(s, d + 1, open, q, pass, out);
                        }
                    }
                    IndexItem::Request(r) => {
                        if q.is_empty() || m(q, pass, r) {
                            out.push((d, r.path.clone()));
                        }
                    }
                }
            }
        }
        let mut out = Vec::new();
        if q.is_empty() {
            walk(root, 0, open, q, 0, &mut out);
        } else {
            walk(root, 0, open, q, 1, &mut out);
            walk(root, 0, open, q, 2, &mut out);
        }
        out
    }

    #[test]
    fn same_rows_as_the_tree_walk() {
        let root = index();
        let t = TreeIndex::from_root(&root);
        let open: HashSet<String> = ["a".to_owned()].into();
        for q in ["", "p", "pay", "get", "customers", "/x", "zz", "ps", "lc"] {
            let m = (!q.is_empty()).then(|| t.filter(q, None));
            let new: Vec<(usize, String)> = t
                .rows(&open, m.as_ref())
                .iter()
                .map(|r| (r.depth, r.path.to_string()))
                .collect();
            assert_eq!(new, tree_walk_rows(&root, &open, q), "{q:?}");
        }
    }

    /// Timings on a scale fixture (`scripts/gen-scale-fixtures.sh`):
    /// `RIGEL_SCALE_COLLECTION=.../coll50k cargo test --release -p rigel-desktop
    /// sidebar_index::tests::scale -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a generated scale fixture"]
    fn scale_timings() {
        use std::time::Instant;
        let Some(dir) = std::env::var_os("RIGEL_SCALE_COLLECTION") else {
            return;
        };
        let root = std::path::PathBuf::from(dir);
        let cache = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let _ = rigel_model::fs::migrate_legacy_realtime(&root);
        println!(
            "legacy realtime migration walk: {:.1} ms",
            t.elapsed().as_secs_f64() * 1000.0
        );
        let t = Instant::now();
        let (idx, _) = WorkspaceIndex::open(&root, cache.path()).unwrap();
        let cold = t.elapsed();
        idx.save(cache.path()).unwrap();
        let t = Instant::now();
        let (idx, _) = WorkspaceIndex::open(&root, cache.path()).unwrap();
        let warm = t.elapsed();
        let t = Instant::now();
        let copy = idx.clone();
        let clone = t.elapsed();
        drop(copy);
        let t = Instant::now();
        let tree = TreeIndex::build(&idx);
        let build = t.elapsed();
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
        println!(
            "requests {} | index cold {:.1} ms, warm (cache) {:.1} ms | index clone (old UI-thread revalidate) {:.1} ms | flat index build {:.1} ms",
            idx.request_count(),
            ms(cold),
            ms(warm),
            ms(clone),
            ms(build)
        );
        let open = HashSet::new();
        let (mut old_max, mut new_max, mut new_ui_max) = (0f64, 0f64, 0f64);
        let mut prev: Option<(String, Matches)> = None;
        let word = "customer";
        let queries: Vec<&str> = (1..=word.len())
            .map(|n| &word[..n])
            .chain(["inv pay", "zzzz-no-match", "post", "/api/v2/refund/4"])
            .collect();
        for q in queries {
            let t = Instant::now();
            let old = tree_walk_rows(&idx.root, &open, q);
            let walked = ms(t.elapsed());
            old_max = old_max.max(walked);
            let t = Instant::now();
            let base = prev
                .as_ref()
                .filter(|(p, _)| q.starts_with(p.as_str()))
                .map(|(_, m)| m.ids.as_slice());
            let m = tree.filter(q, base);
            let filtered = ms(t.elapsed());
            let t = Instant::now();
            let rows = tree.rows(&open, Some(&m));
            let ui = ms(t.elapsed());
            new_max = new_max.max(filtered + ui);
            new_ui_max = new_ui_max.max(ui);
            assert_eq!(rows.len(), old.len(), "{q}");
            println!(
                "  {q:<18} rows {:>6}  tree walk {:>7.1} ms | filter {:>6.1} ms (background) + rows {:>5.1} ms (UI)",
                rows.len(),
                walked,
                filtered,
                ui
            );
            prev = Some((q.to_owned(), m));
        }
        let t = Instant::now();
        let all = tree.rows(&open, None);
        println!(
            "keystroke max: tree walk {old_max:.1} ms | flat filter+rows {new_max:.1} ms (UI part {new_ui_max:.1} ms) | unfiltered rows {} in {:.2} ms",
            all.len(),
            ms(t.elapsed())
        );
    }
}
