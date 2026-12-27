//! Search a bounded set of already-peeked messages by text: payload body and header values.
//! Pure and read-only; it never talks to a broker, so it cannot consume anything.

use serde::Serialize;

use crate::payload::Received;

/// Most payload bytes inspected per message; the rest is ignored.
pub const MAX_SCAN_BYTES: usize = 1 << 20;
/// Most hits one search returns.
pub const MAX_HITS: usize = 200;
/// Characters of context kept on each side of a match in a snippet.
const CONTEXT: usize = 40;

/// What to look for.
#[derive(Debug, Clone, Default)]
pub struct SearchQuery {
    /// Text to find (a plain substring, not a pattern). Empty matches nothing.
    pub text: String,
    /// Respect letter case. Off by default.
    pub case_sensitive: bool,
    /// Also search header names and values.
    pub include_headers: bool,
}

/// One place a query matched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    /// Index of the message in the searched slice.
    pub index: usize,
    /// The message's destination (topic, routing key or subject).
    pub destination: String,
    /// `payload` or `header:<name>`.
    pub field: String,
    /// Text around the first match in that field, on one line.
    pub snippet: String,
}

/// Search `messages`: at most one hit per message field, at most [`MAX_HITS`] in total.
/// Returns the hits in message order.
pub fn search_received(messages: &[Received], q: &SearchQuery) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    if q.text.is_empty() {
        return hits;
    }
    let needle = fold(&q.text, q.case_sensitive);
    for (index, m) in messages.iter().enumerate() {
        let body = &m.payload[..m.payload.len().min(MAX_SCAN_BYTES)];
        let body = String::from_utf8_lossy(body);
        let mut fields = vec![("payload".to_owned(), body.into_owned())];
        if q.include_headers {
            for (k, v) in &m.headers {
                fields.push((format!("header:{k}"), format!("{k}: {v}")));
            }
        }
        for (field, text) in fields {
            if let Some(snippet) = find(&text, &needle, q.case_sensitive) {
                hits.push(SearchHit {
                    index,
                    destination: m.destination.clone(),
                    field,
                    snippet,
                });
                if hits.len() >= MAX_HITS {
                    return hits;
                }
            }
        }
    }
    hits
}

fn fold(s: &str, case_sensitive: bool) -> String {
    if case_sensitive {
        s.to_owned()
    } else {
        s.to_lowercase()
    }
}

/// The snippet around the first match of `needle` (already folded) in `text`.
fn find(text: &str, needle: &str, case_sensitive: bool) -> Option<String> {
    let hay = fold(text, case_sensitive);
    let at = hay.find(needle)?;
    // Count in characters so the cut lands on a boundary of the original text too.
    let start_char = hay[..at].chars().count();
    let len_char = needle.chars().count();
    let chars: Vec<char> = text.chars().collect();
    let from = start_char.saturating_sub(CONTEXT).min(chars.len());
    let to = (start_char + len_char + CONTEXT).min(chars.len());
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
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(dest: &str, body: &str, headers: &[(&str, &str)]) -> Received {
        Received {
            destination: dest.into(),
            payload: body.as_bytes().to_vec(),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            reply_to: None,
            info: vec![],
        }
    }

    fn q(text: &str) -> SearchQuery {
        SearchQuery {
            text: text.into(),
            ..Default::default()
        }
    }

    #[test]
    fn finds_a_substring_case_insensitively_by_default() {
        let ms = [msg("a", "Order 42 shipped", &[]), msg("b", "nothing", &[])];
        let h = search_received(&ms, &q("ORDER"));
        assert_eq!(h.len(), 1);
        assert_eq!((h[0].index, h[0].field.as_str()), (0, "payload"));
        assert_eq!(h[0].snippet, "Order 42 shipped");
    }

    #[test]
    fn case_sensitive_and_empty_queries() {
        let ms = [msg("a", "Order", &[])];
        let mut s = q("order");
        s.case_sensitive = true;
        assert!(search_received(&ms, &s).is_empty());
        assert!(search_received(&ms, &q("")).is_empty());
    }

    #[test]
    fn headers_are_searched_only_when_asked() {
        let ms = [msg("a", "x", &[("trace-id", "abc-123")])];
        assert!(search_received(&ms, &q("abc-123")).is_empty());
        let mut s = q("abc-123");
        s.include_headers = true;
        let h = search_received(&ms, &s);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].field, "header:trace-id");
        assert_eq!(h[0].snippet, "trace-id: abc-123");
    }

    #[test]
    fn long_text_is_cut_around_the_match_on_one_line() {
        let body = format!("{}\nNEEDLE\n{}", "a".repeat(100), "b".repeat(100));
        let h = search_received(&[msg("a", &body, &[])], &q("needle"));
        let s = &h[0].snippet;
        assert!(s.starts_with('…') && s.ends_with('…'), "{s}");
        assert!(s.contains("NEEDLE") && !s.contains('\n'), "{s}");
        assert!(s.chars().count() <= 2 * CONTEXT + "needle".len() + 2);
    }

    #[test]
    fn multibyte_text_does_not_panic() {
        let body = format!("{}ÉCLAIR{}", "é".repeat(60), "ü".repeat(60));
        let h = search_received(&[msg("a", &body, &[])], &q("éclair"));
        assert_eq!(h.len(), 1);
        assert!(h[0].snippet.contains("ÉCLAIR"));
    }

    #[test]
    fn binary_payloads_and_oversized_payloads_are_bounded() {
        let mut big = msg("a", "", &[]);
        big.payload = vec![b'x'; MAX_SCAN_BYTES + 10];
        big.payload.extend_from_slice(b"needle");
        assert!(search_received(&[big], &q("needle")).is_empty());
        let mut bin = msg("a", "", &[]);
        bin.payload = vec![0xff, b'o', b'k', 0xfe];
        assert_eq!(search_received(&[bin], &q("ok")).len(), 1);
    }

    #[test]
    fn hits_are_capped() {
        let ms: Vec<_> = (0..MAX_HITS + 50).map(|_| msg("a", "hit", &[])).collect();
        assert_eq!(search_received(&ms, &q("hit")).len(), MAX_HITS);
    }
}
