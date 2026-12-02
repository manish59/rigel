//! A small Markdown parser for the Docs preview: headings, paragraphs,
//! (nested) lists, fenced code, block quotes, rules, and inline bold, italic,
//! code and links. Pure and allocation-light; no rendering here.

use std::ops::Range;

/// An inline run with uniform styling.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Span {
    /// Text of the run.
    pub text: String,
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// Inline code.
    pub code: bool,
    /// Link target, when the run is link text.
    pub link: Option<String>,
}

/// A block-level element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// `# Heading` (level 1 to 6).
    Heading(u8, Vec<Span>),
    /// A paragraph.
    Paragraph(Vec<Span>),
    /// A bullet or numbered list; each item has a nesting depth.
    List {
        /// Numbered rather than bulleted.
        ordered: bool,
        /// `(depth, content)` per item.
        items: Vec<(usize, Vec<Span>)>,
    },
    /// A fenced code block.
    Code {
        /// Info string after the opening fence.
        lang: String,
        /// Verbatim body.
        text: String,
    },
    /// A block quote.
    Quote(Vec<Span>),
    /// A horizontal rule.
    Rule,
}

/// Inline content flattened to one string plus styled ranges (for a single
/// styled text element).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Flat {
    /// Concatenated text.
    pub text: String,
    /// Byte range and the span style it came from (`text` is empty).
    pub runs: Vec<(Range<usize>, Span)>,
}

impl Flat {
    /// Ranges and targets of all links.
    pub fn links(&self) -> Vec<(Range<usize>, &str)> {
        self.runs
            .iter()
            .filter_map(|(r, s)| s.link.as_deref().map(|l| (r.clone(), l)))
            .collect()
    }
}

/// Concatenate spans, remembering each span's byte range.
pub fn flatten(spans: &[Span]) -> Flat {
    let mut f = Flat::default();
    for s in spans {
        let start = f.text.len();
        f.text.push_str(&s.text);
        let mut style = s.clone();
        style.text = String::new();
        f.runs.push((start..f.text.len(), style));
    }
    f
}

/// Only web and mail links may be opened from a preview.
pub fn is_safe_link(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    u.starts_with("http://") || u.starts_with("https://") || u.starts_with("mailto:")
}

fn is_rule(line: &str) -> bool {
    let t: String = line.chars().filter(|c| *c != ' ').collect();
    t.len() >= 3
        && ["-", "*", "_"]
            .iter()
            .any(|m| t.chars().all(|c| c.to_string() == *m))
}

fn heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if rest.is_empty() {
            return Some((hashes as u8, ""));
        }
        if let Some(r) = rest.strip_prefix(' ') {
            return Some((hashes as u8, r.trim().trim_end_matches('#').trim_end()));
        }
    }
    None
}

/// `(ordered, depth, content)` when the line starts a list item.
fn list_item(line: &str) -> Option<(bool, usize, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let t = &line[indent..];
    for m in ["- ", "* ", "+ "] {
        if let Some(r) = t.strip_prefix(m) {
            return Some((false, indent / 2, r));
        }
    }
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0
        && digits <= 9
        && let Some(r) = t[digits..].strip_prefix(". ")
    {
        return Some((true, indent / 2, r));
    }
    None
}

fn flush(para: &mut Vec<&str>, blocks: &mut Vec<Block>) {
    if !para.is_empty() {
        blocks.push(Block::Paragraph(inline(&para.join(" "))));
        para.clear();
    }
}

fn space() -> Span {
    Span {
        text: " ".into(),
        ..Span::default()
    }
}

/// Parse a document into blocks.
pub fn parse(src: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut para: Vec<&str> = Vec::new();
    let mut lines = src.lines();

    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if let Some(fence) = trimmed.strip_prefix("```") {
            flush(&mut para, &mut blocks);
            let mut text = String::new();
            let mut first = true;
            for l in lines.by_ref() {
                if l.trim_start().starts_with("```") {
                    break;
                }
                if !first {
                    text.push('\n');
                }
                first = false;
                text.push_str(l);
            }
            blocks.push(Block::Code {
                lang: fence.trim().to_owned(),
                text,
            });
        } else if line.trim().is_empty() {
            flush(&mut para, &mut blocks);
        } else if let Some((lvl, t)) = heading(trimmed) {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Heading(lvl, inline(t)));
        } else if is_rule(line) {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Rule);
        } else if let Some(q) = trimmed.strip_prefix('>') {
            flush(&mut para, &mut blocks);
            let q = q.strip_prefix(' ').unwrap_or(q);
            match blocks.last_mut() {
                Some(Block::Quote(prev)) => {
                    prev.push(space());
                    prev.extend(inline(q));
                }
                _ => blocks.push(Block::Quote(inline(q))),
            }
        } else if let Some((ordered, depth, rest)) = list_item(line) {
            flush(&mut para, &mut blocks);
            let item = (depth, inline(rest));
            match blocks.last_mut() {
                Some(Block::List { ordered: o, items }) if *o == ordered => items.push(item),
                _ => blocks.push(Block::List {
                    ordered,
                    items: vec![item],
                }),
            }
        } else if line.starts_with(' ')
            && para.is_empty()
            && matches!(blocks.last(), Some(Block::List { .. }))
        {
            // Continuation line of the previous list item.
            if let Some(Block::List { items, .. }) = blocks.last_mut()
                && let Some((_, last)) = items.last_mut()
            {
                last.push(space());
                last.extend(inline(trimmed));
            }
        } else {
            para.push(trimmed.trim_end());
        }
    }
    flush(&mut para, &mut blocks);
    blocks
}

/// Parse inline Markdown.
pub fn inline(src: &str) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let (mut bold, mut italic) = (false, false);
    let mut buf = String::new();
    let mut i = 0;

    fn push(out: &mut Vec<Span>, buf: &mut String, bold: bool, italic: bool) {
        if !buf.is_empty() {
            out.push(Span {
                text: std::mem::take(buf),
                bold,
                italic,
                ..Span::default()
            });
        }
    }

    while i < src.len() {
        let rest = &src[i..];
        let c = rest.chars().next().unwrap_or(' ');
        if c == '\\'
            && let Some(n) = rest[1..].chars().next()
            && n.is_ascii_punctuation()
        {
            buf.push(n);
            i += 1 + n.len_utf8();
            continue;
        }
        if c == '`'
            && let Some(end) = rest[1..].find('`')
        {
            push(&mut out, &mut buf, bold, italic);
            out.push(Span {
                text: rest[1..1 + end].to_owned(),
                bold,
                italic,
                code: true,
                link: None,
            });
            i += end + 2;
            continue;
        }
        if c == '['
            && let Some(close) = rest.find("](")
            && let Some(paren) = rest[close + 2..].find(')')
            && !rest[1..close].contains('[')
        {
            push(&mut out, &mut buf, bold, italic);
            let label = &rest[1..close];
            let url = rest[close + 2..close + 2 + paren].trim().to_owned();
            for mut s in inline(label) {
                s.link = Some(url.clone());
                s.bold |= bold;
                s.italic |= italic;
                out.push(s);
            }
            i += close + 2 + paren + 1;
            continue;
        }
        if c == '*' || c == '_' {
            let double = rest.starts_with("**") || rest.starts_with("__");
            let len = if double { 2 } else { 1 };
            let marker = &rest[..len];
            let after = &rest[len..];
            let state = if double { bold } else { italic };
            // Underscores inside words are literal (snake_case).
            let word_ok = c != '_' || buf.chars().last().is_none_or(|p| !p.is_alphanumeric());
            let can_open = !state
                && word_ok
                && after.chars().next().is_some_and(|n| !n.is_whitespace())
                && after.contains(marker);
            if can_open || state {
                push(&mut out, &mut buf, bold, italic);
                if double {
                    bold = !bold;
                } else {
                    italic = !italic;
                }
                i += len;
                continue;
            }
        }
        buf.push(c);
        i += c.len_utf8();
    }
    push(&mut out, &mut buf, bold, italic);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn headings_and_paragraphs() {
        let b = parse("# Title\n\nsome text\nmore text\n\n### Sub #");
        assert_eq!(b.len(), 3);
        assert!(matches!(&b[0], Block::Heading(1, s) if text(s) == "Title"));
        assert!(matches!(&b[1], Block::Paragraph(s) if text(s) == "some text more text"));
        assert!(matches!(&b[2], Block::Heading(3, s) if text(s) == "Sub"));
    }

    #[test]
    fn hash_without_space_is_text() {
        assert!(matches!(&parse("#hashtag")[0], Block::Paragraph(_)));
    }

    #[test]
    fn lists_nest_and_continue() {
        let b = parse("- a\n  - b\n- c\n  more\n\n1. one\n2. two");
        let Block::List { ordered, items } = &b[0] else {
            panic!("not a list")
        };
        assert!(!ordered);
        assert_eq!(items.len(), 3);
        assert_eq!(items[1].0, 1);
        assert_eq!(text(&items[2].1), "c more");
        assert!(matches!(&b[1], Block::List { ordered: true, items } if items.len() == 2));
    }

    #[test]
    fn fenced_code_is_verbatim() {
        let b = parse("```json\n{\"a\": *1*}\n\n# x\n```\nafter");
        assert_eq!(
            b[0],
            Block::Code {
                lang: "json".into(),
                text: "{\"a\": *1*}\n\n# x".into()
            }
        );
        assert!(matches!(&b[1], Block::Paragraph(_)));
    }

    #[test]
    fn unterminated_fence_runs_to_end() {
        let b = parse("```\nabc");
        assert_eq!(
            b,
            vec![Block::Code {
                lang: String::new(),
                text: "abc".into()
            }]
        );
    }

    #[test]
    fn quotes_and_rules() {
        let b = parse("> a\n> b\n\n---\n");
        assert!(matches!(&b[0], Block::Quote(s) if text(s) == "a b"));
        assert_eq!(b[1], Block::Rule);
    }

    #[test]
    fn inline_styles() {
        let s = inline("a **b** *c* `d*` e");
        let styled: Vec<_> = s
            .iter()
            .map(|x| (x.text.as_str(), x.bold, x.italic, x.code))
            .collect();
        assert_eq!(
            styled,
            vec![
                ("a ", false, false, false),
                ("b", true, false, false),
                (" ", false, false, false),
                ("c", false, true, false),
                (" ", false, false, false),
                ("d*", false, false, true),
                (" e", false, false, false),
            ]
        );
    }

    #[test]
    fn stray_markers_are_literal() {
        assert_eq!(text(&inline("2 * 3 = 6")), "2 * 3 = 6");
        assert_eq!(text(&inline("snake_case_name")), "snake_case_name");
        assert_eq!(text(&inline("a \\*b\\*")), "a *b*");
    }

    #[test]
    fn links() {
        let s = inline("see [the **docs**](https://x.dev/a) now");
        let flat = flatten(&s);
        assert_eq!(flat.text, "see the docs now");
        let links = flat.links();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].0, 4..8);
        assert_eq!(links[0].1, "https://x.dev/a");
        assert!(is_safe_link("https://x.dev"));
        assert!(!is_safe_link("javascript:alert(1)"));
        assert!(!is_safe_link("file:///etc/passwd"));
    }

    #[test]
    fn multibyte_text_is_safe() {
        assert_eq!(text(&inline("héllo **wörld** ✓")), "héllo wörld ✓");
        assert_eq!(text(&inline("[é](u")), "[é](u");
    }
}
