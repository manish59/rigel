//! Builds a full comparison report from two responses or two requests.
//! Pure and `Send`, so it runs on the blocking pool.

use rigel_model::Request;

use super::diff::{
    Change, Field, Op, Row, diff_headers, diff_json_text, diff_requests, diff_slices, split_lines,
};
use crate::exec::Resp;

/// Line diff plus the texts it indexes into.
#[derive(Debug, Default)]
pub struct LineDiff {
    /// Left text.
    pub a: String,
    /// Right text.
    pub b: String,
    /// Byte ranges of each left line.
    pub ra: Vec<(usize, usize)>,
    /// Byte ranges of each right line.
    pub rb: Vec<(usize, usize)>,
    /// Diff rows.
    pub rows: Vec<Row>,
}

impl LineDiff {
    /// Left line `i`.
    pub fn left(&self, i: u32) -> &str {
        self.ra.get(i as usize).map_or("", |&(s, e)| &self.a[s..e])
    }

    /// Right line `i`.
    pub fn right(&self, i: u32) -> &str {
        self.rb.get(i as usize).map_or("", |&(s, e)| &self.b[s..e])
    }

    /// `(removed, added)` line counts.
    pub fn counts(&self) -> (usize, usize) {
        let d = self.rows.iter().filter(|r| r.op == Op::Del).count();
        let i = self.rows.iter().filter(|r| r.op == Op::Ins).count();
        (d, i)
    }
}

/// Everything the sheet shows for one comparison.
#[derive(Debug, Default)]
pub struct Report {
    /// Scalar fields (status, method, URL, ...).
    pub fields: Vec<Field>,
    /// Query parameter changes (requests only).
    pub params: Vec<Change>,
    /// Header changes.
    pub headers: Vec<Change>,
    /// JSON structural changes, when both bodies are JSON.
    pub json: Option<Vec<Change>>,
    /// Line diff of the (pretty-printed when JSON) bodies.
    pub lines: LineDiff,
}

fn offsets(text: &str) -> Vec<(usize, usize)> {
    let base = text.as_ptr() as usize;
    split_lines(text)
        .iter()
        .map(|l| {
            let s = l.as_ptr() as usize - base;
            (s, s + l.len())
        })
        .collect()
}

fn line_diff(a: String, b: String) -> LineDiff {
    let rows = diff_slices(&split_lines(&a), &split_lines(&b));
    let (ra, rb) = (offsets(&a), offsets(&b));
    LineDiff { a, b, ra, rb, rows }
}

fn pretty(bytes: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    serde_json::to_string_pretty(&v).ok()
}

/// Compare two responses.
pub fn compare_responses(a: &Resp, b: &Resp) -> Report {
    let status = |r: &Resp| format!("{} {}", r.status, r.status_text);
    let json = diff_json_text(&a.body, &b.body);
    let (ta, tb) = match (&json, pretty(&a.body), pretty(&b.body)) {
        (Some(_), Some(x), Some(y)) => (x, y),
        _ => (
            String::from_utf8_lossy(&a.body).into_owned(),
            String::from_utf8_lossy(&b.body).into_owned(),
        ),
    };
    Report {
        fields: vec![
            Field {
                name: "Status",
                left: status(a),
                right: status(b),
            },
            Field {
                name: "Size",
                left: format!("{} B", a.size),
                right: format!("{} B", b.size),
            },
        ],
        params: Vec::new(),
        headers: diff_headers(&a.headers, &b.headers),
        json,
        lines: line_diff(ta, tb),
    }
}

/// Compare two requests.
pub fn compare_requests(a: &Request, b: &Request) -> Report {
    let d = diff_requests(a, b);
    let json = diff_json_text(d.body.0.as_bytes(), d.body.1.as_bytes());
    Report {
        fields: d.fields,
        params: d.params,
        headers: d.headers,
        json,
        lines: line_diff(d.body.0, d.body.1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_report() {
        let mut a = Request::new("r", "GET", "http://x/a");
        a.body = rigel_model::Body::Json {
            text: "{\"a\":1}".into(),
        };
        let mut b = a.clone();
        b.body = rigel_model::Body::Json {
            text: "{\"a\":2}".into(),
        };
        let r = compare_requests(&a, &b);
        assert_eq!(r.json.as_ref().map(Vec::len), Some(1));
        assert_eq!(r.lines.counts(), (1, 1));
        assert_eq!(r.lines.left(0), "{\"a\":1}");
        assert_eq!(r.lines.right(0), "{\"a\":2}");
    }
}
