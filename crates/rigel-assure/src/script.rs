//! A small, deterministic reader of test scripts (Python and JavaScript): it finds the
//! `pm.test` blocks, the checks inside them (`assert ...`, `pm.expect(...)`,
//! `pm.response.to.have.status(...)`) and the values they save, and turns the checks it
//! recognises into plain English. Anything else is reported as custom logic. It never runs
//! code and never guesses: a check is either recognised exactly or flagged for review.

use std::collections::HashMap;

use rigel_model::ScriptLang;

/// A change to one line of a script: replace `len` bytes at `col` with `with`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flip {
    /// Line index (0-based) in the script.
    pub line: usize,
    /// Byte offset in that line.
    pub col: usize,
    /// Bytes replaced.
    pub len: usize,
    /// The replacement text (a different expected value).
    pub with: String,
    /// The expected value as written.
    pub was: String,
}

impl Flip {
    /// `code` with this flip applied (`None` when the line no longer matches).
    pub fn apply(&self, code: &str) -> Option<String> {
        let mut out = String::with_capacity(code.len() + 8);
        let mut found = false;
        for (i, l) in code.split_inclusive('\n').enumerate() {
            if i == self.line {
                let end = self.col.checked_add(self.len)?;
                let head = l.get(..self.col)?;
                let tail = l.get(end..)?;
                out.push_str(head);
                out.push_str(&self.with);
                out.push_str(tail);
                found = true;
            } else {
                out.push_str(l);
            }
        }
        found.then_some(out)
    }
}

/// What one statement of a test does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    /// A recognised check, in plain English.
    Check {
        /// The check, e.g. `HTTP status is 201`.
        text: String,
        /// The check passes whatever the system does (`assert True`).
        always_passes: bool,
        /// How to change its expected value (prove).
        flip: Option<Flip>,
    },
    /// A value saved for later steps.
    Save {
        /// Variable name.
        var: String,
        /// Where it comes from, in plain English.
        from: String,
    },
    /// Code that can fail the test but is not recognised (`raise`, an unusual assert).
    Custom,
    /// The pre-request script starts listening on a message source.
    Listen(String),
}

/// One `pm.test` (or the script's top-level code, `name == None`).
#[derive(Debug, Clone, Default)]
pub struct TestInfo {
    /// The `pm.test` name.
    pub name: Option<String>,
    /// What its statements do, in order.
    pub findings: Vec<Finding>,
    /// It has code (other than blank lines and comments).
    pub has_code: bool,
}

impl TestInfo {
    /// Recognised checks.
    pub fn checks(&self) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(|f| matches!(f, Finding::Check { .. }))
    }

    /// Code that can fail the test without being recognised.
    pub fn has_custom(&self) -> bool {
        self.findings.iter().any(|f| matches!(f, Finding::Custom))
    }
}

/// A run of source lines: `(line index, byte offset of `text` in that line, text)`.
type Lines<'a> = Vec<(usize, usize, &'a str)>;

/// Read a script into tests and their findings. The first entry is the top-level code.
/// `rigel.` and its Postman alias `pm.` are read alike (the reader works on the `pm.`
/// spelling; flip positions are mapped back to `code` as written).
pub fn analyze(code: &str, lang: ScriptLang) -> Vec<TestInfo> {
    let (text, at) = rigel_script::api_name::to_pm_at(code, lang == ScriptLang::Python);
    let mut tests = analyze_pm(&text, lang);
    if !at.is_empty() {
        let starts = line_starts(code);
        for t in &mut tests {
            for f in &mut t.findings {
                if let Finding::Check {
                    flip: Some(flip), ..
                } = f
                {
                    flip.col = original_col(&starts, &at, flip.line, flip.col);
                }
            }
        }
    }
    tests
}

/// Column `col` of line `line` in the `pm.` spelling, as a column of the original text
/// whose `rigel.` rewrites start at the byte offsets `at` (each made the text 3 bytes
/// shorter).
fn original_col(starts: &[usize], at: &[usize], line: usize, col: usize) -> usize {
    let (Some(&start), end) = (starts.get(line), starts.get(line + 1)) else {
        return col;
    };
    let mut before = 0;
    for &a in at
        .iter()
        .filter(|&&a| a >= start && end.is_none_or(|&e| a < e))
    {
        // Where this rewrite starts in the rewritten line.
        if a - start - 3 * before >= col {
            break;
        }
        before += 1;
    }
    col + 3 * before
}

fn analyze_pm(code: &str, lang: ScriptLang) -> Vec<TestInfo> {
    let blocks = match lang {
        ScriptLang::Python => py_blocks(code),
        _ => js_blocks(code),
    };
    blocks
        .into_iter()
        .map(|(name, lines)| {
            let mut info = TestInfo {
                name,
                ..Default::default()
            };
            let mut assigns: HashMap<String, String> = HashMap::new();
            for (no, col, text) in lines {
                let t = strip_comment(text, lang);
                let trimmed = t.trim();
                if trimmed.is_empty() {
                    continue;
                }
                info.has_code = true;
                statement(
                    no,
                    col,
                    text,
                    trimmed,
                    lang,
                    &mut assigns,
                    &mut info.findings,
                );
            }
            info
        })
        .collect()
}

// ------------------------------------------------------------------ blocks

fn indent(l: &str) -> usize {
    l.len() - l.trim_start().len()
}

/// Python: top-level code, then one block per `pm.test` (decorated function or
/// `pm.test("name", fn)` with `fn` defined in the script, or a lambda).
fn py_blocks(code: &str) -> Vec<(Option<String>, Lines<'_>)> {
    let lines: Vec<&str> = code.lines().collect();
    // Function bodies: name -> line range.
    let mut defs: HashMap<&str, (usize, usize)> = HashMap::new();
    let mut in_def = vec![false; lines.len()];
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim_start();
        let def = t
            .strip_prefix("async def ")
            .or_else(|| t.strip_prefix("def "));
        if let Some(rest) = def {
            let name = rest.split('(').next().unwrap_or("").trim();
            let ind = indent(lines[i]);
            let mut j = i + 1;
            while j < lines.len() && (lines[j].trim().is_empty() || indent(lines[j]) > ind) {
                j += 1;
            }
            // Trailing blank lines are not part of the body.
            let mut end = j;
            while end > i + 1 && lines[end - 1].trim().is_empty() {
                end -= 1;
            }
            if ind == 0 {
                defs.insert(name, (i + 1, end));
            }
            for f in in_def.iter_mut().take(end).skip(i) {
                *f = true;
            }
            i = end.max(i + 1);
        } else {
            i += 1;
        }
    }
    let range = |r: (usize, usize)| -> Lines<'_> { (r.0..r.1).map(|k| (k, 0, lines[k])).collect() };
    let mut top: Lines<'_> = Vec::new();
    let mut tests: Vec<(Option<String>, Lines<'_>)> = Vec::new();
    let mut k = 0;
    while k < lines.len() {
        let l = lines[k];
        let t = l.trim();
        if in_def[k] && indent(l) > 0 {
            k += 1;
            continue;
        }
        if let Some(rest) = t.strip_prefix("@pm.test(") {
            let name = first_string(rest).map(str::to_owned);
            // The decorated function follows (possibly after other decorators).
            let mut j = k + 1;
            while j < lines.len() && lines[j].trim().starts_with('@') {
                j += 1;
            }
            let fname = lines.get(j).and_then(|d| {
                let d = d.trim_start();
                d.strip_prefix("async def ")
                    .or_else(|| d.strip_prefix("def "))
                    .map(|r| r.split('(').next().unwrap_or("").trim())
            });
            let body = fname.and_then(|f| defs.get(f).copied());
            tests.push((name, body.map(range).unwrap_or_default()));
            k = j + 1;
            continue;
        }
        if t.starts_with("def ") || t.starts_with("async def ") {
            k += 1;
            continue;
        }
        if let Some(pos) = t.find("pm.test(") {
            let after = &t[pos + "pm.test(".len()..];
            let name = first_string(after).map(str::to_owned);
            let rest = after.find(',').map(|c| after[c + 1..].trim()).unwrap_or("");
            if let Some(lambda) = rest.strip_prefix("lambda") {
                let expr = lambda
                    .trim_start_matches(|c: char| c != ':')
                    .trim_start_matches(':')
                    .trim()
                    .trim_end_matches(')')
                    .trim();
                let col = l.find(expr).unwrap_or(0);
                let full = l.get(col..col + expr.len()).unwrap_or(expr);
                tests.push((name, vec![(k, col, full)]));
            } else {
                let fname = rest.trim_end_matches(')').trim();
                let body = defs.get(fname).copied();
                tests.push((name, body.map(range).unwrap_or_default()));
            }
            k += 1;
            continue;
        }
        top.push((k, 0, l));
        k += 1;
    }
    let mut out = vec![(None, top)];
    out.extend(tests);
    out
}

/// JavaScript: one block per `pm.test("name", function () { ... })` / arrow function;
/// everything outside is top-level code.
fn js_blocks(code: &str) -> Vec<(Option<String>, Lines<'_>)> {
    let starts: Vec<usize> = line_starts(code);
    let mut tests: Vec<(Option<String>, Lines<'_>)> = Vec::new();
    let mut taken: Vec<(usize, usize)> = Vec::new();
    let mut from = 0;
    while let Some(p) = code[from..].find("pm.test(") {
        let at = from + p;
        let args = at + "pm.test(".len();
        let name = first_string(&code[args..]).map(str::to_owned);
        // The function body: the first `{` after `=>` or `function`, else an arrow expression.
        let Some(close_call) = matching(code, args - 1, b'(', b')') else {
            break;
        };
        let call = &code[args..close_call];
        let body_range = call
            .find("=>")
            .map(|a| args + a + 2)
            .or_else(|| call.find("function").map(|f| args + f))
            .and_then(|s| {
                let rest = &code[s..close_call];
                let ws = rest.len() - rest.trim_start().len();
                if rest.trim_start().starts_with('{') || call.contains("function") {
                    let open = s + rest.find('{')?;
                    let close = matching(code, open, b'{', b'}')?;
                    Some((open + 1, close))
                } else {
                    // `() => pm.expect(...)...`: the expression up to the call's end.
                    Some((s + ws, close_call))
                }
            });
        if let Some((s, e)) = body_range {
            tests.push((name, span_lines(code, &starts, s, e)));
            taken.push((at, close_call + 1));
        } else {
            tests.push((name, Vec::new()));
            taken.push((at, close_call + 1));
        }
        from = close_call + 1;
    }
    // Top level: everything outside the test calls.
    let mut top: Lines<'_> = Vec::new();
    let mut pos = 0;
    for (s, e) in &taken {
        top.extend(span_lines(code, &starts, pos, *s));
        pos = *e;
    }
    top.extend(span_lines(code, &starts, pos, code.len()));
    let mut out = vec![(None, top)];
    out.extend(tests);
    out
}

fn line_starts(code: &str) -> Vec<usize> {
    let mut v = vec![0];
    v.extend(code.match_indices('\n').map(|(i, _)| i + 1));
    v
}

/// Lines of `code[s..e]` with their line index and column.
fn span_lines<'a>(code: &'a str, starts: &[usize], s: usize, e: usize) -> Lines<'a> {
    let mut out = Vec::new();
    if s >= e {
        return out;
    }
    let first = starts.partition_point(|&x| x <= s).saturating_sub(1);
    for (no, &ls) in starts.iter().enumerate().skip(first) {
        if ls >= e {
            break;
        }
        let le = starts.get(no + 1).map_or(code.len(), |n| n - 1);
        let a = ls.max(s);
        let b = le.min(e);
        if a < b
            && let Some(t) = code.get(a..b)
        {
            out.push((no, a - ls, t));
        }
    }
    out
}

/// Index of the bracket closing the one at `open` (strings skipped).
fn matching(code: &str, open: usize, o: u8, c: u8) -> Option<usize> {
    let b = code.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let ch = b[i];
        if let Some(q) = quote {
            if ch == b'\\' {
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
        } else if ch == b'"' || ch == b'\'' || ch == b'`' {
            quote = Some(ch);
        } else if ch == o {
            depth += 1;
        } else if ch == c {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// The first string literal's content in `s`.
pub(crate) fn first_string(s: &str) -> Option<&str> {
    let start = s.find(['"', '\''])?;
    let q = s.as_bytes()[start];
    let rest = &s[start + 1..];
    let mut prev_backslash = false;
    for (i, ch) in rest.bytes().enumerate() {
        if ch == q && !prev_backslash {
            return Some(&rest[..i]);
        }
        prev_backslash = ch == b'\\' && !prev_backslash;
    }
    None
}

fn strip_comment(l: &str, lang: ScriptLang) -> &str {
    let marker = if lang == ScriptLang::Python {
        "#"
    } else {
        "//"
    };
    let mut quote: Option<char> = None;
    let mut prev = '\0';
    for (i, ch) in l.char_indices() {
        match quote {
            Some(q) if ch == q && prev != '\\' => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' || ch == '`' => quote = Some(ch),
            None if l[i..].starts_with(marker) => return &l[..i],
            None => {}
        }
        prev = ch;
    }
    l
}

// ------------------------------------------------------------------ statements

#[allow(clippy::too_many_arguments)]
fn statement(
    no: usize,
    col: usize,
    full: &str,
    t: &str,
    lang: ScriptLang,
    assigns: &mut HashMap<String, String>,
    out: &mut Vec<Finding>,
) {
    let t = t.trim_end_matches(';').trim();
    // Column of a subslice of `full` in the script line.
    let at = |s: &str| col + (s.as_ptr() as usize).saturating_sub(full.as_ptr() as usize);
    if let Some(src) = t
        .strip_prefix("pm.messages.listen(")
        .and_then(|r| first_string(r))
    {
        out.push(Finding::Listen(src.to_owned()));
        return;
    }
    if let Some(f) = save(t, assigns) {
        out.push(f);
        return;
    }
    let raises =
        |w: &str| t.starts_with(w) || t.contains(&format!(" {w}")) || t.contains(&format!(":{w}"));
    if raises("raise ") || t == "raise" || raises("throw ") || t.contains("fail(") {
        out.push(Finding::Custom);
        return;
    }
    if lang == ScriptLang::Python
        && let Some(expr) = t.strip_prefix("assert ")
    {
        let cond = split_top(expr, ",")
            .into_iter()
            .next()
            .unwrap_or(expr)
            .trim();
        match describe_cond(cond, assigns) {
            Some(checks) => {
                for (text, always, lit) in checks {
                    let flip = lit.and_then(|l| flip_of(no, at(l), l));
                    out.push(Finding::Check {
                        text,
                        always_passes: always,
                        flip,
                    });
                }
            }
            None => out.push(Finding::Custom),
        }
        return;
    }
    if let Some(p) = t.find("pm.expect(").or_else(|| t.find("pm.response.to.")) {
        match describe_expect(&t[p..], assigns) {
            Some((text, always, lit)) => {
                let flip = lit.and_then(|l| flip_of(no, at(l), l));
                out.push(Finding::Check {
                    text,
                    always_passes: always,
                    flip,
                });
            }
            None => out.push(Finding::Custom),
        }
        return;
    }
    if t.starts_with("pm.eventually(") || t.contains("pm.db.one(") {
        // Fails on its own when the condition never holds / not exactly one row.
        out.push(Finding::Custom);
        return;
    }
    // An assignment: remember what the name stands for.
    if let Some((name, rhs)) = assignment(t, lang)
        && let Some(s) = subject(rhs, assigns)
    {
        assigns.insert(name.to_owned(), s);
    }
}

/// `name = expr` (Python) or `const|let|var name = expr` (JS).
fn assignment(t: &str, lang: ScriptLang) -> Option<(&str, &str)> {
    let t = if lang == ScriptLang::Python {
        t
    } else {
        t.strip_prefix("const ")
            .or_else(|| t.strip_prefix("let "))
            .or_else(|| t.strip_prefix("var "))
            .unwrap_or(t)
    };
    let eq = t.find('=')?;
    let (l, r) = (&t[..eq], &t[eq + 1..]);
    if r.starts_with('=') || l.ends_with(['!', '<', '>', '=']) {
        return None;
    }
    let l = l.trim();
    if l.is_empty() || !l.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    Some((l, r.trim()))
}

fn save(t: &str, assigns: &HashMap<String, String>) -> Option<Finding> {
    for prefix in [
        "pm.environment.set(",
        "pm.variables.set(",
        "pm.collectionVariables.set(",
        "pm.collection_variables.set(",
        "pm.globals.set(",
    ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let var = first_string(rest)?.to_owned();
            let args = rest.strip_suffix(')').unwrap_or(rest);
            let parts = split_top(args, ",");
            let from = parts
                .get(1)
                .map(|e| e.trim())
                .and_then(|e| subject(e, assigns).or_else(|| short_code(e)))
                .unwrap_or_else(|| "a computed value".into());
            return Some(Finding::Save { var, from });
        }
    }
    None
}

/// Split at top-level occurrences of `sep` (outside brackets and strings).
fn split_top<'a>(s: &'a str, sep: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let b = s.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        let ch = b[i];
        if let Some(q) = quote {
            if ch == b'\\' {
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
        } else if ch == b'"' || ch == b'\'' || ch == b'`' {
            quote = Some(ch);
        } else if matches!(ch, b'(' | b'[' | b'{') {
            depth += 1;
        } else if matches!(ch, b')' | b']' | b'}') {
            depth -= 1;
        } else if depth == 0 && s[i..].starts_with(sep) {
            out.push(&s[start..i]);
            i += sep.len();
            start = i;
            continue;
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

/// The first top-level comparison operator in `s`: `(left, op, right)`.
fn comparison(s: &str) -> Option<(&str, &'static str, &str)> {
    const OPS: [&str; 10] = [
        " not in ", " is not ", "==", "!=", ">=", "<=", " in ", " is ", ">", "<",
    ];
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let ch = b[i];
        if let Some(q) = quote {
            if ch == b'\\' {
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
        } else if ch == b'"' || ch == b'\'' {
            quote = Some(ch);
        } else if matches!(ch, b'(' | b'[' | b'{') {
            depth += 1;
        } else if matches!(ch, b')' | b']' | b'}') {
            depth -= 1;
        } else if depth == 0 {
            for op in OPS {
                if s[i..].starts_with(op) {
                    return Some((s[..i].trim(), op.trim(), s[i + op.len()..].trim()));
                }
            }
        }
        i += 1;
    }
    None
}

/// A literal value (number, string, boolean, null, tuple/list of literals).
fn is_literal(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() {
        return false;
    }
    if matches!(
        s,
        "True" | "False" | "None" | "true" | "false" | "null" | "undefined"
    ) {
        return true;
    }
    if s.parse::<f64>().is_ok() {
        return true;
    }
    if (s.starts_with('"') && s.ends_with('"') || s.starts_with('\'') && s.ends_with('\''))
        && s.len() >= 2
    {
        return true;
    }
    if (s.starts_with('(') && s.ends_with(')') || s.starts_with('[') && s.ends_with(']'))
        && s.len() >= 2
    {
        return split_top(&s[1..s.len() - 1], ",")
            .iter()
            .all(|p| p.trim().is_empty() || is_literal(p));
    }
    false
}

/// A literal as shown to people.
fn show(lit: &str) -> String {
    let l = lit.trim();
    match l {
        "True" => "true".into(),
        "False" => "false".into(),
        "None" => "null".into(),
        _ if l.starts_with('\'') && l.ends_with('\'') && l.len() >= 2 => {
            format!("\"{}\"", &l[1..l.len() - 1])
        }
        _ if (l.starts_with('(') || l.starts_with('[')) && l.len() >= 2 => {
            split_top(&l[1..l.len() - 1], ",")
                .iter()
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
                .map(show)
                .collect::<Vec<_>>()
                .join(", ")
        }
        _ => l.to_owned(),
    }
}

/// Short code shown as is (`x.y`), when it is a plain name/field chain.
fn short_code(e: &str) -> Option<String> {
    let e = e.trim();
    (e.len() <= 60
        && !e.is_empty()
        && e.chars()
            .all(|c| c.is_alphanumeric() || "_.[]\"'() ".contains(c)))
    .then(|| format!("`{e}`"))
}

/// Plain-English name of a value: `pm.response.code` -> `HTTP status`.
fn subject(e: &str, assigns: &HashMap<String, String>) -> Option<String> {
    let mut e = e.trim().trim_end_matches(';').trim();
    // `x or []` / `x || {}`: the value is x.
    for sep in [" or ", " || ", " ?? "] {
        if let Some(first) = split_top(e, sep).first()
            && first.len() < e.len()
        {
            e = first.trim();
        }
    }
    for w in [
        "str(", "int(", "float(", "String(", "Number(", "bool(", "Boolean(",
    ] {
        if let Some(inner) = e.strip_prefix(w).and_then(|r| r.strip_suffix(')'))
            && matching(e, w.len() - 1, b'(', b')') == Some(e.len() - 1)
        {
            return subject(inner, assigns);
        }
    }
    match e {
        "pm.response.code" | "pm.response.status_code" | "pm.response.code()" => {
            return Some("HTTP status".into());
        }
        "pm.response.text()" | "pm.response.body" => return Some("the response body".into()),
        "pm.response.json()" => return Some("the response".into()),
        "pm.response.response_time" | "pm.response.responseTime" => {
            return Some("the response time (ms)".into());
        }
        _ => {}
    }
    if let Some(r) = e
        .strip_prefix("pm.response.headers.get(")
        .and_then(first_string)
    {
        return Some(format!("header {r}"));
    }
    for get in [
        "pm.variables.get(",
        "pm.environment.get(",
        "pm.collectionVariables.get(",
        "pm.globals.get(",
    ] {
        if let Some(v) = e.strip_prefix(get).and_then(first_string) {
            return Some(format!("{{{{{v}}}}}"));
        }
    }
    if let Some(inner) = e.strip_prefix("len(").and_then(|r| r.strip_suffix(')')) {
        let inner = inner.trim();
        return Some(match base_name(inner, assigns).as_deref() {
            Some("rows") => "the number of rows".into(),
            Some("messages") => "the number of messages".into(),
            Some(b) => format!("the number of items in {b}"),
            None => format!("the length of {}", short_code(inner)?),
        });
    }
    if let Some(inner) = e.strip_suffix(".length") {
        return subject(&format!("len({inner})"), assigns);
    }
    if let Some(args) = e.strip_prefix("_at(").and_then(|r| r.strip_suffix(')')) {
        let parts = split_top(args, ",");
        let base = parts.first().map(|b| b.trim())?;
        let path = parts.get(1).and_then(|p| first_string(p))?;
        return Some(field(base_name(base, assigns).as_deref(), path));
    }
    match e {
        "msg.get(\"key\")" | "msg[\"key\"]" | "msg.key" => return Some("the message key".into()),
        "msg.get(\"body\")" | "msg[\"body\"]" | "msg.body" => {
            return Some("the message body".into());
        }
        _ => {}
    }
    // A chain: root, then `.a`, `["a"]`, `[0]`, `.get("a")`.
    let (root, path) = chain(e)?;
    let base = if root == "pm.response.json()" {
        Some("response".to_owned())
    } else {
        base_name(root, assigns)
    };
    match (base, path.is_empty()) {
        (Some(b), true) => Some(match b.as_str() {
            "response" => "the response".into(),
            "rows" => "the rows".into(),
            "first row" => "the first row".into(),
            "messages" => "the messages".into(),
            "message" => "the message".into(),
            other => other.to_owned(),
        }),
        (b, false) => Some(field(b.as_deref(), &path)),
        (None, true) => None,
    }
}

/// `root` and the field path of `a.b["c"][0].get("d")`.
fn chain(e: &str) -> Option<(&str, String)> {
    let root_end = if let Some(r) = e.strip_prefix("pm.response.json()") {
        e.len() - r.len()
    } else {
        e.find(['.', '[']).unwrap_or(e.len())
    };
    let root = &e[..root_end];
    if root.is_empty()
        || (root != "pm.response.json()" && !root.chars().all(|c| c.is_alphanumeric() || c == '_'))
    {
        return None;
    }
    let mut path = String::new();
    let mut rest = &e[root_end..];
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix(".get(") {
            let close = r.find(')')?;
            let key = first_string(&r[..close])?;
            push_key(&mut path, key);
            rest = &r[close + 1..];
        } else if let Some(r) = rest.strip_prefix('.') {
            let end = r.find(['.', '[', '(']).unwrap_or(r.len());
            if r[end..].starts_with('(') {
                return None;
            }
            push_key(&mut path, &r[..end]);
            rest = &r[end..];
        } else {
            let r = rest.strip_prefix('[')?;
            let close = r.find(']')?;
            let inner = r[..close].trim();
            if let Some(k) = first_string(inner) {
                push_key(&mut path, k);
            } else if inner.parse::<i64>().is_ok() {
                path.push_str(&format!("[{inner}]"));
            } else {
                return None;
            }
            rest = &r[close + 1..];
        }
    }
    Some((root, path))
}

fn push_key(path: &mut String, k: &str) {
    if !path.is_empty() {
        path.push('.');
    }
    path.push_str(k);
}

/// What a variable holding a result stands for.
fn base_name(name: &str, assigns: &HashMap<String, String>) -> Option<String> {
    // Names the generated tests (and most hand-written ones) use for db/message results.
    match name {
        "row" => return Some("first row".into()),
        "rows" => return Some("rows".into()),
        "msgs" | "messages" => return Some("messages".into()),
        "payload" | "msg" | "message" => return Some("message".into()),
        _ => {}
    }
    if let Some(s) = assigns.get(name) {
        return Some(match s.as_str() {
            "the response" => "response".into(),
            "the rows" => "rows".into(),
            "the messages" => "messages".into(),
            other => other.to_owned(),
        });
    }
    Some(
        match name {
            "body" | "data" | "json" | "jsonData" | "res" | "resp" | "response" => "response",
            "row" => "first row",
            "rows" => "rows",
            "msgs" | "messages" => "messages",
            "payload" | "msg" | "message" => "message",
            _ => return None,
        }
        .into(),
    )
}

fn field(base: Option<&str>, path: &str) -> String {
    match base {
        Some("response") => format!("response field `{path}`"),
        Some("first row") => format!("column `{path}` of the first row"),
        Some("rows") => format!("rows `{path}`"),
        Some("message") | Some("messages") => format!("message field `{path}`"),
        Some(b) => format!("`{path}` of {b}"),
        None => format!("`{path}`"),
    }
}

type Described<'a> = (String, bool, Option<&'a str>);

/// Plain English for a Python assert condition (several for `a and b`).
fn describe_cond<'a>(
    cond: &'a str,
    assigns: &HashMap<String, String>,
) -> Option<Vec<Described<'a>>> {
    let parts = split_top(cond, " and ");
    if parts.len() > 1 {
        let mut all = Vec::new();
        for p in parts {
            all.extend(describe_cond(p.trim(), assigns)?);
        }
        return Some(all);
    }
    let c = strip_parens(cond.trim());
    if c.starts_with("not ") {
        return None;
    }
    if let Some(args) = c
        .strip_prefix("isinstance(")
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts = split_top(args, ",");
        let s = subject(parts.first()?, assigns)?;
        let t = parts.get(1)?.trim();
        return Some(vec![(format!("{s} is a {t}"), false, None)]);
    }
    // `200 <= x < 300`
    let chained: Vec<&str> = split_top(c, "<");
    if chained.len() == 3 {
        let lo = chained[0].trim().trim_end_matches('=').trim();
        let mid = chained[1].trim().trim_start_matches('=').trim();
        let hi = chained[2].trim().trim_start_matches('=').trim();
        let s = subject(mid, assigns)?;
        if s == "HTTP status" && lo == "200" && (hi == "300" || hi == "299") {
            return Some(vec![("HTTP status is 2xx".into(), false, None)]);
        }
        return Some(vec![(format!("{s} is between {lo} and {hi}"), false, None)]);
    }
    let Some((l, op, r)) = comparison(c) else {
        // A bare value.
        if is_literal(c) {
            let falsy = matches!(c, "False" | "None" | "0" | "\"\"" | "''" | "false" | "null");
            return (!falsy).then(|| vec![(format!("always passes (`assert {c}`)"), true, None)]);
        }
        let s = subject(c, assigns)?;
        return Some(vec![(format!("{s} is not empty"), false, None)]);
    };
    // Literal on the left (`201 == x`, `"a" in x`).
    let (subj, lit, lit_left) = if is_literal(l) && !is_literal(r) {
        (r, l, true)
    } else {
        (l, r, false)
    };
    if is_literal(subj) {
        let same = describe_literal_cmp(l, op, r);
        return Some(vec![(
            format!("always {} (`{c}`)", if same { "passes" } else { "fails" }),
            same,
            None,
        )]);
    }
    let s = subject(subj, assigns)?;
    let lit_is = is_literal(lit);
    let rhs = if lit_is {
        show(lit)
    } else {
        subject(lit, assigns)?
    };
    let flip = |ok: bool| (ok && lit_is).then_some(lit);
    let text = match (op, lit_left) {
        ("==", _) => (format!("{s} is {rhs}"), flip(true)),
        ("!=", _) => (format!("{s} is not {rhs}"), None),
        ("in", true) => (format!("{s} contains {rhs}"), flip(true)),
        ("in", false) => (format!("{s} is one of {rhs}"), None),
        ("not in", true) => (format!("{s} does not contain {rhs}"), None),
        ("not in", false) => (format!("{s} is not one of {rhs}"), None),
        ("is not", _) if rhs == "null" => (format!("{s} is present"), None),
        ("is", _) if rhs == "null" => (format!("{s} is null"), None),
        ("is", _) => (format!("{s} is {rhs}"), flip(true)),
        (">", false) | ("<", true) => (format!("{s} is above {rhs}"), None),
        (">=", false) | ("<=", true) => (format!("{s} is at least {rhs}"), None),
        ("<", false) | (">", true) => (format!("{s} is below {rhs}"), None),
        ("<=", false) | (">=", true) => (format!("{s} is at most {rhs}"), None),
        _ => return None,
    };
    Some(vec![(text.0, false, text.1)])
}

/// Whether a comparison of two literals holds (rough: equal text, or numbers).
fn describe_literal_cmp(l: &str, op: &str, r: &str) -> bool {
    let (a, b) = (l.trim(), r.trim());
    let num = a.parse::<f64>().ok().zip(b.parse::<f64>().ok());
    match op {
        "==" | "is" => a == b,
        "!=" | "is not" => a != b,
        ">" => num.is_some_and(|(x, y)| x > y),
        ">=" => num.is_some_and(|(x, y)| x >= y),
        "<" => num.is_some_and(|(x, y)| x < y),
        "<=" => num.is_some_and(|(x, y)| x <= y),
        _ => false,
    }
}

fn strip_parens(s: &str) -> &str {
    let mut s = s;
    while s.starts_with('(') && matching(s, 0, b'(', b')') == Some(s.len() - 1) {
        s = s[1..s.len() - 1].trim();
    }
    s
}

/// Plain English for `pm.expect(x).to...` and `pm.response.to.have.status(n)`.
fn describe_expect<'a>(t: &'a str, assigns: &HashMap<String, String>) -> Option<Described<'a>> {
    let (subj_text, chain_text) = if let Some(rest) = t.strip_prefix("pm.response.to.") {
        ("pm.response", rest)
    } else {
        let open = "pm.expect".len();
        let close = matching(t, open, b'(', b')')?;
        let arg = split_top(&t[open + 1..close], ",")
            .first()
            .copied()
            .unwrap_or("");
        (arg.trim(), t[close + 1..].trim_start_matches('.'))
    };
    let always = is_literal(subj_text);
    // The chain: words, then an optional call.
    let (words, call) = match chain_text.find('(') {
        Some(p) => {
            let close = matching(chain_text, p, b'(', b')')?;
            (&chain_text[..p], Some(chain_text[p + 1..close].trim()))
        }
        None => (chain_text, None),
    };
    let words: Vec<&str> = words.split('.').filter(|w| !w.is_empty()).collect();
    let negated = words.contains(&"not");
    let last = *words.last()?;
    let s = if subj_text == "pm.response" {
        "the response".to_owned()
    } else if always {
        show(subj_text)
    } else {
        subject(subj_text, assigns)?
    };
    let arg = call.unwrap_or("");
    let lit = (is_literal(arg) && !negated).then_some(arg);
    let shown = if is_literal(arg) {
        show(arg)
    } else {
        subject(arg, assigns).unwrap_or_else(|| format!("`{arg}`"))
    };
    let not = if negated { " not" } else { "" };
    let text = match last {
        "status" if subj_text == "pm.response" || s == "the response" => {
            return Some((
                format!("HTTP status is{not} {shown}"),
                always,
                lit.filter(|_| call.is_some()),
            ));
        }
        "ok" | "success" if subj_text == "pm.response" => {
            return Some((format!("HTTP status is{not} 2xx"), false, None));
        }
        "header" => {
            return Some((format!("{s} has{not} header {shown}"), always, None));
        }
        "equal" | "equals" | "eql" | "eq" => format!("{s} is{not} {shown}"),
        "include" | "includes" | "contain" | "contains" | "string" => {
            format!("{s}{} contains {shown}", if negated { " not" } else { "" })
        }
        "above" | "greaterThan" | "gt" => {
            return Some((format!("{s} is above {shown}"), always, None));
        }
        "below" | "lessThan" | "lt" => {
            return Some((format!("{s} is below {shown}"), always, None));
        }
        "least" | "gte" => return Some((format!("{s} is at least {shown}"), always, None)),
        "most" | "lte" => return Some((format!("{s} is at most {shown}"), always, None)),
        "oneOf" => return Some((format!("{s} is{not} one of {shown}"), always, None)),
        "property" => return Some((format!("{s} has{not} field {shown}"), always, None)),
        "lengthOf" | "length" => format!("{s} has{not} length {shown}"),
        "a" | "an" => return Some((format!("{s} is{not} a {shown}"), always, None)),
        "exist" | "exists" => return Some((format!("{s} is{not} present"), always, None)),
        "ok" => return Some((format!("{s} is{not} truthy"), always, None)),
        "true" | "false" | "null" | "undefined" | "empty" => {
            return Some((format!("{s} is{not} {last}"), always, None));
        }
        _ => return None,
    };
    Some((text, always, lit))
}

/// A different value for an expected literal (the change prove makes).
fn flip_of(line: usize, col: usize, lit: &str) -> Option<Flip> {
    let l = lit.trim();
    let with = match l {
        "True" => "False".to_owned(),
        "False" => "True".to_owned(),
        "true" => "false".to_owned(),
        "false" => "true".to_owned(),
        _ if l.len() >= 2
            && (l.starts_with('"') && l.ends_with('"')
                || l.starts_with('\'') && l.ends_with('\'')) =>
        {
            let q = &l[..1];
            format!("{q}{}~rigel-prove{q}", &l[1..l.len() - 1])
        }
        _ => {
            if let Ok(n) = l.parse::<i64>() {
                (n + 1).to_string()
            } else if let Ok(f) = l.parse::<f64>() {
                format!("{}", f + 1.0)
            } else {
                return None;
            }
        }
    };
    Some(Flip {
        line,
        col,
        len: lit.len(),
        with,
        was: l.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(code: &str, lang: ScriptLang) -> Vec<String> {
        analyze(code, lang)
            .iter()
            .flat_map(|t| t.findings.clone())
            .map(|f| match f {
                Finding::Check { text, .. } => text,
                Finding::Save { var, from } => format!("save {var} <- {from}"),
                Finding::Custom => "custom".into(),
                Finding::Listen(s) => format!("listen {s}"),
            })
            .collect()
    }

    #[test]
    fn python_checks() {
        let code = r#"
@pm.test("created")
def _():
    assert pm.response.code == 201, pm.response.text()

body = pm.response.json()
pm.environment.set("order_id", body["id"])

def _c():
    assert 200 <= pm.response.code < 300
    assert body["status"] == "paid"
    assert "ok" in pm.response.text()
    assert True

pm.test("misc", _c)
"#;
        assert_eq!(
            texts(code, ScriptLang::Python),
            [
                "save order_id <- response field `id`",
                "HTTP status is 201",
                "HTTP status is 2xx",
                "response field `status` is \"paid\"",
                "the response body contains \"ok\"",
                "always passes (`assert True`)",
            ]
        );
    }

    #[test]
    fn js_checks() {
        let code = r#"
pm.test("status", function () {
    pm.response.to.have.status(200);
});
const json = pm.response.json();
pm.test("name", () => { pm.expect(json.user.name).to.equal("ann"); });
pm.test("weird", () => { if (x) { throw new Error("no"); } });
pm.collectionVariables.set("uid", json.user.id);
"#;
        assert_eq!(
            texts(code, ScriptLang::Js),
            [
                "save uid <- response field `user.id`",
                "HTTP status is 200",
                "response field `user.name` is \"ann\"",
                "custom",
            ]
        );
    }

    #[test]
    fn flips_change_the_expected_value() {
        let code = "def _s():\n    assert pm.response.code == 201, \"x\"\npm.test(\"s\", _s)\n";
        let tests = analyze(code, ScriptLang::Python);
        let Finding::Check { flip: Some(f), .. } = &tests[1].findings[0] else {
            panic!("{tests:?}")
        };
        assert_eq!(
            f.apply(code).unwrap(),
            "def _s():\n    assert pm.response.code == 202, \"x\"\npm.test(\"s\", _s)\n"
        );
    }

    #[test]
    fn rigel_reads_like_pm() {
        let py = "@rigel.test(\"created\")\ndef _():\n    assert rigel.response.code == 201\n\nbody = rigel.response.json()\nrigel.environment.set(\"order_id\", body[\"id\"])\n";
        assert_eq!(
            texts(py, ScriptLang::Python),
            texts(&py.replace("rigel.", "pm."), ScriptLang::Python)
        );
        assert_eq!(
            texts(py, ScriptLang::Python),
            ["save order_id <- response field `id`", "HTTP status is 201"]
        );
        let js = "rigel.test(\"status\", () => { rigel.response.to.have.status(200); });\nconst json = pm.response.json();\nrigel.test(\"name\", () => { rigel.expect(json.user.name).to.equal(\"ann\"); });\n";
        assert_eq!(
            texts(js, ScriptLang::Js),
            [
                "HTTP status is 200",
                "response field `user.name` is \"ann\""
            ]
        );
        let names: Vec<_> = analyze(js, ScriptLang::Js)
            .into_iter()
            .filter_map(|t| t.name)
            .collect();
        assert_eq!(names, ["status", "name"]);
    }

    #[test]
    fn flips_land_on_the_written_text_with_rigel() {
        let code =
            "rigel.test(\"s\", () => { rigel.expect(rigel.response.code).to.equal(201); });\n";
        let tests = analyze(code, ScriptLang::Js);
        let Finding::Check { flip: Some(f), .. } = &tests[1].findings[0] else {
            panic!("{tests:?}")
        };
        assert_eq!(
            f.apply(code).unwrap(),
            "rigel.test(\"s\", () => { rigel.expect(rigel.response.code).to.equal(202); });\n"
        );
        let py = "def _s():\n    assert rigel.response.code == 201, \"x\"\nrigel.test(\"s\", _s)\n";
        let tests = analyze(py, ScriptLang::Python);
        let Finding::Check { flip: Some(f), .. } = &tests[1].findings[0] else {
            panic!("{tests:?}")
        };
        assert_eq!(
            f.apply(py).unwrap(),
            "def _s():\n    assert rigel.response.code == 202, \"x\"\nrigel.test(\"s\", _s)\n"
        );
    }
}
