//! Incremental, per-line syntax tokenizer with resumable state.
//!
//! Each language lexes one line given the state at the line start and returns
//! the state at its end (`u32`). The [`Highlighter`] caches end states, so only
//! visible lines plus the lines since the last edit are ever lexed.
//! JSON is stateless (strings never span lines), so jumping anywhere is O(1).
//! Token offsets are byte offsets within the line text.

use super::Language;
use super::buffer::Buffer;
use super::document::Change;
use std::ops::Range;

/// Token class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenClass {
    /// JSON/GraphQL object key or argument name.
    Key,
    /// String (also regex literals, CDATA, attribute values).
    String,
    /// Number.
    Number,
    /// `true`, `false`, `null`, `undefined`.
    Literal,
    /// Language keyword.
    Keyword,
    /// Comment.
    Comment,
    /// Punctuation and operators.
    Punct,
    /// `{{variable}}` placeholder.
    Variable,
    /// Invalid text.
    Error,
    /// XML/HTML tag name.
    Tag,
    /// XML/HTML attribute name, GraphQL `$variable`.
    Attr,
}

/// A token: byte range within its line plus class. Gaps are plain text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    /// Start byte in the line.
    pub start: usize,
    /// End byte (exclusive) in the line.
    pub end: usize,
    /// Class.
    pub class: TokenClass,
}

/// Lines longer than this are only tokenized up to this many bytes.
pub const MAX_TOKENIZED_LINE: usize = 20_000;

type Sink<'a> = &'a mut dyn FnMut(usize, usize, TokenClass);

/// Lex one line (`pub(crate)` so folding can reuse it).
pub(crate) fn lex_line(lang: Language, state: u32, line: &str, emit: Sink<'_>) -> u32 {
    match lang {
        Language::Json => {
            lex_json(line, emit);
            0
        }
        Language::Xml | Language::Html => lex_xml(line, state, emit),
        Language::JavaScript => lex_js(line, state, emit),
        Language::GraphQl => lex_gql(line, state, emit),
        Language::Python => lex_py(line, state, emit),
        Language::Yaml => {
            lex_yaml(line, emit);
            0
        }
        Language::Text => 0,
    }
}

/// Incremental tokenizer for one document.
#[derive(Debug, Clone)]
pub struct Highlighter {
    lang: Language,
    /// End-of-line state for lines `0..states.len()`.
    states: Vec<u32>,
}

impl Highlighter {
    /// New highlighter for a language.
    pub fn new(lang: Language) -> Self {
        Self {
            lang,
            states: Vec::new(),
        }
    }

    /// The language in use.
    pub fn language(&self) -> Language {
        self.lang
    }

    /// Switch language (drops cached state).
    pub fn set_language(&mut self, lang: Language) {
        self.lang = lang;
        self.states.clear();
    }

    /// Mark everything from `line` on as needing re-lexing.
    pub fn invalidate_from(&mut self, line: usize) {
        self.states.truncate(line);
    }

    /// Feed a document change.
    pub fn apply_change(&mut self, c: &Change) {
        self.invalidate_from(c.start_line);
    }

    /// Number of lines whose end state is cached.
    pub fn cached_lines(&self) -> usize {
        self.states.len()
    }

    fn state_before(&mut self, buf: &Buffer, line: usize) -> u32 {
        if line == 0 || self.lang == Language::Json || self.lang == Language::Text {
            return 0;
        }
        let have = self.states.len();
        let mut s = if have == 0 { 0 } else { self.states[have - 1] };
        if have < line {
            let mut sink = |_: usize, _: usize, _: TokenClass| {};
            for l in have..line.min(buf.len_lines()) {
                let text = buf.line_text(l);
                s = lex_line(self.lang, s, &text, &mut sink);
                self.states.push(s);
            }
        }
        if line <= self.states.len() {
            self.states[line - 1]
        } else {
            s
        }
    }

    /// Tokens of one line.
    pub fn tokens_for_line(&mut self, buf: &Buffer, line: usize) -> Vec<Token> {
        if line >= buf.len_lines() || self.lang == Language::Text {
            return Vec::new();
        }
        let start = self.state_before(buf, line);
        let text = buf.line_text(line);
        let mut toks: Vec<Token> = Vec::new();
        let mut cut = text.len().min(MAX_TOKENIZED_LINE);
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let long = cut < text.len();
        let end_state = {
            let mut sink = |s: usize, e: usize, c: TokenClass| {
                toks.push(Token {
                    start: s,
                    end: e,
                    class: c,
                })
            };
            lex_line(self.lang, start, &text[..cut], &mut sink)
        };
        if self.states.len() == line {
            if long {
                let mut sink = |_: usize, _: usize, _: TokenClass| {};
                let s = lex_line(self.lang, start, &text, &mut sink);
                self.states.push(s);
            } else {
                self.states.push(end_state);
            }
        }
        if memchr::memmem::find(text.as_bytes(), b"{{").is_some() {
            let strings_only = matches!(self.lang, Language::JavaScript | Language::Python);
            toks = carve_variables(&text[..cut], toks, strings_only);
        }
        toks
    }

    /// Tokens for a range of lines (e.g. the visible 60 lines).
    pub fn tokenize_range(&mut self, buf: &Buffer, lines: Range<usize>) -> Vec<Vec<Token>> {
        lines.map(|l| self.tokens_for_line(buf, l)).collect()
    }
}

/// Replace `{{...}}` spans with Variable tokens, trimming tokens they overlap.
fn carve_variables(line: &str, toks: Vec<Token>, strings_only: bool) -> Vec<Token> {
    let b = line.as_bytes();
    let mut vars: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while let Some(p) = memchr::memmem::find(&b[i..], b"{{") {
        let s = i + p;
        match memchr::memmem::find(&b[s + 2..], b"}}") {
            Some(q) => {
                let e = s + 2 + q + 2;
                vars.push((s, e));
                i = e;
            }
            None => break,
        }
    }
    if strings_only {
        vars.retain(|&(s, e)| {
            toks.iter()
                .any(|t| t.class == TokenClass::String && t.start <= s && e <= t.end)
        });
    }
    if vars.is_empty() {
        return toks;
    }
    let mut out: Vec<Token> = Vec::with_capacity(toks.len() + vars.len());
    for t in toks {
        let mut cur = t.start;
        for &(vs, ve) in &vars {
            if ve <= cur || vs >= t.end {
                continue;
            }
            if vs > cur {
                out.push(Token {
                    start: cur,
                    end: vs,
                    class: t.class,
                });
            }
            cur = cur.max(ve);
        }
        if cur < t.end {
            out.push(Token {
                start: cur,
                end: t.end,
                class: t.class,
            });
        }
    }
    for (s, e) in vars {
        out.push(Token {
            start: s,
            end: e,
            class: TokenClass::Variable,
        });
    }
    out.sort_by_key(|t| t.start);
    out
}

fn utf8_len(b: u8) -> usize {
    match b {
        0..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

// ---------------------------------------------------------------- JSON ---

fn lex_json(line: &str, emit: Sink<'_>) {
    let b = line.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\r' => i += 1,
            b'"' => {
                let s = i;
                i += 1;
                let mut closed = false;
                while i < n {
                    match b[i] {
                        b'\\' => i += 2,
                        b'"' => {
                            i += 1;
                            closed = true;
                            break;
                        }
                        _ => i += 1,
                    }
                }
                i = i.min(n);
                if !closed {
                    emit(s, n, TokenClass::Error);
                    return;
                }
                let mut j = i;
                while j < n && matches!(b[j], b' ' | b'\t') {
                    j += 1;
                }
                let class = if j < n && b[j] == b':' {
                    TokenClass::Key
                } else {
                    TokenClass::String
                };
                emit(s, i, class);
            }
            b'{' | b'}' | b'[' | b']' | b',' | b':' => {
                emit(i, i + 1, TokenClass::Punct);
                i += 1;
            }
            b'-' | b'0'..=b'9' => {
                let s = i;
                i += 1;
                while i < n && matches!(b[i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                    i += 1;
                }
                emit(s, i, TokenClass::Number);
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i;
                while i < n && is_ident_byte(b[i]) {
                    i += 1;
                }
                let w = &line[s..i];
                let class = if matches!(w, "true" | "false" | "null") {
                    TokenClass::Literal
                } else {
                    TokenClass::Error
                };
                emit(s, i, class);
            }
            _ => {
                let l = utf8_len(c);
                emit(i, (i + l).min(n), TokenClass::Error);
                i += l;
            }
        }
    }
}

// ----------------------------------------------------------------- XML ---

const X_TEXT: u32 = 0;
const X_COMMENT: u32 = 1;
const X_CDATA: u32 = 2;
const X_TAG: u32 = 3;
const X_DQ: u32 = 4;
const X_SQ: u32 = 5;
const X_DECL: u32 = 6;

fn lex_xml(line: &str, mut st: u32, emit: Sink<'_>) -> u32 {
    let b = line.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        match st {
            X_COMMENT | X_CDATA => {
                let close: &[u8] = if st == X_COMMENT { b"-->" } else { b"]]>" };
                let class = if st == X_COMMENT {
                    TokenClass::Comment
                } else {
                    TokenClass::String
                };
                match memchr::memmem::find(&b[i..], close) {
                    Some(p) => {
                        emit(i, i + p + 3, class);
                        i += p + 3;
                        st = X_TEXT;
                    }
                    None => {
                        emit(i, n, class);
                        return st;
                    }
                }
            }
            X_DECL => match memchr::memchr(b'>', &b[i..]) {
                Some(p) => {
                    emit(i, i + p + 1, TokenClass::Comment);
                    i += p + 1;
                    st = X_TEXT;
                }
                None => {
                    emit(i, n, TokenClass::Comment);
                    return st;
                }
            },
            X_DQ | X_SQ => {
                let q = if st == X_DQ { b'"' } else { b'\'' };
                match memchr::memchr(q, &b[i..]) {
                    Some(p) => {
                        emit(i, i + p + 1, TokenClass::String);
                        i += p + 1;
                        st = X_TAG;
                    }
                    None => {
                        emit(i, n, TokenClass::String);
                        return st;
                    }
                }
            }
            X_TAG => {
                let c = b[i];
                match c {
                    b' ' | b'\t' | b'\r' => i += 1,
                    b'>' => {
                        emit(i, i + 1, TokenClass::Punct);
                        i += 1;
                        st = X_TEXT;
                    }
                    b'/' if b.get(i + 1) == Some(&b'>') => {
                        emit(i, i + 2, TokenClass::Punct);
                        i += 2;
                        st = X_TEXT;
                    }
                    b'=' => {
                        emit(i, i + 1, TokenClass::Punct);
                        i += 1;
                    }
                    b'"' | b'\'' => {
                        st = if c == b'"' { X_DQ } else { X_SQ };
                        let q = c;
                        match memchr::memchr(q, &b[i + 1..]) {
                            Some(p) => {
                                emit(i, i + 1 + p + 1, TokenClass::String);
                                i += p + 2;
                                st = X_TAG;
                            }
                            None => {
                                emit(i, n, TokenClass::String);
                                return st;
                            }
                        }
                    }
                    _ => {
                        let s = i;
                        while i < n
                            && !matches!(
                                b[i],
                                b' ' | b'\t' | b'\r' | b'=' | b'>' | b'/' | b'"' | b'\''
                            )
                        {
                            i += 1;
                        }
                        if i == s {
                            i += 1;
                            emit(s, i, TokenClass::Error);
                        } else {
                            emit(s, i, TokenClass::Attr);
                        }
                    }
                }
            }
            _ => {
                // Text: find next '<'.
                match memchr::memchr(b'<', &b[i..]) {
                    None => return st,
                    Some(p) => {
                        i += p;
                        let rest = &line[i..];
                        if rest.starts_with("<!--") {
                            st = X_COMMENT;
                            // Re-enter comment scanning after the opener.
                            match memchr::memmem::find(&b[i + 4..], b"-->") {
                                Some(q) => {
                                    emit(i, i + 4 + q + 3, TokenClass::Comment);
                                    i += 4 + q + 3;
                                    st = X_TEXT;
                                }
                                None => {
                                    emit(i, n, TokenClass::Comment);
                                    return st;
                                }
                            }
                        } else if rest.starts_with("<![CDATA[") {
                            match memchr::memmem::find(&b[i + 9..], b"]]>") {
                                Some(q) => {
                                    emit(i, i + 9 + q + 3, TokenClass::String);
                                    i += 9 + q + 3;
                                }
                                None => {
                                    emit(i, n, TokenClass::String);
                                    return X_CDATA;
                                }
                            }
                        } else if rest.starts_with("<?") || rest.starts_with("<!") {
                            match memchr::memchr(b'>', &b[i..]) {
                                Some(q) => {
                                    emit(i, i + q + 1, TokenClass::Comment);
                                    i += q + 1;
                                }
                                None => {
                                    emit(i, n, TokenClass::Comment);
                                    return X_DECL;
                                }
                            }
                        } else {
                            let closing = rest.starts_with("</");
                            let plen = if closing { 2 } else { 1 };
                            emit(i, i + plen, TokenClass::Punct);
                            let s = i + plen;
                            let mut j = s;
                            while j < n
                                && !matches!(b[j], b' ' | b'\t' | b'\r' | b'>' | b'/' | b'<')
                            {
                                j += 1;
                            }
                            if j > s {
                                emit(s, j, TokenClass::Tag);
                            }
                            i = j;
                            st = X_TAG;
                        }
                    }
                }
            }
        }
    }
    st
}

// ----------------------------------------------------------- JavaScript ---

const JS_KEYWORDS: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "finally",
    "for",
    "from",
    "function",
    "get",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "of",
    "return",
    "set",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

/// JS state packing: bits 0-1 mode, bit 2 prev_value, bits 3-4 template depth,
/// bits 8.. three 6-bit brace counters (one per template level).
const JM_NORMAL: u32 = 0;
const JM_BLOCK: u32 = 1;
const JM_TEMPLATE: u32 = 2;

fn lex_js(line: &str, state: u32, emit: Sink<'_>) -> u32 {
    let b = line.as_bytes();
    let n = b.len();
    let mut mode = state & 3;
    let mut prev_value = state & 4 != 0;
    let mut tdepth = ((state >> 3) & 3) as usize;
    let mut braces = [(state >> 8) & 63, (state >> 14) & 63, (state >> 20) & 63];
    let mut i = 0;

    macro_rules! pack {
        () => {
            mode | if prev_value { 4 } else { 0 }
                | ((tdepth as u32) << 3)
                | (braces[0] << 8)
                | (braces[1] << 14)
                | (braces[2] << 20)
        };
    }

    // Scan template text from i until '`' or '${'. Returns true if the template closed.
    fn template_text(
        b: &[u8],
        i: &mut usize,
        emit: &mut dyn FnMut(usize, usize, TokenClass),
    ) -> Option<bool> {
        let s = *i;
        let n = b.len();
        let mut j = s;
        while j < n {
            match b[j] {
                b'\\' => j += 2,
                b'`' => {
                    *i = (j + 1).min(n);
                    emit(s, *i, TokenClass::String);
                    return Some(true);
                }
                b'$' if b.get(j + 1) == Some(&b'{') => {
                    if j > s {
                        emit(s, j, TokenClass::String);
                    }
                    emit(j, j + 2, TokenClass::Punct);
                    *i = j + 2;
                    return Some(false);
                }
                _ => j += 1,
            }
        }
        let j = j.min(n);
        if j > s {
            emit(s, j, TokenClass::String);
        }
        *i = n;
        None
    }

    while i < n {
        match mode {
            JM_BLOCK => match memchr::memmem::find(&b[i..], b"*/") {
                Some(p) => {
                    emit(i, i + p + 2, TokenClass::Comment);
                    i += p + 2;
                    mode = JM_NORMAL;
                }
                None => {
                    emit(i, n, TokenClass::Comment);
                    return pack!();
                }
            },
            JM_TEMPLATE => match template_text(b, &mut i, emit) {
                Some(true) => {
                    mode = JM_NORMAL;
                    prev_value = true;
                    tdepth = tdepth.saturating_sub(0);
                }
                Some(false) => {
                    mode = JM_NORMAL;
                    if tdepth < 3 {
                        braces[tdepth] = 0;
                        tdepth += 1;
                    }
                    prev_value = false;
                }
                None => return pack!(),
            },
            _ => {
                let c = b[i];
                match c {
                    b' ' | b'\t' | b'\r' => i += 1,
                    b'/' if b.get(i + 1) == Some(&b'/') => {
                        emit(i, n, TokenClass::Comment);
                        return pack!();
                    }
                    b'/' if b.get(i + 1) == Some(&b'*') => {
                        mode = JM_BLOCK;
                        match memchr::memmem::find(&b[i + 2..], b"*/") {
                            Some(p) => {
                                emit(i, i + 2 + p + 2, TokenClass::Comment);
                                i += 2 + p + 2;
                                mode = JM_NORMAL;
                            }
                            None => {
                                emit(i, n, TokenClass::Comment);
                                return pack!();
                            }
                        }
                    }
                    b'"' | b'\'' => {
                        let s = i;
                        i += 1;
                        while i < n && b[i] != c {
                            if b[i] == b'\\' {
                                i += 1;
                            }
                            i += 1;
                        }
                        i = (i + 1).min(n);
                        emit(s, i, TokenClass::String);
                        prev_value = true;
                    }
                    b'`' => {
                        i += 1;
                        let s = i - 1;
                        // Emit opener as part of first segment.
                        let before = i;
                        let mut first = true;
                        let mut sink = |a: usize, e: usize, cl: TokenClass| {
                            if first && cl == TokenClass::String && a == before {
                                first = false;
                                emit(s, e, cl);
                            } else {
                                first = false;
                                emit(a, e, cl);
                            }
                        };
                        match template_text(b, &mut i, &mut sink) {
                            Some(true) => prev_value = true,
                            Some(false) => {
                                if first {
                                    emit(s, before, TokenClass::String);
                                }
                                if tdepth < 3 {
                                    braces[tdepth] = 0;
                                    tdepth += 1;
                                }
                                prev_value = false;
                            }
                            None => {
                                if first {
                                    emit(s, n, TokenClass::String);
                                }
                                mode = JM_TEMPLATE;
                                return pack!();
                            }
                        }
                    }
                    b'0'..=b'9' => {
                        let s = i;
                        i += 1;
                        while i < n
                            && (b[i].is_ascii_alphanumeric()
                                || b[i] == b'.'
                                || b[i] == b'_'
                                || ((b[i] == b'+' || b[i] == b'-')
                                    && matches!(b[i - 1], b'e' | b'E')))
                        {
                            i += 1;
                        }
                        emit(s, i, TokenClass::Number);
                        prev_value = true;
                    }
                    b'.' if b.get(i + 1).is_some_and(u8::is_ascii_digit) => {
                        let s = i;
                        i += 1;
                        while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                            i += 1;
                        }
                        emit(s, i, TokenClass::Number);
                        prev_value = true;
                    }
                    c if c.is_ascii_alphabetic() || c == b'_' || c == b'$' || c >= 0x80 => {
                        let s = i;
                        while i < n && is_ident_byte(b[i]) {
                            i += 1;
                        }
                        let w = &line[s..i];
                        if matches!(
                            w,
                            "true" | "false" | "null" | "undefined" | "NaN" | "Infinity"
                        ) {
                            emit(s, i, TokenClass::Literal);
                            prev_value = true;
                        } else if JS_KEYWORDS.contains(&w) {
                            emit(s, i, TokenClass::Keyword);
                            prev_value = matches!(w, "this" | "super");
                        } else {
                            prev_value = true;
                        }
                    }
                    b'/' if !prev_value => {
                        // Regex literal (best effort).
                        let s = i;
                        let mut j = i + 1;
                        let mut in_class = false;
                        let mut closed = false;
                        while j < n {
                            match b[j] {
                                b'\\' => j += 1,
                                b'[' => in_class = true,
                                b']' => in_class = false,
                                b'/' if !in_class => {
                                    closed = true;
                                    break;
                                }
                                _ => {}
                            }
                            j += 1;
                        }
                        if closed {
                            j += 1;
                            while j < n && b[j].is_ascii_alphabetic() {
                                j += 1;
                            }
                            emit(s, j, TokenClass::String);
                            i = j;
                            prev_value = true;
                        } else {
                            emit(i, i + 1, TokenClass::Punct);
                            i += 1;
                        }
                    }
                    b'{' => {
                        if tdepth > 0 {
                            braces[tdepth - 1] += 1;
                        }
                        emit(i, i + 1, TokenClass::Punct);
                        i += 1;
                        prev_value = false;
                    }
                    b'}' => {
                        if tdepth > 0 && braces[tdepth - 1] == 0 {
                            // End of `${ ... }`: back to template text.
                            emit(i, i + 1, TokenClass::Punct);
                            i += 1;
                            tdepth -= 1;
                            mode = JM_TEMPLATE;
                        } else {
                            if tdepth > 0 {
                                braces[tdepth - 1] -= 1;
                            }
                            emit(i, i + 1, TokenClass::Punct);
                            i += 1;
                            prev_value = true;
                        }
                    }
                    b')' | b']' => {
                        emit(i, i + 1, TokenClass::Punct);
                        i += 1;
                        prev_value = true;
                    }
                    _ => {
                        emit(i, i + 1, TokenClass::Punct);
                        i += 1;
                        prev_value = false;
                    }
                }
            }
        }
    }
    pack!()
}

// -------------------------------------------------------------- GraphQL ---

const GQL_KEYWORDS: &[&str] = &[
    "query",
    "mutation",
    "subscription",
    "fragment",
    "on",
    "type",
    "input",
    "enum",
    "interface",
    "union",
    "scalar",
    "schema",
    "extend",
    "directive",
    "implements",
    "repeatable",
];

fn lex_gql(line: &str, mut st: u32, emit: Sink<'_>) -> u32 {
    let b = line.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if st == 1 {
            match memchr::memmem::find(&b[i..], b"\"\"\"") {
                Some(p) => {
                    emit(i, i + p + 3, TokenClass::String);
                    i += p + 3;
                    st = 0;
                }
                None => {
                    emit(i, n, TokenClass::String);
                    return 1;
                }
            }
            continue;
        }
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\r' | b',' => i += 1,
            b'#' => {
                emit(i, n, TokenClass::Comment);
                return st;
            }
            b'"' => {
                if line[i..].starts_with("\"\"\"") {
                    match memchr::memmem::find(&b[i + 3..], b"\"\"\"") {
                        Some(p) => {
                            emit(i, i + 3 + p + 3, TokenClass::String);
                            i += 3 + p + 3;
                        }
                        None => {
                            emit(i, n, TokenClass::String);
                            return 1;
                        }
                    }
                } else {
                    let s = i;
                    i += 1;
                    let mut closed = false;
                    while i < n {
                        match b[i] {
                            b'\\' => i += 2,
                            b'"' => {
                                i += 1;
                                closed = true;
                                break;
                            }
                            _ => i += 1,
                        }
                    }
                    i = i.min(n);
                    emit(
                        s,
                        i,
                        if closed {
                            TokenClass::String
                        } else {
                            TokenClass::Error
                        },
                    );
                }
            }
            b'{' | b'}' | b'(' | b')' | b'[' | b']' | b':' | b'=' | b'!' | b'|' | b'&' => {
                emit(i, i + 1, TokenClass::Punct);
                i += 1;
            }
            b'.' if line[i..].starts_with("...") => {
                emit(i, i + 3, TokenClass::Punct);
                i += 3;
            }
            b'$' | b'@' => {
                let s = i;
                i += 1;
                while i < n && is_ident_byte(b[i]) && b[i] != b'$' {
                    i += 1;
                }
                emit(
                    s,
                    i,
                    if c == b'$' {
                        TokenClass::Attr
                    } else {
                        TokenClass::Keyword
                    },
                );
            }
            b'-' | b'0'..=b'9' => {
                let s = i;
                i += 1;
                while i < n && matches!(b[i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                    i += 1;
                }
                emit(s, i, TokenClass::Number);
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let s = i;
                while i < n && is_ident_byte(b[i]) && b[i] != b'$' {
                    i += 1;
                }
                let w = &line[s..i];
                let mut j = i;
                while j < n && matches!(b[j], b' ' | b'\t') {
                    j += 1;
                }
                if matches!(w, "true" | "false" | "null") {
                    emit(s, i, TokenClass::Literal);
                } else if j < n && b[j] == b':' {
                    emit(s, i, TokenClass::Key);
                } else if GQL_KEYWORDS.contains(&w) {
                    emit(s, i, TokenClass::Keyword);
                }
            }
            _ => {
                let l = utf8_len(c);
                if c < 0x80 {
                    emit(i, i + 1, TokenClass::Error);
                }
                i += l;
            }
        }
    }
    st
}

// --------------------------------------------------------------- Python ---

const PY_KEYWORDS: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "case", "class", "continue", "def", "del",
    "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is",
    "lambda", "match", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with",
    "yield",
];

/// Python state: bits 0-1 the open triple-quoted string (1 double, 2 single
/// quotes), bit 2 that string is raw (backslashes do not escape).
const PY_TRIPLE_DQ: u32 = 1;
const PY_TRIPLE_SQ: u32 = 2;
const PY_RAW: u32 = 4;

fn is_py_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

fn is_py_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// End (exclusive) of the triple quote closing a string, scanning from `from`.
fn py_triple_end(b: &[u8], from: usize, q: u8, raw: bool) -> Option<usize> {
    let mut j = from;
    while j < b.len() {
        if b[j] == b'\\' && !raw {
            j += 2;
            continue;
        }
        if b[j] == q && b.get(j + 1) == Some(&q) && b.get(j + 2) == Some(&q) {
            return Some(j + 3);
        }
        j += 1;
    }
    None
}

/// String prefixes (`r`, `b`, `f`, `rb`, ...): `(raw, f-string)` when `w` is one.
fn py_prefix(w: &str) -> Option<(bool, bool)> {
    if w.len() > 2 {
        return None;
    }
    match w.to_ascii_lowercase().as_str() {
        "r" | "rb" | "br" => Some((true, false)),
        "u" | "b" => Some((false, false)),
        "f" => Some((false, true)),
        "rf" | "fr" => Some((true, true)),
        _ => None,
    }
}

/// YAML, line by line: `# comments`, `key:` keys, quoted strings, numbers and literals.
/// Block scalars and flow collections are shown as plain text (good enough for reading).
fn lex_yaml(line: &str, emit: Sink<'_>) {
    let b = line.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n && matches!(b[i], b' ' | b'\t') {
        i += 1;
    }
    // List markers.
    while i < n && b[i] == b'-' && (i + 1 == n || b[i + 1] == b' ') {
        emit(i, i + 1, TokenClass::Punct);
        i += 1;
        while i < n && b[i] == b' ' {
            i += 1;
        }
    }
    if i < n && b[i] == b'#' {
        emit(i, n, TokenClass::Comment);
        return;
    }
    // A plain or quoted key followed by `:`.
    let key_end = if i < n && (b[i] == b'"' || b[i] == b'\'') {
        let q = b[i];
        let mut j = i + 1;
        while j < n && b[j] != q {
            j += 1;
        }
        (j < n && b.get(j + 1) == Some(&b':')).then_some(j + 1)
    } else {
        let mut j = i;
        while j < n && b[j] != b':' && b[j] != b'#' {
            j += 1;
        }
        (j < n && b[j] == b':' && j > i && (j + 1 == n || b[j + 1] == b' ')).then_some(j)
    };
    if let Some(k) = key_end {
        emit(i, k, TokenClass::Key);
        emit(k, k + 1, TokenClass::Punct);
        i = k + 1;
    }
    while i < n && b[i] == b' ' {
        i += 1;
    }
    if i >= n {
        return;
    }
    // The value: a comment, a quoted string, or a scalar.
    let comment = line[i..]
        .find(" #")
        .map(|o| i + o + 1)
        .filter(|_| b[i] != b'"' && b[i] != b'\'');
    if b[i] == b'#' {
        emit(i, n, TokenClass::Comment);
        return;
    }
    if b[i] == b'"' || b[i] == b'\'' {
        let q = b[i];
        let mut j = i + 1;
        while j < n && b[j] != q {
            if q == b'"' && b[j] == b'\\' {
                j += 1;
            }
            j += 1;
        }
        let end = (j + 1).min(n);
        emit(i, end, TokenClass::String);
        if let Some(c) = line[end..].find('#') {
            emit(end + c, n, TokenClass::Comment);
        }
        return;
    }
    let end = comment.unwrap_or(n);
    let value = line[i..end].trim_end();
    let class = match value {
        "true" | "false" | "null" | "~" | "yes" | "no" | "True" | "False" | "Null" => {
            Some(TokenClass::Literal)
        }
        v if v.parse::<f64>().is_ok() => Some(TokenClass::Number),
        "|" | ">" | "|-" | ">-" | "|+" | ">+" => Some(TokenClass::Punct),
        _ => None,
    };
    if let Some(c) = class {
        emit(i, i + value.len(), c);
    }
    if let Some(c) = comment {
        emit(c, n, TokenClass::Comment);
    }
}

fn lex_py(line: &str, state: u32, emit: Sink<'_>) -> u32 {
    let b = line.as_bytes();
    let n = b.len();
    let mut i = 0;
    if state & 3 != 0 {
        let q = if state & 3 == PY_TRIPLE_DQ {
            b'"'
        } else {
            b'\''
        };
        match py_triple_end(b, 0, q, state & PY_RAW != 0) {
            Some(e) => {
                emit(0, e, TokenClass::String);
                i = e;
            }
            None => {
                if n > 0 {
                    emit(0, n, TokenClass::String);
                }
                return state;
            }
        }
    }
    // The name after `def` / `class` is shown as a definition.
    let mut defines = false;
    while i < n {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\r' => i += 1,
            b'#' => {
                emit(i, n, TokenClass::Comment);
                return 0;
            }
            b'@' if line[..i].trim().is_empty() => {
                let s = i;
                i += 1;
                while i < n && (is_py_ident(b[i]) || b[i] == b'.') {
                    i += 1;
                }
                emit(s, i, TokenClass::Attr);
            }
            b'"' | b'\'' => {
                let (end, st) = py_string(line, i, i, false, false, emit);
                if let Some(st) = st {
                    return st;
                }
                i = end;
                defines = false;
            }
            b'0'..=b'9' => {
                let s = i;
                i += 1;
                if c == b'0' && b.get(i).is_some_and(|x| b"xXoObB".contains(x)) {
                    i += 1;
                    while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                        i += 1;
                    }
                } else {
                    while i < n
                        && (b[i].is_ascii_digit()
                            || matches!(b[i], b'_' | b'.' | b'e' | b'E' | b'j' | b'J')
                            || (matches!(b[i], b'+' | b'-') && matches!(b[i - 1], b'e' | b'E')))
                    {
                        i += 1;
                    }
                }
                emit(s, i, TokenClass::Number);
                defines = false;
            }
            b'.' if b.get(i + 1).is_some_and(u8::is_ascii_digit) => {
                let s = i;
                i += 1;
                while i < n
                    && (b[i].is_ascii_digit() || matches!(b[i], b'_' | b'e' | b'E' | b'j' | b'J'))
                {
                    i += 1;
                }
                emit(s, i, TokenClass::Number);
            }
            c if is_py_ident_start(c) => {
                let s = i;
                while i < n && is_py_ident(b[i]) {
                    i += 1;
                }
                let w = &line[s..i];
                if i < n
                    && matches!(b[i], b'"' | b'\'')
                    && let Some((raw, fstr)) = py_prefix(w)
                {
                    let (end, st) = py_string(line, s, i, raw, fstr, emit);
                    if let Some(st) = st {
                        return st;
                    }
                    i = end;
                    defines = false;
                    continue;
                }
                if matches!(w, "True" | "False" | "None") {
                    emit(s, i, TokenClass::Literal);
                } else if PY_KEYWORDS.contains(&w) {
                    emit(s, i, TokenClass::Keyword);
                    defines = matches!(w, "def" | "class");
                    continue;
                } else if defines {
                    emit(s, i, TokenClass::Tag);
                } else if matches!(w, "rigel" | "pm" | "self") {
                    emit(s, i, TokenClass::Key);
                }
                defines = false;
            }
            _ => {
                emit(i, i + 1, TokenClass::Punct);
                i += 1;
                defines = false;
            }
        }
    }
    0
}

/// Lex a string literal starting at `s` (prefix included) whose opening quote
/// is at `q_at`. Returns its end and, when a triple-quoted string runs past
/// the line, the state to carry to the next line.
fn py_string(
    line: &str,
    s: usize,
    q_at: usize,
    raw: bool,
    fstr: bool,
    emit: Sink<'_>,
) -> (usize, Option<u32>) {
    let b = line.as_bytes();
    let n = b.len();
    let q = b[q_at];
    if b.get(q_at + 1) == Some(&q) && b.get(q_at + 2) == Some(&q) {
        return match py_triple_end(b, q_at + 3, q, raw) {
            Some(e) => {
                emit(s, e, TokenClass::String);
                (e, None)
            }
            None => {
                emit(s, n, TokenClass::String);
                let mut st = if q == b'"' {
                    PY_TRIPLE_DQ
                } else {
                    PY_TRIPLE_SQ
                };
                if raw {
                    st |= PY_RAW;
                }
                (n, Some(st))
            }
        };
    }
    let mut seg = s;
    let mut j = q_at + 1;
    while j < n {
        match b[j] {
            b'\\' => j += 2,
            x if x == q => {
                j += 1;
                emit(seg, j, TokenClass::String);
                return (j, None);
            }
            b'{' if fstr && b.get(j + 1) == Some(&b'{') => j += 2,
            b'{' if fstr => {
                if j > seg {
                    emit(seg, j, TokenClass::String);
                }
                emit(j, j + 1, TokenClass::Punct);
                // The replacement field runs to its matching `}`.
                let start = j + 1;
                let mut depth = 0usize;
                let mut k = start;
                let mut inner_q: Option<u8> = None;
                while k < n {
                    let ch = b[k];
                    match inner_q {
                        Some(iq) => {
                            if ch == iq {
                                inner_q = None;
                            }
                        }
                        None if ch == q => break,
                        None if ch == b'"' || ch == b'\'' => inner_q = Some(ch),
                        None if matches!(ch, b'{' | b'[' | b'(') => depth += 1,
                        None if matches!(ch, b'}' | b']' | b')') => {
                            if depth == 0 && ch == b'}' {
                                break;
                            }
                            depth = depth.saturating_sub(1);
                        }
                        None => {}
                    }
                    k += 1;
                }
                let mut shifted = |a: usize, e: usize, c: TokenClass| emit(a + start, e + start, c);
                lex_py(&line[start..k], 0, &mut shifted);
                if k < n && b[k] == b'}' {
                    emit(k, k + 1, TokenClass::Punct);
                    k += 1;
                }
                j = k;
                seg = k;
            }
            _ => j += 1,
        }
    }
    let j = j.min(n);
    if j > seg {
        emit(seg, j, TokenClass::String);
    }
    (j, None)
}
