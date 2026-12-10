//! JSON helpers: streaming pretty-printer, line index, token highlighter and
//! the deterministic 50 MB benchmark document generator.
//!
//! A [`Doc`] holds its text in memory ([`DocText::Owned`]) or shares bytes it
//! does not own ([`DocText::Shared`]): a memory-mapped response body, or a
//! pretty-printed copy written to a scratch file and mapped. Large responses
//! (BUG-012) never have their whole pretty text in memory.

use std::fmt::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// Bytes a [`Doc`] can share without copying (a mapped file, a cached body).
pub trait ByteSource: Send + Sync {
    /// The bytes.
    fn bytes(&self) -> &[u8];
}

impl ByteSource for bytes::Bytes {
    fn bytes(&self) -> &[u8] {
        self
    }
}

impl ByteSource for memmap2::Mmap {
    fn bytes(&self) -> &[u8] {
        self
    }
}

/// The text of a [`Doc`]; always valid UTF-8, read as `&str`.
pub enum DocText {
    /// Owned text.
    Owned(String),
    /// Shared bytes, checked to be UTF-8 when the document was built.
    Shared(Arc<dyn ByteSource>),
}

impl std::ops::Deref for DocText {
    type Target = str;
    fn deref(&self) -> &str {
        match self {
            DocText::Owned(s) => s,
            DocText::Shared(b) => {
                // SAFETY: built only from bytes `std::str::from_utf8` accepted
                // (`Doc::build_shared`); the sources are immutable (app-owned
                // cache files mapped read-only, or `Bytes`).
                #[allow(unsafe_code)]
                unsafe {
                    std::str::from_utf8_unchecked(b.bytes())
                }
            }
        }
    }
}

impl DocText {
    /// The text is shared (mapped), not held in memory.
    #[allow(dead_code)] // tests and the memory budget test
    pub fn is_shared(&self) -> bool {
        matches!(self, DocText::Shared(_))
    }
}

/// A scratch file mapped read-only, deleted when dropped.
struct Scratch {
    map: memmap2::Mmap,
    path: PathBuf,
}

impl ByteSource for Scratch {
    fn bytes(&self) -> &[u8] {
        &self.map
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Map `file` read-only.
pub fn map_file(file: &std::fs::File) -> std::io::Result<memmap2::Mmap> {
    // SAFETY: only app-owned files (spooled bodies, scratch copies) are mapped,
    // and nothing writes them once they are complete.
    #[allow(unsafe_code)]
    unsafe {
        memmap2::Mmap::map(file)
    }
}

/// A response body prepared for display: pretty text plus a line index.
pub struct Doc {
    pub text: DocText,
    /// Byte offset of the start of each line.
    pub starts: Vec<u32>,
    pub is_json: bool,
    /// Every byte is ASCII, so columns equal byte offsets.
    pub is_ascii: bool,
    /// Longest line in bytes (an upper bound on its column count).
    pub max_line: usize,
    lower: OnceLock<String>,
}

/// Options for [`Doc::find_opts`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FindOpts {
    /// Case sensitive.
    pub match_case: bool,
    /// Treat the query as a regular expression.
    pub regex: bool,
    /// Match whole words only.
    pub whole_word: bool,
}

/// How [`Doc::build_mode`] treats the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Verbatim text, never reformatted.
    Raw,
    /// Pretty-print only if the body starts with `{`/`[` and validates.
    Auto,
    /// Caller believes it is JSON: pretty-print if it validates.
    Json,
}

/// A text position: line and column (in chars).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Pos {
    /// Zero-based line.
    pub line: usize,
    /// Zero-based char column.
    pub col: usize,
}

impl Doc {
    /// Pretty-print (when the body validates as JSON) and index. Heavy: call
    /// off the UI thread. `looks_json` is a hint (content type); other bodies
    /// are sniffed, but nothing is reformatted unless it really is JSON.
    pub fn build(body: Vec<u8>, looks_json: bool) -> Arc<Doc> {
        Self::build_mode(body, if looks_json { Mode::Json } else { Mode::Auto })
    }

    /// Index the body verbatim: never reformatted, never treated as JSON.
    #[allow(dead_code)]
    pub fn raw(body: Vec<u8>) -> Arc<Doc> {
        Self::build_mode(body, Mode::Raw)
    }

    /// Like [`Doc::build`] with an explicit [`Mode`].
    pub fn build_mode(body: Vec<u8>, mode: Mode) -> Arc<Doc> {
        let bytes = match String::from_utf8(body) {
            Ok(s) => std::borrow::Cow::Owned(s.into_bytes()),
            Err(e) => std::borrow::Cow::Owned(
                String::from_utf8_lossy(e.as_bytes())
                    .into_owned()
                    .into_bytes(),
            ),
        };
        Self::build_cow(bytes, mode)
    }

    /// Like [`Doc::build`] from a borrowed body: the bytes are copied at most
    /// once (only when the document is not re-formatted JSON).
    pub fn build_slice(body: &[u8], looks_json: bool) -> Arc<Doc> {
        let bytes = match std::str::from_utf8(body) {
            Ok(_) => std::borrow::Cow::Borrowed(body),
            Err(_) => {
                std::borrow::Cow::Owned(String::from_utf8_lossy(body).into_owned().into_bytes())
            }
        };
        Self::build_cow(bytes, if looks_json { Mode::Json } else { Mode::Auto })
    }

    fn build_cow(bytes: std::borrow::Cow<'_, [u8]>, mode: Mode) -> Arc<Doc> {
        let first = bytes.iter().find(|b| !b.is_ascii_whitespace()).copied();
        let try_json = match mode {
            Mode::Raw => false,
            Mode::Json => true,
            Mode::Auto => matches!(first, Some(b'{') | Some(b'[')),
        };
        let pretty = if try_json && validate_json(&bytes) {
            prettify(&bytes)
        } else {
            None
        };
        let (mut text, is_json) = match pretty {
            // Only ASCII structure bytes are added or removed, so UTF-8 is preserved.
            Some(mut p) => {
                // Growth may have left up to 2x capacity; give the tail back.
                p.shrink_to_fit();
                (String::from_utf8(p).unwrap_or_default(), true)
            }
            None => (
                String::from_utf8(bytes.into_owned()).unwrap_or_default(),
                false,
            ),
        };
        // Line starts are u32: refuse (truncate) anything past 4 GiB.
        if text.len() > u32::MAX as usize {
            let mut cut = u32::MAX as usize;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
        }
        Self::index(DocText::Owned(text), is_json, None)
    }

    /// Index `text` (one pass for the line count, one for the starts).
    fn index(text: DocText, is_json: bool, done: Option<(&AtomicU64, u64)>) -> Arc<Doc> {
        // Exact capacity (one fast extra pass): a guess that is too small
        // doubles the index, ~70 MB instead of ~40 MB for a 200 MB body.
        let len = text.len().min(u32::MAX as usize);
        let bytes = &text.as_bytes()[..len];
        let newlines = memchr::memchr_iter(b'\n', bytes).count();
        let mut starts = Vec::with_capacity(newlines + 2);
        starts.push(0u32);
        let mut max_line = 0usize;
        let mut prev = 0usize;
        let mut report = 1usize << 20;
        for i in memchr::memchr_iter(b'\n', bytes) {
            max_line = max_line.max(i + 1 - prev);
            prev = i + 1;
            starts.push(prev as u32);
            if let Some((d, base)) = done
                && i >= report
            {
                report = i + (1 << 20);
                d.store(base + i as u64, Ordering::Relaxed);
            }
        }
        if starts.len() > 1 && prev == len {
            starts.pop();
        } else {
            max_line = max_line.max(len - prev);
        }
        let is_ascii = bytes.is_ascii();
        Arc::new(Doc {
            text,
            starts,
            is_json,
            is_ascii,
            max_line,
            lower: OnceLock::new(),
        })
    }

    /// Index a large body without copying it into memory: raw text shares
    /// `src`; JSON that needs indenting is pretty-printed into a scratch file
    /// in `scratch` (deleted with the document) and that file is mapped.
    /// `done` counts work in source bytes (twice the body size when it is
    /// pretty-printed, else once), for an "indexing… 45%" display.
    /// `Ok(None)`: the body is not UTF-8 text (show it as binary).
    pub fn build_shared(
        src: Arc<dyn ByteSource>,
        mode: Mode,
        scratch: &Path,
        done: &AtomicU64,
    ) -> std::io::Result<Option<Arc<Doc>>> {
        let bytes = src.bytes();
        if std::str::from_utf8(bytes).is_err() {
            return Ok(None);
        }
        let first = bytes.iter().find(|b| !b.is_ascii_whitespace()).copied();
        let try_json = match mode {
            Mode::Raw => false,
            Mode::Json => true,
            Mode::Auto => matches!(first, Some(b'{') | Some(b'[')),
        };
        let is_json = try_json && validate_json(bytes);
        if !is_json || is_pretty(bytes) {
            return Ok(Some(Self::index(
                DocText::Shared(src),
                is_json,
                Some((done, 0)),
            )));
        }
        std::fs::create_dir_all(scratch)?;
        static N: AtomicU64 = AtomicU64::new(0);
        let path = scratch.join(format!(
            "{}-{}.pretty",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let file = std::fs::File::create(&path)?;
        let mut out = FileOut {
            w: std::io::BufWriter::with_capacity(256 * 1024, file),
            n: 0,
            err: None,
        };
        let ok = prettify_into(bytes, &mut out, false, Some(done)).is_some();
        let flushed = {
            use std::io::Write as _;
            out.w.flush()
        };
        let res = match (ok, out.err.take(), flushed) {
            (_, Some(e), _) | (_, None, Err(e)) => Err(e),
            (false, None, Ok(())) => {
                let _ = std::fs::remove_file(&path);
                return Ok(Some(Self::index(
                    DocText::Shared(src),
                    false,
                    Some((done, 0)),
                )));
            }
            (true, None, Ok(())) => std::fs::File::open(&path).and_then(|f| map_file(&f)),
        };
        let map = match res {
            Ok(m) => m,
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
        };
        let text = DocText::Shared(Arc::new(Scratch { map, path }));
        Ok(Some(Self::index(
            text,
            true,
            Some((done, bytes.len() as u64)),
        )))
    }

    /// The first page of a body that is still arriving or not indexed yet:
    /// cut at the last whole character, JSON indented leniently.
    pub fn build_preview(first: &[u8], looks_json: bool) -> Arc<Doc> {
        let valid = match std::str::from_utf8(first) {
            Ok(_) => first.len(),
            Err(e) => e.valid_up_to(),
        };
        let first = &first[..valid];
        let lead = first.iter().find(|b| !b.is_ascii_whitespace()).copied();
        let json = matches!(lead, Some(b'{') | Some(b'[')) || (looks_json && lead.is_some());
        if json && !is_pretty(first) {
            let p = prettify_prefix(first);
            if let Ok(t) = String::from_utf8(p) {
                return Self::index(DocText::Owned(t), true, None);
            }
        }
        Self::index(
            DocText::Owned(String::from_utf8_lossy(first).into_owned()),
            json,
            None,
        )
    }

    /// Byte offset of char column `col` in line `ix` (clamped to the line end).
    pub fn col_to_byte(&self, ix: usize, col: usize) -> usize {
        let line = self.line(ix);
        if self.is_ascii {
            return col.min(line.len());
        }
        line.char_indices()
            .nth(col)
            .map(|(b, _)| b)
            .unwrap_or(line.len())
    }

    /// Number of chars in line `ix`.
    pub fn line_cols(&self, ix: usize) -> usize {
        let l = self.line(ix);
        if self.is_ascii {
            l.len()
        } else {
            l.chars().count()
        }
    }

    /// The text between two positions (order-insensitive).
    pub fn slice(&self, a: Pos, b: Pos) -> String {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        let n = self.line_count();
        if n == 0 || a.line >= n {
            return String::new();
        }
        let b = if b.line >= n {
            Pos {
                line: n - 1,
                col: usize::MAX,
            }
        } else {
            b
        };
        let mut out = String::new();
        for ix in a.line..=b.line {
            let line = self.line(ix);
            let from = if ix == a.line {
                self.col_to_byte(ix, a.col)
            } else {
                0
            };
            let to = if ix == b.line {
                self.col_to_byte(ix, b.col)
            } else {
                line.len()
            };
            out.push_str(&line[from.min(to)..to]);
            if ix != b.line {
                out.push('\n');
            }
        }
        out
    }

    /// Line index containing byte offset `off`.
    pub fn line_of(&self, off: usize) -> usize {
        self.starts
            .partition_point(|&s| s as usize <= off)
            .saturating_sub(1)
    }

    /// All case-insensitive matches of `needle` (capped), as `(line, col, len)`.
    pub fn find_all(&self, needle: &str, cap: usize) -> Vec<(usize, usize, usize)> {
        if needle.is_empty() {
            return Vec::new();
        }
        if self.is_ascii {
            // No lowercase copy of the document (a 200 MB body would add 200 MB).
            return self.find_ascii(needle, cap);
        }
        let hay = self.lower.get_or_init(|| fold_lower(&self.text));
        let needle = fold_lower(needle);
        let finder = memchr::memmem::Finder::new(needle.as_bytes());
        let mut out = Vec::new();
        for off in finder.find_iter(hay.as_bytes()) {
            let line = self.line_of(off);
            let col_bytes = off - self.starts[line] as usize;
            let col = if self.is_ascii {
                col_bytes
            } else {
                self.text[self.starts[line] as usize..off].chars().count()
            };
            out.push((line, col, needle.chars().count()));
            if out.len() >= cap {
                break;
            }
        }
        out
    }

    /// ASCII case-insensitive search over an ASCII document, in place: scan
    /// for the needle's first byte in both cases, then compare the rest.
    fn find_ascii(&self, needle: &str, cap: usize) -> Vec<(usize, usize, usize)> {
        let mut out = Vec::new();
        if !needle.is_ascii() {
            return out; // an ASCII document holds no non-ASCII text
        }
        let n = needle.as_bytes();
        let hay = self.text.as_bytes();
        let (lo, up) = (n[0].to_ascii_lowercase(), n[0].to_ascii_uppercase());
        let mut at = 0;
        while at + n.len() <= hay.len() {
            let Some(p) = memchr::memchr2(lo, up, &hay[at..=hay.len() - n.len()]) else {
                break;
            };
            let off = at + p;
            if hay[off..off + n.len()].eq_ignore_ascii_case(n) {
                let line = self.line_of(off);
                out.push((line, off - self.starts[line] as usize, n.len()));
                if out.len() >= cap {
                    break;
                }
                at = off + n.len();
            } else {
                at = off + 1;
            }
        }
        out
    }

    /// Matches of `needle` under `opts` (capped), as `(line, col, len)`; a
    /// matching run past the end of its line is cut there. Plain case-insensitive
    /// search takes the fast memchr path; the rest uses a compiled regex.
    pub fn find_opts(
        &self,
        needle: &str,
        opts: FindOpts,
        cap: usize,
    ) -> Result<Vec<(usize, usize, usize)>, String> {
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        if !opts.match_case && !opts.regex && !opts.whole_word {
            return Ok(self.find_all(needle, cap));
        }
        let mut src = if opts.regex {
            needle.to_owned()
        } else {
            regex::escape(needle)
        };
        if opts.whole_word {
            src = format!(r"\b(?:{src})\b");
        }
        let re = regex::RegexBuilder::new(&src)
            .case_insensitive(!opts.match_case)
            .multi_line(opts.regex)
            .size_limit(32 * 1024 * 1024)
            .build()
            .map_err(|e| {
                let m = e.to_string();
                m.lines()
                    .last()
                    .unwrap_or("invalid regex")
                    .trim()
                    .to_owned()
            })?;
        let mut out = Vec::new();
        for m in re.find_iter(&self.text) {
            if m.start() == m.end() {
                continue;
            }
            let line = self.line_of(m.start());
            let ls = self.starts[line] as usize;
            let seg = &self.text[m.start()..m.end()];
            let seg = seg.split('\n').next().unwrap_or(seg);
            let col = if self.is_ascii {
                m.start() - ls
            } else {
                self.text[ls..m.start()].chars().count()
            };
            out.push((line, col, seg.chars().count().max(1)));
            if out.len() >= cap {
                break;
            }
        }
        Ok(out)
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

/// Deepest indentation level emitted (deeper nesting is flattened).
const MAX_INDENT: usize = 64;

/// Case-fold for search. Each char maps to a char of the same UTF-8 length
/// (otherwise it is kept), so byte offsets in the result match the original.
fn fold_lower(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    s.chars()
        .map(|c| {
            let mut it = c.to_lowercase();
            match (it.next(), it.next()) {
                (Some(l), None) if l.len_utf8() == c.len_utf8() => l,
                _ => c,
            }
        })
        .collect()
}

/// The body already has line breaks early on (pretty JSON, NDJSON, logs):
/// indexing it as is beats re-indenting.
fn is_pretty(src: &[u8]) -> bool {
    let head = &src[..src.len().min(64 * 1024)];
    memchr::memchr_iter(b'\n', head).count() >= 4 || head.len() < 2
}

/// Cheap structural JSON check (no DOM, no recursion).
pub fn validate_json(src: &[u8]) -> bool {
    #[derive(PartialEq)]
    enum E {
        Val,
        ValOrClose,
        KeyOrClose,
        Key,
        Colon,
        After,
    }
    let n = src.len();
    let mut stack: Vec<u8> = Vec::new();
    let mut e = E::Val;
    let mut i = 0;
    let skip_str = |i: &mut usize| -> bool {
        *i += 1;
        loop {
            let Some(rest) = src.get(*i..) else {
                return false;
            };
            let Some(p) = memchr::memchr2(b'"', b'\\', rest) else {
                return false;
            };
            *i += p;
            if src[*i] == b'\\' {
                *i += 2;
            } else {
                *i += 1;
                return true;
            }
        }
    };
    while i < n {
        let c = src[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match e {
            E::Val | E::ValOrClose => match c {
                b'{' => {
                    stack.push(b'{');
                    e = E::KeyOrClose;
                    i += 1;
                }
                b'[' => {
                    stack.push(b'[');
                    e = E::ValOrClose;
                    i += 1;
                }
                b']' if e == E::ValOrClose => {
                    stack.pop();
                    e = E::After;
                    i += 1;
                }
                b'"' => {
                    if !skip_str(&mut i) {
                        return false;
                    }
                    e = E::After;
                }
                b'-' | b'0'..=b'9' | b't' | b'f' | b'n' => {
                    let s = i;
                    while i < n
                        && !matches!(src[i], b',' | b']' | b'}')
                        && !src[i].is_ascii_whitespace()
                    {
                        i += 1;
                    }
                    let t = &src[s..i];
                    let ok = matches!(t, b"true" | b"false" | b"null")
                        || (matches!(t[0], b'-' | b'0'..=b'9')
                            && t.iter().all(|b| {
                                matches!(b, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                            }));
                    if !ok {
                        return false;
                    }
                    e = E::After;
                }
                _ => return false,
            },
            E::KeyOrClose | E::Key => match c {
                b'}' if e == E::KeyOrClose => {
                    stack.pop();
                    e = E::After;
                    i += 1;
                }
                b'"' => {
                    if !skip_str(&mut i) {
                        return false;
                    }
                    e = E::Colon;
                }
                _ => return false,
            },
            E::Colon => {
                if c != b':' {
                    return false;
                }
                e = E::Val;
                i += 1;
            }
            E::After => match (c, stack.last()) {
                (b',', Some(b'{')) => {
                    e = E::Key;
                    i += 1;
                }
                (b',', Some(b'[')) => {
                    e = E::Val;
                    i += 1;
                }
                (b'}', Some(b'{')) | (b']', Some(b'[')) => {
                    stack.pop();
                    i += 1;
                }
                _ => return false,
            },
        }
    }
    stack.is_empty() && e == E::After
}

/// Where [`prettify_into`] writes.
trait Out {
    fn push(&mut self, b: u8);
    fn extend(&mut self, s: &[u8]);
    fn pad(&mut self, n: usize);
    fn len(&self) -> usize;
}

impl Out for Vec<u8> {
    fn push(&mut self, b: u8) {
        Vec::push(self, b);
    }
    fn extend(&mut self, s: &[u8]) {
        self.extend_from_slice(s);
    }
    fn pad(&mut self, n: usize) {
        self.resize(Vec::len(self) + n, b' ');
    }
    fn len(&self) -> usize {
        Vec::len(self)
    }
}

/// A buffered file sink that remembers the first write error.
struct FileOut {
    w: std::io::BufWriter<std::fs::File>,
    n: usize,
    err: Option<std::io::Error>,
}

impl FileOut {
    fn write(&mut self, s: &[u8]) {
        use std::io::Write as _;
        if self.err.is_none()
            && let Err(e) = self.w.write_all(s)
        {
            self.err = Some(e);
        }
        self.n += s.len();
    }
}

impl Out for FileOut {
    fn push(&mut self, b: u8) {
        self.write(&[b]);
    }
    fn extend(&mut self, s: &[u8]) {
        self.write(s);
    }
    fn pad(&mut self, n: usize) {
        const SP: [u8; 2 * MAX_INDENT] = [b' '; 2 * MAX_INDENT];
        self.write(&SP[..n.min(SP.len())]);
    }
    fn len(&self) -> usize {
        self.n
    }
}

/// Re-indent JSON with two spaces without building a DOM. `None` if the
/// structure is unbalanced (then the caller shows the raw text).
pub fn prettify(src: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(src.len() + src.len() / 4);
    prettify_into(src, &mut out, false, None)?;
    Some(out)
}

/// Re-indent the first page of a JSON body that may be cut anywhere: what is
/// there is indented, an unfinished string or value is kept as is.
pub fn prettify_prefix(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len() + src.len() / 2);
    let _ = prettify_into(src, &mut out, true, None);
    out
}

fn nl(out: &mut impl Out, d: usize) {
    out.push(b'\n');
    out.pad(d.min(MAX_INDENT) * 2);
}

/// The pretty-printer behind [`prettify`] and [`prettify_prefix`], writing to
/// `out`; `done` gets the source bytes processed so far (every ~1 MB).
fn prettify_into(
    src: &[u8],
    out: &mut impl Out,
    lenient: bool,
    done: Option<&AtomicU64>,
) -> Option<()> {
    let mut depth: usize = 0;
    let mut i = 0;
    let n = src.len();
    let budget = src.len().saturating_mul(4).saturating_add(1 << 20);
    let mut report = 1usize << 20;
    while i < n {
        if i >= report {
            report = i + (1 << 20);
            if let Some(d) = done {
                d.store(i as u64, Ordering::Relaxed);
            }
        }
        let c = src[i];
        match c {
            b'"' => {
                let start = i;
                i += 1;
                loop {
                    let Some(p) = src.get(i..).and_then(|r| memchr::memchr2(b'"', b'\\', r)) else {
                        if lenient {
                            out.extend(&src[start..]);
                            return Some(());
                        }
                        return None;
                    };
                    i += p;
                    if src[i] == b'\\' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                }
                let Some(s) = src.get(start..i) else {
                    if lenient {
                        out.extend(&src[start..]);
                        return Some(());
                    }
                    return None;
                };
                out.extend(s);
                continue;
            }
            b'{' | b'[' => {
                if out.len() > budget {
                    return None;
                }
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
                nl(out, depth);
            }
            b'}' | b']' => {
                if out.len() > budget {
                    return None;
                }
                depth = match depth.checked_sub(1) {
                    Some(d) => d,
                    None if lenient => 0,
                    None => return None,
                };
                nl(out, depth);
                out.push(c);
            }
            b',' => {
                if out.len() > budget {
                    return None;
                }
                out.push(b',');
                nl(out, depth);
            }
            b':' => out.extend(b": "),
            c if c.is_ascii_whitespace() => {}
            c => out.push(c),
        }
        i += 1;
    }
    (depth == 0 || lenient).then_some(())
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

#[cfg(test)]
mod tests {
    #[test]
    fn find_opts_case_word_regex() {
        let d = Doc::build(b"Foo foo FOOD food\nfoo.bar".to_vec(), false);
        let o = FindOpts::default();
        assert_eq!(d.find_opts("foo", o, 99).unwrap().len(), 5);
        let case = FindOpts {
            match_case: true,
            ..o
        };
        assert_eq!(d.find_opts("foo", case, 99).unwrap().len(), 3);
        let word = FindOpts {
            whole_word: true,
            ..o
        };
        assert_eq!(d.find_opts("foo", word, 99).unwrap().len(), 3);
        let re = FindOpts { regex: true, ..o };
        let m = d.find_opts(r"fo+d?\b", re, 99).unwrap();
        assert!(m.contains(&(0, 4, 3)));
        assert!(d.find_opts("(", re, 99).is_err());
        assert_eq!(d.find_opts("foo", o, 2).unwrap().len(), 2);
        // Second line column.
        assert_eq!(d.find_opts("bar", o, 9).unwrap(), vec![(1, 4, 3)]);
    }

    #[test]
    fn find_opts_is_fast_on_large_documents() {
        let d = Doc::build(generate(8 << 20).into_bytes(), true);
        let t = std::time::Instant::now();
        let n = d
            .find_opts(
                "e",
                FindOpts {
                    regex: true,
                    ..Default::default()
                },
                50_000,
            )
            .unwrap()
            .len();
        assert!(n > 0);
        assert!(t.elapsed().as_secs() < 5);
    }

    use super::*;

    #[test]
    fn pretty_and_index() {
        let d = Doc::build(br#"{"a":[1,2],"b":"x"}"#.to_vec(), true);
        assert!(d.is_json && d.is_ascii);
        assert_eq!(d.line_count(), 7);
        assert_eq!(d.line(0), "{");
        assert_eq!(d.line(1), "  \"a\": [");
    }

    #[test]
    fn slice_and_find() {
        let d = Doc::build(b"hello world\nsecond Line\nthird".to_vec(), false);
        assert_eq!(
            d.slice(Pos { line: 0, col: 6 }, Pos { line: 1, col: 6 }),
            "world\nsecond"
        );
        assert_eq!(
            d.slice(Pos { line: 1, col: 6 }, Pos { line: 0, col: 6 }),
            "world\nsecond"
        );
        let m = d.find_all("LINE", 10);
        assert_eq!(m, vec![(1, 7, 4)]);
        assert_eq!(d.find_all("o", 2).len(), 2);
        assert!(d.find_all("", 5).is_empty());
        assert_eq!(d.line_of(13), 1);
    }

    #[test]
    fn non_ascii_columns() {
        let d = Doc::build("h\u{e9}llo w\u{f6}rld\nx".as_bytes().to_vec(), false);
        assert!(!d.is_ascii);
        assert_eq!(d.line_cols(0), 11);
        assert_eq!(
            d.slice(Pos { line: 0, col: 1 }, Pos { line: 0, col: 5 }),
            "\u{e9}llo"
        );
    }

    #[test]
    fn long_line_windowing_metrics() {
        let long = format!("k={}", "x".repeat(100_000));
        let d = Doc::build(long.into_bytes(), false);
        assert!(d.max_line >= 100_000);
        assert_eq!(d.col_to_byte(0, 50_000), 50_000);
    }

    #[test]
    fn non_json_brackets_stay_verbatim() {
        let src = b"[a]\nk = v";
        assert_eq!(Doc::build(src.to_vec(), false).text.as_bytes(), src);
        let log = b"{ not json }  \n  x";
        assert_eq!(Doc::build(log.to_vec(), true).text.as_bytes(), log);
    }

    #[test]
    fn deep_nesting_is_bounded() {
        for depth in [5_000usize, 100_000] {
            let mut src = vec![b'['; depth];
            Extend::extend(&mut src, std::iter::repeat_n(b']', depth));
            let d = Doc::build(src.clone(), true);
            assert!(
                d.text.len() <= 4 * src.len() + (1 << 20) + 1024,
                "{}",
                d.text.len()
            );
        }
    }

    #[test]
    fn ascii_find_needs_no_lowercase_copy() {
        let d = Doc::build(b"aAa\nxAAAy aa\nA".to_vec(), false);
        assert!(d.is_ascii);
        // Non-overlapping, case-insensitive, matching across lines like memmem.
        assert_eq!(d.find_all("aa", 10), vec![(0, 0, 2), (1, 1, 2), (1, 6, 2)]);
        assert_eq!(d.find_all("A", 2).len(), 2);
        assert_eq!(d.find_all("\u{e9}", 10), vec![]);
        assert_eq!(d.find_all("a\nx", 10), vec![(0, 2, 3)]);
        assert!(
            d.lower.get().is_none(),
            "no folded copy for ASCII documents"
        );
    }

    #[test]
    fn find_survives_case_folding_oddities() {
        let d = Doc::build("K\u{212a} \u{130}\u{23a} x".as_bytes().to_vec(), false);
        let _ = d.find_all("k", 10);
        assert_eq!(d.find_all("x", 10).len(), 1);
        let d = Doc::build("Caf\u{c9} CAF\u{c9}".as_bytes().to_vec(), false);
        assert_eq!(d.find_all("caf\u{e9}", 10).len(), 2);
    }

    #[test]
    fn raw_mode_never_transforms() {
        let src = br#"{"a":1}"#;
        let d = Doc::raw(src.to_vec());
        assert_eq!(d.text.as_bytes(), src);
        assert!(!d.is_json);
        assert!(Doc::build(src.to_vec(), false).is_json);
        assert!(validate_json(
            br#"{"a":[1,-2.5e3,true,null,"x\"y"],"b":{}}"#
        ));
        assert!(!validate_json(b"[1,]"));
        assert!(!validate_json(b"{\"a\" 1}"));
    }

    #[test]
    fn max_line_and_starts() {
        let d = Doc::build(b"ab\nabcd\nx\n".to_vec(), false);
        assert_eq!(d.line_count(), 3);
        assert_eq!(d.max_line, 5);
    }
}
