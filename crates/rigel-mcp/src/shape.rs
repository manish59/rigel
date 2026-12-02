//! Compact body summaries (JSON shape, text/HTML head) and a small
//! JSONPath evaluator, so an agent can fetch only what it needs.

use serde_json::{Map, Value, json};

/// Budget for a JSON shape summary, in serialized bytes.
pub const SHAPE_BUDGET: usize = 1024;
/// Longest object key shown in a shape summary.
const MAX_KEY_LEN: usize = 48;
/// Longest `<title>` shown in an HTML summary.
const MAX_TITLE_LEN: usize = 200;
/// Cap on intermediate JSONPath matches (guards `..a..a..a` blow-ups).
const MAX_INTERMEDIATE: usize = 100_000;

fn scalar(v: &Value) -> Option<&'static str> {
    Some(match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "int",
        Value::String(_) => "string",
        _ => return None,
    })
}

fn shape_at(v: &Value, depth: usize, max_keys: usize) -> Value {
    if let Some(s) = scalar(v) {
        return json!(s);
    }
    match v {
        Value::Array(a) => {
            let mut m = Map::new();
            m.insert("[]".into(), json!(a.len()));
            if let Some(first) = a.first() {
                if depth == 0 {
                    m.insert("e".into(), json!("…"));
                } else {
                    // Merge the shapes of the first few elements so optional
                    // keys are not lost, but keep a single example.
                    m.insert("e".into(), shape_at(first, depth - 1, max_keys));
                }
            }
            Value::Object(m)
        }
        Value::Object(o) => {
            if depth == 0 {
                return json!(format!("{{{} keys}}", o.len()));
            }
            let mut m = Map::new();
            for (k, val) in o.iter().take(max_keys) {
                m.insert(
                    clip(k, MAX_KEY_LEN).to_owned(),
                    shape_at(val, depth - 1, max_keys),
                );
            }
            if o.len() > max_keys {
                m.insert(
                    "…".into(),
                    json!(format!("+{} more keys", o.len() - max_keys)),
                );
            }
            Value::Object(m)
        }
        _ => json!("?"),
    }
}

/// Summarise `v`: keys, types, array lengths and one example per array.
/// The result is shrunk (depth, then keys) until it fits [`SHAPE_BUDGET`]
/// (keys are clipped, so the smallest form is always small).
pub fn json_shape(v: &Value) -> Value {
    let mut depth = 6;
    let mut keys = 24;
    loop {
        let s = shape_at(v, depth, keys);
        let len = s.to_string().len();
        if len <= SHAPE_BUDGET || (depth <= 1 && keys <= 4) {
            return s;
        }
        if keys > 8 {
            keys = (keys * 2 / 3).max(8);
        } else if depth > 1 {
            depth -= 1;
        } else {
            keys = 4;
        }
    }
}

fn clip(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// First `max` bytes of `s` (on a char boundary).
pub fn head(s: &str, max: usize) -> &str {
    clip(s, max)
}

/// Visible-text head of an HTML document plus its `<title>`.
pub fn html_summary(html: &str, max: usize) -> (Option<String>, String) {
    let lower = html.to_ascii_lowercase();
    let title = lower.find("<title").and_then(|s| {
        let after = lower[s..].find('>')? + s + 1;
        let end = lower[after..].find("</title")? + after;
        Some(clip(html[after..end].trim(), MAX_TITLE_LEN).to_owned())
    });
    // Drop <script>/<style> blocks, then tags, then collapse whitespace.
    let mut text = String::new();
    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() && text.len() < max * 4 {
        if bytes[i] == b'<' {
            let rest = &lower[i..];
            let skip_to = if rest.starts_with("<script") {
                rest.find("</script>").map(|p| p + 9)
            } else if rest.starts_with("<style") {
                rest.find("</style>").map(|p| p + 8)
            } else {
                None
            };
            if let Some(n) = skip_to {
                i += n;
                continue;
            }
            match rest.find('>') {
                Some(p) => {
                    i += p + 1;
                    text.push(' ');
                }
                None => break,
            }
        } else {
            // Copy up to the next tag in one go (stay on char boundaries).
            let next = html[i..].find('<').map_or(html.len(), |p| i + p);
            text.push_str(&html[i..next]);
            i = next;
        }
    }
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (title, clip(&collapsed, max).to_owned())
}

// ---------------------------------------------------------------------------
// JSONPath (subset): $  .name  ['name']  [n]  [-n]  [*]  .*  ..name  [a:b]
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Seg {
    Key(String),
    Index(i64),
    Wildcard,
    Slice(Option<i64>, Option<i64>),
    Descend(String),
}

fn parse_path(path: &str) -> Result<Vec<Seg>, String> {
    let p = path.trim();
    let mut chars: Vec<char> = p.chars().collect();
    if chars.first() == Some(&'$') {
        chars.remove(0);
    }
    let mut i = 0;
    let mut segs = Vec::new();
    while i < chars.len() {
        match chars[i] {
            '.' => {
                if chars.get(i + 1) == Some(&'.') {
                    i += 2;
                    let start = i;
                    while i < chars.len() && !matches!(chars[i], '.' | '[') {
                        i += 1;
                    }
                    let name: String = chars[start..i].iter().collect();
                    if name.is_empty() {
                        return Err("expected a name after `..`".into());
                    }
                    segs.push(Seg::Descend(name));
                } else {
                    i += 1;
                    let start = i;
                    while i < chars.len() && !matches!(chars[i], '.' | '[') {
                        i += 1;
                    }
                    let name: String = chars[start..i].iter().collect();
                    if name == "*" {
                        segs.push(Seg::Wildcard);
                    } else if name.is_empty() {
                        return Err("empty name after `.`".into());
                    } else {
                        segs.push(Seg::Key(name));
                    }
                }
            }
            '[' => {
                let close = chars[i..]
                    .iter()
                    .position(|&c| c == ']')
                    .ok_or("missing `]`")?
                    + i;
                let inner: String = chars[i + 1..close].iter().collect();
                let inner = inner.trim();
                i = close + 1;
                if inner == "*" {
                    segs.push(Seg::Wildcard);
                } else if (inner.starts_with('\'') && inner.ends_with('\'') && inner.len() >= 2)
                    || (inner.starts_with('"') && inner.ends_with('"') && inner.len() >= 2)
                {
                    segs.push(Seg::Key(inner[1..inner.len() - 1].to_owned()));
                } else if let Some((a, b)) = inner.split_once(':') {
                    let num = |s: &str| -> Result<Option<i64>, String> {
                        let s = s.trim();
                        if s.is_empty() {
                            Ok(None)
                        } else {
                            s.parse()
                                .map(Some)
                                .map_err(|_| format!("bad slice `{inner}`"))
                        }
                    };
                    segs.push(Seg::Slice(num(a)?, num(b)?));
                } else {
                    let n: i64 = inner
                        .parse()
                        .map_err(|_| format!("unsupported selector `[{inner}]`"))?;
                    segs.push(Seg::Index(n));
                }
            }
            c if segs.is_empty() && i == 0 => {
                // `name.rest` without a leading `$` or `.`.
                let _ = c;
                let start = i;
                while i < chars.len() && !matches!(chars[i], '.' | '[') {
                    i += 1;
                }
                segs.push(Seg::Key(chars[start..i].iter().collect()));
            }
            c => return Err(format!("unexpected `{c}` in path")),
        }
    }
    Ok(segs)
}

fn descend<'a>(v: &'a Value, name: &str, out: &mut Vec<&'a Value>) {
    if out.len() > MAX_INTERMEDIATE {
        return;
    }
    match v {
        Value::Object(o) => {
            if let Some(x) = o.get(name) {
                out.push(x);
            }
            o.values().for_each(|x| descend(x, name, out));
        }
        Value::Array(a) => a.iter().for_each(|x| descend(x, name, out)),
        _ => {}
    }
}

/// Evaluate a JSONPath subset against `root`. At most `limit` matches are
/// returned along with the total match count.
pub fn jsonpath<'a>(
    root: &'a Value,
    path: &str,
    limit: usize,
) -> Result<(Vec<&'a Value>, usize), String> {
    let segs = parse_path(path)?;
    let mut cur: Vec<&Value> = vec![root];
    for seg in &segs {
        let mut next = Vec::new();
        for v in cur {
            match seg {
                Seg::Key(k) => {
                    if let Some(x) = v.get(k.as_str()) {
                        next.push(x);
                    }
                }
                Seg::Index(n) => {
                    if let Value::Array(a) = v {
                        let idx = if *n < 0 {
                            (a.len() as i64).checked_add(*n)
                        } else {
                            Some(*n)
                        };
                        if let Some(x) = idx
                            .and_then(|i| usize::try_from(i).ok())
                            .and_then(|i| a.get(i))
                        {
                            next.push(x);
                        }
                    }
                }
                Seg::Wildcard => match v {
                    Value::Array(a) => next.extend(a.iter()),
                    Value::Object(o) => next.extend(o.values()),
                    _ => {}
                },
                Seg::Slice(a, b) => {
                    if let Value::Array(arr) = v {
                        let len = arr.len() as i64;
                        let norm = |x: i64| {
                            if x < 0 {
                                len.saturating_add(x).max(0)
                            } else {
                                x.min(len)
                            }
                        };
                        let s = norm(a.unwrap_or(0)) as usize;
                        let e = norm(b.unwrap_or(len)) as usize;
                        if s < e {
                            next.extend(arr[s..e].iter());
                        }
                    }
                }
                Seg::Descend(name) => descend(v, name, &mut next),
            }
            if next.len() > MAX_INTERMEDIATE {
                return Err(format!(
                    "path matches too many nodes (over {MAX_INTERMEDIATE}); narrow it"
                ));
            }
        }
        cur = next;
    }
    let total = cur.len();
    cur.truncate(limit);
    Ok((cur, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_is_small_for_big_arrays() {
        let items: Vec<Value> = (0..5000)
            .map(|i| json!({"id": i, "name": format!("n{i}"), "tags": ["a","b"], "meta": {"x": 1.5}}))
            .collect();
        let v = json!({"items": items, "next": null});
        let s = json_shape(&v).to_string();
        assert!(s.len() <= SHAPE_BUDGET, "{}", s.len());
        assert!(s.contains("5000"));
        assert!(s.contains("\"id\":\"int\""));
    }

    #[test]
    fn shape_shrinks_wide_objects() {
        let mut m = Map::new();
        for i in 0..500 {
            m.insert(format!("key_number_{i}"), json!({"a": [1,2,3], "b": "x"}));
        }
        let s = json_shape(&Value::Object(m)).to_string();
        assert!(s.len() <= SHAPE_BUDGET, "{}", s.len());
    }

    #[test]
    fn jsonpath_basics() {
        let v = json!({"a": [{"id": 1}, {"id": 2}, {"id": 3}], "b": {"c": "x"}});
        let get = |p: &str| {
            let (m, t) = jsonpath(&v, p, 10).unwrap();
            (m.into_iter().cloned().collect::<Vec<_>>(), t)
        };
        assert_eq!(get("$.a[1].id").0, vec![json!(2)]);
        assert_eq!(get("$.a[-1].id").0, vec![json!(3)]);
        assert_eq!(get("$.a[*].id").0, vec![json!(1), json!(2), json!(3)]);
        assert_eq!(get("$..id").1, 3);
        assert_eq!(get("$['b']['c']").0, vec![json!("x")]);
        assert_eq!(get("$.a[0:2].id").0, vec![json!(1), json!(2)]);
        assert_eq!(get("a[0].id").0, vec![json!(1)]);
        assert!(jsonpath(&v, "$.a[?(@.id)]", 5).is_err());
    }

    #[test]
    fn jsonpath_blowups_and_overflows_are_errors_or_empty() {
        // Nested objects each holding key "a": `..a..a..a..a` explodes.
        let mut v = json!({"a": 1});
        for _ in 0..60 {
            v = json!({"a": v, "b": 1});
        }
        let r = jsonpath(&v, "$..a..a..a..a..a..a..a..a", 10);
        assert!(r.is_err() || r.unwrap().1 <= MAX_INTERMEDIATE);
        let arr = json!([1, 2, 3]);
        assert_eq!(jsonpath(&arr, "$[-9223372036854775808]", 5).unwrap().1, 0);
        let s = format!("$[-9223372036854775808:{}]", i64::MAX);
        assert_eq!(jsonpath(&arr, &s, 5).unwrap().1, 3);
    }

    #[test]
    fn shape_clips_keys_and_html_titles() {
        let mut m = Map::new();
        for i in 0..30 {
            m.insert(format!("{}{i}", "k".repeat(5000)), json!(1));
        }
        let s = json_shape(&Value::Object(m)).to_string();
        assert!(s.len() <= SHAPE_BUDGET * 2, "{}", s.len());
        let html = format!("<title>{}</title>", "t".repeat(100_000));
        assert!(html_summary(&html, 100).0.unwrap().len() <= MAX_TITLE_LEN);
    }

    #[test]
    fn html_summary_extracts_title_and_text() {
        let (t, h) = html_summary(
            "<html><head><title>Hi</title><style>p{}</style></head><body><script>x()</script><p>Hello <b>world</b></p></body></html>",
            100,
        );
        assert_eq!(t.as_deref(), Some("Hi"));
        assert_eq!(h, "Hi Hello world");
    }
}
