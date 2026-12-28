//! Run-to-run response diff: what each request returned differently.
//!
//! Bodies are compared semantically when both sides are JSON: added, removed
//! and changed paths with old and new values. Arrays match by index, or by
//! `id` when every element of both sides is an object with a unique `id`.
//! Headers are compared by name, skipping volatile ones ([`VOLATILE_HEADERS`];
//! for `Set-Cookie` only the cookie names count). Ignore rules come from
//! `runs/diff.toml` ([`rigel_model::diff_rules`]).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use rigel_model::diff_rules::DiffRules;
use rigel_script::TestStatus;
use serde::Serialize;
use serde_json::Value;

use crate::runner::{RequestResult, RunSummary};
use crate::steps::Step;

pub use super::packet::{DEFAULT_PACKET_CAP, FailurePacketContext, format_failure_packet};
use super::responses::{RequestKey, StoredResponse, load_responses};

/// Minimum relative latency increase (%) to flag a notable regression.
pub const LATENCY_REGRESSION_PCT: f64 = 50.0;
/// Minimum absolute latency increase (ms) to flag a notable regression.
pub const LATENCY_REGRESSION_MS: i64 = 50;

/// Headers that change on every response and are never compared.
pub const VOLATILE_HEADERS: &[&str] = &[
    "date",
    "age",
    "x-request-id",
    "x-correlation-id",
    "traceparent",
    "tracestate",
    "content-length",
];
/// Most body changes reported per request.
pub const MAX_CHANGES: usize = 500;
/// Longest text shown for a changed non-JSON body.
const TEXT_PREVIEW: usize = 64 * 1024;
/// Most nodes a path selection holds at any step.
const MAX_SELECTED: usize = 10_000;

// ---------------------------------------------------------------------------
// Paths and ignore patterns
// ---------------------------------------------------------------------------

/// One step of a path into a JSON body.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seg {
    Key(String),
    Index(usize),
    /// Array element matched by `id`; the index is its position in the newer body.
    Id(String, usize),
}

fn is_ident(k: &str) -> bool {
    let mut c = k.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_' || f == '$')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_' || x == '$')
}

fn display(path: &[Seg]) -> String {
    let mut s = String::from("$");
    for seg in path {
        match seg {
            Seg::Key(k) if is_ident(k) => {
                s.push('.');
                s.push_str(k);
            }
            Seg::Key(k) => {
                s.push_str("['");
                s.push_str(&k.replace('\\', "\\\\").replace('\'', "\\'"));
                s.push_str("']");
            }
            Seg::Index(i) => s.push_str(&format!("[{i}]")),
            Seg::Id(id, _) => s.push_str(&format!("[id={id}]")),
        }
    }
    s
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Sel {
    Key(String),
    Index(usize),
    Any,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Child(Sel),
    Descend(Sel),
}

/// The key inside a quoted selector, `\\` escapes resolved; `None` when it is
/// not exactly one quoted string (`'a','b'` lists are not supported).
fn unquote(inner: &str) -> Option<String> {
    let quote = inner.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let body = inner.strip_prefix(quote)?.strip_suffix(quote)?;
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next()? {
                e @ ('\\' | '\'' | '"') => out.push(e),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            },
            c if c == quote => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// A compiled ignore path (JSONPath subset: `$`, `.k`, `['k']`, `[n]`, `[*]`,
/// `.*`, `..k`). It ignores the node it names and everything below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnorePath(Vec<Tok>);

impl IgnorePath {
    /// Parse a JSONPath.
    pub fn parse(src: &str) -> Result<Self, String> {
        let bad = |why: &str| format!("invalid ignore path {src:?}: {why}");
        let s = src.trim();
        let rest = s
            .strip_prefix('$')
            .ok_or_else(|| bad("must start with $"))?;
        let b = rest.as_bytes();
        let mut i = 0;
        let mut toks = Vec::new();
        while i < b.len() {
            let descend = rest[i..].starts_with("..");
            if descend {
                i += 2;
            } else if b[i] == b'.' {
                i += 1;
            } else if b[i] != b'[' {
                return Err(bad("expected . or ["));
            }
            let sel = if i < b.len() && b[i] == b'[' {
                let end = find_bracket_end(rest, i).ok_or_else(|| bad("unclosed ["))?;
                let inner = rest[i + 1..end].trim();
                i = end + 1;
                if inner == "*" {
                    Sel::Any
                } else if inner.starts_with(['\'', '"']) {
                    Sel::Key(unquote(inner).ok_or_else(|| bad("bad quoted name"))?)
                } else {
                    Sel::Index(inner.parse().map_err(|_| bad("bad index"))?)
                }
            } else {
                let start = i;
                while i < b.len() && b[i] != b'.' && b[i] != b'[' {
                    i += 1;
                }
                let name = &rest[start..i];
                if name.is_empty() {
                    return Err(bad("empty name"));
                }
                if name == "*" {
                    Sel::Any
                } else {
                    Sel::Key(name.to_owned())
                }
            };
            toks.push(if descend {
                Tok::Descend(sel)
            } else {
                Tok::Child(sel)
            });
        }
        Ok(Self(toks))
    }

    fn matches(&self, path: &[Seg]) -> bool {
        match_toks(&self.0, path)
    }

    /// Every node of `root` this path selects (read-only JSONPath evaluation).
    pub fn select<'a>(&self, root: &'a Value) -> Vec<&'a Value> {
        let mut cur = vec![root];
        for tok in &self.0 {
            let mut next = Vec::new();
            for v in cur {
                match tok {
                    Tok::Child(sel) => children(v, sel, &mut next),
                    Tok::Descend(sel) => descend(v, sel, &mut next, 0),
                }
                if next.len() >= MAX_SELECTED {
                    break;
                }
            }
            cur = next;
        }
        cur
    }
}

fn children<'a>(v: &'a Value, sel: &Sel, out: &mut Vec<&'a Value>) {
    let room = MAX_SELECTED.saturating_sub(out.len());
    match (v, sel) {
        (Value::Object(m), Sel::Key(k)) => out.extend(m.get(k).into_iter().take(room)),
        (Value::Object(m), Sel::Any) => out.extend(m.values().take(room)),
        (Value::Array(a), Sel::Index(i)) => out.extend(a.get(*i).into_iter().take(room)),
        (Value::Array(a), Sel::Any) => out.extend(a.iter().take(room)),
        _ => {}
    }
}

/// Apply `sel` to `v` and every node below it (depth-bounded).
fn descend<'a>(v: &'a Value, sel: &Sel, out: &mut Vec<&'a Value>, depth: usize) {
    if depth > 64 || out.len() >= MAX_SELECTED {
        return;
    }
    children(v, sel, out);
    match v {
        Value::Object(m) => m.values().for_each(|c| descend(c, sel, out, depth + 1)),
        Value::Array(a) => a.iter().for_each(|c| descend(c, sel, out, depth + 1)),
        _ => {}
    }
}

fn find_bracket_end(s: &str, open: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let b = s.as_bytes();
    let mut i = open + 1;
    while i < b.len() {
        match (quote, b[i]) {
            (Some(_), b'\\') => i += 1,
            (Some(q), c) if c == q => quote = None,
            (None, b'\'' | b'"') => quote = Some(b[i]),
            (None, b']') => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn sel_ok(sel: &Sel, seg: &Seg) -> bool {
    match (sel, seg) {
        (Sel::Any, _) => true,
        (Sel::Key(k), Seg::Key(s)) => k == s,
        (Sel::Index(n), Seg::Index(i) | Seg::Id(_, i)) => n == i,
        _ => false,
    }
}

/// Prefix match: a pattern that matches a node also covers its children.
fn match_toks(toks: &[Tok], path: &[Seg]) -> bool {
    match toks.split_first() {
        None => true,
        Some((Tok::Child(sel), rest)) => path
            .split_first()
            .is_some_and(|(s, tail)| sel_ok(sel, s) && match_toks(rest, tail)),
        Some((Tok::Descend(sel), rest)) => {
            (0..path.len()).any(|i| sel_ok(sel, &path[i]) && match_toks(rest, &path[i + 1..]))
        }
    }
}

// ---------------------------------------------------------------------------
// Diff types
// ---------------------------------------------------------------------------

/// Kind of a body change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// Only in the newer body.
    Added,
    /// Only in the older body.
    Removed,
    /// In both, with a different value.
    Changed,
}

/// One changed path in a body.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FieldChange {
    /// JSONPath of the node (`$.items[id=4].name`).
    pub path: String,
    /// Added, removed or changed.
    pub kind: ChangeKind,
    /// Value in the older run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<Value>,
    /// Value in the newer run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<Value>,
}

/// One changed response header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeaderChange {
    /// Header name (lower case).
    pub name: String,
    /// Value in the older run, if present.
    pub old: Option<String>,
    /// Value in the newer run, if present.
    pub new: Option<String>,
}

/// Whether a request ran in both runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Presence {
    /// Ran in both.
    Both,
    /// Ran only in the newer run.
    Added,
    /// Ran only in the older run.
    Removed,
}

/// Differences of one request execution between two runs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RequestDiff {
    /// Which execution this is.
    pub key: RequestKey,
    /// `path [iteration n] #n`.
    pub label: String,
    /// HTTP method.
    pub method: String,
    /// Ran in both, or only one.
    pub presence: Presence,
    /// Old and new status, when they differ.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<(Option<u16>, Option<u16>)>,
    /// Changed headers.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<HeaderChange>,
    /// Changed body paths.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub body: Vec<FieldChange>,
    /// More than [`MAX_CHANGES`] body changes; the rest are not listed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
    /// Why parts could not be compared (body not stored, binary, ...).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Response time in the older and newer run (ms).
    pub time_ms: (u64, u64),
}

impl RequestDiff {
    /// Number of differences (status, headers, body paths, presence).
    pub fn change_count(&self) -> usize {
        usize::from(self.presence != Presence::Both)
            + usize::from(self.status.is_some())
            + self.headers.len()
            + self.body.len()
    }

    /// Whether anything differs.
    pub fn differs(&self) -> bool {
        self.change_count() > 0
    }

    /// Newer minus older response time (ms).
    pub fn time_delta(&self) -> i64 {
        self.time_ms.1 as i64 - self.time_ms.0 as i64
    }
}

/// Differences between an older run A and a newer run B, per request.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RunDiff {
    /// Older run id.
    pub a: String,
    /// Newer run id.
    pub b: String,
    /// Every request execution, in the newer run's order (then removed ones).
    pub requests: Vec<RequestDiff>,
}

impl RunDiff {
    /// Requests that differ.
    pub fn differing(&self) -> usize {
        self.requests.iter().filter(|r| r.differs()).count()
    }

    /// Sum of all differences.
    pub fn change_count(&self) -> usize {
        self.requests.iter().map(RequestDiff::change_count).sum()
    }

    /// The differing requests only.
    pub fn changed(&self) -> impl Iterator<Item = &RequestDiff> {
        self.requests.iter().filter(|r| r.differs())
    }
}

// ---------------------------------------------------------------------------
// Diffing
// ---------------------------------------------------------------------------

struct Ctx<'a> {
    ignore: &'a [IgnorePath],
    out: Vec<FieldChange>,
    more: bool,
}

impl Ctx<'_> {
    fn ignored(&self, path: &[Seg]) -> bool {
        self.ignore.iter().any(|p| p.matches(path))
    }

    fn push(&mut self, path: &[Seg], kind: ChangeKind, old: Option<&Value>, new: Option<&Value>) {
        if self.out.len() >= MAX_CHANGES {
            self.more = true;
            return;
        }
        self.out.push(FieldChange {
            path: display(path),
            kind,
            old: old.cloned(),
            new: new.cloned(),
        });
    }
}

fn id_of(v: &Value) -> Option<String> {
    match v.get("id")? {
        Value::String(s) => Some(format!("{s:?}")),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Ids of every element, when all are objects with distinct ids.
fn ids(arr: &[Value]) -> Option<Vec<String>> {
    let ids: Vec<String> = arr.iter().map(id_of).collect::<Option<_>>()?;
    let mut sorted: Vec<&String> = ids.iter().collect();
    sorted.sort_unstable();
    sorted.dedup();
    (sorted.len() == ids.len()).then_some(ids)
}

fn diff_value(a: &Value, b: &Value, path: &mut Vec<Seg>, cx: &mut Ctx<'_>) {
    if cx.ignored(path) || a == b {
        return;
    }
    match (a, b) {
        (Value::Object(ma), Value::Object(mb)) => {
            for (k, va) in ma {
                path.push(Seg::Key(k.clone()));
                match mb.get(k) {
                    Some(vb) => diff_value(va, vb, path, cx),
                    None if !cx.ignored(path) => cx.push(path, ChangeKind::Removed, Some(va), None),
                    None => {}
                }
                path.pop();
            }
            for (k, vb) in mb.iter().filter(|(k, _)| !ma.contains_key(*k)) {
                path.push(Seg::Key(k.clone()));
                if !cx.ignored(path) {
                    cx.push(path, ChangeKind::Added, None, Some(vb));
                }
                path.pop();
            }
        }
        (Value::Array(xa), Value::Array(xb)) => match (ids(xa), ids(xb)) {
            (Some(ia), Some(ib)) if !xa.is_empty() && !xb.is_empty() => {
                let pos_b: HashMap<&str, usize> = ib
                    .iter()
                    .enumerate()
                    .map(|(i, id)| (id.as_str(), i))
                    .collect();
                let pos_a: HashMap<&str, usize> = ia
                    .iter()
                    .enumerate()
                    .map(|(i, id)| (id.as_str(), i))
                    .collect();
                for (i, id) in ia.iter().enumerate() {
                    let j = pos_b.get(id.as_str()).copied();
                    path.push(Seg::Id(id.clone(), j.unwrap_or(i)));
                    match j {
                        Some(j) => diff_value(&xa[i], &xb[j], path, cx),
                        None if !cx.ignored(path) => {
                            cx.push(path, ChangeKind::Removed, Some(&xa[i]), None)
                        }
                        None => {}
                    }
                    path.pop();
                }
                for (j, id) in ib.iter().enumerate() {
                    if pos_a.contains_key(id.as_str()) {
                        continue;
                    }
                    path.push(Seg::Id(id.clone(), j));
                    if !cx.ignored(path) {
                        cx.push(path, ChangeKind::Added, None, Some(&xb[j]));
                    }
                    path.pop();
                }
            }
            _ => {
                for i in 0..xa.len().max(xb.len()) {
                    path.push(Seg::Index(i));
                    match (xa.get(i), xb.get(i)) {
                        (Some(va), Some(vb)) => diff_value(va, vb, path, cx),
                        (Some(va), None) if !cx.ignored(path) => {
                            cx.push(path, ChangeKind::Removed, Some(va), None)
                        }
                        (None, Some(vb)) if !cx.ignored(path) => {
                            cx.push(path, ChangeKind::Added, None, Some(vb))
                        }
                        _ => {}
                    }
                    path.pop();
                }
            }
        },
        _ => cx.push(path, ChangeKind::Changed, Some(a), Some(b)),
    }
}

/// Semantic diff of two JSON values, skipping `ignore` paths. Returns the
/// changes and whether the list was cut at [`MAX_CHANGES`].
pub fn diff_json(a: &Value, b: &Value, ignore: &[IgnorePath]) -> (Vec<FieldChange>, bool) {
    let mut cx = Ctx {
        ignore,
        out: Vec::new(),
        more: false,
    };
    diff_value(a, b, &mut Vec::new(), &mut cx);
    (cx.out, cx.more)
}

/// Headers grouped by lower-case name, volatile and ignored ones removed.
fn header_map(r: &StoredResponse, ignored: &[String]) -> BTreeMap<String, String> {
    let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (k, v) in &r.headers {
        let k = k.to_ascii_lowercase();
        if VOLATILE_HEADERS.contains(&k.as_str()) || ignored.contains(&k) {
            continue;
        }
        let v = if k == "set-cookie" {
            // Values change every time; the cookie names are what matters.
            v.split(';')
                .next()
                .and_then(|p| p.split('=').next())
                .unwrap_or("")
                .trim()
                .to_owned()
        } else {
            v.clone()
        };
        m.entry(k).or_default().push(v);
    }
    m.into_iter()
        .map(|(k, mut v)| {
            if k == "set-cookie" {
                v.sort();
                v.dedup();
            }
            (k, v.join(", "))
        })
        .collect()
}

fn preview(s: &str) -> Value {
    if s.len() <= TEXT_PREVIEW {
        return Value::String(s.to_owned());
    }
    let mut end = TEXT_PREVIEW;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    Value::String(format!("{}... [truncated]", &s[..end]))
}

fn size_note(r: &StoredResponse) -> Value {
    Value::String(format!(
        "{} bytes, sha256 {}",
        r.size,
        r.hash.as_deref().map_or("-", |h| &h[..h.len().min(12)])
    ))
}

fn diff_one(a: &StoredResponse, b: &StoredResponse, rules: &CompiledRules) -> RequestDiff {
    let (paths, headers) = rules.for_request(&b.path);
    let mut d = RequestDiff {
        key: b.key(),
        label: b.key().label(),
        method: b.method.clone(),
        presence: Presence::Both,
        status: (a.status != b.status).then_some((a.status, b.status)),
        headers: vec![],
        body: vec![],
        more: false,
        notes: vec![],
        time_ms: (a.time_ms, b.time_ms),
    };
    if !(a.stored && b.stored) {
        let which = match (a.stored, b.stored) {
            (false, false) => "either run",
            (false, true) => "the older run",
            _ => "the newer run",
        };
        d.notes
            .push(format!("headers and body not stored in {which}"));
        return d;
    }
    let (ha, hb) = (header_map(a, &headers), header_map(b, &headers));
    for (k, va) in &ha {
        match hb.get(k) {
            Some(vb) if vb == va => {}
            vb => d.headers.push(HeaderChange {
                name: k.clone(),
                old: Some(va.clone()),
                new: vb.cloned(),
            }),
        }
    }
    for (k, vb) in hb.iter().filter(|(k, _)| !ha.contains_key(*k)) {
        d.headers.push(HeaderChange {
            name: k.clone(),
            old: None,
            new: Some(vb.clone()),
        });
    }
    if paths.iter().any(|p| p.matches(&[])) {
        return d;
    }
    if a.omitted || b.omitted {
        d.notes
            .push("body not stored (run size cap reached)".to_owned());
        return d;
    }
    match (a.json(), b.json()) {
        (Some(ja), Some(jb)) => {
            let (changes, more) = diff_json(&ja, &jb, &paths);
            d.body = changes;
            d.more = more;
        }
        _ if a.body.is_some() && b.body.is_some() && !a.truncated && !b.truncated => {
            if a.body != b.body {
                d.body.push(FieldChange {
                    path: "$".into(),
                    kind: ChangeKind::Changed,
                    old: a.body.as_deref().map(preview),
                    new: b.body.as_deref().map(preview),
                });
            }
        }
        _ => {
            // Binary, truncated or JSON on one side only: compare by hash.
            if a.binary || b.binary {
                d.notes.push("binary body compared by hash".to_owned());
            } else if a.truncated || b.truncated {
                d.notes
                    .push("body truncated at the size cap; compared by hash".to_owned());
            }
            if a.hash != b.hash {
                d.body.push(FieldChange {
                    path: "$".into(),
                    kind: ChangeKind::Changed,
                    old: Some(size_note(a)),
                    new: Some(size_note(b)),
                });
            }
        }
    }
    d
}

/// Ignore rules compiled once per diff.
struct CompiledRules {
    paths: Vec<IgnorePath>,
    headers: Vec<String>,
    per_request: HashMap<String, (Vec<IgnorePath>, Vec<String>)>,
}

impl CompiledRules {
    fn new(rules: &DiffRules) -> Result<Self, String> {
        let paths = |v: &[String]| -> Result<Vec<IgnorePath>, String> {
            v.iter().map(|p| IgnorePath::parse(p)).collect()
        };
        let headers = |v: &[String]| v.iter().map(|h| h.to_ascii_lowercase()).collect();
        let mut per_request = HashMap::new();
        for (req, r) in &rules.requests {
            per_request.insert(req.clone(), (paths(&r.ignore)?, headers(&r.ignore_headers)));
        }
        Ok(Self {
            paths: paths(&rules.ignore)?,
            headers: headers(&rules.ignore_headers),
            per_request,
        })
    }

    fn for_request(&self, path: &str) -> (Vec<IgnorePath>, Vec<String>) {
        let mut p = self.paths.clone();
        let mut h = self.headers.clone();
        // A rule may name the request with or without its `.req.toml` suffix.
        let own = self.per_request.get(path).or_else(|| {
            path.strip_suffix(".req.toml")
                .and_then(|p| self.per_request.get(p))
        });
        if let Some((rp, rh)) = own {
            p.extend(rp.iter().cloned());
            h.extend(rh.iter().cloned());
        }
        (p, h)
    }
}

/// Check that every path in `rules` parses.
pub fn validate_rules(rules: &DiffRules) -> Result<(), String> {
    CompiledRules::new(rules).map(|_| ())
}

/// Diff the stored responses of two runs (`a` older, `b` newer).
pub fn diff_responses(
    a: &[StoredResponse],
    b: &[StoredResponse],
    rules: &DiffRules,
) -> Result<Vec<RequestDiff>, String> {
    let rules = CompiledRules::new(rules)?;
    let by_key: HashMap<RequestKey, &StoredResponse> = a.iter().map(|r| (r.key(), r)).collect();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(b.len());
    for rb in b {
        let key = rb.key();
        match by_key.get(&key) {
            Some(ra) => {
                seen.insert(key);
                out.push(diff_one(ra, rb, &rules));
            }
            None => out.push(only(rb, Presence::Added)),
        }
    }
    for ra in a.iter().filter(|r| !seen.contains(&r.key())) {
        out.push(only(ra, Presence::Removed));
    }
    Ok(out)
}

fn only(r: &StoredResponse, presence: Presence) -> RequestDiff {
    let t = r.time_ms;
    RequestDiff {
        key: r.key(),
        label: r.key().label(),
        method: r.method.clone(),
        presence,
        status: None,
        headers: vec![],
        body: vec![],
        more: false,
        notes: vec![],
        time_ms: if presence == Presence::Added {
            (0, t)
        } else {
            (t, 0)
        },
    }
}

/// Diff two stored runs of the collection at `root`, with its `runs/diff.toml`.
pub fn diff_runs(root: &Path, a: &str, b: &str) -> std::io::Result<RunDiff> {
    let rules = rigel_model::diff_rules::load_diff_rules(root).map_err(std::io::Error::other)?;
    diff_runs_with(root, a, b, &rules)
}

/// Diff two stored runs with explicit rules.
pub fn diff_runs_with(
    root: &Path,
    a: &str,
    b: &str,
    rules: &DiffRules,
) -> std::io::Result<RunDiff> {
    let missing = |id: &str, e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotFound {
            std::io::Error::new(
                e.kind(),
                format!(
                    "run {id} has no stored responses (stored with responses off, or before they were kept)"
                ),
            )
        } else {
            e
        }
    };
    let ra = load_responses(root, a).map_err(|e| missing(a, e))?;
    let rb = load_responses(root, b).map_err(|e| missing(b, e))?;
    let requests = diff_responses(&ra, &rb, rules).map_err(std::io::Error::other)?;
    Ok(RunDiff {
        a: a.to_owned(),
        b: b.to_owned(),
        requests,
    })
}

// ---------------------------------------------------------------------------
// Cross-service summary diff (assertions, status/errors, steps, published, latency)
// ---------------------------------------------------------------------------

/// Change in a request-level transport or script error message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorChange {
    /// Error in the older run A, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    /// Error in the newer run B, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
}

/// Request-level status code flip, error change, or presence difference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestOutcomeDiff {
    /// Request file path.
    pub request: String,
    /// Execution identity (`path`, `iteration`, `occurrence`).
    pub key: RequestKey,
    /// HTTP method.
    pub method: String,
    /// Whether the request ran in both runs or only one.
    pub presence: Presence,
    /// Old and new HTTP status codes when they differ.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_flip: Option<(Option<u16>, Option<u16>)>,
    /// Old and new request-level error messages when they differ.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_change: Option<ErrorChange>,
}

impl RequestOutcomeDiff {
    /// Whether this request outcome represents a regression in run B.
    pub fn is_regression(&self) -> bool {
        if let Some(err) = &self.error_change
            && err.new.is_some()
        {
            return true;
        }
        if let Some((old, new)) = self.status_flip {
            let old_ok = old.is_some_and(|c| c < 400);
            let new_ok = new.is_some_and(|c| c < 400);
            if old_ok && !new_ok {
                return true;
            }
        }
        false
    }
}

/// Kind of assertion outcome flip between two runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssertionFlipKind {
    /// Passed (or skipped) in A, failed in B.
    NewlyFailing,
    /// Failed in A, passed in B.
    NewlyPassing,
    /// Failed in both A and B, with a different error message.
    ErrorChanged,
    /// Assertion only present in B.
    Added,
    /// Assertion only present in A.
    Removed,
}

fn is_zero_usize(n: &usize) -> bool {
    *n == 0
}

/// One assertion whose pass/fail outcome or error message changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AssertionFlip {
    /// Request file path.
    pub request: String,
    /// Execution identity.
    pub key: RequestKey,
    /// Assertion name.
    pub name: String,
    /// Zero-based occurrence of `name` within the request (for duplicate assertion names).
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub occurrence: usize,
    /// Kind of flip.
    pub kind: AssertionFlipKind,
    /// Status in A (`"passed"`, `"failed"`, `"skipped"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_status: Option<String>,
    /// Status in B (`"passed"`, `"failed"`, `"skipped"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_status: Option<String>,
    /// Error message in A, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_error: Option<String>,
    /// Error message in B, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_error: Option<String>,
}

impl AssertionFlip {
    /// Whether this flip represents a regression in run B.
    pub fn is_regression(&self) -> bool {
        matches!(
            self.kind,
            AssertionFlipKind::NewlyFailing | AssertionFlipKind::ErrorChanged
        ) || (self.kind == AssertionFlipKind::Added && self.new_status.as_deref() == Some("failed"))
    }
}

/// Kind of cross-service step difference between two runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepChangeKind {
    /// Step ran only in B.
    Added,
    /// Step ran only in A.
    Removed,
    /// Step succeeded in A and failed in B.
    NewlyFailing,
    /// Step failed in A and succeeded in B.
    NewlyPassing,
    /// Step outcome changed while keeping the same pass/fail status.
    OutcomeChanged,
    /// Step target changed for the same `(kind, name)` operation.
    TargetChanged,
}

/// Difference of one cross-service step (DB, Kafka, Redis, logs, traces, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepDiff {
    /// Request file path.
    pub request: String,
    /// Execution identity.
    pub key: RequestKey,
    /// Raw step kind (`db`, `messages`, `logs`, `traces`, `mail`, ...).
    pub step_kind: String,
    /// Normalized service label (`db`, `kafka`, `redis`, `logs`, `traces`, ...).
    pub service: String,
    /// Operation name (`query`, `wait`, `exec`, `get`, ...).
    pub name: String,
    /// What changed.
    pub change: StepChangeKind,
    /// Target in A, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_target: Option<String>,
    /// Target in B, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_target: Option<String>,
    /// Outcome in A, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_outcome: Option<String>,
    /// Outcome in B, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_outcome: Option<String>,
    /// Step success flags in `(A, B)`.
    pub ok: (Option<bool>, Option<bool>),
    /// Step durations in `(A, B)` in milliseconds.
    pub duration_ms: (Option<u64>, Option<u64>),
}

impl StepDiff {
    /// Whether this step difference represents a regression in run B.
    pub fn is_regression(&self) -> bool {
        self.change == StepChangeKind::NewlyFailing
            || (self.change == StepChangeKind::Added && self.ok.1 == Some(false))
            || (self.change == StepChangeKind::TargetChanged
                && self.ok.0 == Some(true)
                && self.ok.1 == Some(false))
    }
}

/// Difference in a `rigel.evidence.publish` key between two runs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PublishedDiff {
    /// Request file path.
    pub request: String,
    /// Execution identity.
    pub key: RequestKey,
    /// Evidence key name.
    pub evidence_key: String,
    /// Added, removed, or changed.
    pub kind: ChangeKind,
    /// Value in A.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<Value>,
    /// Value in B.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<Value>,
}

/// Per-request latency delta and regression flag.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LatencyDiff {
    /// Request file path.
    pub request: String,
    /// Execution identity.
    pub key: RequestKey,
    /// Duration in older run A (ms).
    pub a_ms: u64,
    /// Duration in newer run B (ms).
    pub b_ms: u64,
    /// `b_ms - a_ms` (ms).
    pub delta_ms: i64,
    /// Percentage change `((b - a) / a) * 100.0`; `None` when `a_ms == 0`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent_change: Option<f64>,
    /// True when `delta_ms >= LATENCY_REGRESSION_MS` and
    /// `percent_change >= LATENCY_REGRESSION_PCT` (or `a_ms == 0 && delta_ms >= LATENCY_REGRESSION_MS`).
    pub regression: bool,
}

/// Cross-service diff between two run summaries (`a` older, `b` newer):
/// status/error flips, assertion flips, cross-service step diffs,
/// published evidence diffs, and per-request latency regressions.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct CrossServiceDiff {
    /// Request-level status code flips, error message changes, and added/removed requests.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outcomes: Vec<RequestOutcomeDiff>,
    /// Assertion flips (newly failing, newly passing, error changed, added, removed).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub assertions: Vec<AssertionFlip>,
    /// Cross-service step diffs (DB, Kafka, Redis, messages, logs, traces, capture, probes).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepDiff>,
    /// `rigel.evidence.publish` key diffs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub published: Vec<PublishedDiff>,
    /// Per-request latency deltas (notable regressions first, then largest delta).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub latencies: Vec<LatencyDiff>,
    /// Overall run duration `(a_ms, b_ms)`.
    pub duration_ms: (u64, u64),
}

impl CrossServiceDiff {
    /// Whether any regression (assertion, outcome, step, or latency) was detected.
    pub fn has_regressions(&self) -> bool {
        self.outcomes.iter().any(RequestOutcomeDiff::is_regression)
            || self.assertions.iter().any(AssertionFlip::is_regression)
            || self.steps.iter().any(StepDiff::is_regression)
            || self.latencies.iter().any(|l| l.regression)
    }

    /// Requests flagged as latency regressions.
    pub fn latency_regressions(&self) -> impl Iterator<Item = &LatencyDiff> {
        self.latencies.iter().filter(|l| l.regression)
    }

    /// Newly failing assertions.
    pub fn newly_failing_assertions(&self) -> impl Iterator<Item = &AssertionFlip> {
        self.assertions
            .iter()
            .filter(|a| a.kind == AssertionFlipKind::NewlyFailing)
    }

    /// Newly passing assertions.
    pub fn newly_passing_assertions(&self) -> impl Iterator<Item = &AssertionFlip> {
        self.assertions
            .iter()
            .filter(|a| a.kind == AssertionFlipKind::NewlyPassing)
    }

    /// Regressing cross-service steps.
    pub fn step_regressions(&self) -> impl Iterator<Item = &StepDiff> {
        self.steps.iter().filter(|s| s.is_regression())
    }

    /// True when no outcome, assertion, step, published, or latency regression differs.
    pub fn is_empty(&self) -> bool {
        self.outcomes.is_empty()
            && self.assertions.is_empty()
            && self.steps.is_empty()
            && self.published.is_empty()
            && !self.latencies.iter().any(|l| l.regression)
    }
}

/// Classify a cross-service step into a concise service label
/// (`kafka`, `redis`, `db`, `logs`, `traces`, `messages`, `mail`, ...).
pub fn step_service(step: &Step) -> String {
    let text = format!("{} {} {}", step.kind, step.name, step.target).to_ascii_lowercase();
    if text.contains("kafka") {
        "kafka".to_owned()
    } else if text.contains("redis") {
        "redis".to_owned()
    } else {
        let k = step.kind.trim().to_ascii_lowercase();
        if k.is_empty() { "step".to_owned() } else { k }
    }
}

/// Compute `(delta_ms, percent_change, is_regression)` for a pair of durations.
///
/// A notable regression is `delta_ms >= LATENCY_REGRESSION_MS` (+50 ms) and
/// `percent_change >= LATENCY_REGRESSION_PCT` (+50%), or `a_ms == 0` with
/// `delta_ms >= LATENCY_REGRESSION_MS`.
pub fn is_latency_regression(a_ms: u64, b_ms: u64) -> (i64, Option<f64>, bool) {
    let delta_ms = b_ms as i64 - a_ms as i64;
    if a_ms == 0 {
        let reg = delta_ms >= LATENCY_REGRESSION_MS;
        return (delta_ms, None, reg);
    }
    let pct = (delta_ms as f64 / a_ms as f64) * 100.0;
    let reg = delta_ms >= LATENCY_REGRESSION_MS && pct >= LATENCY_REGRESSION_PCT;
    (delta_ms, Some(pct), reg)
}

fn test_status_str(s: TestStatus) -> &'static str {
    match s {
        TestStatus::Passed => "passed",
        TestStatus::Failed => "failed",
        TestStatus::Skipped => "skipped",
    }
}

/// Strip volatile timing notes (` (connection reused, run 4 ms)`) and Kafka
/// publish partition/offset notes (` (partition 2, offset 418)`) when checking
/// whether two step outcomes meaningfully changed.
fn normalize_step_outcome(mut outcome: &str) -> &str {
    // 1. Strip trailing `call_info` timing note (` (...run N ms)`).
    if let Some(open) = outcome.rfind(" (")
        && outcome.ends_with(')')
    {
        let inside = &outcome[open + 2..outcome.len() - 1];
        if inside.contains("run ") && inside.ends_with(" ms") {
            outcome = &outcome[..open];
        }
    }
    // 2. Strip trailing Kafka publish partition/offset (` (partition P, offset O)`).
    if let Some(open) = outcome.rfind(" (partition ")
        && outcome.ends_with(')')
    {
        let inside = &outcome[open + 2..outcome.len() - 1];
        if let Some(rest) = inside.strip_prefix("partition ")
            && let Some((part, off)) = rest.split_once(", offset ")
            && !part.is_empty()
            && !off.is_empty()
            && part.bytes().all(|b| b.is_ascii_digit())
            && off.bytes().all(|b| b.is_ascii_digit())
        {
            outcome = &outcome[..open];
        }
    }
    outcome
}

/// Assign a stable [`RequestKey`] to each non-skipped result in execution order.
pub(crate) fn keyed_results(results: &[RequestResult]) -> Vec<(RequestKey, &RequestResult)> {
    let mut counts: HashMap<(u32, &str), u32> = HashMap::new();
    let mut out = Vec::with_capacity(results.len());
    for r in results.iter().filter(|r| !r.skipped) {
        let occ = counts.entry((r.iteration, r.path.as_str())).or_insert(0);
        let key = RequestKey {
            path: r.path.clone(),
            iteration: r.iteration,
            occurrence: *occ,
        };
        *occ += 1;
        out.push((key, r));
    }
    out
}

fn index_tests(
    tests: &[rigel_script::TestResult],
) -> Vec<((String, usize), &rigel_script::TestResult)> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut map = Vec::with_capacity(tests.len());
    for t in tests {
        let n = counts.entry(t.name.as_str()).or_insert(0);
        map.push(((t.name.clone(), *n), t));
        *n += 1;
    }
    map
}

fn diff_request_assertions(
    key: &RequestKey,
    ra: &RequestResult,
    rb: &RequestResult,
    out: &mut Vec<AssertionFlip>,
) {
    let list_a = index_tests(&ra.tests);
    let list_b = index_tests(&rb.tests);
    let map_a: HashMap<&(String, usize), &rigel_script::TestResult> =
        list_a.iter().map(|(k, v)| (k, *v)).collect();
    let mut seen = std::collections::HashSet::new();

    for (k, tb) in &list_b {
        match map_a.get(k) {
            Some(ta) => {
                seen.insert(k.clone());
                let kind = match (ta.status, tb.status) {
                    (TestStatus::Passed | TestStatus::Skipped, TestStatus::Failed) => {
                        Some(AssertionFlipKind::NewlyFailing)
                    }
                    (TestStatus::Failed, TestStatus::Passed) => {
                        Some(AssertionFlipKind::NewlyPassing)
                    }
                    (TestStatus::Failed, TestStatus::Failed) if ta.error != tb.error => {
                        Some(AssertionFlipKind::ErrorChanged)
                    }
                    _ => None,
                };
                if let Some(kind) = kind {
                    out.push(AssertionFlip {
                        request: rb.path.clone(),
                        key: key.clone(),
                        name: tb.name.clone(),
                        occurrence: k.1,
                        kind,
                        old_status: Some(test_status_str(ta.status).to_owned()),
                        new_status: Some(test_status_str(tb.status).to_owned()),
                        old_error: ta.error.clone(),
                        new_error: tb.error.clone(),
                    });
                }
            }
            None => {
                out.push(AssertionFlip {
                    request: rb.path.clone(),
                    key: key.clone(),
                    name: tb.name.clone(),
                    occurrence: k.1,
                    kind: AssertionFlipKind::Added,
                    old_status: None,
                    new_status: Some(test_status_str(tb.status).to_owned()),
                    old_error: None,
                    new_error: tb.error.clone(),
                });
            }
        }
    }
    for (k, ta) in &list_a {
        if !seen.contains(k) {
            out.push(AssertionFlip {
                request: ra.path.clone(),
                key: key.clone(),
                name: ta.name.clone(),
                occurrence: k.1,
                kind: AssertionFlipKind::Removed,
                old_status: Some(test_status_str(ta.status).to_owned()),
                new_status: None,
                old_error: ta.error.clone(),
                new_error: None,
            });
        }
    }
}

fn diff_request_steps(
    request: &str,
    key: &RequestKey,
    steps_a: &[Step],
    steps_b: &[Step],
    out: &mut Vec<StepDiff>,
) {
    // Pass 1: exact match on (kind, name, target) in occurrence order.
    let mut unmatched_a: Vec<bool> = vec![true; steps_a.len()];
    let mut unmatched_b: Vec<bool> = vec![true; steps_b.len()];

    for (bi, sb) in steps_b.iter().enumerate() {
        if let Some(ai) = steps_a.iter().enumerate().find_map(|(ai, sa)| {
            (unmatched_a[ai] && sa.kind == sb.kind && sa.name == sb.name && sa.target == sb.target)
                .then_some(ai)
        }) {
            unmatched_a[ai] = false;
            unmatched_b[bi] = false;
            let sa = &steps_a[ai];
            let change = match (sa.ok, sb.ok) {
                (true, false) => Some(StepChangeKind::NewlyFailing),
                (false, true) => Some(StepChangeKind::NewlyPassing),
                _ if normalize_step_outcome(&sa.outcome) != normalize_step_outcome(&sb.outcome) => {
                    Some(StepChangeKind::OutcomeChanged)
                }
                _ => None,
            };
            if let Some(change) = change {
                out.push(StepDiff {
                    request: request.to_owned(),
                    key: key.clone(),
                    step_kind: sb.kind.clone(),
                    service: step_service(sb),
                    name: sb.name.clone(),
                    change,
                    old_target: Some(sa.target.clone()),
                    new_target: Some(sb.target.clone()),
                    old_outcome: Some(sa.outcome.clone()),
                    new_outcome: Some(sb.outcome.clone()),
                    ok: (Some(sa.ok), Some(sb.ok)),
                    duration_ms: (Some(sa.duration_ms), Some(sb.duration_ms)),
                });
            }
        }
    }

    // Pass 2: remaining unmatched steps sharing (kind, name) -> target changed.
    for (bi, sb) in steps_b.iter().enumerate() {
        if !unmatched_b[bi] {
            continue;
        }
        if let Some(ai) = steps_a.iter().enumerate().find_map(|(ai, sa)| {
            (unmatched_a[ai] && sa.kind == sb.kind && sa.name == sb.name).then_some(ai)
        }) {
            unmatched_a[ai] = false;
            unmatched_b[bi] = false;
            let sa = &steps_a[ai];
            out.push(StepDiff {
                request: request.to_owned(),
                key: key.clone(),
                step_kind: sb.kind.clone(),
                service: step_service(sb),
                name: sb.name.clone(),
                change: StepChangeKind::TargetChanged,
                old_target: Some(sa.target.clone()),
                new_target: Some(sb.target.clone()),
                old_outcome: Some(sa.outcome.clone()),
                new_outcome: Some(sb.outcome.clone()),
                ok: (Some(sa.ok), Some(sb.ok)),
                duration_ms: (Some(sa.duration_ms), Some(sb.duration_ms)),
            });
        }
    }

    // Pass 3: remaining in B are added; remaining in A are removed.
    for (bi, sb) in steps_b.iter().enumerate() {
        if unmatched_b[bi] {
            out.push(StepDiff {
                request: request.to_owned(),
                key: key.clone(),
                step_kind: sb.kind.clone(),
                service: step_service(sb),
                name: sb.name.clone(),
                change: StepChangeKind::Added,
                old_target: None,
                new_target: Some(sb.target.clone()),
                old_outcome: None,
                new_outcome: Some(sb.outcome.clone()),
                ok: (None, Some(sb.ok)),
                duration_ms: (None, Some(sb.duration_ms)),
            });
        }
    }
    for (ai, sa) in steps_a.iter().enumerate() {
        if unmatched_a[ai] {
            out.push(StepDiff {
                request: request.to_owned(),
                key: key.clone(),
                step_kind: sa.kind.clone(),
                service: step_service(sa),
                name: sa.name.clone(),
                change: StepChangeKind::Removed,
                old_target: Some(sa.target.clone()),
                new_target: None,
                old_outcome: Some(sa.outcome.clone()),
                new_outcome: None,
                ok: (Some(sa.ok), None),
                duration_ms: (Some(sa.duration_ms), None),
            });
        }
    }
}

fn diff_request_published(
    request: &str,
    key: &RequestKey,
    pa: &BTreeMap<String, Value>,
    pb: &BTreeMap<String, Value>,
    out: &mut Vec<PublishedDiff>,
) {
    for (k, va) in pa {
        match pb.get(k) {
            Some(vb) if vb == va => {}
            Some(vb) => out.push(PublishedDiff {
                request: request.to_owned(),
                key: key.clone(),
                evidence_key: k.clone(),
                kind: ChangeKind::Changed,
                old: Some(va.clone()),
                new: Some(vb.clone()),
            }),
            None => out.push(PublishedDiff {
                request: request.to_owned(),
                key: key.clone(),
                evidence_key: k.clone(),
                kind: ChangeKind::Removed,
                old: Some(va.clone()),
                new: None,
            }),
        }
    }
    for (k, vb) in pb.iter().filter(|(k, _)| !pa.contains_key(*k)) {
        out.push(PublishedDiff {
            request: request.to_owned(),
            key: key.clone(),
            evidence_key: k.clone(),
            kind: ChangeKind::Added,
            old: None,
            new: Some(vb.clone()),
        });
    }
}

/// Pure cross-service diff between two run summaries (`a` older, `b` newer).
///
/// Computes status/error flips, assertion flips, cross-service step diffs
/// (`db`, `kafka`, `redis`, `messages`, `logs`, `traces`, capture, probes),
/// `published` evidence key diffs, and per-request latency regressions.
pub fn diff_summaries(a: &RunSummary, b: &RunSummary) -> CrossServiceDiff {
    let ka = keyed_results(&a.results);
    let kb = keyed_results(&b.results);
    let by_key_a: HashMap<RequestKey, &RequestResult> =
        ka.iter().map(|(k, r)| (k.clone(), *r)).collect();
    let mut seen = std::collections::HashSet::new();

    let mut diff = CrossServiceDiff {
        duration_ms: (a.duration_ms, b.duration_ms),
        ..CrossServiceDiff::default()
    };

    for (key, rb) in &kb {
        match by_key_a.get(key) {
            Some(ra) => {
                seen.insert(key.clone());
                let status_flip = (ra.status != rb.status).then_some((ra.status, rb.status));
                let error_change = (ra.error != rb.error).then(|| ErrorChange {
                    old: ra.error.clone(),
                    new: rb.error.clone(),
                });
                if status_flip.is_some() || error_change.is_some() {
                    diff.outcomes.push(RequestOutcomeDiff {
                        request: rb.path.clone(),
                        key: key.clone(),
                        method: rb.method.clone(),
                        presence: Presence::Both,
                        status_flip,
                        error_change,
                    });
                }
                diff_request_assertions(key, ra, rb, &mut diff.assertions);
                diff_request_steps(&rb.path, key, &ra.steps, &rb.steps, &mut diff.steps);
                diff_request_published(
                    &rb.path,
                    key,
                    &ra.published,
                    &rb.published,
                    &mut diff.published,
                );
                let (delta_ms, percent_change, regression) =
                    is_latency_regression(ra.time_ms, rb.time_ms);
                diff.latencies.push(LatencyDiff {
                    request: rb.path.clone(),
                    key: key.clone(),
                    a_ms: ra.time_ms,
                    b_ms: rb.time_ms,
                    delta_ms,
                    percent_change,
                    regression,
                });
            }
            None => {
                diff.outcomes.push(RequestOutcomeDiff {
                    request: rb.path.clone(),
                    key: key.clone(),
                    method: rb.method.clone(),
                    presence: Presence::Added,
                    status_flip: rb.status.map(|s| (None, Some(s))),
                    error_change: rb.error.as_ref().map(|e| ErrorChange {
                        old: None,
                        new: Some(e.clone()),
                    }),
                });
                for ((_, occ), tb) in index_tests(&rb.tests) {
                    diff.assertions.push(AssertionFlip {
                        request: rb.path.clone(),
                        key: key.clone(),
                        name: tb.name.clone(),
                        occurrence: occ,
                        kind: AssertionFlipKind::Added,
                        old_status: None,
                        new_status: Some(test_status_str(tb.status).to_owned()),
                        old_error: None,
                        new_error: tb.error.clone(),
                    });
                }
                diff_request_steps(&rb.path, key, &[], &rb.steps, &mut diff.steps);
                diff_request_published(
                    &rb.path,
                    key,
                    &BTreeMap::new(),
                    &rb.published,
                    &mut diff.published,
                );
            }
        }
    }

    for (key, ra) in &ka {
        if seen.contains(key) {
            continue;
        }
        diff.outcomes.push(RequestOutcomeDiff {
            request: ra.path.clone(),
            key: key.clone(),
            method: ra.method.clone(),
            presence: Presence::Removed,
            status_flip: ra.status.map(|s| (Some(s), None)),
            error_change: ra.error.as_ref().map(|e| ErrorChange {
                old: Some(e.clone()),
                new: None,
            }),
        });
        for ((_, occ), ta) in index_tests(&ra.tests) {
            diff.assertions.push(AssertionFlip {
                request: ra.path.clone(),
                key: key.clone(),
                name: ta.name.clone(),
                occurrence: occ,
                kind: AssertionFlipKind::Removed,
                old_status: Some(test_status_str(ta.status).to_owned()),
                new_status: None,
                old_error: ta.error.clone(),
                new_error: None,
            });
        }
        diff_request_steps(&ra.path, key, &ra.steps, &[], &mut diff.steps);
        diff_request_published(
            &ra.path,
            key,
            &ra.published,
            &BTreeMap::new(),
            &mut diff.published,
        );
    }

    diff.latencies.sort_by(|x, y| {
        y.regression
            .cmp(&x.regression)
            .then_with(|| y.delta_ms.cmp(&x.delta_ms))
            .then_with(|| x.request.cmp(&y.request))
    });
    diff
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ig(v: &[&str]) -> Vec<IgnorePath> {
        v.iter().map(|p| IgnorePath::parse(p).unwrap()).collect()
    }

    #[test]
    fn json_diff_paths() {
        let a = json!({"name": "a", "n": 1, "gone": true, "nested": {"x": [1, 2, 3]}});
        let b = json!({"name": "b", "n": 1, "new": null, "nested": {"x": [1, 5]}});
        let (c, more) = diff_json(&a, &b, &[]);
        assert!(!more);
        let paths: Vec<_> = c.iter().map(|c| (c.path.as_str(), c.kind)).collect();
        assert_eq!(
            paths,
            [
                ("$.name", ChangeKind::Changed),
                ("$.gone", ChangeKind::Removed),
                ("$.nested.x[1]", ChangeKind::Changed),
                ("$.nested.x[2]", ChangeKind::Removed),
                ("$.new", ChangeKind::Added),
            ]
        );
        assert_eq!(c[0].old, Some(json!("a")));
        assert_eq!(c[0].new, Some(json!("b")));
    }

    #[test]
    fn arrays_match_by_id() {
        let a = json!({"items": [{"id": 1, "v": "a"}, {"id": 2, "v": "b"}, {"id": 3, "v": "c"}]});
        // Reordered, one changed, one removed, one added.
        let b = json!({"items": [{"id": 3, "v": "c"}, {"id": 1, "v": "A"}, {"id": "x", "v": "n"}]});
        let (c, _) = diff_json(&a, &b, &[]);
        let paths: Vec<_> = c.iter().map(|c| (c.path.as_str(), c.kind)).collect();
        assert_eq!(
            paths,
            [
                ("$.items[id=1].v", ChangeKind::Changed),
                ("$.items[id=2]", ChangeKind::Removed),
                ("$.items[id=\"x\"]", ChangeKind::Added),
            ]
        );
        // Duplicate ids fall back to index matching.
        let a = json!([{"id": 1}, {"id": 1}]);
        let b = json!([{"id": 1}, {"id": 2}]);
        assert_eq!(diff_json(&a, &b, &[]).0[0].path, "$[1].id");
    }

    #[test]
    fn ignore_paths() {
        let a = json!({"createdAt": 1, "meta": {"t": 1, "u": 1}, "items": [{"id": 1, "ts": 1, "v": 1}], "deep": {"x": {"requestId": 1}}, "odd key": 1});
        let b = json!({"createdAt": 2, "meta": {"t": 2, "u": 2}, "items": [{"id": 1, "ts": 2, "v": 2}], "deep": {"x": {"requestId": 2}}, "odd key": 2});
        let (c, _) = diff_json(
            &a,
            &b,
            &ig(&[
                "$.createdAt",
                "$.meta",
                "$.items[*].ts",
                "$..requestId",
                "$['odd key']",
            ]),
        );
        let paths: Vec<_> = c.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["$.items[id=1].v"]);
        assert_eq!(diff_json(&a, &b, &ig(&["$.items[0]", "$.*"])).0.len(), 0);
        assert!(IgnorePath::parse("createdAt").is_err());
        assert!(IgnorePath::parse("$.a[").is_err());
        assert!(IgnorePath::parse("$.a[x]").is_err());
        assert_eq!(
            IgnorePath::parse("$..a['b.c'][2].*").unwrap().0,
            vec![
                Tok::Descend(Sel::Key("a".into())),
                Tok::Child(Sel::Key("b.c".into())),
                Tok::Child(Sel::Index(2)),
                Tok::Child(Sel::Any),
            ]
        );
    }

    #[test]
    fn selection_is_bounded_while_expanding() {
        let v = Value::Array(vec![Value::Null; 50_000]);
        let mut out = Vec::new();
        descend(&v, &Sel::Any, &mut out, 0);
        assert!(out.len() <= 10_000, "{}", out.len());
        let mut out = Vec::new();
        children(&v, &Sel::Any, &mut out);
        assert!(out.len() <= 10_000, "{}", out.len());
    }

    #[test]
    fn quoted_keys_unescape_and_lists_are_rejected() {
        assert_eq!(
            IgnorePath::parse(r#"$["a\"b"]['c\'d']['e\\f']"#).unwrap().0,
            vec![
                Tok::Child(Sel::Key("a\"b".into())),
                Tok::Child(Sel::Key("c'd".into())),
                Tok::Child(Sel::Key("e\\f".into())),
            ]
        );
        assert!(IgnorePath::parse("$['a','b']").is_err());
        assert!(IgnorePath::parse(r#"$["a","b"]"#).is_err());
    }

    fn resp(path: &str, status: u16, headers: &[(&str, &str)], body: &str) -> StoredResponse {
        StoredResponse {
            path: path.into(),
            method: "GET".into(),
            status: Some(status),
            stored: true,
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            size: body.len() as u64,
            hash: Some(body.len().to_string()),
            body: Some(body.into()),
            ..StoredResponse::default()
        }
    }

    #[test]
    fn request_level_diff() {
        let a = vec![
            resp(
                "users",
                200,
                &[
                    ("Date", "x"),
                    ("Set-Cookie", "sid=1; Path=/"),
                    ("ETag", "1"),
                    ("X-A", "1"),
                ],
                r#"{"n":1,"createdAt":1}"#,
            ),
            resp("gone", 200, &[], "{}"),
            resp("text", 200, &[], "hello"),
        ];
        let b = vec![
            resp(
                "users",
                201,
                &[
                    ("date", "y"),
                    ("set-cookie", "sid=2; Path=/"),
                    ("ETag", "2"),
                    ("X-B", "1"),
                ],
                r#"{"n":2,"createdAt":2}"#,
            ),
            resp("new", 200, &[], "{}"),
            resp("text", 200, &[], "world"),
        ];
        let mut rules = DiffRules {
            ignore: vec!["$.createdAt".into()],
            ..DiffRules::default()
        };
        rules.requests.insert(
            "users".into(),
            rigel_model::diff_rules::IgnoreRules {
                ignore: vec![],
                ignore_headers: vec!["etag".into()],
            },
        );
        let d = diff_responses(&a, &b, &rules).unwrap();
        assert_eq!(d.len(), 4);
        let u = &d[0];
        assert_eq!(u.status, Some((Some(200), Some(201))));
        let names: Vec<_> = u.headers.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["x-a", "x-b"]);
        assert_eq!(u.body.len(), 1);
        assert_eq!(u.body[0].path, "$.n");
        assert_eq!(u.change_count(), 4);
        assert_eq!(d[1].presence, Presence::Added);
        assert_eq!(d[2].body[0].old, Some(json!("hello")));
        assert_eq!(d[3].presence, Presence::Removed);
        let bad = DiffRules {
            ignore: vec!["nope".into()],
            ..DiffRules::default()
        };
        assert!(diff_responses(&a, &b, &bad).is_err());
        // Ignoring `$` skips the body entirely.
        let all = DiffRules {
            ignore: vec!["$".into()],
            ..DiffRules::default()
        };
        assert!(diff_responses(&a, &b, &all).unwrap()[2].body.is_empty());
    }

    #[test]
    fn unstored_and_binary_bodies() {
        let mut a = resp("r", 200, &[], "x");
        let mut b = resp("r", 200, &[], "y");
        a.stored = false;
        let d = diff_responses(&[a.clone()], &[b.clone()], &DiffRules::default()).unwrap();
        assert!(!d[0].differs());
        assert_eq!(d[0].notes.len(), 1);
        a.stored = true;
        a.body = None;
        a.binary = true;
        a.hash = Some("aaa".into());
        b.body = None;
        b.binary = true;
        b.hash = Some("bbb".into());
        let d = diff_responses(&[a], &[b], &DiffRules::default()).unwrap();
        assert_eq!(d[0].body.len(), 1);
    }

    fn req_result(path: &str, status: Option<u16>, ms: u64) -> RequestResult {
        RequestResult {
            iteration: 0,
            path: path.into(),
            name: path.into(),
            folders: vec![],
            method: "POST".into(),
            url: format!("https://api.example.test/{path}"),
            status,
            status_text: String::new(),
            time_ms: ms,
            time_us: 0,
            size: 0,
            tests: vec![],
            console: vec![],
            error: None,
            skipped: false,
            visualizer: None,
            published: BTreeMap::new(),
            attempts: 1,
            flaky: false,
            quarantined: false,
            steps: vec![],
            failure: None,
        }
    }

    fn mk_step(kind: &str, name: &str, target: &str, ok: bool, outcome: &str) -> Step {
        Step {
            kind: kind.into(),
            name: name.into(),
            target: target.into(),
            at_ms: 10,
            duration_ms: 15,
            ok,
            outcome: outcome.into(),
            artifact: None,
        }
    }

    fn mk_summary(results: Vec<RequestResult>, duration_ms: u64) -> RunSummary {
        RunSummary {
            collection: "orders-e2e".into(),
            environment: Some("staging".into()),
            results,
            stats: Default::default(),
            duration_ms,
            seed: 42,
            run_id: "r1".into(),
            hooks: vec![],
            cancelled: false,
            variables: Default::default(),
            project: None,
            plain_summary: vec![],
        }
    }

    #[test]
    fn cross_service_assertion_and_outcome_flips() {
        use rigel_script::TestResult;
        let mut a1 = req_result("orders/create.req.toml", Some(201), 100);
        a1.tests = vec![
            TestResult {
                name: "status 201".into(),
                status: TestStatus::Passed,
                error: None,
            },
            TestResult {
                name: "legacy check".into(),
                status: TestStatus::Failed,
                error: Some("old err".into()),
            },
            TestResult {
                name: "error drifts".into(),
                status: TestStatus::Failed,
                error: Some("expected 1, got 2".into()),
            },
        ];
        let mut b1 = req_result("orders/create.req.toml", Some(500), 110);
        b1.error = Some("upstream timeout".into());
        b1.tests = vec![
            TestResult {
                name: "status 201".into(),
                status: TestStatus::Failed,
                error: Some("expected 201, got 500".into()),
            },
            TestResult {
                name: "legacy check".into(),
                status: TestStatus::Passed,
                error: None,
            },
            TestResult {
                name: "error drifts".into(),
                status: TestStatus::Failed,
                error: Some("expected 1, got 3".into()),
            },
        ];
        let d = diff_summaries(&mk_summary(vec![a1], 100), &mk_summary(vec![b1], 110));
        assert!(d.has_regressions());
        assert_eq!(d.outcomes.len(), 1);
        assert_eq!(d.outcomes[0].status_flip, Some((Some(201), Some(500))));
        assert_eq!(
            d.outcomes[0].error_change.as_ref().unwrap().new.as_deref(),
            Some("upstream timeout")
        );
        assert!(d.outcomes[0].is_regression());
        assert_eq!(d.newly_failing_assertions().count(), 1);
        assert_eq!(d.newly_passing_assertions().count(), 1);
        assert!(
            d.assertions
                .iter()
                .any(|f| f.name == "error drifts" && f.kind == AssertionFlipKind::ErrorChanged)
        );
    }

    #[test]
    fn cross_service_step_and_published_diffs() {
        let mut a1 = req_result("orders/create.req.toml", Some(201), 80);
        a1.steps = vec![
            mk_step(
                "db",
                "query",
                "pg: SELECT status FROM orders",
                true,
                "1 row(s) (connection reused, run 3 ms)",
            ),
            mk_step("messages", "wait", "kafka:orders.created", true, "matched"),
            mk_step("messages", "get", "redis:cart:42", true, "hit"),
            mk_step("logs", "query", "service=orders v1", true, "2 lines"),
            mk_step("traces", "wait", "span=checkout", true, "found"),
        ];
        a1.published.insert("order_id".into(), json!("ord-1"));
        a1.published.insert("old_key".into(), json!(true));

        let mut b1 = req_result("orders/create.req.toml", Some(201), 90);
        b1.steps = vec![
            // Only timing jitter changed -> must NOT be reported as a diff.
            mk_step(
                "db",
                "query",
                "pg: SELECT status FROM orders",
                true,
                "1 row(s) (connection reused, run 9 ms)",
            ),
            // Newly failing Kafka step.
            mk_step(
                "messages",
                "wait",
                "kafka:orders.created",
                false,
                "timed out",
            ),
            // Outcome changed while ok stayed true.
            mk_step("messages", "get", "redis:cart:42", true, "miss"),
            // Target changed for same (kind, name).
            mk_step("logs", "query", "service=orders v2", true, "2 lines"),
            // traces removed; mail added.
            mk_step("mail", "wait", "to=buyer@test", false, "no message"),
        ];
        b1.published.insert("order_id".into(), json!("ord-2"));
        b1.published.insert("new_key".into(), json!(99));

        let d = diff_summaries(&mk_summary(vec![a1], 80), &mk_summary(vec![b1], 90));
        assert!(d.has_regressions());
        // DB step with identical normalized outcome is skipped.
        assert!(!d.steps.iter().any(|s| s.service == "db"));
        assert!(
            d.steps
                .iter()
                .any(|s| s.service == "kafka" && s.change == StepChangeKind::NewlyFailing)
        );
        assert!(
            d.steps
                .iter()
                .any(|s| s.service == "redis" && s.change == StepChangeKind::OutcomeChanged)
        );
        assert!(
            d.steps
                .iter()
                .any(|s| s.service == "logs" && s.change == StepChangeKind::TargetChanged)
        );
        assert!(d.steps.iter().any(|s| s.service == "mail"
            && s.change == StepChangeKind::Added
            && s.is_regression()));
        assert!(
            d.steps
                .iter()
                .any(|s| s.service == "traces" && s.change == StepChangeKind::Removed)
        );
        assert_eq!(d.published.len(), 3);
        assert!(
            d.published
                .iter()
                .any(|p| p.evidence_key == "order_id" && p.kind == ChangeKind::Changed)
        );
        assert!(
            d.published
                .iter()
                .any(|p| p.evidence_key == "old_key" && p.kind == ChangeKind::Removed)
        );
        assert!(
            d.published
                .iter()
                .any(|p| p.evidence_key == "new_key" && p.kind == ChangeKind::Added)
        );
    }

    #[test]
    fn latency_regression_thresholds() {
        // Below 50ms absolute even if +200% -> not flagged.
        assert!(!is_latency_regression(10, 30).2);
        // Below +50% relative even if +60ms -> not flagged.
        assert!(!is_latency_regression(1000, 1060).2);
        // Exactly +50% and +50ms -> flagged.
        let (delta, pct, reg) = is_latency_regression(100, 150);
        assert_eq!(delta, 50);
        assert!((pct.unwrap() - 50.0).abs() < 1e-6);
        assert!(reg);
        // Zero baseline with >= +50ms -> flagged, pct None.
        let (delta0, pct0, reg0) = is_latency_regression(0, 60);
        assert_eq!(delta0, 60);
        assert!(pct0.is_none());
        assert!(reg0);
        // Speedup -> not flagged.
        assert!(!is_latency_regression(200, 80).2);

        let a = mk_summary(
            vec![
                req_result("fast.req.toml", Some(200), 10),
                req_result("slow.req.toml", Some(200), 100),
                req_result("steady.req.toml", Some(200), 1000),
            ],
            1110,
        );
        let b = mk_summary(
            vec![
                req_result("fast.req.toml", Some(200), 30),
                req_result("slow.req.toml", Some(200), 220),
                req_result("steady.req.toml", Some(200), 1060),
            ],
            1310,
        );
        let d = diff_summaries(&a, &b);
        assert_eq!(d.latency_regressions().count(), 1);
        assert_eq!(d.latencies[0].request, "slow.req.toml");
        assert!(d.latencies[0].regression);
        assert_eq!(d.latencies[0].delta_ms, 120);
    }

    #[test]
    fn kafka_publish_partition_and_offset_changes_are_ignored() {
        let mut a1 = req_result("events/publish.req.toml", Some(200), 40);
        a1.steps = vec![
            mk_step(
                "messages",
                "publish",
                "kafka:orders.created",
                true,
                "published (partition 0, offset 12)",
            ),
            mk_step(
                "messages",
                "publish",
                "kafka:orders.audit",
                true,
                "published (partition 1, offset 99) (connection reused, run 4 ms)",
            ),
        ];
        let mut b1 = req_result("events/publish.req.toml", Some(200), 42);
        b1.steps = vec![
            mk_step(
                "messages",
                "publish",
                "kafka:orders.created",
                true,
                "published (partition 3, offset 418)",
            ),
            mk_step(
                "messages",
                "publish",
                "kafka:orders.audit",
                true,
                "published (partition 2, offset 1042) (connection reused, run 9 ms)",
            ),
        ];
        let d = diff_summaries(&mk_summary(vec![a1.clone()], 40), &mk_summary(vec![b1], 42));
        assert!(
            d.steps.is_empty(),
            "partition/offset increments should not produce StepDiff noise: {:?}",
            d.steps
        );

        // A real failure on Kafka publish is still caught as NewlyFailing.
        let mut b_fail = req_result("events/publish.req.toml", Some(200), 42);
        b_fail.steps = vec![
            mk_step(
                "messages",
                "publish",
                "kafka:orders.created",
                false,
                "broker disconnected",
            ),
            mk_step(
                "messages",
                "publish",
                "kafka:orders.audit",
                true,
                "published (partition 2, offset 1043)",
            ),
        ];
        let d_fail = diff_summaries(&mk_summary(vec![a1], 40), &mk_summary(vec![b_fail], 42));
        assert_eq!(d_fail.steps.len(), 1);
        assert_eq!(d_fail.steps[0].change, StepChangeKind::NewlyFailing);
    }
}
