//! JSONPath: "copy path" at a cursor, and filtering a JSON document.
//!
//! The filter parses the document into a span-carrying tree, so the result keeps
//! the exact source text (number text, escapes) of every matched value.
//! Supported syntax: `$`, `.name`, `['name']`, `[0]`, `[-1]`, `[a:b:c]`, `[*]`,
//! `.*`, `..name`, `..*`, unions `[0,2]` / `['a','b']`, filters
//! `[?(@.price < 10 && @.tags)]` with `== != < <= > >= =~`, `&& || !`, parentheses.

use super::buffer::Buffer;
use super::document::Document;
use super::format::{FormatError, line_col};

// ------------------------------------------------------------ path at cursor

enum Frame {
    Obj {
        key: Option<String>,
        expect_key: bool,
    },
    Arr {
        index: usize,
        has_content: bool,
    },
}

fn push_key(path: &mut String, k: &str) {
    let ident = !k.is_empty()
        && k.chars().enumerate().all(|(i, c)| {
            c == '_' || c == '$' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())
        });
    if ident {
        path.push('.');
        path.push_str(k);
    } else {
        path.push_str("['");
        for c in k.chars() {
            if c == '\'' || c == '\\' {
                path.push('\\');
            }
            path.push(c);
        }
        path.push_str("']");
    }
}

fn decode(raw_inner: &str) -> String {
    if !raw_inner.contains('\\') {
        return raw_inner.to_string();
    }
    serde_json::from_str::<String>(&format!("\"{raw_inner}\""))
        .unwrap_or_else(|_| raw_inner.to_string())
}

/// JSONPath of the value at char offset `cursor`. Scans from the document start, so
/// the cost is proportional to `cursor` (a user action, not per-keystroke).
pub fn path_at(buf: &Buffer, cursor: usize) -> String {
    let mut end = buf.char_to_byte(cursor.min(buf.len_chars()));
    // When the cursor sits inside a string, include the rest of it (a key resolves whole).
    let line = buf.char_to_line(cursor.min(buf.len_chars()));
    let ls = buf.line_start_byte(line);
    let head = buf.byte_slice_string(ls..end);
    let mut in_str = false;
    let mut esc = false;
    for b in head.bytes() {
        if esc {
            esc = false;
        } else if b == b'\\' {
            esc = true;
        } else if b == b'"' {
            in_str = !in_str;
        }
    }
    if in_str {
        let rest_end = buf.floor_boundary((end + 4096).min(buf.len_bytes()));
        let rest = buf.byte_slice_string(end..rest_end);
        let mut esc = false;
        for (i, b) in rest.bytes().enumerate() {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                end += i + 1;
                break;
            } else if b == b'\n' {
                break;
            }
        }
    }
    let text = buf.byte_slice_string(0..end);
    path_at_str(&text)
}

/// JSONPath for the position at the end of `text` (the document prefix up to the cursor).
pub fn path_at_str(text: &str) -> String {
    let b = text.as_bytes();
    let n = b.len();
    let mut stack: Vec<Frame> = Vec::new();
    let mut i = 0;
    // Pending partial key when the prefix ends inside a key string.
    let mut cursor_key: Option<String> = None;
    while i < n {
        match b[i] {
            b'{' => {
                mark_value(&mut stack);
                stack.push(Frame::Obj {
                    key: None,
                    expect_key: true,
                });
                i += 1;
            }
            b'[' => {
                mark_value(&mut stack);
                stack.push(Frame::Arr {
                    index: 0,
                    has_content: false,
                });
                i += 1;
            }
            b'}' | b']' => {
                stack.pop();
                i += 1;
            }
            b',' => {
                match stack.last_mut() {
                    Some(Frame::Obj { key, expect_key }) => {
                        *key = None;
                        *expect_key = true;
                    }
                    Some(Frame::Arr { index, has_content }) => {
                        *index += 1;
                        *has_content = false;
                    }
                    None => {}
                }
                i += 1;
            }
            b'"' => {
                let s = i + 1;
                let mut j = s;
                let mut closed = false;
                while j < n {
                    match b[j] {
                        b'\\' => j += 2,
                        b'"' => {
                            closed = true;
                            break;
                        }
                        _ => j += 1,
                    }
                }
                let inner = &text[s..j.min(n)];
                let is_key = matches!(
                    stack.last(),
                    Some(Frame::Obj {
                        expect_key: true,
                        ..
                    })
                );
                if is_key {
                    let k = decode(inner);
                    if closed {
                        if let Some(Frame::Obj { key, expect_key }) = stack.last_mut() {
                            *key = Some(k);
                            *expect_key = false;
                        }
                    } else {
                        cursor_key = Some(k);
                    }
                } else {
                    mark_value(&mut stack);
                }
                i = j + 1;
            }
            b' ' | b'\t' | b'\n' | b'\r' | b':' => i += 1,
            _ => {
                mark_value(&mut stack);
                i += 1;
            }
        }
    }
    let mut path = String::from("$");
    for f in &stack {
        match f {
            Frame::Obj { key: Some(k), .. } => push_key(&mut path, k),
            Frame::Obj { key: None, .. } => {}
            Frame::Arr { index, has_content } => {
                if *has_content {
                    path.push_str(&format!("[{index}]"));
                }
            }
        }
    }
    if let Some(k) = cursor_key {
        push_key(&mut path, &k);
    }
    path
}

fn mark_value(stack: &mut [Frame]) {
    if let Some(Frame::Arr { has_content, .. }) = stack.last_mut() {
        *has_content = true;
    }
}

// ------------------------------------------------------------------ JSON tree

enum V<'a> {
    Null,
    Bool(bool),
    Num(&'a str),
    /// Raw inner text (between the quotes, escapes intact).
    Str(&'a str),
    Arr(Vec<Node<'a>>),
    Obj(Vec<(&'a str, Node<'a>)>),
}

struct Node<'a> {
    raw: &'a str,
    v: V<'a>,
}

struct P<'a> {
    t: &'a str,
    b: &'a [u8],
    i: usize,
}

fn perr(t: &str, at: usize, m: &str) -> FormatError {
    let (line, column) = line_col(t, at);
    FormatError {
        line,
        column,
        message: m.into(),
    }
}

impl<'a> P<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn string(&mut self) -> Result<&'a str, FormatError> {
        let start = self.i;
        self.i += 1;
        loop {
            match memchr::memchr2(b'"', b'\\', &self.b[self.i..]) {
                Some(p) => {
                    self.i += p;
                    if self.b[self.i] == b'"' {
                        self.i += 1;
                        return Ok(&self.t[start + 1..self.i - 1]);
                    }
                    self.i += 2;
                }
                None => return Err(perr(self.t, start, "unterminated string")),
            }
        }
    }

    fn value(&mut self, depth: usize) -> Result<Node<'a>, FormatError> {
        if depth > 512 {
            return Err(perr(self.t, self.i, "nesting too deep"));
        }
        self.ws();
        let start = self.i;
        let Some(&c) = self.b.get(self.i) else {
            return Err(perr(self.t, self.i, "unexpected end of input"));
        };
        let v = match c {
            b'{' => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                } else {
                    loop {
                        self.ws();
                        if self.b.get(self.i) != Some(&b'"') {
                            return Err(perr(self.t, self.i, "expected object key"));
                        }
                        let k = self.string()?;
                        self.ws();
                        if self.b.get(self.i) != Some(&b':') {
                            return Err(perr(self.t, self.i, "expected ':'"));
                        }
                        self.i += 1;
                        let v = self.value(depth + 1)?;
                        items.push((k, v));
                        self.ws();
                        match self.b.get(self.i) {
                            Some(b',') => self.i += 1,
                            Some(b'}') => {
                                self.i += 1;
                                break;
                            }
                            _ => return Err(perr(self.t, self.i, "expected ',' or '}'")),
                        }
                    }
                }
                V::Obj(items)
            }
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                } else {
                    loop {
                        items.push(self.value(depth + 1)?);
                        self.ws();
                        match self.b.get(self.i) {
                            Some(b',') => self.i += 1,
                            Some(b']') => {
                                self.i += 1;
                                break;
                            }
                            _ => return Err(perr(self.t, self.i, "expected ',' or ']'")),
                        }
                    }
                }
                V::Arr(items)
            }
            b'"' => V::Str(self.string()?),
            _ => {
                while self.i < self.b.len()
                    && !matches!(
                        self.b[self.i],
                        b' ' | b'\t' | b'\n' | b'\r' | b',' | b']' | b'}'
                    )
                {
                    self.i += 1;
                }
                let a = &self.t[start..self.i];
                match a {
                    "true" => V::Bool(true),
                    "false" => V::Bool(false),
                    "null" => V::Null,
                    _ if a.parse::<f64>().is_ok() && !a.is_empty() => V::Num(a),
                    _ => return Err(perr(self.t, start, "invalid value")),
                }
            }
        };
        Ok(Node {
            raw: &self.t[start..self.i],
            v,
        })
    }
}

// --------------------------------------------------------------- path syntax

#[derive(Debug, Clone)]
enum Sel {
    Name(String),
    Index(i64),
    Slice(Option<i64>, Option<i64>, Option<i64>),
    Wild,
    Filter(Box<Expr>),
}

#[derive(Debug, Clone)]
enum Seg {
    Child(Vec<Sel>),
    Desc(Vec<Sel>),
}

#[derive(Debug, Clone)]
enum Lit {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
}

#[derive(Debug, Clone)]
enum Operand {
    Lit(Lit),
    Path { root: bool, segs: Vec<Seg> },
    Regex(String, bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Match,
}

#[derive(Debug, Clone)]
enum Expr {
    Or(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Cmp(Operand, Op, Operand),
    Exists(Operand),
}

struct PP<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
}

fn qerr(path: &str, at: usize, m: impl Into<String>) -> FormatError {
    FormatError {
        line: 1,
        column: path[..at.min(path.len())].chars().count() + 1,
        message: m.into(),
    }
}

impl<'a> PP<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i] == b' ' {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn segments(&mut self) -> Result<Vec<Seg>, FormatError> {
        let mut segs = Vec::new();
        loop {
            match self.peek() {
                Some(b'.') => {
                    self.i += 1;
                    if self.eat(b'.') {
                        let sels = if self.peek() == Some(b'[') {
                            self.bracket()?
                        } else {
                            vec![self.dot_name()?]
                        };
                        segs.push(Seg::Desc(sels));
                    } else {
                        segs.push(Seg::Child(vec![self.dot_name()?]));
                    }
                }
                Some(b'[') => segs.push(Seg::Child(self.bracket()?)),
                _ => break,
            }
        }
        Ok(segs)
    }

    fn dot_name(&mut self) -> Result<Sel, FormatError> {
        if self.eat(b'*') {
            return Ok(Sel::Wild);
        }
        let s = self.i;
        while self.i < self.b.len()
            && (self.b[self.i].is_ascii_alphanumeric()
                || matches!(self.b[self.i], b'_' | b'-' | b'$')
                || self.b[self.i] >= 0x80)
        {
            self.i += 1;
        }
        if s == self.i {
            return Err(qerr(self.s, self.i, "expected a name after '.'"));
        }
        Ok(Sel::Name(self.s[s..self.i].to_string()))
    }

    fn quoted(&mut self) -> Result<String, FormatError> {
        let q = self.b[self.i];
        let start = self.i;
        self.i += 1;
        let mut out = String::new();
        while let Some(c) = self.s[self.i..].chars().next() {
            self.i += c.len_utf8();
            if c as u32 == q as u32 {
                return Ok(out);
            }
            if c == '\\' {
                if let Some(n) = self.s[self.i..].chars().next() {
                    self.i += n.len_utf8();
                    out.push(match n {
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    });
                }
            } else {
                out.push(c);
            }
        }
        Err(qerr(self.s, start, "unterminated string"))
    }

    fn int(&mut self) -> Option<i64> {
        let s = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        let d = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        if d == self.i {
            self.i = s;
            return None;
        }
        self.s[s..self.i].parse().ok()
    }

    fn bracket(&mut self) -> Result<Vec<Sel>, FormatError> {
        self.i += 1; // [
        let mut sels = Vec::new();
        loop {
            self.ws();
            match self.peek() {
                Some(b'*') => {
                    self.i += 1;
                    sels.push(Sel::Wild);
                }
                Some(b'\'' | b'"') => sels.push(Sel::Name(self.quoted()?)),
                Some(b'?') => {
                    self.i += 1;
                    self.ws();
                    let e = self.or_expr()?;
                    sels.push(Sel::Filter(Box::new(e)));
                }
                _ => {
                    let a = self.int();
                    self.ws();
                    if self.eat(b':') {
                        self.ws();
                        let b2 = self.int();
                        self.ws();
                        let step = if self.eat(b':') {
                            self.ws();
                            self.int()
                        } else {
                            None
                        };
                        sels.push(Sel::Slice(a, b2, step));
                    } else if let Some(a) = a {
                        sels.push(Sel::Index(a));
                    } else {
                        return Err(qerr(self.s, self.i, "invalid selector"));
                    }
                }
            }
            self.ws();
            if self.eat(b',') {
                continue;
            }
            if self.eat(b']') {
                return Ok(sels);
            }
            return Err(qerr(self.s, self.i, "expected ',' or ']'"));
        }
    }

    fn or_expr(&mut self) -> Result<Expr, FormatError> {
        let mut l = self.and_expr()?;
        loop {
            self.ws();
            if self.s[self.i..].starts_with("||") {
                self.i += 2;
                let r = self.and_expr()?;
                l = Expr::Or(Box::new(l), Box::new(r));
            } else {
                return Ok(l);
            }
        }
    }

    fn and_expr(&mut self) -> Result<Expr, FormatError> {
        let mut l = self.unary()?;
        loop {
            self.ws();
            if self.s[self.i..].starts_with("&&") {
                self.i += 2;
                let r = self.unary()?;
                l = Expr::And(Box::new(l), Box::new(r));
            } else {
                return Ok(l);
            }
        }
    }

    fn unary(&mut self) -> Result<Expr, FormatError> {
        self.ws();
        if self.peek() == Some(b'!') && self.b.get(self.i + 1) != Some(&b'=') {
            self.i += 1;
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        if self.peek() == Some(b'(') {
            self.i += 1;
            let e = self.or_expr()?;
            self.ws();
            if !self.eat(b')') {
                return Err(qerr(self.s, self.i, "expected ')'"));
            }
            return Ok(e);
        }
        let l = self.operand()?;
        self.ws();
        let rest = &self.s[self.i..];
        let op = if rest.starts_with("==") {
            Some((Op::Eq, 2))
        } else if rest.starts_with("!=") {
            Some((Op::Ne, 2))
        } else if rest.starts_with("<=") {
            Some((Op::Le, 2))
        } else if rest.starts_with(">=") {
            Some((Op::Ge, 2))
        } else if rest.starts_with("=~") {
            Some((Op::Match, 2))
        } else if rest.starts_with('<') {
            Some((Op::Lt, 1))
        } else if rest.starts_with('>') {
            Some((Op::Gt, 1))
        } else {
            None
        };
        match op {
            Some((op, n)) => {
                self.i += n;
                self.ws();
                let r = self.operand()?;
                Ok(Expr::Cmp(l, op, r))
            }
            None => Ok(Expr::Exists(l)),
        }
    }

    fn operand(&mut self) -> Result<Operand, FormatError> {
        self.ws();
        match self.peek() {
            Some(b'@') | Some(b'$') => {
                let root = self.b[self.i] == b'$';
                self.i += 1;
                Ok(Operand::Path {
                    root,
                    segs: self.segments()?,
                })
            }
            Some(b'\'' | b'"') => Ok(Operand::Lit(Lit::Str(self.quoted()?))),
            Some(b'/') => {
                let s = self.i + 1;
                let mut j = s;
                while j < self.b.len() && self.b[j] != b'/' {
                    if self.b[j] == b'\\' {
                        j += 1;
                    }
                    j += 1;
                }
                if j >= self.b.len() {
                    return Err(qerr(self.s, self.i, "unterminated regex"));
                }
                let pat = self.s[s..j].to_string();
                self.i = j + 1;
                let ci = if self.peek() == Some(b'i') {
                    self.i += 1;
                    true
                } else {
                    false
                };
                Ok(Operand::Regex(pat, ci))
            }
            Some(c) if c == b'-' || c.is_ascii_digit() => {
                let s = self.i;
                self.i += 1;
                while self.peek().is_some_and(|c| {
                    c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-')
                }) {
                    self.i += 1;
                }
                self.s[s..self.i]
                    .parse()
                    .map(|f| Operand::Lit(Lit::Num(f)))
                    .map_err(|_| qerr(self.s, s, "invalid number"))
            }
            _ => {
                let rest = &self.s[self.i..];
                for (w, l) in [
                    ("true", Lit::Bool(true)),
                    ("false", Lit::Bool(false)),
                    ("null", Lit::Null),
                ] {
                    if rest.starts_with(w) {
                        self.i += w.len();
                        return Ok(Operand::Lit(l));
                    }
                }
                Err(qerr(self.s, self.i, "expected a value"))
            }
        }
    }
}

fn parse_path(path: &str) -> Result<Vec<Seg>, FormatError> {
    let mut p = PP {
        s: path,
        b: path.as_bytes(),
        i: 0,
    };
    p.ws();
    let mut segs = Vec::new();
    if p.peek() == Some(b'$') {
        p.i += 1;
    } else if p.peek().is_some_and(|c| c != b'.' && c != b'[') {
        segs.push(Seg::Child(vec![p.dot_name()?]));
    }
    segs.extend(p.segments()?);
    p.ws();
    if p.i < path.len() {
        return Err(qerr(path, p.i, "unexpected trailing characters"));
    }
    Ok(segs)
}

// ---------------------------------------------------------------- evaluation

fn key_eq(raw: &str, name: &str) -> bool {
    if raw.contains('\\') {
        decode(raw) == name
    } else {
        raw == name
    }
}

fn children<'a, 'n>(n: &'n Node<'a>) -> Vec<&'n Node<'a>> {
    match &n.v {
        V::Arr(a) => a.iter().collect(),
        V::Obj(o) => o.iter().map(|(_, v)| v).collect(),
        _ => Vec::new(),
    }
}

fn descend<'a, 'n>(n: &'n Node<'a>, out: &mut Vec<&'n Node<'a>>) {
    out.push(n);
    match &n.v {
        V::Arr(a) => a.iter().for_each(|c| descend(c, out)),
        V::Obj(o) => o.iter().for_each(|(_, c)| descend(c, out)),
        _ => {}
    }
}

fn norm(i: i64, len: i64) -> i64 {
    if i < 0 { len + i } else { i }
}

fn select<'a, 'n>(
    n: &'n Node<'a>,
    sel: &Sel,
    root: &'n Node<'a>,
    out: &mut Vec<&'n Node<'a>>,
) -> Result<(), FormatError> {
    match sel {
        Sel::Name(name) => {
            if let V::Obj(o) = &n.v {
                for (k, v) in o {
                    if key_eq(k, name) {
                        out.push(v);
                    }
                }
            }
        }
        Sel::Index(i) => {
            if let V::Arr(a) = &n.v {
                let i = norm(*i, a.len() as i64);
                if i >= 0 && (i as usize) < a.len() {
                    out.push(&a[i as usize]);
                }
            }
        }
        Sel::Slice(a, b, s) => {
            if let V::Arr(arr) = &n.v {
                let len = arr.len() as i64;
                let step = s.unwrap_or(1);
                if step == 0 {
                    return Ok(());
                }
                if step > 0 {
                    let lo = norm(a.unwrap_or(0), len).clamp(0, len);
                    let hi = norm(b.unwrap_or(len), len).clamp(0, len);
                    let mut i = lo;
                    while i < hi {
                        out.push(&arr[i as usize]);
                        i += step;
                    }
                } else {
                    let lo = norm(a.unwrap_or(len - 1), len).clamp(-1, len - 1);
                    let hi = match b {
                        Some(b) => norm(*b, len).clamp(-1, len - 1),
                        None => -1,
                    };
                    let mut i = lo;
                    while i > hi {
                        out.push(&arr[i as usize]);
                        i += step;
                    }
                }
            }
        }
        Sel::Wild => out.extend(children(n)),
        Sel::Filter(e) => {
            for c in children(n) {
                if truthy(e, c, root)? {
                    out.push(c);
                }
            }
        }
    }
    Ok(())
}

fn eval_segs<'a, 'n>(
    start: Vec<&'n Node<'a>>,
    segs: &[Seg],
    root: &'n Node<'a>,
) -> Result<Vec<&'n Node<'a>>, FormatError> {
    let mut cur = start;
    for seg in segs {
        let mut next = Vec::new();
        match seg {
            Seg::Child(sels) => {
                for n in &cur {
                    for s in sels {
                        select(n, s, root, &mut next)?;
                    }
                }
            }
            Seg::Desc(sels) => {
                for n in &cur {
                    let mut all = Vec::new();
                    descend(n, &mut all);
                    for d in all {
                        for s in sels {
                            select(d, s, root, &mut next)?;
                        }
                    }
                }
            }
        }
        cur = next;
    }
    Ok(cur)
}

fn truthy<'a, 'n>(e: &Expr, at: &'n Node<'a>, root: &'n Node<'a>) -> Result<bool, FormatError> {
    Ok(match e {
        Expr::Or(a, b) => truthy(a, at, root)? || truthy(b, at, root)?,
        Expr::And(a, b) => truthy(a, at, root)? && truthy(b, at, root)?,
        Expr::Not(a) => !truthy(a, at, root)?,
        Expr::Exists(o) => match o {
            Operand::Path { root: r, segs } => {
                !eval_segs(vec![if *r { root } else { at }], segs, root)?.is_empty()
            }
            Operand::Lit(Lit::Bool(b)) => *b,
            _ => true,
        },
        Expr::Cmp(l, op, r) => {
            let lv = operand_values(l, at, root)?;
            let rv = operand_values(r, at, root)?;
            // Existential comparison over singular values.
            lv.iter().any(|x| rv.iter().any(|y| compare(x, *op, y)))
        }
    })
}

/// Resolved operands: JSON nodes become comparable scalars.
enum Scalar {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Other(String),
    Re(String, bool),
}

fn operand_values<'a, 'n>(
    o: &Operand,
    at: &'n Node<'a>,
    root: &'n Node<'a>,
) -> Result<Vec<Scalar>, FormatError> {
    Ok(match o {
        Operand::Lit(Lit::Null) => vec![Scalar::Null],
        Operand::Lit(Lit::Bool(b)) => vec![Scalar::Bool(*b)],
        Operand::Lit(Lit::Num(n)) => vec![Scalar::Num(*n)],
        Operand::Lit(Lit::Str(s)) => vec![Scalar::Str(s.clone())],
        Operand::Regex(p, ci) => vec![Scalar::Re(p.clone(), *ci)],
        Operand::Path { root: r, segs } => eval_segs(vec![if *r { root } else { at }], segs, root)?
            .into_iter()
            .map(|n| match &n.v {
                V::Null => Scalar::Null,
                V::Bool(b) => Scalar::Bool(*b),
                V::Num(s) => Scalar::Num(s.parse().unwrap_or(f64::NAN)),
                V::Str(s) => Scalar::Str(decode(s)),
                _ => Scalar::Other(n.raw.to_string()),
            })
            .collect(),
    })
}

fn compare(a: &Scalar, op: Op, b: &Scalar) -> bool {
    use Scalar::*;
    if op == Op::Match {
        return match (a, b) {
            (Str(s), Re(p, ci)) => regex::RegexBuilder::new(p)
                .case_insensitive(*ci)
                .build()
                .is_ok_and(|r| r.is_match(s)),
            _ => false,
        };
    }
    let ord = match (a, b) {
        (Num(x), Num(y)) => x.partial_cmp(y),
        (Str(x), Str(y)) => Some(x.cmp(y)),
        (Bool(x), Bool(y)) => Some(x.cmp(y)),
        (Null, Null) => Some(std::cmp::Ordering::Equal),
        (Other(x), Other(y)) if matches!(op, Op::Eq | Op::Ne) => Some(x.cmp(y)),
        _ => None,
    };
    match (op, ord) {
        (Op::Eq, Some(o)) => o.is_eq(),
        (Op::Ne, Some(o)) => o.is_ne(),
        (Op::Ne, None) => true,
        (Op::Lt, Some(o)) => o.is_lt(),
        (Op::Le, Some(o)) => o.is_le(),
        (Op::Gt, Some(o)) => o.is_gt(),
        (Op::Ge, Some(o)) => o.is_ge(),
        _ => false,
    }
}

/// Result of a JSONPath query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonPathOutput {
    /// JSON array text of the matched values (source text preserved).
    pub text: String,
    /// Number of matches.
    pub count: usize,
}

/// Run `path` over `text`; matches keep their exact source text.
pub fn filter(text: &str, path: &str) -> Result<JsonPathOutput, FormatError> {
    let segs = parse_path(path)?;
    let mut p = P {
        t: text,
        b: text.as_bytes(),
        i: 0,
    };
    let root = p.value(0)?;
    p.ws();
    if p.i < text.len() {
        return Err(perr(text, p.i, "unexpected trailing content"));
    }
    let hits = eval_segs(vec![&root], &segs, &root)?;
    let mut out = String::with_capacity(2 + hits.iter().map(|h| h.raw.len() + 4).sum::<usize>());
    if hits.is_empty() {
        out.push_str("[]");
    } else {
        out.push_str("[\n");
        for (i, h) in hits.iter().enumerate() {
            out.push_str("  ");
            out.push_str(h.raw);
            if i + 1 < hits.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push(']');
    }
    Ok(JsonPathOutput {
        text: out,
        count: hits.len(),
    })
}

/// Filter a buffer and return a new read-only [`Document`] with the result.
pub fn filter_document(buf: &Buffer, path: &str) -> Result<Document, FormatError> {
    let text = buf.to_text();
    let out = filter(&text, path)?;
    Ok(Document::read_only(&out.text))
}
