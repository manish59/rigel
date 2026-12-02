//! Source positions: JSON pointer -> line/column for JSON and YAML text.
//!
//! The scanner is tolerant (it never fails) so the editor can still locate
//! things while a document is mid-edit and does not parse. Block-style YAML is
//! tracked by indentation; flow collections (`{}`/`[]`, and all of JSON) by a
//! small bracket scanner. Positions point at the start of the *key* of a
//! member, or at the start of an array element.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use serde_json::Value;

/// A 1-based line/column position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pos {
    /// 1-based line.
    pub line: u32,
    /// 1-based column in characters.
    pub column: u32,
}

/// A text that failed to parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Message from the parser.
    pub message: String,
    /// Where it went wrong.
    pub pos: Pos,
}

/// Escape a key for use as one JSON pointer segment.
pub fn escape(key: &str) -> Cow<'_, str> {
    if key.contains(['~', '/']) {
        Cow::Owned(key.replace('~', "~0").replace('/', "~1"))
    } else {
        Cow::Borrowed(key)
    }
}

/// FNV-1a: pointer strings are short and trusted, so SipHash's DoS
/// resistance is not worth its cost on 100k+ nodes.
#[derive(Default)]
pub struct Fnv(u64);

impl Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for b in bytes {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h;
    }
}

type OffsetMap = HashMap<String, u32, BuildHasherDefault<Fnv>>;

/// Undo [`escape`].
pub fn unescape(seg: &str) -> String {
    if seg.contains('~') {
        seg.replace("~1", "/").replace("~0", "~")
    } else {
        seg.to_owned()
    }
}

/// Parse JSON or YAML text into a generic value.
pub fn parse_document(text: &str) -> Result<Value, ParseError> {
    let t = text.trim_start_matches('\u{feff}').trim_start();
    if t.starts_with('{') || t.starts_with('[') {
        serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).map_err(|e| ParseError {
            message: e.to_string(),
            pos: Pos {
                line: e.line().max(1) as u32,
                column: e.column().max(1) as u32,
            },
        })
    } else {
        serde_saphyr::from_str::<Value>(text).map_err(|e| ParseError {
            message: e.to_string(),
            pos: e
                .location()
                .map(|l| Pos {
                    line: l.line().max(1) as u32,
                    column: l.column().max(1) as u32,
                })
                .unwrap_or(Pos { line: 1, column: 1 }),
        })
    }
}

/// Pointer -> offset index of one source text.
#[derive(Debug, Clone, Default)]
pub struct SourceMap {
    text: String,
    line_starts: Vec<u32>,
    /// Lines containing non-ASCII bytes (columns need a character count there).
    wide_lines: Vec<bool>,
    offsets: OffsetMap,
}

impl SourceMap {
    /// Scan `text` (JSON or YAML) and index every node.
    pub fn scan(text: String) -> SourceMap {
        let mut line_starts = vec![0u32];
        let mut wide_lines = vec![false];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push((i + 1) as u32);
                wide_lines.push(false);
            } else if b >= 0x80
                && let Some(w) = wide_lines.last_mut()
            {
                *w = true;
            }
        }
        let mut map = SourceMap {
            text,
            line_starts,
            wide_lines,
            offsets: OffsetMap::default(),
        };
        let mut offsets = OffsetMap::default();
        let bytes = map.text.as_bytes();
        let start = bytes
            .iter()
            .position(|b| !b.is_ascii_whitespace() && *b != 0xEF)
            .unwrap_or(0);
        if matches!(bytes.get(start), Some(b'{' | b'[')) {
            offsets.insert(String::new(), start as u32);
            Flow::new(bytes, &mut offsets, false).value(start, "");
        } else {
            offsets.insert(String::new(), start as u32);
            scan_yaml(&map.text, &mut offsets);
        }
        map.offsets = offsets;
        map
    }

    /// The scanned text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Number of indexed nodes.
    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    /// True when nothing was indexed.
    pub fn is_empty(&self) -> bool {
        self.offsets.is_empty()
    }

    /// All indexed pointers (unordered).
    pub fn pointers(&self) -> impl Iterator<Item = &str> {
        self.offsets.keys().map(String::as_str)
    }

    /// True when `pointer` exists in the text.
    pub fn contains(&self, pointer: &str) -> bool {
        self.offsets.contains_key(pointer)
    }

    /// Position of an offset.
    pub fn pos_of_offset(&self, off: usize) -> Pos {
        let off = off.min(self.text.len());
        let line = match self.line_starts.binary_search(&(off as u32)) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let start = self.line_starts[line] as usize;
        let column = if self.wide_lines[line] {
            self.text.get(start..off).unwrap_or("").chars().count()
        } else {
            off - start
        };
        Pos {
            line: line as u32 + 1,
            column: column as u32 + 1,
        }
    }

    /// Byte offset of a 1-based line/column (clamped).
    pub fn offset_of(&self, line: u32, column: u32) -> usize {
        let li = (line.max(1) as usize - 1).min(self.line_starts.len() - 1);
        let start = self.line_starts[li] as usize;
        let end = self
            .line_starts
            .get(li + 1)
            .map(|e| *e as usize)
            .unwrap_or(self.text.len());
        let line_text = &self.text[start..end];
        match line_text
            .char_indices()
            .nth(column.saturating_sub(1) as usize)
        {
            Some((i, c)) if c != '\n' && c != '\r' => start + i,
            _ => start + line_text.trim_end_matches(['\n', '\r']).len(),
        }
    }

    /// Position of `pointer`, if indexed.
    pub fn pos(&self, pointer: &str) -> Option<Pos> {
        self.offsets
            .get(pointer)
            .map(|o| self.pos_of_offset(*o as usize))
    }

    /// Position of `pointer`, or of its nearest indexed ancestor, or 1:1.
    pub fn pos_or_ancestor(&self, pointer: &str) -> Pos {
        let mut p = pointer;
        loop {
            if let Some(pos) = self.pos(p) {
                return pos;
            }
            match p.rfind('/') {
                Some(i) => p = &p[..i],
                None => return Pos { line: 1, column: 1 },
            }
        }
    }
}

fn child_ptr(parent: &str, key: &str) -> String {
    let mut s = String::with_capacity(parent.len() + key.len() + 1);
    s.push_str(parent);
    s.push('/');
    s.push_str(&escape(key));
    s
}

// ---------------------------------------------------------------- flow ----

struct Flow<'a, 'o> {
    b: &'a [u8],
    out: &'o mut OffsetMap,
    yaml: bool,
}

const MAX_DEPTH: usize = 400;

impl<'a, 'o> Flow<'a, 'o> {
    fn new(b: &'a [u8], out: &'o mut OffsetMap, yaml: bool) -> Self {
        Flow { b, out, yaml }
    }

    fn ws(&self, mut i: usize) -> usize {
        while i < self.b.len() {
            match self.b[i] {
                b' ' | b'\t' | b'\n' | b'\r' => i += 1,
                b'#' if self.yaml => {
                    while i < self.b.len() && self.b[i] != b'\n' {
                        i += 1;
                    }
                }
                _ => break,
            }
        }
        i
    }

    fn quoted_end(&self, mut i: usize) -> usize {
        let q = self.b[i];
        i += 1;
        while i < self.b.len() {
            if q == b'"' && self.b[i] == b'\\' {
                i += 2;
                continue;
            }
            if self.b[i] == q {
                if q == b'\'' && self.b.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                return i + 1;
            }
            i += 1;
        }
        self.b.len()
    }

    /// Scan one value at `i` (already past whitespace); returns the end offset.
    fn value(&mut self, i: usize, ptr: &str) -> usize {
        self.value_at(i, ptr, 0)
    }

    fn value_at(&mut self, i: usize, ptr: &str, depth: usize) -> usize {
        if i >= self.b.len() || depth > MAX_DEPTH {
            return self.b.len();
        }
        match self.b[i] {
            b'{' => {
                let mut i = i + 1;
                loop {
                    i = self.ws(i);
                    match self.b.get(i) {
                        None => return i,
                        Some(b'}') => return i + 1,
                        Some(b',') => {
                            i += 1;
                            continue;
                        }
                        _ => {}
                    }
                    let key_start = i;
                    let (key, after) = self.key(i);
                    i = self.ws(after);
                    if self.b.get(i) == Some(&b':') {
                        i += 1;
                    }
                    i = self.ws(i);
                    let child = child_ptr(ptr, &key);
                    if matches!(self.b.get(i), Some(b',' | b'}') | None) {
                        self.out.entry(child).or_insert(key_start as u32);
                        continue;
                    }
                    i = self.value_at(i, &child, depth + 1);
                    self.out.entry(child).or_insert(key_start as u32);
                }
            }
            b'[' => {
                let mut i = i + 1;
                let mut idx = 0usize;
                loop {
                    i = self.ws(i);
                    match self.b.get(i) {
                        None => return i,
                        Some(b']') => return i + 1,
                        Some(b',') => {
                            i += 1;
                            continue;
                        }
                        _ => {}
                    }
                    let child = format!("{ptr}/{idx}");
                    idx += 1;
                    let start = i;
                    i = self.value_at(i, &child, depth + 1);
                    self.out.entry(child).or_insert(start as u32);
                }
            }
            b'"' | b'\'' => self.quoted_end(i),
            _ => {
                let mut j = i;
                while j < self.b.len() && !matches!(self.b[j], b',' | b'}' | b']') {
                    if !self.yaml && matches!(self.b[j], b'\n') {
                        break;
                    }
                    j += 1;
                }
                j.max(i + 1)
            }
        }
    }

    fn key(&self, i: usize) -> (String, usize) {
        if matches!(self.b[i], b'"' | b'\'') {
            let end = self.quoted_end(i);
            let raw = std::str::from_utf8(&self.b[i..end]).unwrap_or("\"\"");
            let key = if self.b[i] == b'"' {
                if raw.len() >= 2 && !raw.contains('\\') {
                    raw[1..raw.len() - 1].to_owned()
                } else {
                    serde_json::from_str::<String>(raw)
                        .unwrap_or_else(|_| raw.trim_matches('"').to_owned())
                }
            } else {
                raw.trim_matches('\'').replace("''", "'")
            };
            (key, end)
        } else {
            let mut j = i;
            while j < self.b.len() {
                let c = self.b[j];
                if c == b':'
                    && self
                        .b
                        .get(j + 1)
                        .is_none_or(|n| matches!(n, b' ' | b'\n' | b'\r' | b'\t' | b',' | b'}'))
                {
                    break;
                }
                if matches!(c, b',' | b'}' | b']' | b'\n') {
                    break;
                }
                j += 1;
            }
            let key = std::str::from_utf8(&self.b[i..j])
                .unwrap_or("")
                .trim()
                .to_owned();
            (key, j)
        }
    }
}

// ---------------------------------------------------------------- yaml ----

struct Frame {
    indent: usize,
    ptr: String,
    seq: bool,
    next: usize,
    pending: Option<String>,
}

/// Split `key: rest` (key may be quoted). Returns (key, offset of rest in `s`).
fn split_key(s: &str) -> Option<(String, usize)> {
    let b = s.as_bytes();
    if b.is_empty() {
        return None;
    }
    if b[0] == b'"' || b[0] == b'\'' {
        let q = b[0];
        let mut i = 1;
        while i < b.len() {
            if q == b'"' && b[i] == b'\\' {
                i += 2;
                continue;
            }
            if b[i] == q {
                if q == b'\'' && b.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                break;
            }
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        let raw = &s[..=i];
        let mut j = i + 1;
        while b.get(j) == Some(&b' ') {
            j += 1;
        }
        if b.get(j) != Some(&b':') {
            return None;
        }
        let after = j + 1;
        if after < b.len() && !matches!(b[after], b' ' | b'\t') {
            return None;
        }
        let key = if q == b'"' {
            serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.trim_matches('"').to_owned())
        } else {
            raw.trim_matches('\'').replace("''", "'")
        };
        return Some((key, after));
    }
    if matches!(b[0], b'{' | b'[' | b'#' | b'|' | b'>' | b'*') {
        return None;
    }
    let mut j = 0;
    while j < b.len() {
        if b[j] == b':' && (j + 1 == b.len() || matches!(b[j + 1], b' ' | b'\t')) {
            let key = s[..j].trim_end().to_owned();
            if key.is_empty() {
                return None;
            }
            return Some((key, j + 1));
        }
        if b[j] == b' ' && b.get(j + 1) == Some(&b'#') {
            return None;
        }
        j += 1;
    }
    None
}

/// Strip leading YAML anchors/tags (`&a`, `!!map`) from a value.
fn strip_props(mut s: &str) -> &str {
    loop {
        let t = s.trim_start();
        if t.starts_with('&') || t.starts_with('!') {
            match t.find(' ') {
                Some(i) => s = &t[i..],
                None => return "",
            }
        } else {
            return t;
        }
    }
}

fn scan_yaml(text: &str, out: &mut OffsetMap) {
    let mut stack: Vec<Frame> = Vec::new();
    let mut off = 0usize;
    let mut skip_until = 0usize;
    let mut block_indent: Option<usize> = None;

    for line in text.split_inclusive('\n') {
        let line_start = off;
        off += line.len();
        if line_start < skip_until {
            continue;
        }
        let raw = line.trim_end_matches(['\n', '\r']);
        let indent = raw.len() - raw.trim_start_matches(' ').len();
        let content = &raw[indent..];
        if content.trim().is_empty() {
            continue;
        }
        if let Some(bi) = block_indent {
            if indent > bi {
                continue;
            }
            block_indent = None;
        }
        if content.starts_with('#') {
            continue;
        }
        if indent == 0
            && (content.starts_with("---")
                || content.starts_with("...")
                || content.starts_with('%'))
        {
            continue;
        }

        let mut ind = indent;
        let mut cont = content;
        let mut base = line_start + indent;
        loop {
            while stack.last().is_some_and(|f| f.indent > ind) {
                stack.pop();
            }
            if cont.starts_with("- ") || cont == "-" {
                let top_ok = stack.last().is_some_and(|f| f.seq && f.indent == ind);
                if !top_ok {
                    let ptr = match stack.last_mut() {
                        Some(f) => match f.pending.take() {
                            Some(p) => p,
                            None => break, // stray dash: continuation text
                        },
                        None => String::new(),
                    };
                    stack.push(Frame {
                        indent: ind,
                        ptr,
                        seq: true,
                        next: 0,
                        pending: None,
                    });
                }
                let f = stack.last_mut().expect("seq frame just ensured");
                let item_ptr = format!("{}/{}", f.ptr, f.next);
                f.next += 1;
                out.entry(item_ptr.clone()).or_insert(base as u32);
                let after = &cont[1..];
                let spaces = after.len() - after.trim_start().len();
                let rest = after.trim_start();
                if rest.is_empty() || rest.starts_with('#') {
                    f.pending = Some(item_ptr);
                    break;
                }
                let rest_off = base + 1 + spaces;
                let rest_core = strip_props(rest);
                if rest_core.starts_with("- ") || rest_core == "-" || split_key(rest_core).is_some()
                {
                    f.pending = Some(item_ptr);
                    ind += 1 + spaces;
                    base = rest_off;
                    cont = rest;
                    continue;
                }
                // scalar, flow or block scalar item
                value_tail(
                    text,
                    rest,
                    rest_off,
                    ind,
                    &item_ptr,
                    out,
                    &mut skip_until,
                    &mut block_indent,
                    &mut stack,
                );
                break;
            }

            // mapping key line
            if stack.last().is_some_and(|f| f.seq && f.indent == ind) {
                stack.pop();
            }
            let Some((key, rest_at)) = split_key(cont) else {
                // flow value on its own line, as the value of a pending key
                if (cont.starts_with('{') || cont.starts_with('['))
                    && let Some(f) = stack.last_mut()
                    && let Some(p) = f.pending.take()
                {
                    let end = Flow::new(text.as_bytes(), out, true).value(base, &p);
                    skip_until = end;
                } else if (cont.starts_with('{') || cont.starts_with('[')) && stack.is_empty() {
                    let end = Flow::new(text.as_bytes(), out, true).value(base, "");
                    skip_until = end;
                }
                break;
            };
            let need_new = match stack.last() {
                Some(f) if !f.seq && f.indent == ind => false,
                Some(_) | None => true,
            };
            if need_new {
                let ptr = match stack.last_mut() {
                    Some(f) => match f.pending.take() {
                        Some(p) => p,
                        None => break, // continuation line of a multi-line scalar
                    },
                    None => String::new(),
                };
                stack.push(Frame {
                    indent: ind,
                    ptr,
                    seq: false,
                    next: 0,
                    pending: None,
                });
            }
            let f = stack.last_mut().expect("map frame just ensured");
            let key_ptr = format!("{}/{}", f.ptr, escape(&key));
            out.entry(key_ptr.clone()).or_insert(base as u32);
            let rest = &cont[rest_at..];
            let rest_trim = rest.trim_start();
            let rest_core = strip_props(rest_trim);
            if rest_core.is_empty() || rest_core.starts_with('#') {
                f.pending = Some(key_ptr);
            } else {
                let rest_off = base + rest_at + (rest.len() - rest_trim.len());
                value_tail(
                    text,
                    rest_core,
                    rest_off + (rest_trim.len() - rest_core.len()),
                    ind,
                    &key_ptr,
                    out,
                    &mut skip_until,
                    &mut block_indent,
                    &mut stack,
                );
            }
            break;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn value_tail(
    text: &str,
    rest: &str,
    rest_off: usize,
    ind: usize,
    ptr: &str,
    out: &mut OffsetMap,
    skip_until: &mut usize,
    block_indent: &mut Option<usize>,
    _stack: &mut [Frame],
) {
    if rest.starts_with('|') || rest.starts_with('>') {
        *block_indent = Some(ind);
    } else if rest.starts_with('{') || rest.starts_with('[') {
        let end = Flow::new(text.as_bytes(), out, true).value(rest_off, ptr);
        *skip_until = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_of(m: &SourceMap, p: &str) -> u32 {
        m.pos(p).unwrap_or_else(|| panic!("missing {p}")).line
    }

    #[test]
    fn json_positions() {
        let m = SourceMap::scan("{\n  \"a\": {\n    \"b/c\": [1,\n 2]\n  }\n}".into());
        assert_eq!(line_of(&m, "/a"), 2);
        assert_eq!(line_of(&m, "/a/b~1c"), 3);
        assert_eq!(line_of(&m, "/a/b~1c/1"), 4);
        assert_eq!(m.pos("/a").unwrap().column, 3);
    }

    #[test]
    fn yaml_positions() {
        let y = "openapi: 3.0.3\ninfo:\n  title: T\npaths:\n  /pets:\n    get:\n      tags:\n      - a\n      - b\n      responses:\n        '200':\n          description: |\n            x: y\n            z\n    post: {summary: s,\n      operationId: o}\nx: [1, 2]\n";
        let m = SourceMap::scan(y.into());
        assert_eq!(line_of(&m, "/info/title"), 3);
        assert_eq!(line_of(&m, "/paths/~1pets/get/tags/1"), 9);
        assert_eq!(line_of(&m, "/paths/~1pets/get/responses/200"), 11);
        assert_eq!(
            line_of(&m, "/paths/~1pets/get/responses/200/description"),
            12
        );
        assert!(!m.contains("/paths/~1pets/get/responses/200/description/x"));
        assert_eq!(line_of(&m, "/paths/~1pets/post/operationId"), 16);
        assert_eq!(line_of(&m, "/x/1"), 17);
    }

    #[test]
    fn yaml_sequence_of_maps() {
        let y = "a:\n  - name: x\n    in: query\n  - name: y\nb: 1\n";
        let m = SourceMap::scan(y.into());
        assert_eq!(line_of(&m, "/a/0/in"), 3);
        assert_eq!(line_of(&m, "/a/1/name"), 4);
        assert_eq!(line_of(&m, "/b"), 5);
    }

    #[test]
    fn parse_errors_have_positions() {
        let e = parse_document("{\n \"a\": ,\n}").unwrap_err();
        assert_eq!(e.pos.line, 2);
    }
}
