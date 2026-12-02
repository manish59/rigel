//! Response documents: pretty-printing and a line index for virtualized display.

use std::ops::Range;

/// A text document with a precomputed line-start index.
pub struct Doc {
    text: String,
    starts: Vec<u32>,
}

impl Doc {
    /// Index the lines of `text`.
    pub fn new(text: String) -> Self {
        let mut starts = Vec::with_capacity(text.len() / 24 + 1);
        starts.push(0u32);
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                starts.push((i + 1) as u32);
            }
        }
        Self { text, starts }
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    pub fn line(&self, i: usize) -> &str {
        let Some(&s) = self.starts.get(i) else {
            return "";
        };
        let e = self
            .starts
            .get(i + 1)
            .map_or(self.text.len(), |&e| e as usize - 1);
        &self.text[s as usize..e.max(s as usize)]
    }
}

/// Re-indent JSON with two spaces. The input must already be valid JSON.
pub fn pretty(src: &[u8]) -> Vec<u8> {
    fn nl(out: &mut Vec<u8>, depth: usize) {
        out.push(b'\n');
        out.resize(out.len() + depth * 2, b' ');
    }
    let n = src.len();
    let mut out = Vec::with_capacity(n + n / 4);
    let (mut depth, mut in_str, mut esc) = (0usize, false, false);
    let mut i = 0;
    while i < n {
        let b = src[i];
        if in_str {
            out.push(b);
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => {
                    in_str = true;
                    out.push(b);
                }
                b'{' | b'[' => {
                    let close = if b == b'{' { b'}' } else { b']' };
                    let mut j = i + 1;
                    while j < n && src[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    out.push(b);
                    if j < n && src[j] == close {
                        out.push(close);
                        i = j;
                    } else {
                        depth += 1;
                        nl(&mut out, depth);
                    }
                }
                b'}' | b']' => {
                    depth = depth.saturating_sub(1);
                    nl(&mut out, depth);
                    out.push(b);
                }
                b',' => {
                    out.push(b);
                    nl(&mut out, depth);
                }
                b':' => out.extend_from_slice(b": "),
                _ if b.is_ascii_whitespace() => {}
                _ => out.push(b),
            }
        }
        i += 1;
    }
    out
}

/// Turn a raw response body into a displayable document (runs off the UI thread).
pub fn prepare_body(body: &[u8]) -> Doc {
    let looks_json = body
        .iter()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|b| matches!(b, b'{' | b'['));
    if looks_json && serde_json::from_slice::<serde::de::IgnoredAny>(body).is_ok() {
        let out = pretty(body);
        let text = String::from_utf8(out)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
        return Doc::new(text);
    }
    Doc::new(String::from_utf8_lossy(body).into_owned())
}

/// Deterministic pretty JSON of at least `bytes` bytes (array of nested objects).
pub fn generate_json(bytes: usize) -> Vec<u8> {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes + 4096);
    s.push_str("[\n");
    let mut i: u64 = 0;
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    while s.len() < bytes {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let r = seed >> 33;
        if i > 0 {
            s.push_str(",\n");
        }
        let _ = write!(
            s,
            "  {{\n    \"id\": {i},\n    \"uuid\": \"{:08x}-{:04x}-4{:03x}-a{:03x}-{:012x}\",\n    \"name\": \"User {i} Example\",\n    \"email\": \"user{i}@example.com\",\n    \"active\": {},\n    \"score\": {}.{:02},\n    \"profile\": {{\n      \"age\": {},\n      \"country\": \"{}\",\n      \"address\": {{\n        \"street\": \"{} Main Street\",\n        \"city\": \"Springfield\",\n        \"geo\": {{\n          \"lat\": {}.{:04},\n          \"lng\": -{}.{:04}\n        }}\n      }}\n    }},\n    \"tags\": [\n      \"alpha\",\n      \"beta-{}\",\n      \"gamma\"\n    ],\n    \"notes\": null\n  }}",
            r as u32,
            (r >> 8) as u16,
            r & 0xfff,
            (r >> 4) & 0xfff,
            r.wrapping_mul(2654435761) & 0xffff_ffff_ffff,
            r.is_multiple_of(2),
            r % 1000,
            r % 100,
            18 + r % 60,
            ["US", "DE", "IN", "JP", "BR", "FR"][(r % 6) as usize],
            r % 9999,
            r % 90,
            r % 10000,
            r % 180,
            (r >> 3) % 10000,
            r % 17,
        );
        i += 1;
    }
    s.push_str("\n]\n");
    s.into_bytes()
}

/// Token classes for the JSON highlighter.
#[derive(Clone, Copy)]
pub enum Tok {
    Key,
    Str,
    Num,
    Lit,
    Punct,
    Plain,
}

/// Split one pretty-printed JSON line into highlighted tokens.
pub fn tokenize(line: &str, out: &mut Vec<(Range<usize>, Tok)>) {
    let line = &line[..line.floor_char_boundary(400)];
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let s = i;
        match b[i] {
            b' ' => {
                while i < b.len() && b[i] == b' ' {
                    i += 1;
                }
                out.push((s..i, Tok::Plain));
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i = (i + 1).min(b.len());
                let key = b.get(i) == Some(&b':');
                out.push((s..i, if key { Tok::Key } else { Tok::Str }));
            }
            b'{' | b'}' | b'[' | b']' | b',' | b':' => {
                i += 1;
                out.push((s..i, Tok::Punct));
            }
            b'-' | b'0'..=b'9' => {
                while i < b.len() && matches!(b[i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                {
                    i += 1;
                }
                out.push((s..i, Tok::Num));
            }
            b't' | b'f' | b'n' => {
                while i < b.len() && b[i].is_ascii_alphabetic() {
                    i += 1;
                }
                out.push((s..i, Tok::Lit));
            }
            _ => {
                i += line[i..].chars().next().map_or(1, char::len_utf8);
                out.push((s..i, Tok::Plain));
            }
        }
    }
}
