//! Two-way sync between the URL text and the params table, plus path variables.
//!
//! The URL text is the source of truth while the user types in the URL field;
//! the params table is the source of truth while the user edits rows. Rows
//! that cannot appear in a URL (disabled rows, blank rows) are anchored to the
//! number of URL rows before them so they survive URL edits in place.

use rigel_model::KeyValue;

/// A URL split at the first top-level `?` and `#` (ignoring `{{vars}}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlParts {
    /// Everything before `?`/`#`: what `Request.url` stores.
    pub base: String,
    /// The query string without the leading `?`, if a `?` was present.
    pub query: Option<String>,
    /// The fragment without `#`, if present.
    pub fragment: Option<String>,
}

/// Index of the first byte in `s` equal to one of `targets`, outside `{{ }}`.
fn find_top_level(s: &str, targets: &[u8]) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{'
            && b.get(i + 1) == Some(&b'{')
            && let Some(end) = s[i + 2..].find("}}")
        {
            i += end + 4;
            continue;
        }
        if targets.contains(&b[i]) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Split a full URL into base, query and fragment.
pub fn split_url(full: &str) -> UrlParts {
    let (rest, fragment) = match find_top_level(full, b"#") {
        Some(i) => (&full[..i], Some(full[i + 1..].to_owned())),
        None => (full, None),
    };
    match find_top_level(rest, b"?") {
        Some(i) => UrlParts {
            base: rest[..i].to_owned(),
            query: Some(rest[i + 1..].to_owned()),
            fragment,
        },
        None => UrlParts {
            base: rest.to_owned(),
            query: None,
            fragment,
        },
    }
}

/// Parse a query string into wire-form `(key, value)` pairs, in order,
/// keeping duplicates. Empty segments (`a=1&&b`) are skipped.
pub fn parse_query(query: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = query;
    while !rest.is_empty() {
        let end = find_top_level(rest, b"&").unwrap_or(rest.len());
        let seg = &rest[..end];
        rest = if end < rest.len() {
            &rest[end + 1..]
        } else {
            ""
        };
        if seg.is_empty() {
            continue;
        }
        match find_top_level(seg, b"=") {
            Some(i) => out.push((seg[..i].to_owned(), seg[i + 1..].to_owned())),
            None => out.push((seg.to_owned(), String::new())),
        }
    }
    out
}

/// True when the row is written into the URL (enabled and not blank).
pub fn is_url_row(kv: &KeyValue) -> bool {
    kv.enabled && !(kv.key.is_empty() && kv.value.is_empty())
}

/// Build the query string (no leading `?`) from the rows that appear in a URL.
pub fn build_query(rows: &[KeyValue]) -> String {
    let mut out = String::new();
    for kv in rows.iter().filter(|kv| is_url_row(kv)) {
        if !out.is_empty() {
            out.push('&');
        }
        out.push_str(&kv.key);
        if !kv.key.is_empty() || !kv.value.is_empty() {
            out.push('=');
            out.push_str(&kv.value);
        }
    }
    out
}

/// Compose the displayed URL from its parts.
pub fn compose_url(base: &str, rows: &[KeyValue], fragment: Option<&str>) -> String {
    let mut out = base.to_owned();
    let q = build_query(rows);
    if !q.is_empty() {
        out.push('?');
        out.push_str(&q);
    }
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// Rebuild the params table after the URL's query changed.
///
/// Rows not representable in a URL (disabled or blank) keep their position
/// relative to the URL rows; descriptions follow rows with the same key.
pub fn merge_params(old: &[KeyValue], new_pairs: Vec<(String, String)>) -> Vec<KeyValue> {
    let old_url: Vec<&KeyValue> = old.iter().filter(|kv| is_url_row(kv)).collect();
    let mut used = vec![false; old_url.len()];
    let n = new_pairs.len();
    let mut rows: Vec<KeyValue> = Vec::with_capacity(n);
    for (idx, (key, value)) in new_pairs.into_iter().enumerate() {
        let mut description = None;
        let positional = old_url.get(idx).filter(|o| o.key == key);
        let found = match positional {
            Some(_) if !used[idx] => Some(idx),
            _ => old_url
                .iter()
                .enumerate()
                .find(|(j, o)| !used[*j] && o.key == key)
                .map(|(j, _)| j),
        };
        if let Some(j) = found {
            used[j] = true;
            description = old_url[j].description.clone();
        }
        rows.push(KeyValue {
            key,
            value,
            enabled: true,
            description,
        });
    }
    // Anchors: how many URL rows precede each non-URL row. Rows after the
    // last URL row stay at the end, so appending in the URL does not jump them.
    let total = old_url.len();
    let mut anchored: Vec<(usize, &KeyValue)> = Vec::new();
    let mut seen_url = 0;
    for kv in old {
        if is_url_row(kv) {
            seen_url += 1;
        } else if seen_url == total {
            anchored.push((n, kv));
        } else {
            anchored.push((seen_url.min(n), kv));
        }
    }
    let mut out = Vec::with_capacity(rows.len() + anchored.len());
    let mut a = 0;
    for (e, row) in rows.into_iter().enumerate() {
        while a < anchored.len() && anchored[a].0 <= e {
            out.push(anchored[a].1.clone());
            a += 1;
        }
        out.push(row);
    }
    for (_, kv) in &anchored[a..] {
        out.push((*kv).clone());
    }
    out
}

/// Byte range of the path inside a base URL (after `scheme://authority`).
fn path_range(base: &str) -> (usize, usize) {
    let start = match base.find("://") {
        Some(i) => base[i + 3..]
            .find('/')
            .map(|j| i + 3 + j)
            .unwrap_or(base.len()),
        None => base.find('/').unwrap_or(base.len()),
    };
    (start, base.len())
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Locations (`start..end` byte ranges including the `:`) and names of
/// `:name` path variables in a base URL. `{{vars}}` and the port are skipped.
fn path_var_spans(base: &str) -> Vec<(usize, usize, String)> {
    let (start, end) = path_range(base);
    let b = base.as_bytes();
    let mut out = Vec::new();
    let mut i = start;
    while i < end {
        if b[i] == b'{'
            && b.get(i + 1) == Some(&b'{')
            && let Some(close) = base[i + 2..].find("}}")
        {
            i += close + 4;
            continue;
        }
        let prev_is_sep = i == start || b[i - 1] == b'/';
        if b[i] == b':' && prev_is_sep {
            let name_len = base[i + 1..end]
                .chars()
                .take_while(|c| is_name_char(*c))
                .count();
            let first_ok = base[i + 1..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
            if name_len > 0 && first_ok {
                out.push((
                    i,
                    i + 1 + name_len,
                    base[i + 1..i + 1 + name_len].to_owned(),
                ));
                i += 1 + name_len;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Names of `:name` path variables in a base URL, in order, deduplicated.
pub fn extract_path_vars(base: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (_, _, n) in path_var_spans(base) {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names
}

/// Rebuild the path-variables table for `base`, keeping values (and
/// descriptions) of variables that still exist.
pub fn sync_path_vars(base: &str, old: &[KeyValue]) -> Vec<KeyValue> {
    extract_path_vars(base)
        .into_iter()
        .map(|name| match old.iter().find(|o| o.key == name) {
            Some(o) => KeyValue {
                key: name,
                value: o.value.clone(),
                enabled: true,
                description: o.description.clone(),
            },
            None => KeyValue::new(name, ""),
        })
        .collect()
}

/// Replace `:name` path variables in `base` with their values. Variables
/// with an empty value are left as `:name`.
pub fn substitute_path_vars(base: &str, vars: &[KeyValue]) -> String {
    let spans = path_var_spans(base);
    let mut out = String::with_capacity(base.len());
    let mut last = 0;
    for (s, e, name) in spans {
        out.push_str(&base[last..s]);
        match vars.iter().find(|v| v.key == name && !v.value.is_empty()) {
            Some(v) => out.push_str(&v.value),
            None => out.push_str(&base[s..e]),
        }
        last = e;
    }
    out.push_str(&base[last..]);
    out
}
