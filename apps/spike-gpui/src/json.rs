//! JSON helpers: streaming pretty-printer, line index, token highlighter and
//! the deterministic 50 MB benchmark document generator.

use std::fmt::Write as _;
use std::ops::Range;
use std::sync::Arc;

/// A response body prepared for display: pretty text plus a line index.
pub struct Doc {
    pub text: String,
    /// Byte offset of the start of each line.
    pub starts: Vec<u32>,
    pub is_json: bool,
}

impl Doc {
    /// Pretty-print (when JSON) and index. Heavy: call off the UI thread.
    pub fn build(body: Vec<u8>, looks_json: bool) -> Arc<Doc> {
        let bytes = match String::from_utf8(body) {
            Ok(s) => s.into_bytes(),
            Err(e) => String::from_utf8_lossy(e.as_bytes())
                .into_owned()
                .into_bytes(),
        };
        let first = bytes.iter().find(|b| !b.is_ascii_whitespace()).copied();
        let try_json = looks_json || matches!(first, Some(b'{') | Some(b'['));
        let pretty = if try_json { prettify(&bytes) } else { None };
        let (text, is_json) = match pretty {
            // Only ASCII structure bytes are added or removed, so UTF-8 is preserved.
            Some(p) => (String::from_utf8(p).unwrap_or_default(), true),
            None => (String::from_utf8(bytes).unwrap_or_default(), false),
        };
        let mut starts = Vec::with_capacity(text.len() / 24 + 2);
        starts.push(0u32);
        for i in memchr::memchr_iter(b'\n', text.as_bytes()) {
            starts.push((i + 1) as u32);
        }
        if starts.len() > 1 && starts.last().copied().unwrap_or(0) as usize == text.len() {
            starts.pop();
        }
        Arc::new(Doc {
            text,
            starts,
            is_json,
        })
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    /// Line `ix` without its trailing newline.
    pub fn line(&self, ix: usize) -> &str {
        let s = self.starts[ix] as usize;
        let e = self
            .starts
            .get(ix + 1)
            .map(|&e| e as usize)
            .unwrap_or(self.text.len());
        self.text[s..e].trim_end_matches(['\n', '\r'])
    }
}

/// Re-indent JSON with two spaces without building a DOM. `None` if the
/// structure is unbalanced (then the caller shows the raw text).
pub fn prettify(src: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(src.len() + src.len() / 4);
    let mut depth: usize = 0;
    let mut i = 0;
    let n = src.len();
    let indent = |out: &mut Vec<u8>, d: usize| {
        out.push(b'\n');
        out.resize(out.len() + d * 2, b' ');
    };
    while i < n {
        let c = src[i];
        match c {
            b'"' => {
                let start = i;
                i += 1;
                loop {
                    let p = memchr::memchr2(b'"', b'\\', src.get(i..)?)?;
                    i += p;
                    if src[i] == b'\\' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                }
                out.extend_from_slice(src.get(start..i)?);
                continue;
            }
            b'{' | b'[' => {
                let close = if c == b'{' { b'}' } else { b']' };
                let mut j = i + 1;
                while j < n && src[j].is_ascii_whitespace() {
                    j += 1;
                }
                out.push(c);
                if j < n && src[j] == close {
                    out.push(close);
                    i = j + 1;
                    continue;
                }
                depth += 1;
                indent(&mut out, depth);
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                indent(&mut out, depth);
                out.push(c);
            }
            b',' => {
                out.push(b',');
                indent(&mut out, depth);
            }
            b':' => out.extend_from_slice(b": "),
            c if c.is_ascii_whitespace() => {}
            c => out.push(c),
        }
        i += 1;
    }
    (depth == 0).then_some(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tok {
    Key,
    Str,
    Num,
    Lit,
    Punct,
}

/// Tokenise one pretty-printed JSON line (clipped to `limit` bytes).
pub fn tokens(line: &str, limit: usize) -> Vec<(Range<usize>, Tok)> {
    let b = line.as_bytes();
    let n = b.len().min(limit);
    let mut out = Vec::with_capacity(6);
    let mut i = 0;
    while i < n {
        match b[i] {
            b' ' | b'\t' => i += 1,
            b'"' => {
                let s = i;
                i += 1;
                while i < n && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(n);
                let is_key = b.get(i) == Some(&b':');
                out.push((s..i, if is_key { Tok::Key } else { Tok::Str }));
            }
            b'{' | b'}' | b'[' | b']' | b',' | b':' => {
                out.push((i..i + 1, Tok::Punct));
                i += 1;
            }
            _ => {
                let s = i;
                while i < n && !matches!(b[i], b',' | b'}' | b']' | b' ') {
                    i += 1;
                }
                let kind = if matches!(&b[s..i], b"true" | b"false" | b"null") {
                    Tok::Lit
                } else {
                    Tok::Num
                };
                out.push((s..i, kind));
            }
        }
    }
    out
}

/// Deterministic pretty JSON document of about `target` bytes.
pub fn generate(target: usize) -> String {
    const CITIES: [&str; 8] = [
        "Lisbon", "Osaka", "Nairobi", "Toronto", "Oslo", "Santiago", "Pune", "Cairo",
    ];
    const TAGS: [&str; 6] = ["alpha", "beta", "gamma", "delta", "omega", "sigma"];
    let mut s = String::with_capacity(target + 4096);
    s.push_str("[\n");
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut i = 0u64;
    while s.len() < target {
        if i > 0 {
            s.push_str(",\n");
        }
        let r = next();
        let _ = write!(
            s,
            "  {{\n    \"id\": {i},\n    \"uuid\": \"{:08x}-{:04x}-4{:03x}-a{:03x}-{:012x}\",\n    \"name\": \"User {i}\",\n    \"email\": \"user{i}@example.com\",\n    \"active\": {},\n    \"score\": {}.{:02},\n    \"manager\": null,\n    \"tags\": [\"{}\", \"{}\", \"{}\"],\n    \"address\": {{\n      \"street\": \"{} Maple Street\",\n      \"city\": \"{}\",\n      \"geo\": {{\n        \"lat\": {}.{:04},\n        \"lng\": -{}.{:04}\n      }}\n    }},\n    \"orders\": [\n",
            r >> 32,
            (r >> 16) & 0xffff,
            r & 0xfff,
            (r >> 8) & 0xfff,
            r & 0xffff_ffff_ffff,
            r & 1 == 0,
            r % 100,
            (r >> 7) % 100,
            TAGS[(r % 6) as usize],
            TAGS[((r >> 3) % 6) as usize],
            TAGS[((r >> 5) % 6) as usize],
            (r >> 11) % 999,
            CITIES[((r >> 13) % 8) as usize],
            (r >> 17) % 90,
            (r >> 21) % 10000,
            (r >> 25) % 180,
            (r >> 29) % 10000,
        );
        for k in 0..3u64 {
            if k > 0 {
                s.push_str(",\n");
            }
            let q = next();
            let _ = write!(
                s,
                "      {{\n        \"sku\": \"SKU-{:06}\",\n        \"qty\": {},\n        \"price\": {}.{:02},\n        \"note\": \"Order {k} of user {i}, handled by agent {}\"\n      }}",
                q % 1_000_000,
                q % 9 + 1,
                (q >> 8) % 500,
                (q >> 20) % 100,
                (q >> 30) % 77,
            );
        }
        s.push_str("\n    ]\n  }");
        i += 1;
    }
    s.push_str("\n]\n");
    s
}
