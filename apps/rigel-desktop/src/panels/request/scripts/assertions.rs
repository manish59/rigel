//! No-code assertion builder: pure model, code generation and parsing.
//!
//! Each assertion becomes one readable `rigel.test` block in the post-response
//! script. The generated text is canonical, so [`parse`] reads back exactly
//! what [`render`] wrote (and the same blocks spelled with the Postman alias
//! `pm.`, as earlier versions wrote them); code the user wrote by hand is left
//! untouched.

use serde_json::Value;

/// What to check about the value found at a JSON path or in a header.
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// Deep-equals the value.
    Equals(Value),
    /// String or array contains the value.
    Contains(Value),
    /// The value is present (not null or undefined).
    Exists,
    /// Chai type name: string, number, boolean, object, array, null.
    Type(String),
}

/// One no-code assertion.
#[derive(Debug, Clone, PartialEq)]
pub enum Assertion {
    /// Response status code equals.
    Status(u16),
    /// Response time is below this many milliseconds.
    TimeBelow(u32),
    /// A check on a JSON body path (`data.items[0].id`).
    Json { path: String, check: Check },
    /// A check on a response header (case-insensitive name).
    Header { name: String, check: Check },
    /// The body text contains this text.
    BodyContains(String),
    /// The body text matches this regular expression.
    BodyRegex(String),
}

/// One path step.
#[derive(Debug, Clone, PartialEq)]
enum Seg {
    Key(String),
    Index(usize),
}

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(f) if f.is_ascii_alphabetic() || f == '_' || f == '$')
        && c.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn parse_path(path: &str) -> Vec<Seg> {
    let p = path.trim();
    let p = p.strip_prefix('$').unwrap_or(p);
    let b = p.as_bytes();
    let (mut i, mut out) = (0, vec![]);
    while i < b.len() {
        match b[i] {
            b'.' => i += 1,
            b'[' => {
                let Some(end) = p[i..].find(']').map(|n| n + i) else {
                    break;
                };
                let inner = p[i + 1..end].trim();
                if let Ok(n) = inner.parse::<usize>() {
                    out.push(Seg::Index(n));
                } else if let Ok(Value::String(s)) = serde_json::from_str::<Value>(inner) {
                    out.push(Seg::Key(s));
                } else {
                    out.push(Seg::Key(inner.trim_matches('\'').to_owned()));
                }
                i = end + 1;
            }
            _ => {
                let end = p[i..].find(['.', '[']).map_or(b.len(), |n| n + i);
                let key = &p[i..end];
                out.push(match key.parse::<usize>() {
                    Ok(n) => Seg::Index(n),
                    Err(_) => Seg::Key(key.to_owned()),
                });
                i = end;
            }
        }
    }
    out
}

/// Canonical text of a path: `a.b[0].c`, `a["odd key"]`.
fn canon(segs: &[Seg]) -> String {
    let mut s = String::new();
    for g in segs {
        match g {
            Seg::Key(k) if is_ident(k) => {
                if !s.is_empty() {
                    s.push('.');
                }
                s.push_str(k);
            }
            Seg::Key(k) => s.push_str(&format!("[{}]", json_str(k))),
            Seg::Index(n) => s.push_str(&format!("[{n}]")),
        }
    }
    s
}

/// Normalise a user-typed path (`$.a[0]` and `a.0` become `a[0]` / `a.0`).
pub fn normalize_path(path: &str) -> String {
    canon(&parse_path(path))
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn lit(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

/// Parse a typed value: JSON when it is JSON (`5`, `true`, `"x"`), else text.
pub fn parse_value(text: &str) -> Value {
    let t = text.trim();
    serde_json::from_str::<Value>(t).unwrap_or_else(|_| Value::String(text.to_owned()))
}

/// Show a value the way [`parse_value`] reads it back.
#[cfg(test)]
pub fn show_value(v: &Value) -> String {
    match v {
        Value::String(s) if serde_json::from_str::<Value>(s.trim()).is_err() => s.clone(),
        other => lit(other),
    }
}

fn check_tail(c: &Check) -> String {
    match c {
        Check::Equals(v) => format!(".to.eql({})", lit(v)),
        Check::Contains(v) => format!(".to.include({})", lit(v)),
        Check::Exists => ".to.exist".into(),
        Check::Type(t) => format!(".to.be.a({})", json_str(t)),
    }
}

fn accessor(path: &str) -> String {
    let mut s = String::from("rigel.response.json()");
    for g in parse_path(path) {
        match g {
            Seg::Key(k) if is_ident(&k) => {
                s.push('.');
                s.push_str(&k);
            }
            Seg::Key(k) => s.push_str(&format!("[{}]", json_str(&k))),
            Seg::Index(n) => s.push_str(&format!("[{n}]")),
        }
    }
    s
}

/// A short title for the test name.
pub fn title(a: &Assertion) -> String {
    let c = |c: &Check| match c {
        Check::Equals(v) => format!("equals {}", lit(v)),
        Check::Contains(v) => format!("contains {}", lit(v)),
        Check::Exists => "exists".to_owned(),
        Check::Type(t) => format!("is a {t}"),
    };
    match a {
        Assertion::Status(n) => format!("Status is {n}"),
        Assertion::TimeBelow(n) => format!("Response time is below {n} ms"),
        Assertion::Json { path, check } => format!("JSON {} {}", normalize_path(path), c(check)),
        Assertion::Header { name, check } => format!("Header {name} {}", c(check)),
        Assertion::BodyContains(t) => format!("Body contains {}", json_str(t)),
        Assertion::BodyRegex(r) => format!("Body matches /{r}/"),
    }
}

fn body_line(a: &Assertion) -> String {
    match a {
        Assertion::Status(n) => format!("rigel.response.to.have.status({n});"),
        Assertion::TimeBelow(n) => {
            format!("rigel.expect(rigel.response.responseTime).to.be.below({n});")
        }
        Assertion::Json { path, check } => {
            format!("rigel.expect({}){};", accessor(path), check_tail(check))
        }
        Assertion::Header { name, check } => format!(
            "rigel.expect(rigel.response.headers.get({})){};",
            json_str(name),
            check_tail(check)
        ),
        Assertion::BodyContains(t) => {
            format!(
                "rigel.expect(rigel.response.text()).to.include({});",
                json_str(t)
            )
        }
        Assertion::BodyRegex(r) => {
            format!(
                "rigel.expect(rigel.response.text()).to.match(/{}/);",
                r.replace('/', "\\/")
            )
        }
    }
}

/// The readable `rigel.test` block for one assertion.
pub fn render(a: &Assertion) -> String {
    format!(
        "rigel.test({}, () => {{\n  {}\n}});",
        json_str(&title(a)),
        body_line(a)
    )
}

/// Every assertion in `a`, one block each, separated by blank lines.
#[cfg(test)]
pub fn render_all(list: &[Assertion]) -> String {
    list.iter().map(render).collect::<Vec<_>>().join("\n\n")
}

/// A parsed block and where it sits in the script.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// The assertion the block expresses.
    pub assertion: Assertion,
    /// Byte range of the whole `rigel.test(...)` block.
    pub range: std::ops::Range<usize>,
}

fn parse_check(tail: &str) -> Option<Check> {
    if tail == ".to.exist" {
        return Some(Check::Exists);
    }
    let arg = |prefix: &str| -> Option<&str> { tail.strip_prefix(prefix)?.strip_suffix(')') };
    if let Some(a) = arg(".to.eql(") {
        return Some(Check::Equals(serde_json::from_str(a).ok()?));
    }
    if let Some(a) = arg(".to.include(") {
        return Some(Check::Contains(serde_json::from_str(a).ok()?));
    }
    if let Some(a) = arg(".to.be.a(") {
        return match serde_json::from_str::<Value>(a).ok()? {
            Value::String(s) => Some(Check::Type(s)),
            _ => None,
        };
    }
    None
}

fn parse_line(line: &str) -> Option<Assertion> {
    // `rigel.` reads as its alias `pm.` (the same object).
    let line = rigel_script::api_name::to_pm(line, false);
    let line = line.trim().strip_suffix(';')?;
    if let Some(n) = line
        .strip_prefix("pm.response.to.have.status(")
        .and_then(|r| r.strip_suffix(')'))
    {
        return n.parse().ok().map(Assertion::Status);
    }
    let rest = line.strip_prefix("pm.expect(")?;
    if let Some(n) = rest
        .strip_prefix("pm.response.responseTime).to.be.below(")
        .and_then(|r| r.strip_suffix(')'))
    {
        return n.parse().ok().map(Assertion::TimeBelow);
    }
    if let Some(r) = rest.strip_prefix("pm.response.text()).to.include(") {
        let v: Value = serde_json::from_str(r.strip_suffix(')')?).ok()?;
        return v.as_str().map(|s| Assertion::BodyContains(s.to_owned()));
    }
    if let Some(r) = rest.strip_prefix("pm.response.text()).to.match(/") {
        let re = r.strip_suffix("/)")?;
        return Some(Assertion::BodyRegex(re.replace("\\/", "/")));
    }
    if let Some(r) = rest.strip_prefix("pm.response.headers.get(") {
        let end = json_string_end(r)?;
        let name: Value = serde_json::from_str(&r[..end]).ok()?;
        let tail = r[end..].strip_prefix("))")?;
        return Some(Assertion::Header {
            name: name.as_str()?.to_owned(),
            check: parse_check(tail)?,
        });
    }
    if let Some(r) = rest.strip_prefix("pm.response.json()") {
        // The accessor ends at the `)` that precedes `.to.`.
        let split = r.find(").to.")?;
        let (acc, tail) = (&r[..split], &r[split + 1..]);
        return Some(Assertion::Json {
            path: canon(&parse_path(acc)),
            check: parse_check(tail)?,
        });
    }
    None
}

/// Index just past the JSON string literal that starts at `s[0]`.
fn json_string_end(s: &str) -> Option<usize> {
    if !s.starts_with('"') {
        return None;
    }
    let b = s.as_bytes();
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// Find every builder-written block in `script`.
pub fn parse(script: &str) -> Vec<Found> {
    let mut out = vec![];
    let mut at = 0;
    // Blocks start with `rigel.test("` (what `render` writes) or `pm.test("`.
    let next = |from: &str| {
        ["rigel.test(", "pm.test("]
            .iter()
            .filter_map(|h| from.find(&format!("{h}\"")).map(|p| (p, h.len())))
            .min()
    };
    while let Some((p, head)) = next(&script[at..]) {
        let start = at + p;
        at = start + head + 1;
        let after = &script[start + head..];
        let Some(end) = json_string_end(after) else {
            continue;
        };
        let Some(rest) = after[end..].strip_prefix(", () => {\n  ") else {
            continue;
        };
        let Some(nl) = rest.find("\n});") else {
            continue;
        };
        let Some(assertion) = parse_line(&rest[..nl]) else {
            continue;
        };
        // The line must be a single line (no nested blocks swallowed).
        if rest[..nl].contains('\n') {
            continue;
        }
        let len = head + end + ", () => {\n  ".len() + nl + "\n});".len();
        out.push(Found {
            assertion,
            range: start..start + len,
        });
        at = start + len;
    }
    out
}

/// `script` with `a` appended as a new block.
pub fn append(script: &str, a: &Assertion) -> String {
    let block = render(a);
    if script.trim().is_empty() {
        block
    } else {
        format!("{}\n\n{block}", script.trim_end())
    }
}

/// `script` without the block at `range` (and one blank line around it).
pub fn remove(script: &str, range: std::ops::Range<usize>) -> String {
    let mut start = range.start;
    let mut end = range.end;
    let bytes = script.as_bytes();
    while end < bytes.len() && bytes[end] == b'\n' && end - range.end < 2 {
        end += 1;
    }
    if end == range.end {
        while start > 0 && bytes[start - 1] == b'\n' && range.start - start < 2 {
            start -= 1;
        }
    }
    format!("{}{}", &script[..start], &script[end..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn all() -> Vec<Assertion> {
        vec![
            Assertion::Status(201),
            Assertion::TimeBelow(500),
            Assertion::Json {
                path: "data.items[0].id".into(),
                check: Check::Equals(json!(7)),
            },
            Assertion::Json {
                path: "data.name".into(),
                check: Check::Equals(json!("Ada \"the\" first")),
            },
            Assertion::Json {
                path: "a[\"odd key\"].b".into(),
                check: Check::Exists,
            },
            Assertion::Json {
                path: "tags".into(),
                check: Check::Contains(json!("x")),
            },
            Assertion::Json {
                path: "tags".into(),
                check: Check::Type("array".into()),
            },
            Assertion::Header {
                name: "Content-Type".into(),
                check: Check::Contains(json!("json")),
            },
            Assertion::Header {
                name: "X-Id".into(),
                check: Check::Exists,
            },
            Assertion::Header {
                name: "X-Mode".into(),
                check: Check::Equals(json!("fast")),
            },
            Assertion::BodyContains("hello \"w\"".into()),
            Assertion::BodyRegex("^a/b\\d+$".into()),
        ]
    }

    #[test]
    fn every_assertion_round_trips() {
        let list = all();
        let text = render_all(&list);
        let found = parse(&text);
        assert_eq!(
            found
                .iter()
                .map(|f| f.assertion.clone())
                .collect::<Vec<_>>(),
            list
        );
        // Re-rendering the parsed list is byte-identical.
        let again = render_all(
            &found
                .iter()
                .map(|f| f.assertion.clone())
                .collect::<Vec<_>>(),
        );
        assert_eq!(again, text);
    }

    #[test]
    fn output_is_readable_rigel_test_code() {
        let t = render(&Assertion::Json {
            path: "data.token".into(),
            check: Check::Equals(json!("abc")),
        });
        assert_eq!(
            t,
            "rigel.test(\"JSON data.token equals \\\"abc\\\"\", () => {\n  rigel.expect(rigel.response.json().data.token).to.eql(\"abc\");\n});"
        );
        assert_eq!(
            render(&Assertion::Status(200)),
            "rigel.test(\"Status is 200\", () => {\n  rigel.response.to.have.status(200);\n});"
        );
    }

    #[test]
    fn blocks_written_with_pm_still_parse() {
        let list = all();
        let rigel = render_all(&list);
        let pm = rigel_script::api_name::to_pm(&rigel, false).into_owned();
        assert!(!pm.contains("rigel."));
        let found = parse(&pm);
        assert_eq!(
            found
                .iter()
                .map(|f| f.assertion.clone())
                .collect::<Vec<_>>(),
            list
        );
        // Ranges cover whole blocks in either spelling, mixed in one script.
        let mixed = format!("{}\n\n{}", render(&Assertion::Status(200)), pm);
        let found = parse(&mixed);
        assert_eq!(found.len(), list.len() + 1);
        let without = remove(&mixed, found[0].range.clone());
        assert_eq!(without, pm);
        let second = &mixed[found[1].range.clone()];
        assert!(
            second.starts_with("pm.test(") && second.ends_with("});"),
            "{second}"
        );
    }

    #[test]
    fn hand_written_code_is_left_alone() {
        let script = format!(
            "const x = 1;\n\npm.test(\"custom\", () => {{\n  pm.expect(x).to.eql(1);\n  pm.expect(2).to.eql(2);\n}});\n\n{}\n",
            render(&Assertion::Status(200))
        );
        let found = parse(&script);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].assertion, Assertion::Status(200));
        let without = remove(&script, found[0].range.clone());
        assert!(without.contains("custom"));
        assert!(!without.contains("Status is 200"));
        assert!(parse(&without).is_empty());
    }

    #[test]
    fn append_and_remove_keep_other_blocks() {
        let mut s = String::new();
        for a in [Assertion::Status(200), Assertion::TimeBelow(300)] {
            s = append(&s, &a);
        }
        let found = parse(&s);
        assert_eq!(found.len(), 2);
        let s2 = remove(&s, found[0].range.clone());
        let f2 = parse(&s2);
        assert_eq!(f2.len(), 1);
        assert_eq!(f2[0].assertion, Assertion::TimeBelow(300));
        assert_eq!(s2, render(&Assertion::TimeBelow(300)));
    }

    #[test]
    fn values_and_paths_normalise() {
        assert_eq!(normalize_path("$.a.b[0]"), "a.b[0]");
        assert_eq!(normalize_path("a.items.0"), "a.items[0]");
        assert_eq!(parse_value("5"), json!(5));
        assert_eq!(parse_value("true"), json!(true));
        assert_eq!(parse_value("hello"), json!("hello"));
        assert_eq!(parse_value("\"7\""), json!("7"));
        assert_eq!(show_value(&json!("hello")), "hello");
        assert_eq!(show_value(&json!("7")), "\"7\"");
    }

    #[test]
    fn generated_script_runs_and_passes() {
        use rigel_script::{
            Header, Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput, ScriptRequest,
            ScriptResponse, TestStatus, VariableScopes,
        };
        let list = vec![
            Assertion::Status(200),
            Assertion::TimeBelow(500),
            Assertion::Json {
                path: "data.items[1].id".into(),
                check: Check::Equals(json!(8)),
            },
            Assertion::Json {
                path: "data.token".into(),
                check: Check::Exists,
            },
            Assertion::Json {
                path: "data.tags".into(),
                check: Check::Type("array".into()),
            },
            Assertion::Json {
                path: "data.tags".into(),
                check: Check::Contains(json!("b")),
            },
            Assertion::Header {
                name: "Content-Type".into(),
                check: Check::Contains(json!("json")),
            },
            Assertion::BodyContains("T0K".into()),
            Assertion::BodyRegex("\"id\":\\s*8".into()),
            Assertion::Json {
                path: "data.token".into(),
                check: Check::Equals(json!("nope")),
            },
        ];
        let body = r#"{"data":{"token":"T0K","tags":["a","b"],"items":[{"id":7},{"id":8}]}}"#;
        let input = ScriptInput {
            phase: Phase::Test,
            variables: VariableScopes::default(),
            request: ScriptRequest::default(),
            response: Some(ScriptResponse {
                code: 200,
                status: "OK".into(),
                headers: vec![Header {
                    key: "Content-Type".into(),
                    value: "application/json".into(),
                }],
                body: body.into(),
                response_time_ms: 12,
                timings: Default::default(),
                size: body.len() as u64,
            }),
            info: ScriptInfo::default(),
        };
        let out = rigel_script::js::QuickJsEngine
            .run(&render_all(&list), &input, &Limits::default())
            .unwrap();
        assert_eq!(out.error, None);
        assert_eq!(out.tests.len(), list.len());
        let passed = out
            .tests
            .iter()
            .filter(|t| t.status == TestStatus::Passed)
            .count();
        assert_eq!(passed, list.len() - 1, "{:?}", out.tests);
        assert_eq!(out.tests.last().unwrap().status, TestStatus::Failed);
    }
}
