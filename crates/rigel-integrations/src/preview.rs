//! Safe previews and diffs of object bodies: classify (JSON, CSV, text, image, binary), cap what
//! is returned, and compare two objects as JSON, text or bytes.
//!
//! Pure and read-only. Nothing is decoded or rendered beyond the caps; images are described
//! (format, size) and never expanded, and errors never carry object content.

use serde::Serialize;
use serde_json::Value;

/// What a body is, for choosing how to show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewKind {
    /// A JSON document.
    Json,
    /// Delimited text (CSV or TSV).
    Csv,
    /// Other readable text.
    Text,
    /// A raster image recognised by its leading bytes.
    Image,
    /// Anything else.
    Binary,
}

/// Limits on what [`preview`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewCaps {
    /// Most bytes looked at (hard limit 4 MiB).
    pub max_bytes: usize,
    /// Most CSV rows returned.
    pub max_rows: usize,
    /// Most CSV columns returned per row.
    pub max_cols: usize,
    /// Most characters kept in one CSV cell.
    pub max_cell_chars: usize,
}

impl Default for PreviewCaps {
    fn default() -> Self {
        Self {
            max_bytes: 64 * 1024,
            max_rows: 50,
            max_cols: 20,
            max_cell_chars: 200,
        }
    }
}

/// Hard ceiling for [`PreviewCaps::max_bytes`] and [`DiffCaps::max_bytes`].
pub const HARD_MAX_BYTES: usize = 4 * 1024 * 1024;

/// What an image's header says (the pixels are never decoded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImageInfo {
    /// One of png, jpeg, gif, webp or bmp.
    pub format: &'static str,
    /// Width in pixels, when the header gave it.
    pub width: Option<u32>,
    /// Height in pixels, when the header gave it.
    pub height: Option<u32>,
}

/// A capped, safe view of one object body.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Preview {
    /// How the body was classified.
    pub kind: PreviewKind,
    /// Full size of the object in bytes.
    pub size: u64,
    /// Whether less than the whole object is shown.
    pub truncated: bool,
    /// Pretty JSON or text (JSON, text).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Table cells (CSV).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<Vec<Vec<String>>>,
    /// Header facts (image).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageInfo>,
    /// Leading bytes as hex (binary).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hex: Option<String>,
    /// A short remark, e.g. why JSON was not pretty-printed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn image_of(b: &[u8]) -> Option<ImageInfo> {
    let be32 = |o: usize| {
        b.get(o..o + 4)
            .map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]))
    };
    let le16 = |o: usize| {
        b.get(o..o + 2)
            .map(|x| u32::from(u16::from_le_bytes([x[0], x[1]])))
    };
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(ImageInfo {
            format: "png",
            width: be32(16),
            height: be32(20),
        });
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        return Some(ImageInfo {
            format: "gif",
            width: le16(6),
            height: le16(8),
        });
    }
    // "BM" alone also starts ordinary text ("BMW,..."): require the zero reserved bytes and a
    // known DIB header size.
    if b.starts_with(b"BM") && b.len() >= 26 && b[6..10] == [0; 4] {
        let le32 = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let size = match le32(14) {
            // OS/2 core header: 16-bit sizes.
            12 => Some((le16(18), le16(20))),
            // A negative height means the rows run top-down.
            40 | 52 | 56 | 64 | 108 | 124 => Some((
                Some(le32(18)),
                Some(i32::from_le_bytes(le32(22).to_le_bytes()).unsigned_abs()),
            )),
            _ => None,
        };
        if let Some((width, height)) = size {
            return Some(ImageInfo {
                format: "bmp",
                width,
                height,
            });
        }
    }
    if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        let (mut w, mut h) = (None, None);
        if b.get(12..16) == Some(b"VP8X") && b.len() >= 30 {
            let n =
                |o: usize| u32::from(b[o]) | u32::from(b[o + 1]) << 8 | u32::from(b[o + 2]) << 16;
            w = Some(n(24) + 1);
            h = Some(n(27) + 1);
        }
        return Some(ImageInfo {
            format: "webp",
            width: w,
            height: h,
        });
    }
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let (mut w, mut h) = (None, None);
        let mut i = 2;
        while i + 9 < b.len() {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            let m = b[i + 1];
            if m == 0xFF || m == 0x01 || (0xD0..=0xD9).contains(&m) {
                i += if m == 0xFF { 1 } else { 2 };
                continue;
            }
            let len = usize::from(b[i + 2]) << 8 | usize::from(b[i + 3]);
            if (0xC0..=0xCF).contains(&m) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
                h = Some(u32::from(b[i + 5]) << 8 | u32::from(b[i + 6]));
                w = Some(u32::from(b[i + 7]) << 8 | u32::from(b[i + 8]));
                break;
            }
            if len < 2 {
                break;
            }
            i += 2 + len;
        }
        return Some(ImageInfo {
            format: "jpeg",
            width: w,
            height: h,
        });
    }
    None
}

/// Whether [`b`] is readable UTF-8 text; a multi-byte character cut off at the end is allowed
/// when [`cut`] says the data was truncated.
fn is_text(b: &[u8], cut: bool) -> bool {
    if has_binary_control(b) {
        return false;
    }
    match std::str::from_utf8(b) {
        Ok(_) => true,
        Err(e) => cut && e.error_len().is_none(),
    }
}

/// Whether [`b`] has a control byte no text file uses (anything below 0x20 but tab, newline,
/// carriage return and form feed).
fn has_binary_control(b: &[u8]) -> bool {
    b.iter()
        .any(|&c| c < 0x20 && !matches!(c, b'\t' | b'\n' | b'\r' | 0x0c))
}

fn ext_of(key: &str) -> Option<String> {
    let name = key.rsplit('/').next()?;
    let (_, ext) = name.rsplit_once('.')?;
    Some(ext.to_ascii_lowercase())
}

/// Classify a body from its leading bytes, its content type and its key (images by their magic
/// bytes first; text by content type, then extension, then content).
///
/// [`cut`] tells that [`head`] is only a prefix of the object.
pub fn classify(
    head: &[u8],
    content_type: Option<&str>,
    key: Option<&str>,
    cut: bool,
) -> PreviewKind {
    if image_of(head).is_some() {
        return PreviewKind::Image;
    }
    if !is_text(head, cut) {
        return PreviewKind::Binary;
    }
    let ct = content_type
        .map(|c| {
            c.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    if ct == "application/json" || ct.ends_with("+json") || ct == "text/json" {
        return PreviewKind::Json;
    }
    if ct == "text/csv" || ct == "text/tab-separated-values" || ct == "application/csv" {
        return PreviewKind::Csv;
    }
    if ct.starts_with("text/") || ct.ends_with("+xml") || ct == "application/xml" {
        return PreviewKind::Text;
    }
    let generic = ct.is_empty() || ct == "application/octet-stream";
    match key.and_then(ext_of).as_deref() {
        Some("json" | "jsonl" | "ndjson") if generic => return PreviewKind::Json,
        Some("csv" | "tsv") if generic => return PreviewKind::Csv,
        _ => {}
    }
    let t = std::str::from_utf8(head).unwrap_or("").trim_start();
    if !cut
        && (t.starts_with('{') || t.starts_with('['))
        && serde_json::from_slice::<Value>(head).is_ok()
    {
        return PreviewKind::Json;
    }
    PreviewKind::Text
}

/// Drop a multi-byte character that truncation cut in half at the end of `b`.
fn whole_chars(b: &[u8]) -> &[u8] {
    match std::str::from_utf8(b) {
        Err(e) if e.error_len().is_none() => &b[..e.valid_up_to()],
        _ => b,
    }
}

/// Keep at most [`max`] bytes of [`s`], ending on a character boundary.
fn cap_str(s: &str, max: usize) -> (&str, bool) {
    if s.len() <= max {
        return (s, false);
    }
    let mut n = max;
    while n > 0 && !s.is_char_boundary(n) {
        n -= 1;
    }
    (&s[..n], true)
}

fn cap_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut o: String = s.chars().take(max).collect();
        o.push('…');
        o
    }
}

/// Parse delimited text into at most [`max_rows`] rows of [`max_cols`] cells (RFC 4180 quoting).
/// The flag tells that something was left out: rows, columns or the end of a cell.
pub fn parse_delimited(
    text: &str,
    delim: char,
    max_rows: usize,
    max_cols: usize,
    max_cell_chars: usize,
) -> (Vec<Vec<String>>, bool) {
    let keep = max_cell_chars.saturating_mul(4);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut cell_has = false;
    let mut chars = text.chars().peekable();
    let mut left_out = false;
    let finish_cell = |row: &mut Vec<String>, cell: &mut String, left_out: &mut bool| {
        if row.len() < max_cols {
            *left_out |= cell.chars().nth(max_cell_chars).is_some();
            row.push(cap_chars(cell, max_cell_chars));
        } else {
            *left_out = true;
        }
        cell.clear();
    };
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    if cell.len() <= keep {
                        cell.push('"');
                    }
                } else {
                    quoted = false;
                }
            } else if cell.len() <= keep {
                cell.push(c);
            }
            continue;
        }
        match c {
            '"' if !cell_has => {
                quoted = true;
                cell_has = true;
            }
            c if c == delim => {
                finish_cell(&mut row, &mut cell, &mut left_out);
                cell_has = false;
            }
            '\r' => {}
            '\n' => {
                finish_cell(&mut row, &mut cell, &mut left_out);
                cell_has = false;
                rows.push(std::mem::take(&mut row));
                if rows.len() >= max_rows {
                    let rest = chars.any(|c| !c.is_whitespace());
                    return (rows, rest || left_out);
                }
            }
            c => {
                cell_has = true;
                if cell.len() <= keep {
                    cell.push(c);
                }
            }
        }
    }
    if cell_has || !row.is_empty() || !cell.is_empty() {
        finish_cell(&mut row, &mut cell, &mut left_out);
        rows.push(row);
    }
    (rows, left_out)
}

fn delimiter(text: &str, key: Option<&str>, content_type: Option<&str>) -> char {
    if key.and_then(ext_of).as_deref() == Some("tsv")
        || content_type.is_some_and(|c| c.contains("tab-separated"))
    {
        return '\t';
    }
    let first = text.lines().next().unwrap_or("");
    [',', ';', '\t']
        .into_iter()
        .max_by_key(|d| first.matches(*d).count())
        .filter(|d| first.contains(*d))
        .unwrap_or(',')
}

fn hex_head(b: &[u8]) -> String {
    b.iter()
        .take(32)
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A capped preview of [`data`], which is the start of an object of [`total_size`] bytes.
pub fn preview(
    data: &[u8],
    total_size: u64,
    content_type: Option<&str>,
    key: Option<&str>,
    caps: &PreviewCaps,
) -> Preview {
    let max = caps.max_bytes.min(HARD_MAX_BYTES);
    let head = &data[..data.len().min(max)];
    let cut = (head.len() as u64) < total_size;
    let kind = classify(head, content_type, key, cut);
    let mut p = Preview {
        kind,
        size: total_size,
        truncated: cut,
        text: None,
        rows: None,
        image: None,
        hex: None,
        note: None,
    };
    match kind {
        PreviewKind::Image => p.image = image_of(head),
        PreviewKind::Binary => p.hex = Some(hex_head(head)),
        PreviewKind::Json | PreviewKind::Text => {
            let lossy = String::from_utf8_lossy(if cut { whole_chars(head) } else { head });
            let s: &str = &lossy;
            if kind == PreviewKind::Json && !cut {
                match serde_json::from_str::<Value>(s)
                    .ok()
                    .and_then(|v| serde_json::to_string_pretty(&v).ok())
                {
                    Some(pretty) => {
                        let (t, over) = cap_str(&pretty, max);
                        p.truncated = over;
                        p.text = Some(t.to_owned());
                        return p;
                    }
                    None => p.note = Some("not valid JSON, shown as text".into()),
                }
            } else if kind == PreviewKind::Json {
                p.note = Some("truncated, so not pretty-printed".into());
            }
            p.text = Some(s.to_owned());
        }
        PreviewKind::Csv => {
            let lossy = String::from_utf8_lossy(if cut { whole_chars(head) } else { head });
            let s: &str = &lossy;
            let d = delimiter(s, key, content_type);
            // A cut-off body ends in a partial row: drop it.
            let body: &str = if cut {
                s.rfind('\n').map_or("", |i| &s[..i])
            } else {
                s
            };
            let (rows, more) =
                parse_delimited(body, d, caps.max_rows, caps.max_cols, caps.max_cell_chars);
            p.truncated = cut || more;
            p.rows = Some(rows);
        }
    }
    p
}

/// The LCS table has one cell per pair of differing lines, so both sides are capped.
const HARD_MAX_LINES: usize = 5_000;
const HARD_MAX_CONTEXT: usize = 1_000;

/// What happened to a line in a diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffOp {
    /// In both (shown as context).
    Same,
    /// Only in the second object.
    Added,
    /// Only in the first object.
    Removed,
}

/// One line of a text diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffLine {
    /// Same, added or removed.
    pub op: DiffOp,
    /// The line (without its newline), cut to 500 characters.
    pub text: String,
    /// 1-based line number in the first object, for same and removed lines.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a_line: Option<usize>,
    /// 1-based line number in the second object, for same and added lines.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b_line: Option<usize>,
}

/// Limits on the diffs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffCaps {
    /// Largest object compared, per side (hard limit 4 MiB).
    pub max_bytes: usize,
    /// Most differing lines compared per side, after common ends are skipped (hard limit 5000).
    pub max_lines: usize,
    /// Most lines or changes returned.
    pub max_output: usize,
    /// Unchanged lines kept around each change (hard limit 1000).
    pub context: usize,
}

impl Default for DiffCaps {
    fn default() -> Self {
        Self {
            max_bytes: 1024 * 1024,
            max_lines: 2000,
            max_output: 500,
            context: 3,
        }
    }
}

/// A line diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextDiff {
    /// No line differs.
    pub identical: bool,
    /// Lines only in the second object.
    pub added: usize,
    /// Lines only in the first object.
    pub removed: usize,
    /// Changed lines with context, in order.
    pub lines: Vec<DiffLine>,
    /// Whether [`lines`] was cut at the output cap.
    pub truncated: bool,
}

fn line_of(op: DiffOp, text: &str, a: Option<usize>, b: Option<usize>) -> DiffLine {
    DiffLine {
        op,
        text: cap_chars(text, 500),
        a_line: a,
        b_line: b,
    }
}

/// Compare two texts line by line (longest common subsequence after trimming common ends).
pub fn diff_text(a: &str, b: &str, caps: &DiffCaps) -> Result<TextDiff, String> {
    let limit = caps.max_bytes.min(HARD_MAX_BYTES);
    if a.len() > limit || b.len() > limit {
        return Err(format!(
            "too large to diff (limit {limit} bytes per object)"
        ));
    }
    let al: Vec<&str> = a.lines().collect();
    let bl: Vec<&str> = b.lines().collect();
    let pre = al.iter().zip(&bl).take_while(|(x, y)| x == y).count();
    let suf = al[pre..]
        .iter()
        .rev()
        .zip(bl[pre..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (am, bm) = (&al[pre..al.len() - suf], &bl[pre..bl.len() - suf]);
    let max_lines = caps.max_lines.min(HARD_MAX_LINES);
    if am.len() > max_lines || bm.len() > max_lines {
        return Err(format!(
            "too many differing lines to compare (limit {max_lines} per object)"
        ));
    }
    let context = caps.context.min(HARD_MAX_CONTEXT);
    // LCS table over the differing middle.
    let (n, m) = (am.len(), bm.len());
    let w = m + 1;
    let mut t = vec![0u32; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i * w + j] = if am[i] == bm[j] {
                t[(i + 1) * w + j + 1] + 1
            } else {
                t[(i + 1) * w + j].max(t[i * w + j + 1])
            };
        }
    }
    let mut all: Vec<DiffLine> = Vec::new();
    // Only the context next to the changes is built from the common ends.
    for (i, l) in al
        .iter()
        .enumerate()
        .take(pre)
        .skip(pre.saturating_sub(context))
    {
        all.push(line_of(DiffOp::Same, l, Some(i + 1), Some(i + 1)));
    }
    let (mut i, mut j) = (0, 0);
    let (mut added, mut removed) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && am[i] == bm[j] {
            all.push(line_of(
                DiffOp::Same,
                am[i],
                Some(pre + i + 1),
                Some(pre + j + 1),
            ));
            i += 1;
            j += 1;
        } else if i < n && (j == m || t[(i + 1) * w + j] >= t[i * w + j + 1]) {
            all.push(line_of(DiffOp::Removed, am[i], Some(pre + i + 1), None));
            removed += 1;
            i += 1;
        } else {
            all.push(line_of(DiffOp::Added, bm[j], None, Some(pre + j + 1)));
            added += 1;
            j += 1;
        }
    }
    for k in 0..suf.min(context) {
        let (ai, bi) = (al.len() - suf + k, bl.len() - suf + k);
        all.push(line_of(DiffOp::Same, al[ai], Some(ai + 1), Some(bi + 1)));
    }
    // Keep the changes and the context lines around them.
    let mut keep = vec![false; all.len()];
    for (idx, l) in all.iter().enumerate() {
        if l.op != DiffOp::Same {
            let lo = idx.saturating_sub(context);
            let hi = (idx + context + 1).min(all.len());
            keep[lo..hi].iter_mut().for_each(|k| *k = true);
        }
    }
    let mut lines: Vec<DiffLine> = all
        .into_iter()
        .zip(keep)
        .filter_map(|(l, k)| k.then_some(l))
        .collect();
    let truncated = lines.len() > caps.max_output;
    lines.truncate(caps.max_output);
    Ok(TextDiff {
        identical: added == 0 && removed == 0,
        added,
        removed,
        lines,
        truncated,
    })
}

/// How one JSON value differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    /// Present only in the second document.
    Added,
    /// Present only in the first document.
    Removed,
    /// Present in both with different values or types.
    Changed,
}

/// One difference between two JSON documents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JsonChange {
    /// JSON pointer to the value (empty for the root).
    pub path: String,
    /// Added, removed or changed.
    pub kind: ChangeKind,
    /// The first document's value (cut to 200 characters).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// The second document's value (cut to 200 characters).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// A structural JSON diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JsonDiff {
    /// The documents are equal as JSON (formatting and key order aside).
    pub identical: bool,
    /// The differences, in document order.
    pub changes: Vec<JsonChange>,
    /// Whether more differences exist than [`changes`] holds.
    pub truncated: bool,
}

/// Collects serialised JSON up to `room` bytes, then fails so serialising stops.
struct Capped {
    buf: Vec<u8>,
    room: usize,
}

impl std::io::Write for Capped {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let n = data.len().min(self.room - self.buf.len());
        self.buf.extend_from_slice(&data[..n]);
        if n == 0 && !data.is_empty() {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn show(v: &Value) -> String {
    // 201 characters of at most 4 bytes: enough to tell whether 200 were exceeded.
    let mut w = Capped {
        buf: Vec::new(),
        room: 804,
    };
    // An error here only means the value is longer than what is shown.
    let _ = serde_json::to_writer(&mut w, v);
    cap_chars(&String::from_utf8_lossy(whole_chars(&w.buf)), 200)
}

struct Walk {
    /// Values compared, to check the walk stops at the cap.
    #[cfg(test)]
    visited: usize,
    max: usize,
    out: Vec<JsonChange>,
    truncated: bool,
}

impl Walk {
    fn push(
        &mut self,
        path: &str,
        kind: ChangeKind,
        before: Option<&Value>,
        after: Option<&Value>,
    ) {
        if self.out.len() >= self.max {
            self.truncated = true;
            return;
        }
        self.out.push(JsonChange {
            path: path.to_owned(),
            kind,
            before: before.map(show),
            after: after.map(show),
        });
    }

    fn walk(&mut self, a: &Value, b: &Value, path: &str) {
        #[cfg(test)]
        {
            self.visited += 1;
        }
        if self.truncated {
            return;
        }
        match (a, b) {
            (Value::Object(x), Value::Object(y)) => {
                for (k, av) in x {
                    if self.truncated {
                        return;
                    }
                    let p = format!("{path}/{}", k.replace('~', "~0").replace('/', "~1"));
                    match y.get(k) {
                        Some(bv) => self.walk(av, bv, &p),
                        None => self.push(&p, ChangeKind::Removed, Some(av), None),
                    }
                }
                for (k, bv) in y {
                    if self.truncated {
                        return;
                    }
                    if !x.contains_key(k) {
                        let p = format!("{path}/{}", k.replace('~', "~0").replace('/', "~1"));
                        self.push(&p, ChangeKind::Added, None, Some(bv));
                    }
                }
            }
            (Value::Array(x), Value::Array(y)) => {
                for i in 0..x.len().max(y.len()) {
                    if self.truncated {
                        return;
                    }
                    let p = format!("{path}/{i}");
                    match (x.get(i), y.get(i)) {
                        (Some(av), Some(bv)) => self.walk(av, bv, &p),
                        (Some(av), None) => self.push(&p, ChangeKind::Removed, Some(av), None),
                        (None, Some(bv)) => self.push(&p, ChangeKind::Added, None, Some(bv)),
                        (None, None) => {}
                    }
                }
            }
            _ if a == b => {}
            _ => self.push(path, ChangeKind::Changed, Some(a), Some(b)),
        }
    }
}

/// Compare two JSON documents; arrays are compared by index.
pub fn diff_json(a: &Value, b: &Value, max_changes: usize) -> JsonDiff {
    let mut w = Walk {
        #[cfg(test)]
        visited: 0,
        max: max_changes.max(1),
        out: Vec::new(),
        truncated: false,
    };
    w.walk(a, b, "");
    JsonDiff {
        identical: w.out.is_empty(),
        changes: w.out,
        truncated: w.truncated,
    }
}

/// The result of comparing two object bodies.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ObjectDiff {
    /// Byte for byte equal.
    Identical,
    /// Both are JSON.
    Json(JsonDiff),
    /// Both are text.
    Text(TextDiff),
    /// At least one is binary.
    Binary {
        /// Size of the first object.
        a_len: usize,
        /// Size of the second object.
        b_len: usize,
        /// Offset of the first differing byte.
        first_difference: usize,
    },
}

/// Compare two object bodies: as JSON when both parse, as text when both are text, else as bytes.
pub fn diff_objects(a: &[u8], b: &[u8], caps: &DiffCaps) -> Result<ObjectDiff, String> {
    if a == b {
        return Ok(ObjectDiff::Identical);
    }
    let limit = caps.max_bytes.min(HARD_MAX_BYTES);
    if a.len() > limit || b.len() > limit {
        return Err(format!(
            "too large to diff (limit {limit} bytes per object)"
        ));
    }
    if let (Ok(x), Ok(y)) = (
        serde_json::from_slice::<Value>(a),
        serde_json::from_slice::<Value>(b),
    ) {
        return Ok(ObjectDiff::Json(diff_json(&x, &y, caps.max_output)));
    }
    if let (Ok(x), Ok(y)) = (std::str::from_utf8(a), std::str::from_utf8(b))
        && !has_binary_control(a)
        && !has_binary_control(b)
    {
        return diff_text(x, y, caps).map(ObjectDiff::Text);
    }
    let first = a
        .iter()
        .zip(b)
        .position(|(x, y)| x != y)
        .unwrap_or(a.len().min(b.len()));
    Ok(ObjectDiff::Binary {
        a_len: a.len(),
        b_len: b.len(),
        first_difference: first,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x01\x40\0\0\0\xf0\x08\x06\0\0\0";

    #[test]
    fn classifies() {
        let c = |d: &[u8], ct: Option<&str>, k: Option<&str>| classify(d, ct, k, false);
        assert_eq!(
            c(PNG, Some("application/octet-stream"), None),
            PreviewKind::Image
        );
        assert_eq!(
            c(b"{\"a\":1}", Some("application/json; charset=utf-8"), None),
            PreviewKind::Json
        );
        assert_eq!(
            c(b"{}", Some("application/vnd.api+json"), None),
            PreviewKind::Json
        );
        assert_eq!(c(b"{\"a\":1}", None, Some("x/y.json")), PreviewKind::Json);
        assert_eq!(c(b"[1,2]", None, None), PreviewKind::Json);
        assert_eq!(c(b"{not json", None, None), PreviewKind::Text);
        assert_eq!(c(b"a,b\n1,2\n", Some("text/csv"), None), PreviewKind::Csv);
        assert_eq!(c(b"a,b\n", None, Some("export.CSV")), PreviewKind::Csv);
        assert_eq!(c(b"hello", Some("text/plain"), None), PreviewKind::Text);
        assert_eq!(
            c(b"abc\0def", Some("text/plain"), None),
            PreviewKind::Binary
        );
        assert_eq!(c(&[0xff, 0xfe, 0x00], None, None), PreviewKind::Binary);
        assert_eq!(c(&[0xc3, 0xa9, 0xff], None, None), PreviewKind::Binary);
        // A multi-byte character cut by truncation is still text.
        assert_eq!(classify(&[b'a', 0xc3], None, None, true), PreviewKind::Text);
    }

    #[test]
    fn image_headers() {
        let i = image_of(PNG).unwrap();
        assert_eq!((i.format, i.width, i.height), ("png", Some(320), Some(240)));
        let g = image_of(b"GIF89a\x10\0\x20\0\0").unwrap();
        assert_eq!((g.width, g.height), (Some(16), Some(32)));
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0, 0, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x78,
            0x00, 0xA0, 0x03,
        ];
        let j = image_of(&jpeg).unwrap();
        assert_eq!(
            (j.format, j.width, j.height),
            ("jpeg", Some(160), Some(120))
        );
        assert!(image_of(b"plain").is_none());
    }

    #[test]
    fn json_preview_is_pretty_and_capped() {
        let body = br#"{"a":[1,2],"b":"x"}"#;
        let p = preview(
            body,
            body.len() as u64,
            Some("application/json"),
            None,
            &PreviewCaps::default(),
        );
        assert_eq!(p.kind, PreviewKind::Json);
        assert!(!p.truncated);
        assert!(p.text.unwrap().contains("\n  \"a\": ["));
        let big = format!("[{}]", vec!["1"; 10_000].join(","));
        let caps = PreviewCaps {
            max_bytes: 100,
            ..Default::default()
        };
        let p = preview(
            big.as_bytes(),
            big.len() as u64,
            None,
            Some("a.json"),
            &caps,
        );
        assert!(p.truncated);
        assert!(p.text.as_ref().unwrap().len() <= 100);
        assert!(p.note.unwrap().contains("not pretty-printed"));
    }

    #[test]
    fn invalid_json_falls_back_to_text() {
        let p = preview(
            b"{oops",
            5,
            Some("application/json"),
            None,
            &PreviewCaps::default(),
        );
        assert_eq!(p.kind, PreviewKind::Json);
        assert_eq!(p.text.as_deref(), Some("{oops"));
        assert!(p.note.is_some());
    }

    #[test]
    fn csv_preview_respects_caps_and_quotes() {
        let data = "id,name,note\n1,\"Smith, J\",\"say \"\"hi\"\"\"\n2,b,c\n3,d,e\n4,f,g\n";
        let caps = PreviewCaps {
            max_rows: 3,
            max_cols: 2,
            ..Default::default()
        };
        let p = preview(
            data.as_bytes(),
            data.len() as u64,
            Some("text/csv"),
            None,
            &caps,
        );
        let rows = p.rows.unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], ["id", "name"]);
        assert_eq!(rows[1], ["1", "Smith, J"]);
        assert!(p.truncated);
        let full = preview(
            data.as_bytes(),
            data.len() as u64,
            Some("text/csv"),
            None,
            &PreviewCaps::default(),
        );
        assert_eq!(full.rows.as_ref().unwrap().len(), 5);
        assert_eq!(full.rows.unwrap()[1][2], "say \"hi\"");
        assert!(!full.truncated);
    }

    #[test]
    fn csv_cut_drops_partial_row_and_cell_is_capped() {
        let data = "a;b\n1;2\n3;par";
        let p = preview(
            data.as_bytes(),
            1000,
            None,
            Some("x.csv"),
            &PreviewCaps::default(),
        );
        assert_eq!(p.rows.unwrap(), vec![vec!["a", "b"], vec!["1", "2"]]);
        assert!(p.truncated);
        let long = format!("{}\n", "x".repeat(1000));
        let c = PreviewCaps {
            max_cell_chars: 10,
            ..Default::default()
        };
        let p = preview(
            long.as_bytes(),
            long.len() as u64,
            Some("text/csv"),
            None,
            &c,
        );
        assert_eq!(p.rows.unwrap()[0][0].chars().count(), 11);
    }

    #[test]
    fn binary_and_image_previews_hold_no_content() {
        let p = preview(&[0, 1, 2, 255], 4, None, None, &PreviewCaps::default());
        assert_eq!(p.kind, PreviewKind::Binary);
        assert_eq!(p.hex.as_deref(), Some("00 01 02 ff"));
        assert!(p.text.is_none());
        let i = preview(PNG, 9000, Some("image/png"), None, &PreviewCaps::default());
        assert_eq!(i.kind, PreviewKind::Image);
        assert!(i.truncated);
        assert!(i.text.is_none() && i.hex.is_none());
        assert_eq!(i.image.unwrap().width, Some(320));
    }

    #[test]
    fn text_diff_with_context() {
        let a = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
        let b = "1\n2\n3\n4\nFIVE\n6\n7\n8\n9\n10\n";
        let caps = DiffCaps {
            context: 1,
            ..Default::default()
        };
        let d = diff_text(a, b, &caps).unwrap();
        assert!(!d.identical);
        assert_eq!((d.added, d.removed), (1, 1));
        let ops: Vec<_> = d.lines.iter().map(|l| (l.op, l.text.as_str())).collect();
        assert_eq!(
            ops,
            vec![
                (DiffOp::Same, "4"),
                (DiffOp::Removed, "5"),
                (DiffOp::Added, "FIVE"),
                (DiffOp::Same, "6"),
            ]
        );
        assert_eq!(d.lines[1].a_line, Some(5));
        assert_eq!(d.lines[2].b_line, Some(5));
        assert!(diff_text("x\ny", "x\ny", &caps).unwrap().identical);
    }

    #[test]
    fn text_diff_inserts_and_deletes() {
        let d = diff_text("a\nb\nc\n", "a\nc\nd\n", &DiffCaps::default()).unwrap();
        assert_eq!((d.added, d.removed), (1, 1));
        let d = diff_text("", "x\ny\n", &DiffCaps::default()).unwrap();
        assert_eq!((d.added, d.removed), (2, 0));
    }

    #[test]
    fn text_diff_caps() {
        let caps = DiffCaps {
            max_bytes: 10,
            ..Default::default()
        };
        let e = diff_text("0123456789ab", "x", &caps).unwrap_err();
        assert!(e.contains("too large") && !e.contains("0123"));
        let a: String = (0..50).map(|i| format!("a{i}\n")).collect();
        let b: String = (0..50).map(|i| format!("b{i}\n")).collect();
        let caps = DiffCaps {
            max_lines: 10,
            ..Default::default()
        };
        assert!(diff_text(&a, &b, &caps).unwrap_err().contains("too many"));
        let caps = DiffCaps {
            max_output: 5,
            ..Default::default()
        };
        let d = diff_text(&a, &b, &caps).unwrap();
        assert!(d.truncated);
        assert_eq!(d.lines.len(), 5);
        assert_eq!((d.added, d.removed), (50, 50));
    }

    #[test]
    fn json_diff_paths() {
        let a = json!({"id": 1, "tags": ["x", "y"], "a/b": {"k": true}, "gone": 1});
        let b = json!({"id": 2, "tags": ["x", "y", "z"], "a/b": {"k": false}, "new": null});
        let d = diff_json(&a, &b, 100);
        let got: Vec<_> = d
            .changes
            .iter()
            .map(|c| (c.path.as_str(), c.kind))
            .collect();
        assert!(got.contains(&("/id", ChangeKind::Changed)));
        assert!(got.contains(&("/tags/2", ChangeKind::Added)));
        assert!(got.contains(&("/a~1b/k", ChangeKind::Changed)));
        assert!(got.contains(&("/gone", ChangeKind::Removed)));
        assert!(got.contains(&("/new", ChangeKind::Added)));
        assert_eq!(d.changes.len(), 5);
        let id = d.changes.iter().find(|c| c.path == "/id").unwrap();
        assert_eq!(
            (id.before.as_deref(), id.after.as_deref()),
            (Some("1"), Some("2"))
        );
        assert!(diff_json(&a, &a, 10).identical);
    }

    #[test]
    fn json_diff_caps_changes_and_values() {
        let a = Value::Array((0..100).map(|i| json!(i)).collect());
        let b = Value::Array((0..100).map(|i| json!(i + 1)).collect());
        let d = diff_json(&a, &b, 10);
        assert_eq!(d.changes.len(), 10);
        assert!(d.truncated);
        let long = json!("x".repeat(1000));
        let d = diff_json(&long, &json!(1), 10);
        assert!(d.changes[0].before.as_ref().unwrap().chars().count() <= 201);
        assert_eq!(d.changes[0].path, "");
        assert_eq!(
            diff_json(&json!(1), &json!("1"), 10).changes[0].kind,
            ChangeKind::Changed
        );
    }

    #[test]
    fn objects_pick_the_right_comparison() {
        let caps = DiffCaps::default();
        assert_eq!(
            diff_objects(b"same", b"same", &caps).unwrap(),
            ObjectDiff::Identical
        );
        match diff_objects(b"{\"a\": 1}", b"{ \"a\":1 }", &caps).unwrap() {
            ObjectDiff::Json(j) => assert!(j.identical),
            o => panic!("{o:?}"),
        }
        assert!(matches!(
            diff_objects(b"{\"a\":1}", b"{\"a\":2}", &caps).unwrap(),
            ObjectDiff::Json(_)
        ));
        assert!(matches!(
            diff_objects(b"a\nb", b"a\nc", &caps).unwrap(),
            ObjectDiff::Text(_)
        ));
        assert_eq!(
            diff_objects(&[1, 2, 3], &[1, 9, 3, 4], &caps).unwrap(),
            ObjectDiff::Binary {
                a_len: 3,
                b_len: 4,
                first_difference: 1
            }
        );
        let tiny = DiffCaps {
            max_bytes: 2,
            ..caps
        };
        assert!(diff_objects(b"abc", b"abd", &tiny).is_err());
    }

    #[test]
    fn serializes_for_scripts() {
        let p = preview(b"hi", 2, Some("text/plain"), None, &PreviewCaps::default());
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["kind"], "text");
        assert!(v.get("rows").is_none());
        let d =
            serde_json::to_value(diff_objects(b"a", b"b", &DiffCaps::default()).unwrap()).unwrap();
        assert_eq!(d["type"], "text");
    }

    #[test]
    fn text_diff_clamps_huge_limits() {
        let a: String = (0..6000).map(|i| format!("a{i}\n")).collect();
        let b: String = (0..6000).map(|i| format!("b{i}\n")).collect();
        let caps = DiffCaps {
            max_lines: usize::MAX,
            ..Default::default()
        };
        assert!(diff_text(&a, &b, &caps).unwrap_err().contains("too many"));
        let caps = DiffCaps {
            context: usize::MAX,
            ..Default::default()
        };
        let d = diff_text("1\n2\n3\n", "1\nx\n3\n", &caps).unwrap();
        assert_eq!(d.lines.len(), 4);
    }

    #[test]
    fn text_diff_keeps_only_context_of_common_ends() {
        let ends: String = (0..5000).map(|i| format!("{i}\n")).collect();
        let caps = DiffCaps {
            context: 2,
            ..Default::default()
        };
        let d = diff_text(
            &format!("{ends}a\n{ends}"),
            &format!("{ends}b\n{ends}"),
            &caps,
        )
        .unwrap();
        let got: Vec<_> = d.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(got, ["4998", "4999", "a", "b", "0", "1"]);
        assert_eq!(d.lines[5].b_line, Some(5003));
        assert!(!d.truncated);
    }

    #[test]
    fn text_starting_with_bm_is_not_a_bitmap() {
        let csv = b"BMW,price,year,colour\nBMW X5,100,2020,red\n";
        assert_eq!(
            classify(csv, Some("text/csv"), None, false),
            PreviewKind::Csv
        );
    }

    #[test]
    fn bmp_sizes_including_top_down() {
        let mut b = vec![0u8; 30];
        b[..2].copy_from_slice(b"BM");
        b[14..18].copy_from_slice(&40u32.to_le_bytes());
        b[18..22].copy_from_slice(&640i32.to_le_bytes());
        b[22..26].copy_from_slice(&(-480i32).to_le_bytes());
        let i = image_of(&b).unwrap();
        assert_eq!((i.width, i.height), (Some(640), Some(480)));
        b[14..18].copy_from_slice(&12u32.to_le_bytes());
        b[18..20].copy_from_slice(&7u16.to_le_bytes());
        b[20..22].copy_from_slice(&9u16.to_le_bytes());
        let i = image_of(&b).unwrap();
        assert_eq!((i.width, i.height), (Some(7), Some(9)));
    }

    #[test]
    fn dropped_columns_and_clipped_cells_are_truncation() {
        let run = |data: &str, caps: PreviewCaps| {
            preview(
                data.as_bytes(),
                data.len() as u64,
                Some("text/csv"),
                None,
                &caps,
            )
            .truncated
        };
        let cols = PreviewCaps {
            max_cols: 2,
            ..Default::default()
        };
        assert!(run("a,b,c\n", cols));
        assert!(run("a,b,c", cols));
        assert!(!run("a,b\n", cols));
        let cells = PreviewCaps {
            max_cell_chars: 3,
            ..Default::default()
        };
        assert!(run("abcd\n", cells));
        assert!(!run("abc\n", cells));
    }

    #[test]
    fn a_character_cut_in_half_is_dropped() {
        for (ct, data) in [
            ("text/plain", "ab\u{e9}"),
            ("application/json", "\"a\u{e9}"),
        ] {
            let cut = &data.as_bytes()[..data.len() - 1];
            let p = preview(cut, 100, Some(ct), None, &PreviewCaps::default());
            let t = p.text.unwrap();
            assert!(!t.contains('\u{fffd}'), "{t:?}");
            assert!(data.starts_with(&t));
        }
    }

    #[test]
    fn json_diff_stops_walking_once_truncated() {
        let a = json!(vec![0; 10_000]);
        let b = json!(vec![1; 10_000]);
        let mut w = Walk {
            visited: 0,
            max: 2,
            out: Vec::new(),
            truncated: false,
        };
        w.walk(&a, &b, "");
        assert!(w.truncated);
        assert_eq!(w.visited, 4);
    }

    #[test]
    fn json_diff_shows_large_values_cut() {
        let big = json!({"k": vec!["\u{e9}".repeat(100); 100]});
        let d = diff_json(&big, &json!(1), 10);
        let before = d.changes[0].before.clone().unwrap();
        let full = cap_chars(&big.to_string(), 200);
        assert_eq!(before, full);
    }
}
