//! Bulk edit: key-value tables <-> `key: value` text.
//!
//! Disabled rows are written as `// key: value`. Round trip is exact for keys
//! without `:`, and for single-line values; descriptions are not part of the
//! text and are carried over by matching keys.

use rigel_model::KeyValue;

/// Render rows as bulk-edit text, one row per line.
pub fn to_bulk(rows: &[KeyValue]) -> String {
    let mut out = String::new();
    for (i, kv) in rows.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if !kv.enabled {
            out.push_str("// ");
        }
        out.push_str(&kv.key);
        out.push_str(": ");
        out.push_str(&kv.value);
    }
    out
}

/// Parse bulk-edit text into rows. `old` supplies descriptions for rows whose
/// key is unchanged (matched in order).
pub fn from_bulk(text: &str, old: &[KeyValue]) -> Vec<KeyValue> {
    let mut used = vec![false; old.len()];
    let mut out = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.trim().is_empty() {
            continue;
        }
        let (enabled, body) = match line.trim_start().strip_prefix("//") {
            Some(rest) => (false, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (true, line),
        };
        let (key, value) = match body.find(':') {
            Some(i) => {
                let v = &body[i + 1..];
                (body[..i].trim(), v.strip_prefix(' ').unwrap_or(v))
            }
            None => (body.trim(), ""),
        };
        let description = old
            .iter()
            .enumerate()
            .find(|(j, o)| !used[*j] && o.key == key)
            .map(|(j, o)| {
                used[j] = true;
                o.description.clone()
            })
            .unwrap_or(None);
        out.push(KeyValue {
            key: key.to_owned(),
            value: value.to_owned(),
            enabled,
            description,
        });
    }
    out
}
