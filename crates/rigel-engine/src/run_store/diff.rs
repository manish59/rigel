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
use serde::Serialize;
use serde_json::Value;

use super::responses::{RequestKey, StoredResponse, load_responses};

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
                } else if let Some(q) = inner
                    .strip_prefix('\'')
                    .and_then(|x| x.strip_suffix('\''))
                    .or_else(|| inner.strip_prefix('"').and_then(|x| x.strip_suffix('"')))
                {
                    Sel::Key(q.replace("\\'", "'").replace("\\\\", "\\"))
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
}
