//! Bulk edit: key-value tables <-> `key: value` text.
//!
//! Disabled rows are written as `// key: value`. Round trip is exact for keys
//! without `:`, and for single-line values; descriptions are not part of the
//! text and are carried over by matching keys.

use rigel_model::{KeyValue, MultipartPart};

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

/// Content types offered for a form-data part or a binary body.
pub const CONTENT_TYPES: [&str; 12] = [
    "application/json",
    "text/plain",
    "application/xml",
    "text/csv",
    "text/html",
    "application/octet-stream",
    "application/pdf",
    "application/zip",
    "image/png",
    "image/jpeg",
    "application/x-www-form-urlencoded",
    "application/yaml",
];

fn esc_line(v: &str) -> String {
    v.replace('\\', "\\\\").replace('\n', "\\n")
}

fn unesc_line(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some(o) => out.push(o),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Render form-data parts as bulk text, one part per line in `curl -F` style:
/// `key=value;type=ct` or `key=@a.png,b.png;type=ct;filename=x.png`.
/// Disabled parts start with `// `. Headers and descriptions are not part of
/// the text (see [`parts_from_bulk`]).
pub fn parts_to_bulk(parts: &[MultipartPart]) -> String {
    let mut out = String::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if !p.enabled {
            out.push_str("// ");
        }
        out.push_str(&p.key);
        out.push('=');
        if p.file.is_some() {
            out.push('@');
            out.push_str(&p.all_files().cloned().collect::<Vec<_>>().join(","));
        } else {
            out.push_str(&esc_line(&p.value));
        }
        if let Some(ct) = p.content_type.as_deref().filter(|c| !c.is_empty()) {
            out.push_str(";type=");
            out.push_str(ct);
        }
        if let Some(f) = p.file_name.as_deref().filter(|f| !f.is_empty()) {
            out.push_str(";filename=");
            out.push_str(f);
        }
    }
    out
}

/// Parse bulk text into parts. `old` supplies headers and descriptions for
/// parts whose key is unchanged (matched in order).
pub fn parts_from_bulk(text: &str, old: &[MultipartPart]) -> Vec<MultipartPart> {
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
        let (key, mut value) = match body.split_once('=') {
            Some((k, v)) => (k.trim(), v.to_owned()),
            None => (body.trim(), String::new()),
        };
        let mut content_type = None;
        let mut file_name = None;
        // Options after the value: only `;type=` and `;filename=` count, so a
        // value may contain other semicolons.
        while let Some(pos) = [";type=", ";filename="]
            .iter()
            .filter_map(|m| value.rfind(m))
            .max()
        {
            let opt = value.split_off(pos);
            if let Some(v) = opt.strip_prefix(";type=") {
                content_type = Some(v.to_owned());
            } else if let Some(v) = opt.strip_prefix(";filename=") {
                file_name = Some(v.to_owned());
            }
        }
        let mut part = match value.strip_prefix('@') {
            Some(list) => {
                let mut files = list.split(',').map(str::to_owned);
                let mut p = MultipartPart::file(key, files.next().unwrap_or_default());
                p.more_files = files.filter(|f| !f.is_empty()).collect();
                p
            }
            None => MultipartPart::text(key, unesc_line(&value)),
        };
        part.enabled = enabled;
        part.content_type = content_type.filter(|c| !c.is_empty());
        part.file_name = file_name.filter(|f| !f.is_empty());
        if let Some(j) = old
            .iter()
            .enumerate()
            .position(|(j, o)| !used[j] && o.key == key)
        {
            used[j] = true;
            part.headers = old[j].headers.clone();
            part.description = old[j].description.clone();
        }
        out.push(part);
    }
    out
}

/// The wire form of a url-encoded field (`key=value`), or `None` when it
/// needs no encoding (so the editor shows it only when it differs).
pub fn encoded_preview(key: &str, value: &str) -> Option<String> {
    let enc = url::form_urlencoded::Serializer::new(String::new())
        .append_pair(key, value)
        .finish();
    (enc != format!("{key}={value}")).then_some(enc)
}

#[cfg(test)]
mod form_tests {
    use super::*;

    #[test]
    fn parts_round_trip() {
        let mut a = MultipartPart::text("meta", "{\"a\":1}\nline2 \\ end");
        a.content_type = Some("application/json".into());
        let mut b = MultipartPart::file("docs", "a.png");
        b.more_files = vec!["b.png".into()];
        b.file_name = Some("x.png".into());
        b.content_type = Some("image/png".into());
        let mut c = MultipartPart::text("off", "v;w");
        c.enabled = false;
        c.description = Some("note".into());
        let parts = vec![a, b, c];
        let text = parts_to_bulk(&parts);
        assert_eq!(
            text,
            "meta={\"a\":1}\\nline2 \\\\ end;type=application/json\n\
             docs=@a.png,b.png;type=image/png;filename=x.png\n// off=v;w"
        );
        assert_eq!(parts_from_bulk(&text, &parts), parts);
    }

    #[test]
    fn encoded_preview_only_when_it_differs() {
        assert_eq!(encoded_preview("a", "b"), None);
        assert_eq!(
            encoded_preview("q", "a b&c=d").as_deref(),
            Some("q=a+b%26c%3Dd")
        );
    }
}
