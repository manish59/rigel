//! Reads sent as POST (ADR 0047): content classifiers that say when a request whose method
//! is not a read method only reads.
//!
//! A `read_only` rule allows `GET`, `HEAD` and `OPTIONS`. Some reads travel as POST: GraphQL
//! queries, and SQL `SELECT`s sent to a data platform's statement API. The classifiers here
//! look at the request's content, as a standard or a documented API defines it, and say
//! [`ContentRead::Read`] with a reason (`graphql:query`, `sql:select:<api>`) only when they
//! understand it completely. Anything they cannot parse is not a read (fail closed), and so is
//! a JSON body that repeats a key (servers differ on which copy wins).
//!
//! Recognized shapes (each names the API version it parses):
//!
//! | Reason | Request | Statement |
//! |---|---|---|
//! | `graphql:query` | POST, JSON body `{query, operationName?, variables?, extensions?}` (GraphQL over HTTP, October 2021 spec), Content-Type `application/json` when present, no `extensions.persistedQuery` | every operation is a `query` |
//! | `sql:select:databricks` | POST `/api/2.0/sql/statements` (Databricks SQL Statement Execution API 2.0) | `statement` |
//! | `sql:select:snowflake` | POST `/api/v2/statements` (Snowflake SQL API v2) | `statement`, no `SYSTEM$` call |
//! | `sql:select:athena` | POST, `X-Amz-Target: AmazonAthena.StartQueryExecution` (Athena API 2017-05-18) | `QueryString` |
//! | `sql:select:redshift-data` | POST, `X-Amz-Target: RedshiftData.ExecuteStatement` (Redshift Data API 2019-12-20) | `Sql` |
//!
//! SQL statements go through `rigel_db::classify`, the classifier that guards database
//! connections: one statement, starting with a read keyword, with no write keyword anywhere.

use std::collections::BTreeMap;

use serde_json::Value;

/// Bodies larger than this are not inspected (and so are not reads).
pub const MAX_CLASSIFIED_BODY: usize = 1024 * 1024;

const OVERRIDE_HEADERS: [&str; 3] = [
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
];

/// What a request's content says about whether it only reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ContentRead {
    /// The content was not looked at (no body or headers were available).
    #[default]
    NotInspected,
    /// A classifier says the request only reads; the reason, e.g. `graphql:query`.
    Read(String),
    /// Not classifiable as a read; why.
    NotRead(String),
    /// A method-override header or `_method` parameter is present: the server may act on
    /// another method, so neither a classifier nor a `[[read_requests]]` entry applies.
    MethodOverride,
    /// Preflight only: a recognized shape whose statement still holds `{{variables}}`; the
    /// per-send guard decides on the resolved content.
    Deferred,
}

impl ContentRead {
    /// The reason when a classifier says read.
    pub fn read_reason(&self) -> Option<&str> {
        match self {
            ContentRead::Read(r) => Some(r),
            _ => None,
        }
    }
}

/// Classify an HTTP send by its content: `headers` as sent, `body` the in-memory body
/// (`None` when there is none or it streams from a file). Only POST is ever a read here.
pub fn classify_http(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> ContentRead {
    classify(method, url, headers, Payload::Bytes(body), false)
}

/// Classify a saved request before a run (`rigel run` preflight, MCP approval). `url` and
/// `headers` are resolved where possible and `body` has had known variables substituted: a
/// recognized shape whose statement still holds `{{variables}}` is [`ContentRead::Deferred`].
pub fn classify_model(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: &rigel_model::Body,
) -> ContentRead {
    let payload = match body {
        rigel_model::Body::Json { text } | rigel_model::Body::Raw { text, .. } => {
            Payload::Bytes(Some(text.as_bytes()))
        }
        rigel_model::Body::Graphql { query, .. } => Payload::Graphql(query),
        rigel_model::Body::None => Payload::Bytes(None),
        _ => return ContentRead::NotRead("the body is not JSON".into()),
    };
    classify(method, url, headers, payload, true)
}

/// [`classify_model`] after substituting `vars` (non-secret variables) into the body.
pub fn classify_model_with(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: &rigel_model::Body,
    vars: &BTreeMap<String, String>,
) -> ContentRead {
    let sub = |t: &str| crate::facts::substitute(t, vars);
    let body = match body {
        rigel_model::Body::Json { text } => rigel_model::Body::Json { text: sub(text) },
        rigel_model::Body::Raw { text, content_type } => rigel_model::Body::Raw {
            text: sub(text),
            content_type: content_type.clone(),
        },
        rigel_model::Body::Graphql { query, variables } => rigel_model::Body::Graphql {
            query: sub(query),
            variables: variables.clone(),
        },
        other => return classify_model(method, url, headers, other),
    };
    classify_model(method, url, headers, &body)
}

enum Payload<'a> {
    Bytes(Option<&'a [u8]>),
    /// A GraphQL document the engine wraps as `{"query": ..., "variables": ...}`.
    Graphql(&'a str),
}

/// Whether any JSON object in `bytes` repeats a key; `Err` when `bytes` is not JSON.
fn has_duplicate_keys(bytes: &[u8]) -> Result<bool, ()> {
    use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};

    struct Check;
    impl<'de> Visitor<'de> for Check {
        type Value = bool;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("JSON")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<bool, A::Error> {
            let mut seen = std::collections::BTreeSet::new();
            let mut dup = false;
            while let Some(k) = m.next_key::<String>()? {
                dup |= !seen.insert(k);
                dup |= m.next_value_seed(Seed)?;
            }
            Ok(dup)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<bool, A::Error> {
            let mut dup = false;
            while let Some(d) = s.next_element_seed(Seed)? {
                dup |= d;
            }
            Ok(dup)
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<bool, E> {
            Ok(false)
        }
        fn visit_unit<E: de::Error>(self) -> Result<bool, E> {
            Ok(false)
        }
    }
    struct Seed;
    impl<'de> de::DeserializeSeed<'de> for Seed {
        type Value = bool;
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
            d.deserialize_any(Check)
        }
    }
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let dup = de.deserialize_any(Check).map_err(|_| ())?;
    de.end().map_err(|_| ())?;
    Ok(dup)
}

fn header<'a>(headers: &[(&'a str, &'a str)], name: &str) -> Result<Option<&'a str>, ()> {
    let mut it = headers
        .iter()
        .filter(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim());
    let first = it.next();
    if it.next().is_some() {
        return Err(()); // ambiguous: which one does the server read?
    }
    Ok(first)
}

fn has_override(url: &str, headers: &[(&str, &str)]) -> bool {
    if headers
        .iter()
        .any(|(k, _)| OVERRIDE_HEADERS.contains(&k.trim().to_ascii_lowercase().as_str()))
    {
        return true;
    }
    match url::Url::parse(url) {
        // Frameworks differ on case; any spelling counts.
        Ok(u) => u
            .query_pairs()
            .any(|(k, _)| k.trim().eq_ignore_ascii_case("_method")),
        Err(_) => url.split_once('?').is_some_and(|(_, q)| {
            q.split('&')
                .any(|p| p.to_ascii_lowercase().trim_start().starts_with("_method"))
        }),
    }
}

fn url_path(url: &str) -> Option<String> {
    url::Url::parse(url).ok().map(|u| u.path().to_owned())
}

fn classify(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    payload: Payload<'_>,
    preflight: bool,
) -> ContentRead {
    if !method.trim().eq_ignore_ascii_case("POST") {
        return ContentRead::NotRead(format!("method {} is not classified", method.trim()));
    }
    if has_override(url, headers) {
        return ContentRead::MethodOverride;
    }
    let deferred = |field: &str| {
        if preflight && field.contains("{{") {
            Some(ContentRead::Deferred)
        } else if field.contains("{{") {
            Some(ContentRead::NotRead("unresolved {{variable}}".into()))
        } else {
            None
        }
    };
    let bytes = match payload {
        Payload::Graphql(q) => {
            if let Some(d) = deferred(q) {
                return d;
            }
            return graphql_verdict(q, None);
        }
        Payload::Bytes(None) => return ContentRead::NotRead("no body".into()),
        Payload::Bytes(Some(b)) => b,
    };
    if bytes.len() > MAX_CLASSIFIED_BODY {
        return ContentRead::NotRead("body too large to classify".into());
    }
    let Ok(target) = header(headers, "x-amz-target") else {
        return ContentRead::NotRead("several X-Amz-Target headers".into());
    };
    // serde_json keeps the last of two equal keys; a server may keep the first. A body with
    // a repeated key can therefore mean one statement here and another there: not a read.
    match has_duplicate_keys(bytes) {
        Ok(false) => {}
        Ok(true) => return ContentRead::NotRead("the JSON body repeats a key".into()),
        Err(()) => return ContentRead::NotRead("the body is not a JSON object".into()),
    }
    let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(bytes) else {
        return ContentRead::NotRead("the body is not a JSON object".into());
    };
    // A data platform's statement API, by its documented shape.
    let sql = match target {
        Some("AmazonAthena.StartQueryExecution") => {
            Some(("athena", "QueryString", rigel_db::Dialect::Generic))
        }
        Some("RedshiftData.ExecuteStatement") => {
            Some(("redshift-data", "Sql", rigel_db::Dialect::Postgres))
        }
        Some(t) => return ContentRead::NotRead(format!("X-Amz-Target {t} is not classified")),
        None => match url_path(url).as_deref().map(|p| p.trim_end_matches('/')) {
            Some("/api/2.0/sql/statements") => {
                Some(("databricks", "statement", rigel_db::Dialect::Generic))
            }
            Some("/api/v2/statements") => {
                Some(("snowflake", "statement", rigel_db::Dialect::Generic))
            }
            _ => None,
        },
    };
    if let Some((api, field, dialect)) = sql {
        let Some(Value::String(stmt)) = body.get(field) else {
            return ContentRead::NotRead(format!("no `{field}` string in the {api} body"));
        };
        if let Some(d) = deferred(stmt) {
            return d;
        }
        return sql_verdict(api, stmt, dialect);
    }
    // GraphQL over HTTP: only the keys the spec defines, a string `query`, sent as JSON.
    if body.contains_key("query") {
        let Ok(ct) = header(headers, "content-type") else {
            return ContentRead::NotRead("several Content-Type headers".into());
        };
        if let Some(ct) = ct {
            let media = ct.split(';').next().unwrap_or_default().trim();
            if !media.eq_ignore_ascii_case("application/json") {
                return ContentRead::NotRead(format!(
                    "Content-Type {media} is not application/json"
                ));
            }
        }
        // A persisted-query hash may make the server run a stored document instead of `query`.
        if let Some(Value::Object(ext)) = body.get("extensions")
            && ext.contains_key("persistedQuery")
        {
            return ContentRead::NotRead("`extensions.persistedQuery` is set".into());
        }
        if let Some(k) = body.keys().find(|k| {
            !matches!(
                k.as_str(),
                "query" | "operationName" | "variables" | "extensions"
            )
        }) {
            return ContentRead::NotRead(format!("`{k}` is not a GraphQL request key"));
        }
        let Some(Value::String(q)) = body.get("query") else {
            return ContentRead::NotRead("GraphQL `query` is not a string".into());
        };
        let op_name = match body.get("operationName") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => return ContentRead::NotRead("`operationName` is not a string".into()),
        };
        if !matches!(
            body.get("variables"),
            None | Some(Value::Null | Value::Object(_))
        ) {
            return ContentRead::NotRead("`variables` is not an object".into());
        }
        if let Some(d) = deferred(q) {
            return d;
        }
        return graphql_verdict(q, op_name);
    }
    ContentRead::NotRead("no classifier recognizes this request".into())
}

fn sql_verdict(api: &str, stmt: &str, dialect: rigel_db::Dialect) -> ContentRead {
    // Snowflake's SYSTEM$ functions include ones with side effects (cancel, abort, ...).
    if api == "snowflake" && stmt.to_ascii_lowercase().contains("system$") {
        return ContentRead::NotRead("the statement calls a SYSTEM$ function".into());
    }
    match rigel_db::classify(stmt, dialect) {
        rigel_db::SqlClass::ReadOnly => ContentRead::Read(format!("sql:select:{api}")),
        rigel_db::SqlClass::Write(why) => ContentRead::NotRead(format!("SQL {why}")),
    }
}

fn graphql_verdict(doc: &str, op_name: Option<&str>) -> ContentRead {
    let ops = match graphql_operations(doc) {
        Ok(ops) => ops,
        Err(e) => return ContentRead::NotRead(format!("GraphQL document: {e}")),
    };
    if let Some(name) = op_name
        && !ops.iter().any(|o| o.name.as_deref() == Some(name))
    {
        return ContentRead::NotRead(format!("no operation named {name:?}"));
    }
    match ops.iter().find(|o| o.kind != OpKind::Query) {
        Some(o) => ContentRead::NotRead(format!("GraphQL {} operation", o.kind.as_str())),
        None => ContentRead::Read("graphql:query".into()),
    }
}

/// A GraphQL operation type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpKind {
    Query,
    Mutation,
    Subscription,
}

impl OpKind {
    fn as_str(self) -> &'static str {
        match self {
            OpKind::Query => "query",
            OpKind::Mutation => "mutation",
            OpKind::Subscription => "subscription",
        }
    }
}

/// One operation of a GraphQL document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Operation {
    pub(crate) kind: OpKind,
    pub(crate) name: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Tok {
    Name(String),
    Open(char),
    Close(char),
    Other,
}

/// Tokens of a GraphQL document (October 2021 spec, lexical grammar). Comments, commas,
/// white space and string contents are dropped; brackets must balance.
fn graphql_lex(doc: &str) -> Result<Vec<Tok>, &'static str> {
    let b: Vec<char> = doc.chars().collect();
    let mut out = Vec::new();
    let mut stack: Vec<char> = Vec::new();
    let mut i = 0;
    let at = |i: usize, s: &str| s.chars().enumerate().all(|(k, c)| b.get(i + k) == Some(&c));
    while i < b.len() {
        let c = b[i];
        match c {
            ' ' | '\t' | '\n' | '\r' | ',' | '\u{feff}' => i += 1,
            '#' => {
                while i < b.len() && b[i] != '\n' && b[i] != '\r' {
                    i += 1;
                }
            }
            '"' if at(i, "\"\"\"") => {
                i += 3;
                loop {
                    if i >= b.len() {
                        return Err("unterminated block string");
                    }
                    if at(i, "\\\"\"\"") {
                        i += 4;
                    } else if at(i, "\"\"\"") {
                        i += 3;
                        break;
                    } else {
                        i += 1;
                    }
                }
                out.push(Tok::Other);
            }
            '"' => {
                i += 1;
                loop {
                    match b.get(i) {
                        None | Some('\n' | '\r') => return Err("unterminated string"),
                        Some('\\') => i += 2,
                        Some('"') => {
                            i += 1;
                            break;
                        }
                        Some(_) => i += 1,
                    }
                }
                out.push(Tok::Other);
            }
            '{' | '(' | '[' => {
                stack.push(c);
                out.push(Tok::Open(c));
                i += 1;
            }
            '}' | ')' | ']' => {
                let want = match c {
                    '}' => '{',
                    ')' => '(',
                    _ => '[',
                };
                if stack.pop() != Some(want) {
                    return Err("unbalanced brackets");
                }
                out.push(Tok::Close(c));
                i += 1;
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == '_') {
                    i += 1;
                }
                out.push(Tok::Name(b[start..i].iter().collect()));
            }
            c if c.is_ascii_digit() || c == '-' => {
                i += 1;
                while i < b.len()
                    && (b[i].is_ascii_alphanumeric() || matches!(b[i], '.' | '+' | '-'))
                {
                    i += 1;
                }
                out.push(Tok::Other);
            }
            '.' if at(i, "...") => {
                i += 3;
                out.push(Tok::Other);
            }
            '!' | '$' | '&' | ':' | '=' | '@' | '|' => {
                i += 1;
                out.push(Tok::Other);
            }
            _ => return Err("unexpected character"),
        }
    }
    if !stack.is_empty() {
        return Err("unbalanced brackets");
    }
    Ok(out)
}

/// Index after the bracket group opened at `i`.
fn skip_group(t: &[Tok], mut i: usize) -> Result<usize, &'static str> {
    let mut depth = 0usize;
    while i < t.len() {
        match t[i] {
            Tok::Open(_) => depth += 1,
            Tok::Close(_) => {
                depth = depth.checked_sub(1).ok_or("unbalanced brackets")?;
                if depth == 0 {
                    return Ok(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    Err("unbalanced brackets")
}

/// The operations of an executable GraphQL document. Fragments are skipped; anything that
/// is not an operation or a fragment (type definitions, stray tokens) is an error, as is an
/// anonymous `{ ... }` operation next to others.
pub(crate) fn graphql_operations(doc: &str) -> Result<Vec<Operation>, &'static str> {
    let t = graphql_lex(doc)?;
    let mut ops = Vec::new();
    let mut anonymous = 0usize;
    let mut i = 0;
    while i < t.len() {
        match &t[i] {
            Tok::Open('{') => {
                ops.push(Operation {
                    kind: OpKind::Query,
                    name: None,
                });
                anonymous += 1;
                i = skip_group(&t, i)?;
            }
            Tok::Name(kw)
                if matches!(
                    kw.as_str(),
                    "query" | "mutation" | "subscription" | "fragment"
                ) =>
            {
                let kind = match kw.as_str() {
                    "query" => Some(OpKind::Query),
                    "mutation" => Some(OpKind::Mutation),
                    "subscription" => Some(OpKind::Subscription),
                    _ => None,
                };
                i += 1;
                let mut name = None;
                if let Some(Tok::Name(n)) = t.get(i) {
                    name = Some(n.clone());
                    i += 1;
                }
                if kind.is_some() && name.is_none() {
                    anonymous += 1;
                }
                // Variable definitions, `on Type`, directives, then the selection set.
                loop {
                    match t.get(i) {
                        None => return Err("definition without a selection set"),
                        Some(Tok::Open('{')) => {
                            i = skip_group(&t, i)?;
                            break;
                        }
                        Some(Tok::Open(_)) => i = skip_group(&t, i)?,
                        Some(Tok::Close(_)) => return Err("unbalanced brackets"),
                        Some(_) => i += 1,
                    }
                }
                if let Some(kind) = kind {
                    ops.push(Operation { kind, name });
                }
            }
            _ => return Err("not an executable definition"),
        }
    }
    if ops.is_empty() {
        return Err("no operation");
    }
    if anonymous > 0 && ops.len() > 1 {
        return Err("an anonymous operation must be the only one");
    }
    Ok(ops)
}

/// Case-sensitive glob with `*` (any run of characters), for URL paths.
pub(crate) fn path_glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gql(body: &str) -> ContentRead {
        classify_http(
            "POST",
            "https://api.example/graphql",
            &[],
            Some(body.as_bytes()),
        )
    }

    fn q(doc: &str) -> String {
        serde_json::json!({ "query": doc }).to_string()
    }

    fn is_read(c: &ContentRead) -> bool {
        matches!(c, ContentRead::Read(_))
    }

    #[test]
    fn repeated_keys_wrong_content_type_and_persisted_queries_are_not_reads() {
        let url = "https://x.cloud.databricks.com/api/2.0/sql/statements";
        let dup = br#"{"statement": "DROP TABLE t", "warehouse_id": "w", "statement": "SELECT 1"}"#;
        assert!(!is_read(&classify_http("POST", url, &[], Some(dup))));
        let nested = br#"{"query": "{ a }", "variables": {"x": 1, "x": 2}}"#;
        assert!(!is_read(&gql(std::str::from_utf8(nested).unwrap())));
        assert!(is_read(&gql(
            r#"{"query": "{ a }", "variables": {"x": [1, {"y": 2}]}}"#
        )));
        let body = q("{ a }");
        let at = |ct: &str| {
            classify_http(
                "POST",
                "https://api.example/graphql",
                &[("Content-Type", ct)],
                Some(body.as_bytes()),
            )
        };
        assert!(is_read(&at("application/json; charset=utf-8")));
        assert!(!is_read(&at("application/x-www-form-urlencoded")));
        assert!(!is_read(&at("text/plain")));
        let apq = r#"{"query": "{ a }", "extensions": {"persistedQuery": {"version": 1, "sha256Hash": "ab"}}}"#;
        assert!(!is_read(&gql(apq)));
        assert!(is_read(&gql(
            r#"{"query": "{ a }", "extensions": {"tracing": true}}"#
        )));
    }

    #[test]
    fn graphql_queries_are_reads() {
        for doc in [
            "{ viewer { id } }",
            "query { a }",
            "query Q($id: ID = \"x\") @live { node(id: $id) { ...F } } fragment F on Node { id }",
            "# mutation { x }\nquery { a }",
            "query { a(s: \"mutation { x }\") }",
            "query { a(s: \"\"\"\nmutation { b } \\\"\"\" still\n\"\"\") }",
            "query A { a } query B { b }",
            "\u{feff}query { a(o: {k: [1, -2.5e3, true]}) }",
        ] {
            assert_eq!(
                gql(&q(doc)),
                ContentRead::Read("graphql:query".into()),
                "{doc}"
            );
        }
    }

    #[test]
    fn graphql_writes_and_garbage_are_not_reads() {
        for doc in [
            "mutation { addItem { id } }",
            "mutation M { a }",
            "subscription { ticks }",
            "query A { a }\n# c\nmutation B { b }",
            "fragment F on T { a } mutation { b }",
            "{ a } query B { b }",            // anonymous next to another
            "{ a } { b }",                    // two anonymous
            "query { a(s: \"unterminated) }", // bad string
            "query { a",                      // unbalanced
            "query { a } }",
            "type Query { a: Int }",           // not executable
            "query Q",                         // no selection set
            "",                                // empty
            "mutation{a}",                     // no spaces
            "query { a(s: \"line\nbreak\") }", // newline in a string
            "query { a } é",
            "fragment F on T { a }", // fragments only
        ] {
            assert!(!is_read(&gql(&q(doc))), "{doc}");
        }
    }

    #[test]
    fn graphql_operation_name_and_body_shape() {
        let two = "query A { a } query B { b }";
        let body = serde_json::json!({"query": two, "operationName": "B", "variables": {"x": 1}});
        assert!(is_read(&gql(&body.to_string())));
        let body = serde_json::json!({"query": two, "operationName": "C"});
        assert!(!is_read(&gql(&body.to_string())));
        // A write anywhere makes the document a write, whatever operation is selected.
        let body =
            serde_json::json!({"query": "query A { a } mutation B { b }", "operationName": "A"});
        assert!(!is_read(&gql(&body.to_string())));
        for bad in [
            "{\"query\": \"{ a }\", \"delete\": true}",
            "{\"query\": 5}",
            "{\"query\": \"{ a }\", \"variables\": \"x\"}",
            "{\"query\": \"{ a }\", \"operationName\": 1}",
            "[{\"query\": \"{ a }\"}]",
            "{\"query\": \"{ a }\"",
            "not json",
            "{\"query\": \"{ a(x: {{id}}) }\"}",
        ] {
            assert!(!is_read(&gql(bad)), "{bad}");
        }
        // Not POST, no body, or a method override: never a read here.
        let b = q("{ a }");
        assert!(!is_read(&classify_http(
            "PUT",
            "https://h/graphql",
            &[],
            Some(b.as_bytes())
        )));
        assert!(!is_read(&classify_http(
            "POST",
            "https://h/graphql",
            &[],
            None
        )));
        assert_eq!(
            classify_http(
                "POST",
                "https://h/graphql",
                &[("X-HTTP-Method-Override", "DELETE")],
                Some(b.as_bytes())
            ),
            ContentRead::MethodOverride
        );
        assert_eq!(
            classify_http(
                "POST",
                "https://h/graphql?_method=DELETE",
                &[],
                Some(b.as_bytes())
            ),
            ContentRead::MethodOverride
        );
        for url in [
            "https://h/graphql?_METHOD=DELETE",
            "https://h/graphql?a=1&_Method=PUT",
        ] {
            assert_eq!(
                classify_http("POST", url, &[], Some(b.as_bytes())),
                ContentRead::MethodOverride,
                "{url}"
            );
        }
    }

    fn sql(url: &str, target: Option<&str>, body: Value) -> ContentRead {
        let h: Vec<(&str, &str)> = target.map(|t| ("X-Amz-Target", t)).into_iter().collect();
        classify_http("POST", url, &h, Some(body.to_string().as_bytes()))
    }

    #[test]
    fn sql_statement_apis() {
        let dbx = "https://x.cloud.databricks.com/api/2.0/sql/statements/";
        let sf = "https://acct.snowflakecomputing.com/api/v2/statements?async=true";
        let aws = "https://athena.us-east-1.amazonaws.com/";
        let rs = "https://redshift-data.us-east-1.amazonaws.com/";
        let read = |s: &str| ContentRead::Read(format!("sql:select:{s}"));
        assert_eq!(
            sql(
                dbx,
                None,
                serde_json::json!({"statement": "SELECT 1", "warehouse_id": "w"})
            ),
            read("databricks")
        );
        assert_eq!(
            sql(
                sf,
                None,
                serde_json::json!({"statement": "with t as (select 1) select * from t"})
            ),
            read("snowflake")
        );
        assert_eq!(
            sql(
                aws,
                Some("AmazonAthena.StartQueryExecution"),
                serde_json::json!({"QueryString": "SHOW TABLES"})
            ),
            read("athena")
        );
        assert_eq!(
            sql(
                rs,
                Some("RedshiftData.ExecuteStatement"),
                serde_json::json!({"Sql": "select $$x$$", "Database": "d"})
            ),
            read("redshift-data")
        );
        for (url, target, body) in [
            (dbx, None, serde_json::json!({"statement": "DELETE FROM t"})),
            (
                dbx,
                None,
                serde_json::json!({"statement": "SELECT 1; DROP TABLE t"}),
            ),
            (
                dbx,
                None,
                serde_json::json!({"statement": "WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x"}),
            ),
            (dbx, None, serde_json::json!({"statement": "SELECT '"})),
            (dbx, None, serde_json::json!({"sql": "SELECT 1"})),
            (dbx, None, serde_json::json!({"statement": 1})),
            (
                sf,
                None,
                serde_json::json!({"statement": "select system$cancel_all_queries(1)"}),
            ),
            (sf, None, serde_json::json!({"statement": "CALL p()"})),
            (
                aws,
                Some("AmazonAthena.StartQueryExecution"),
                serde_json::json!({"QueryString": "UNLOAD (SELECT 1) TO 's3://b/'"}),
            ),
            (
                aws,
                Some("AmazonAthena.StartQueryExecution"),
                serde_json::json!({"QueryString": "CREATE TABLE t AS SELECT 1"}),
            ),
            (
                aws,
                Some("AmazonAthena.DeleteWorkGroup"),
                serde_json::json!({"WorkGroup": "w"}),
            ),
            (
                rs,
                Some("RedshiftData.BatchExecuteStatement"),
                serde_json::json!({"Sqls": ["select 1"]}),
            ),
            (
                rs,
                Some("RedshiftData.ExecuteStatement"),
                serde_json::json!({"Sql": "select 1 -- \n; insert into t values (1)"}),
            ),
            (
                rs,
                Some("RedshiftData.ExecuteStatement"),
                serde_json::json!({"Sql": "select {{x}}"}),
            ),
        ] {
            assert!(!is_read(&sql(url, target, body.clone())), "{url} {body}");
        }
        // Two X-Amz-Target headers: ambiguous.
        let b = serde_json::json!({"QueryString": "SELECT 1"}).to_string();
        let h = [
            ("X-Amz-Target", "AmazonAthena.StartQueryExecution"),
            ("x-amz-target", "AmazonAthena.StartQueryExecution"),
        ];
        assert!(!is_read(&classify_http(
            "POST",
            aws,
            &h,
            Some(b.as_bytes())
        )));
    }

    #[test]
    fn preflight_defers_templated_statements() {
        let body = rigel_model::Body::Json {
            text: "{\"statement\": \"SELECT * FROM t WHERE id = {{id}}\"}".into(),
        };
        let url = "https://x/api/2.0/sql/statements";
        assert_eq!(
            classify_model("POST", url, &[], &body),
            ContentRead::Deferred
        );
        let mut vars = BTreeMap::new();
        vars.insert("id".to_owned(), "7".to_owned());
        assert_eq!(
            classify_model_with("POST", url, &[], &body, &vars),
            ContentRead::Read("sql:select:databricks".into())
        );
        let g = rigel_model::Body::Graphql {
            query: "query { a }".into(),
            variables: Some("{\"x\": \"{{y}}\"}".into()),
        };
        assert!(is_read(&classify_model("POST", "https://h/g", &[], &g)));
        let g = rigel_model::Body::Graphql {
            query: "{{op}} { a }".into(),
            variables: None,
        };
        assert_eq!(
            classify_model("POST", "https://h/g", &[], &g),
            ContentRead::Deferred
        );
        let form = rigel_model::Body::FormUrlencoded { fields: vec![] };
        assert!(!is_read(&classify_model("POST", "https://h/g", &[], &form)));
    }

    #[test]
    fn path_globs_are_case_sensitive() {
        assert!(path_glob("/*/_search", "/logs/_search"));
        assert!(!path_glob("/*/_search", "/logs/_SEARCH"));
        assert!(path_glob("/v1/*", "/v1/a/b"));
        assert!(!path_glob("/v1/x", "/v1/x/"));
    }
}
