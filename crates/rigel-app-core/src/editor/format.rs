//! Beautify / minify for JSON, XML/HTML and GraphQL.
//!
//! JSON is formatted by a streaming byte scanner (no value tree, no float
//! round-trip): number text, key order and `{{var}}` placeholders pass through
//! byte for byte. Invalid input yields a positioned [`FormatError`].

use super::{Indent, Language};
use quick_xml::Reader;
use quick_xml::events::Event;

/// A formatting failure with a 1-based position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatError {
    /// 1-based line.
    pub line: usize,
    /// 1-based column (chars).
    pub column: usize,
    /// Human-readable description.
    pub message: String,
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

impl std::error::Error for FormatError {}

/// Convert a byte offset to a 1-based (line, column).
pub fn line_col(text: &str, byte: usize) -> (usize, usize) {
    let byte = byte.min(text.len());
    let mut b = byte;
    while !text.is_char_boundary(b) {
        b -= 1;
    }
    let head = &text[..b];
    let line = memchr::memchr_iter(b'\n', head.as_bytes()).count() + 1;
    let ls = head.rfind('\n').map(|i| i + 1).unwrap_or(0);
    (line, head[ls..].chars().count() + 1)
}

fn err(text: &str, at: usize, msg: impl Into<String>) -> FormatError {
    let (line, column) = line_col(text, at);
    FormatError {
        line,
        column,
        message: msg.into(),
    }
}

impl Indent {
    fn unit(self) -> &'static str {
        match self {
            Indent::Spaces(2) => "  ",
            Indent::Spaces(8) => "        ",
            Indent::Spaces(_) => "    ",
            Indent::Tab => "\t",
        }
    }
}

/// Beautify `text` as `lang`.
pub fn beautify(lang: Language, text: &str, indent: Indent) -> Result<String, FormatError> {
    match lang {
        Language::Json => json(text, Some(indent.unit())),
        Language::Xml => xml(text, Some(indent.unit()), false),
        Language::Html => xml(text, Some(indent.unit()), true),
        Language::GraphQl => graphql(text, indent.unit()),
        _ => Err(err(
            text,
            0,
            "formatting is not supported for this language",
        )),
    }
}

/// Minify `text` as `lang`.
pub fn minify(lang: Language, text: &str) -> Result<String, FormatError> {
    match lang {
        Language::Json => json(text, None),
        Language::Xml => xml(text, None, false),
        Language::Html => xml(text, None, true),
        Language::GraphQl => graphql_minify(text),
        _ => Err(err(text, 0, "minify is not supported for this language")),
    }
}

// ---------------------------------------------------------------- JSON ---

#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    Value,
    ValueOrEnd,
    KeyOrEnd,
    Key,
    Colon,
    CommaOrEnd,
    Done,
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

fn valid_number(s: &[u8]) -> bool {
    let mut i = 0;
    if s.first() == Some(&b'-') {
        i = 1;
    }
    match s.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => {
            while s.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        _ => return false,
    }
    if s.get(i) == Some(&b'.') {
        i += 1;
        let st = i;
        while s.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == st {
            return false;
        }
    }
    if matches!(s.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(s.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let st = i;
        while s.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == st {
            return false;
        }
    }
    i == s.len()
}

fn json(text: &str, indent: Option<&str>) -> Result<String, FormatError> {
    let b = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len() + b.len() / 4);
    let mut stack: Vec<u8> = Vec::new();
    let mut expect = Expect::Value;
    let mut just_opened = false;
    let mut i = 0usize;
    let n = b.len();

    macro_rules! nl {
        ($depth:expr) => {
            if let Some(u) = indent {
                out.push(b'\n');
                for _ in 0..$depth {
                    out.extend_from_slice(u.as_bytes());
                }
            }
        };
    }

    while i < n {
        let c = b[i];
        if is_ws(c) {
            i += 1;
            continue;
        }
        match c {
            b'{' | b'[' if !(c == b'{' && b.get(i + 1) == Some(&b'{')) => {
                if !matches!(expect, Expect::Value | Expect::ValueOrEnd) {
                    return Err(err(text, i, format!("unexpected '{}'", c as char)));
                }
                if just_opened {
                    nl!(stack.len());
                }
                out.push(c);
                stack.push(c);
                just_opened = true;
                expect = if c == b'{' {
                    Expect::KeyOrEnd
                } else {
                    Expect::ValueOrEnd
                };
                i += 1;
            }
            b'}' | b']' => {
                let want = if c == b'}' { b'{' } else { b'[' };
                let ok_state = match expect {
                    Expect::CommaOrEnd => true,
                    Expect::KeyOrEnd => c == b'}',
                    Expect::ValueOrEnd => c == b']',
                    _ => false,
                };
                if !ok_state || stack.last() != Some(&want) {
                    return Err(err(text, i, format!("unexpected '{}'", c as char)));
                }
                stack.pop();
                if !std::mem::take(&mut just_opened) {
                    nl!(stack.len());
                }
                out.push(c);
                expect = if stack.is_empty() {
                    Expect::Done
                } else {
                    Expect::CommaOrEnd
                };
                i += 1;
            }
            b',' => {
                if expect != Expect::CommaOrEnd {
                    return Err(err(text, i, "unexpected ','"));
                }
                out.push(b',');
                nl!(stack.len());
                expect = if stack.last() == Some(&b'{') {
                    Expect::Key
                } else {
                    Expect::Value
                };
                i += 1;
            }
            b':' => {
                if expect != Expect::Colon {
                    return Err(err(text, i, "unexpected ':'"));
                }
                out.push(b':');
                if indent.is_some() {
                    out.push(b' ');
                }
                expect = Expect::Value;
                i += 1;
            }
            _ => {
                let is_key = matches!(expect, Expect::Key | Expect::KeyOrEnd);
                if !matches!(
                    expect,
                    Expect::Value | Expect::ValueOrEnd | Expect::Key | Expect::KeyOrEnd
                ) {
                    return Err(err(text, i, "unexpected value"));
                }
                if just_opened {
                    nl!(stack.len());
                    just_opened = false;
                }
                let start = i;
                if c == b'"' {
                    i += 1;
                    loop {
                        match memchr::memchr3(b'"', b'\\', b'\n', &b[i..]) {
                            Some(p) => {
                                i += p;
                                match b[i] {
                                    b'"' => {
                                        i += 1;
                                        break;
                                    }
                                    b'\\' => i += 2,
                                    _ => return Err(err(text, start, "unterminated string")),
                                }
                            }
                            None => return Err(err(text, start, "unterminated string")),
                        }
                        if i > n {
                            return Err(err(text, start, "unterminated string"));
                        }
                    }
                } else {
                    let mut has_placeholder = false;
                    while i < n {
                        let d = b[i];
                        if d == b'{' && b.get(i + 1) == Some(&b'{') {
                            match memchr::memmem::find(&b[i + 2..], b"}}") {
                                Some(p) => {
                                    i += 2 + p + 2;
                                    has_placeholder = true;
                                    continue;
                                }
                                None => {
                                    return Err(err(text, i, "unterminated {{placeholder}}"));
                                }
                            }
                        }
                        if is_ws(d) || matches!(d, b',' | b':' | b']' | b'}' | b'[' | b'{' | b'"') {
                            break;
                        }
                        i += 1;
                    }
                    let atom = &b[start..i];
                    if atom.is_empty() {
                        return Err(err(text, start, "unexpected character"));
                    }
                    if !has_placeholder
                        && (is_key
                            || !(atom == b"true"
                                || atom == b"false"
                                || atom == b"null"
                                || valid_number(atom)))
                    {
                        return Err(err(
                            text,
                            start,
                            if is_key {
                                "object keys must be strings"
                            } else {
                                "invalid value"
                            },
                        ));
                    }
                }
                out.extend_from_slice(&b[start..i]);
                expect = if is_key {
                    Expect::Colon
                } else if stack.is_empty() {
                    Expect::Done
                } else {
                    Expect::CommaOrEnd
                };
            }
        }
    }
    if expect != Expect::Done {
        return Err(err(
            text,
            n,
            if n == 0 || out.is_empty() {
                "empty document"
            } else {
                "unexpected end of input"
            },
        ));
    }
    // Only valid UTF-8 slices of valid UTF-8 input are copied.
    String::from_utf8(out).map_err(|_| err(text, 0, "invalid UTF-8"))
}

// ----------------------------------------------------------------- XML ---

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
const RAW: &[&str] = &["script", "style", "pre", "textarea"];

struct Frame {
    name: String,
    children: bool,
    inline_text: bool,
}

fn xml(text: &str, indent: Option<&str>, html: bool) -> Result<String, FormatError> {
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut stack: Vec<Frame> = Vec::new();
    let mut base = 0usize;
    let mut reader = Reader::from_str(text);
    configure(&mut reader, html);
    let mut prev = 0usize;
    let mut any = false;

    let newline = |out: &mut String, depth: usize, any: bool| {
        if let Some(u) = indent {
            if any {
                out.push('\n');
            }
            for _ in 0..depth {
                out.push_str(u);
            }
        }
    };

    loop {
        let ev = reader.read_event();
        let pos = base + reader.buffer_position() as usize;
        let ev = match ev {
            Ok(e) => e,
            Err(e) => {
                let at = base + reader.error_position() as usize;
                return Err(err(text, at, e.to_string()));
            }
        };
        let raw = &text[prev..pos];
        prev = pos;
        match ev {
            Event::Eof => break,
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if let Some(f) = stack.last_mut() {
                    f.children = true;
                }
                newline(&mut out, stack.len(), any);
                out.push_str(raw);
                any = true;
                if html && VOID.contains(&name.as_str()) {
                    continue;
                }
                if html && RAW.contains(&name.as_str()) {
                    // Copy raw content up to the matching close tag verbatim.
                    let lower = text[pos..].to_ascii_lowercase();
                    let close = format!("</{name}");
                    if let Some(p) = lower.find(&close) {
                        out.push_str(&text[pos..pos + p]);
                        base = pos + p;
                        reader = Reader::from_str(&text[base..]);
                        configure(&mut reader, html);
                        prev = base;
                        let f = Frame {
                            name,
                            children: false,
                            inline_text: true,
                        };
                        stack.push(f);
                        continue;
                    }
                }
                stack.push(Frame {
                    name,
                    children: false,
                    inline_text: false,
                });
            }
            Event::Empty(_) => {
                if let Some(f) = stack.last_mut() {
                    f.children = true;
                }
                newline(&mut out, stack.len(), any);
                out.push_str(raw);
                any = true;
            }
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if html {
                    if let Some(idx) = stack.iter().rposition(|f| f.name == name) {
                        // Close implicitly-open elements (e.g. <li>, <p>).
                        while stack.len() > idx + 1 {
                            if let Some(f) = stack.pop() {
                                if f.children || !f.inline_text {
                                    newline(&mut out, stack.len(), any);
                                }
                                out.push_str(&format!("</{}>", f.name));
                            }
                        }
                    } else {
                        continue;
                    }
                }
                let f = stack.pop();
                let inline = f.as_ref().is_none_or(|f| !f.children);
                if !inline {
                    newline(&mut out, stack.len(), any);
                }
                out.push_str(raw);
                any = true;
            }
            Event::Text(_) => {
                let t = raw.trim();
                if t.is_empty() {
                    continue;
                }
                match stack.last_mut() {
                    Some(f) if !f.children && !f.inline_text => {
                        f.inline_text = true;
                        out.push_str(t);
                    }
                    Some(f) if f.inline_text && !f.children && indent.is_none() => out.push_str(t),
                    _ => {
                        if let Some(f) = stack.last_mut() {
                            f.children = true;
                        }
                        newline(&mut out, stack.len(), any);
                        out.push_str(t);
                    }
                }
                any = true;
            }
            _ => {
                // CDATA, comment, declaration, PI, doctype.
                if let Some(f) = stack.last_mut() {
                    f.children = true;
                }
                newline(&mut out, stack.len(), any);
                out.push_str(raw.trim());
                any = true;
            }
        }
    }
    if !html {
        if let Some(f) = stack.last() {
            return Err(err(
                text,
                text.len(),
                format!("unclosed element <{}>", f.name),
            ));
        }
    }
    if !any {
        return Err(err(text, 0, "empty document"));
    }
    while let Some(f) = stack.pop() {
        newline(&mut out, stack.len(), true);
        out.push_str(&format!("</{}>", f.name));
    }
    Ok(out)
}

fn configure(reader: &mut Reader<&[u8]>, html: bool) {
    let c = reader.config_mut();
    if html {
        c.check_end_names = false;
        c.allow_unmatched_ends = true;
    }
}

// ------------------------------------------------------------- GraphQL ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GT {
    Name,
    Punct,
    Str,
    Comment,
}

struct GTok<'a> {
    kind: GT,
    text: &'a str,
    /// Newlines in the whitespace before this token.
    nl: usize,
    at: usize,
}

fn gql_lex(text: &str) -> Result<Vec<GTok<'_>>, FormatError> {
    let b = text.as_bytes();
    let mut toks = Vec::new();
    let mut i = 0;
    let mut nl = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b'\n' => {
                nl += 1;
                i += 1;
            }
            b' ' | b'\t' | b'\r' => i += 1,
            b',' => {
                toks.push(GTok {
                    kind: GT::Punct,
                    text: ",",
                    nl,
                    at: i,
                });
                nl = 0;
                i += 1;
            }
            b'#' => {
                let e = memchr::memchr(b'\n', &b[i..]).map_or(b.len(), |p| i + p);
                toks.push(GTok {
                    kind: GT::Comment,
                    text: text[i..e].trim_end(),
                    nl,
                    at: i,
                });
                nl = 0;
                i = e;
            }
            b'"' => {
                let start = i;
                if text[i..].starts_with("\"\"\"") {
                    let mut j = i + 3;
                    loop {
                        match memchr::memmem::find(&b[j..], b"\"\"\"") {
                            Some(p) => {
                                if p > 0 && b[j + p - 1] == b'\\' {
                                    j += p + 3;
                                    continue;
                                }
                                i = j + p + 3;
                                break;
                            }
                            None => return Err(err(text, start, "unterminated block string")),
                        }
                    }
                } else {
                    i += 1;
                    loop {
                        match memchr::memchr3(b'"', b'\\', b'\n', &b[i..]) {
                            Some(p) => {
                                i += p;
                                match b[i] {
                                    b'"' => {
                                        i += 1;
                                        break;
                                    }
                                    b'\\' => i += 2,
                                    _ => return Err(err(text, start, "unterminated string")),
                                }
                            }
                            None => return Err(err(text, start, "unterminated string")),
                        }
                    }
                }
                toks.push(GTok {
                    kind: GT::Str,
                    text: &text[start..i.min(b.len())],
                    nl,
                    at: start,
                });
                nl = 0;
            }
            b'{' if b.get(i + 1) == Some(&b'{') => {
                // {{placeholder}} acts like a name.
                let Some(p) = memchr::memmem::find(&b[i + 2..], b"}}") else {
                    return Err(err(text, i, "unterminated {{placeholder}}"));
                };
                let e = i + 2 + p + 2;
                toks.push(GTok {
                    kind: GT::Name,
                    text: &text[i..e],
                    nl,
                    at: i,
                });
                nl = 0;
                i = e;
            }
            b'.' if text[i..].starts_with("...") => {
                toks.push(GTok {
                    kind: GT::Punct,
                    text: "...",
                    nl,
                    at: i,
                });
                nl = 0;
                i += 3;
            }
            b'{' | b'}' | b'(' | b')' | b'[' | b']' | b':' | b'=' | b'!' | b'|' | b'&' | b'@'
            | b'$' => {
                toks.push(GTok {
                    kind: GT::Punct,
                    text: &text[i..i + 1],
                    nl,
                    at: i,
                });
                nl = 0;
                i += 1;
            }
            _ => {
                let start = i;
                while i < b.len()
                    && !is_ws(b[i])
                    && !matches!(
                        b[i],
                        b',' | b'{'
                            | b'}'
                            | b'('
                            | b')'
                            | b'['
                            | b']'
                            | b':'
                            | b'='
                            | b'!'
                            | b'|'
                            | b'&'
                            | b'@'
                            | b'$'
                            | b'#'
                            | b'"'
                    )
                {
                    if b[i] == b'.' && text[i..].starts_with("...") {
                        break;
                    }
                    i += 1;
                }
                if i == start {
                    i += 1;
                }
                while !text.is_char_boundary(i) {
                    i += 1;
                }
                toks.push(GTok {
                    kind: GT::Name,
                    text: &text[start..i],
                    nl,
                    at: start,
                });
                nl = 0;
            }
        }
    }
    Ok(toks)
}

fn graphql(text: &str, unit: &str) -> Result<String, FormatError> {
    let all = gql_lex(text)?;
    let mut st: Vec<(char, usize)> = Vec::new();
    for t in &all {
        if t.kind != GT::Punct {
            continue;
        }
        match t.text {
            "{" | "(" | "[" => st.push((t.text.chars().next().unwrap_or('{'), t.at)),
            "}" | ")" | "]" => {
                let want = match t.text {
                    "}" => '{',
                    ")" => '(',
                    _ => '[',
                };
                if st.pop().map(|p| p.0) != Some(want) {
                    return Err(err(text, t.at, format!("unmatched '{}'", t.text)));
                }
            }
            _ => {}
        }
    }
    if let Some((c, at)) = st.pop() {
        return Err(err(text, at, format!("unclosed '{c}'")));
    }
    if all.iter().all(|t| t.text == ",") {
        return Err(err(text, 0, "empty document"));
    }

    const DEFS: &[&str] = &[
        "query",
        "mutation",
        "subscription",
        "fragment",
        "type",
        "input",
        "enum",
        "interface",
        "union",
        "scalar",
        "schema",
        "extend",
        "directive",
    ];
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    // true = block brace (own lines), false = inline object value.
    let mut blocks: Vec<bool> = Vec::new();
    let mut paren = 0usize;
    let mut depth = 0usize;
    let mut prev: Option<&GTok> = None;
    let mut prev_opened_block = false;

    for t in &all {
        if tp_is(t, ",") {
            if paren > 0 {
                out.push(',');
                prev = Some(t);
            }
            continue;
        }
        let in_block = paren == 0 && blocks.last() == Some(&true);
        let top = paren == 0 && blocks.is_empty();
        let closes_block = tp_is(t, "}") && paren == 0 && blocks.last() == Some(&true);
        let opens_block = tp_is(t, "{") && paren == 0 && blocks.last() != Some(&false);
        let starts_field = matches!(t.kind, GT::Name | GT::Str) || tp_is(t, "...");

        let mut brk = false;
        let mut blank = false;
        if let Some(p) = prev {
            if closes_block {
                brk = !prev_opened_block;
            } else if prev_opened_block || p.kind == GT::Comment {
                brk = true;
            } else if t.kind == GT::Comment {
                brk = t.nl > 0 && (in_block || top);
            } else if in_block {
                let glue_prev = (p.kind == GT::Punct
                    && matches!(
                        p.text,
                        "..." | "@" | "$" | ":" | "=" | "(" | "[" | "|" | "&"
                    ))
                    || (p.kind == GT::Name && p.text == "on");
                let ends_field = matches!(p.kind, GT::Name | GT::Str)
                    || (p.kind == GT::Punct && matches!(p.text, ")" | "]" | "!" | "}"));
                brk = !glue_prev && starts_field && (t.nl > 0 || ends_field);
                blank = brk && t.nl > 1;
            } else if top {
                brk = tp_is(p, "}") || (t.nl > 0 && t.kind == GT::Name && DEFS.contains(&t.text));
                blank = brk;
            }
        }
        if closes_block {
            depth = depth.saturating_sub(1);
        }
        if brk {
            while out.ends_with(' ') {
                out.pop();
            }
            out.push('\n');
            if blank && !out.ends_with("\n\n") {
                out.push('\n');
            }
            for _ in 0..depth {
                out.push_str(unit);
            }
        } else if let Some(p) = prev {
            let pp = p.kind == GT::Punct;
            let tp = t.kind == GT::Punct;
            let no_space = (tp && matches!(t.text, ")" | "]" | ":" | "!" | "("))
                || (tp && t.text == "[" && pp && matches!(p.text, "[" | "("))
                || (pp && matches!(p.text, "(" | "[" | "@" | "$"))
                || (pp && p.text == "..." && t.text != "on")
                || (tp && t.text == "}" && prev_opened_block);
            if !no_space {
                out.push(' ');
            }
        }
        out.push_str(t.text);
        prev_opened_block = false;
        if tp_is(t, "{") {
            if opens_block {
                blocks.push(true);
                depth += 1;
                prev_opened_block = true;
            } else {
                blocks.push(false);
            }
        } else if tp_is(t, "}") {
            blocks.pop();
        } else if tp_is(t, "(") || tp_is(t, "[") {
            paren += 1;
        } else if tp_is(t, ")") || tp_is(t, "]") {
            paren = paren.saturating_sub(1);
        }
        prev = Some(t);
    }
    Ok(out.trim_end().to_string())
}

fn tp_is(t: &GTok, s: &str) -> bool {
    t.kind == GT::Punct && t.text == s
}

fn graphql_minify(text: &str) -> Result<String, FormatError> {
    let toks = gql_lex(text)?;
    let mut out = String::with_capacity(text.len());
    let mut prev: Option<&GTok> = None;
    for t in &toks {
        if t.kind == GT::Comment || tp_is(t, ",") {
            continue;
        }
        if let Some(p) = prev {
            let word = |k: &GTok| k.kind == GT::Name || k.kind == GT::Str;
            if word(p) && word(t) {
                out.push(' ');
            }
        }
        out.push_str(t.text);
        prev = Some(t);
    }
    if out.is_empty() {
        return Err(err(text, 0, "empty document"));
    }
    Ok(out)
}
