//! Search a bounded set of already-peeked queue messages (from a "Receive N" action) by
//! text or regular expression. Pure and read-only: nothing is received, released or deleted.

use anyhow::Result;
use serde::Serialize;

use crate::wait::{Message, compile_match_regex};

/// Most body bytes inspected per message.
pub const MAX_SCAN_BYTES: usize = 1 << 20;
/// Most hits one search returns.
pub const MAX_HITS: usize = 200;
/// Characters of context kept on each side of a match.
const CONTEXT: usize = 40;

/// What to look for. Exactly one of `text` and `regex` should be set; `regex` wins.
#[derive(Debug, Clone, Default)]
pub struct SearchQuery {
    /// Plain substring.
    pub text: Option<String>,
    /// Regular expression (Rust `regex` syntax, linear time).
    pub regex: Option<String>,
    /// Respect letter case for `text` (a regex uses its own `(?i)`). Off by default.
    pub case_sensitive: bool,
    /// Also search header or attribute names and values.
    pub include_headers: bool,
}

/// One place a query matched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    /// Index of the message in the searched slice.
    pub index: usize,
    /// Backend message id, when there is one.
    pub id: Option<String>,
    /// `body` or `header:<name>`.
    pub field: String,
    /// Text around the first match in that field, on one line.
    pub snippet: String,
}

enum Matcher {
    Re(regex::Regex),
    Text { needle: String, fold: bool },
}

impl Matcher {
    /// Byte range of the first match in `hay`.
    fn find(&self, hay: &str) -> Option<(usize, usize)> {
        match self {
            Self::Re(r) => r.find(hay).map(|m| (m.start(), m.end())),
            Self::Text {
                needle,
                fold: false,
            } => hay.find(needle).map(|i| (i, i + needle.len())),
            Self::Text { needle, fold: true } => {
                let at = lower(hay).find(needle.as_str())?;
                Some(original_range(hay, at, at + needle.len()))
            }
        }
    }
}

/// Lowercase one character at a time, so [`original_range`] can walk the same mapping.
fn lower(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

/// The byte range of `hay` whose lowercase form covers `at..end` of `lower(hay)`. Lowercasing
/// can change lengths ('İ' becomes two characters), so offsets cannot be reused as they are.
fn original_range(hay: &str, at: usize, end: usize) -> (usize, usize) {
    let mut folded = 0;
    let mut start = None;
    for (i, c) in hay.char_indices() {
        folded += c.to_lowercase().map(char::len_utf8).sum::<usize>();
        if start.is_none() && folded > at {
            start = Some(i);
        }
        if folded >= end {
            return (start.unwrap_or(i), i + c.len_utf8());
        }
    }
    (start.unwrap_or(hay.len()), hay.len())
}

/// Search `messages`: at most one hit per message field and [`MAX_HITS`] in total, in message
/// order. An empty query matches nothing; a bad regex is an error.
pub fn search_messages(messages: &[Message], q: &SearchQuery) -> Result<Vec<SearchHit>> {
    let matcher = match (&q.regex, &q.text) {
        (Some(r), _) if !r.is_empty() => Matcher::Re(compile_match_regex("search", r)?),
        (_, Some(t)) if !t.is_empty() => Matcher::Text {
            needle: if q.case_sensitive {
                t.clone()
            } else {
                lower(t)
            },
            fold: !q.case_sensitive,
        },
        _ => return Ok(Vec::new()),
    };
    let mut hits = Vec::new();
    for (index, m) in messages.iter().enumerate() {
        let body = String::from_utf8_lossy(&m.body[..m.body.len().min(MAX_SCAN_BYTES)]);
        let mut fields = vec![("body".to_owned(), body.into_owned())];
        if q.include_headers {
            for (k, v) in &m.headers {
                fields.push((format!("header:{k}"), format!("{k}: {v}")));
            }
        }
        for (field, text) in fields {
            if let Some((s, e)) = matcher.find(&text) {
                hits.push(SearchHit {
                    index,
                    id: m.id.clone(),
                    field,
                    snippet: snippet(&text, s, e),
                });
                if hits.len() >= MAX_HITS {
                    return Ok(hits);
                }
            }
        }
    }
    Ok(hits)
}

fn snippet(text: &str, start: usize, end: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let sc = text[..start].chars().count();
    let ec = sc + text[start..end].chars().count();
    let from = sc.saturating_sub(CONTEXT);
    let to = (ec + CONTEXT).min(chars.len());
    let mut s: String = chars[from..to]
        .iter()
        .map(|c| if c.is_control() { ' ' } else { *c })
        .collect();
    if from > 0 {
        s.insert(0, '…');
    }
    if to < chars.len() {
        s.push('…');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str, body: &str, headers: &[(&str, &str)]) -> Message {
        let mut x = Message::new("q", body.to_owned());
        x.id = Some(id.into());
        x.headers = headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        x
    }

    fn text(t: &str) -> SearchQuery {
        SearchQuery {
            text: Some(t.into()),
            ..Default::default()
        }
    }

    #[test]
    fn text_search_is_case_insensitive_unless_asked() {
        let ms = [m("1", "Order 42 shipped", &[]), m("2", "other", &[])];
        let h = search_messages(&ms, &text("ORDER")).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].id.as_deref(), Some("1"));
        assert_eq!(h[0].snippet, "Order 42 shipped");
        let mut q = text("ORDER");
        q.case_sensitive = true;
        assert!(search_messages(&ms, &q).unwrap().is_empty());
    }

    #[test]
    fn regex_search_and_bad_regex() {
        let ms = [m("1", "user=alice id=17", &[]), m("2", "user=bob", &[])];
        let q = SearchQuery {
            regex: Some(r"id=\d+".into()),
            ..Default::default()
        };
        let h = search_messages(&ms, &q).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].index, 0);
        let bad = SearchQuery {
            regex: Some("(".into()),
            ..Default::default()
        };
        assert!(search_messages(&ms, &bad).is_err());
    }

    #[test]
    fn empty_query_matches_nothing() {
        let ms = [m("1", "x", &[])];
        assert!(
            search_messages(&ms, &SearchQuery::default())
                .unwrap()
                .is_empty()
        );
        assert!(search_messages(&ms, &text("")).unwrap().is_empty());
    }

    #[test]
    fn headers_only_when_included() {
        let ms = [m("1", "x", &[("trace", "t-99")])];
        assert!(search_messages(&ms, &text("t-99")).unwrap().is_empty());
        let mut q = text("t-99");
        q.include_headers = true;
        let h = search_messages(&ms, &q).unwrap();
        assert_eq!(h[0].field, "header:trace");
    }

    #[test]
    fn snippets_are_one_line_and_char_safe() {
        let body = format!("{}\nÉCLAIR\n{}", "é".repeat(80), "ü".repeat(80));
        let h = search_messages(&[m("1", &body, &[])], &text("éclair")).unwrap();
        let s = &h[0].snippet;
        assert!(
            s.starts_with('…') && s.ends_with('…') && s.contains("ÉCLAIR"),
            "{s}"
        );
        assert!(!s.contains('\n'));
    }

    #[test]
    fn hits_are_capped_and_bodies_bounded() {
        let ms: Vec<_> = (0..MAX_HITS + 20)
            .map(|i| m(&i.to_string(), "hit", &[]))
            .collect();
        assert_eq!(search_messages(&ms, &text("hit")).unwrap().len(), MAX_HITS);
        let mut big = vec![b'x'; MAX_SCAN_BYTES];
        big.extend_from_slice(b"needle");
        let far = Message::new("q", big);
        assert!(search_messages(&[far], &text("needle")).unwrap().is_empty());
    }

    #[test]
    fn lowercasing_that_grows_text_keeps_the_snippet_on_the_match() {
        let body = format!("{}NEEDLE{}", "\u{130}".repeat(100), "z".repeat(100));
        let h = search_messages(&[m("1", &body, &[])], &text("needle")).unwrap();
        assert!(h[0].snippet.contains("NEEDLE"), "{}", h[0].snippet);
    }
}
