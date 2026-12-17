//! Which actions change data: the classification behind the agent-write approval.
//!
//! An agent's data-changing action needs a person's OK (MCP elicitation, or the
//! `--allow-agent-writes` flag a person sets). This module decides *what counts as a write*
//! (reading the resolved request, never a body or a secret) and keeps the [`WriteScope`] a
//! run was approved for, which the run guard enforces on every send, scripts included.

use std::collections::BTreeMap;

use rigel_model::{Body, Folder, Request, RequestKind, Scripts};

use crate::policy::{Origin, is_mutating};

/// What a [`WriteAction`] needs from the run guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteKey {
    /// An HTTP write: the effective method and the origin (`scheme://host:port`).
    Http(String, String),
    /// A message, Kafka or mail publish.
    Publish,
    /// A database (or Redis) write.
    Db,
    /// Any other action (gRPC, WebSocket sends, scripts that send requests): approved, not
    /// counted by the guard.
    Other,
}

/// One data-changing action, described for the approval prompt (no body, no query string,
/// no credentials).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteAction {
    /// What will happen, e.g. `POST api.example.com/orders`.
    pub what: String,
    /// What the run guard must allow for it.
    pub key: WriteKey,
}

/// `scheme://host:port` of an absolute URL, lower case (the unit an approval is limited to).
pub fn origin_key(url: &str) -> Option<String> {
    let o = Origin::of_url(url)?;
    Some(format!(
        "{}://{}:{}",
        o.scheme.unwrap_or_default(),
        o.host.to_ascii_lowercase(),
        o.port.unwrap_or(0)
    ))
}

/// What a run was approved to write. The guard takes from it on every write send, so a
/// script (or a `setNextRequest` loop) cannot write to another target or more often than
/// the prompt said.
#[derive(Debug, Clone, Default)]
pub struct WriteScope {
    /// A person set `--allow-agent-writes` (or the protocol run was approved): no limit.
    pub any: bool,
    /// Approved scripts may send HTTP writes anywhere the policy allows.
    pub http_any: bool,
    /// Approved HTTP writes left, by (effective method, origin).
    pub http: BTreeMap<(String, String), usize>,
    /// Approved publishes left.
    pub publish: usize,
    /// Database and Redis writes are approved.
    pub db: bool,
}

impl WriteScope {
    /// Everything allowed (`--allow-agent-writes`, an approved protocol run).
    pub fn unlimited() -> Self {
        Self {
            any: true,
            ..Self::default()
        }
    }

    /// The scope of the approved `actions`; `any` when no approval is needed.
    pub fn of(actions: &[WriteAction], any: bool) -> Self {
        let mut s = Self {
            any,
            ..Self::default()
        };
        for a in actions {
            match &a.key {
                WriteKey::Http(m, o) => {
                    *s.http.entry((m.clone(), o.clone())).or_insert(0) += 1;
                }
                WriteKey::Publish => s.publish = s.publish.saturating_add(1),
                WriteKey::Db => s.db = true,
                WriteKey::Other => {}
            }
        }
        s
    }

    /// Mark that approved scripts may send requests anywhere, publish, or write to databases.
    pub fn with_script_flags(mut self, f: &ScriptWrites) -> Self {
        self.http_any |= f.send;
        self.db |= f.db;
        if f.publish {
            self.publish = usize::MAX / 4;
        }
        self
    }

    /// Take one HTTP write of `method` to `url` from the scope; `false` when not approved.
    pub fn take_http(&mut self, method: &str, url: &str) -> bool {
        if self.any || self.http_any {
            return true;
        }
        let Some(origin) = origin_key(url) else {
            return false;
        };
        match self
            .http
            .get_mut(&(method.trim().to_ascii_uppercase(), origin))
        {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        }
    }

    /// Take one publish; `false` when not approved.
    pub fn take_publish(&mut self) -> bool {
        if self.any {
            return true;
        }
        if self.publish > 0 {
            self.publish -= 1;
            true
        } else {
            false
        }
    }

    /// Are database writes approved?
    pub fn db_ok(&self) -> bool {
        self.any || self.db
    }
}

/// `METHOD host/path` for an absolute URL: user info, query and fragment are dropped.
pub fn describe_http(method: &str, url: &str) -> String {
    let method = method.trim().to_ascii_uppercase();
    match url::Url::parse(url) {
        Ok(u) => {
            let host = u.host_str().unwrap_or("(unknown host)");
            let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            format!("{method} {host}{port}{}", u.path())
        }
        Err(_) => format!("{method} (unparsable URL)"),
    }
}

/// True when an HTTP method changes data (anything but GET, HEAD, OPTIONS; empty is GET).
pub fn http_is_write(method: &str) -> bool {
    let m = method.trim();
    !m.is_empty() && is_mutating(m)
}

const OVERRIDE_HEADERS: [&str; 3] = [
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
];

/// The method a server will act on: the real one, unless a method-override header
/// (`X-HTTP-Method-Override`, `X-HTTP-Method`, `X-Method-Override`) or a `_method` query
/// parameter names a data-changing one. An override that is still a `{{variable}}` counts as
/// `POST` (fail closed).
pub fn effective_method(method: &str, headers: &[(String, String)], url: &str) -> String {
    let base = method.trim().to_ascii_uppercase();
    let mut candidates: Vec<String> = headers
        .iter()
        .filter(|(k, _)| OVERRIDE_HEADERS.contains(&k.trim().to_ascii_lowercase().as_str()))
        .map(|(_, v)| v.trim().to_ascii_uppercase())
        .collect();
    if let Ok(u) = url::Url::parse(url) {
        candidates.extend(
            u.query_pairs()
                .filter(|(k, _)| k == "_method")
                .map(|(_, v)| v.trim().to_ascii_uppercase()),
        );
    } else if let Some((_, q)) = url.split_once('?') {
        candidates.extend(
            q.split('&')
                .filter_map(|p| p.strip_prefix("_method="))
                .map(|v| v.trim().to_ascii_uppercase()),
        );
    }
    for c in candidates {
        if c.contains("{{") {
            return "POST".into();
        }
        if http_is_write(&c) {
            return c;
        }
    }
    if base.is_empty() { "GET".into() } else { base }
}

/// The reason an HTTP send counts as a read despite its method (ADR 0047): a GraphQL query or
/// a SQL read to a known statement API, judged by `rigel-policy`'s content classifiers on the
/// headers and in-memory body as sent. `None` when it is not classifiable as a read.
pub fn classified_read(
    method: &str,
    url: &str,
    headers: &[rigel_script::Header],
    body: Option<&[u8]>,
) -> Option<String> {
    let h: Vec<(&str, &str)> = headers
        .iter()
        .map(|h| (h.key.as_str(), h.value.as_str()))
        .collect();
    match rigel_policy::classify_http(method, url, &h, body) {
        rigel_policy::ContentRead::Read(r) => Some(r),
        _ => None,
    }
}

/// [`classified_read`] for a saved request before it is resolved: a statement that still
/// holds `{{variables}}` is not a read here (the run guard judges the resolved one).
pub fn classified_read_model(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &Body,
) -> Option<String> {
    let h: Vec<(&str, &str)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    match rigel_policy::classify_model(method, url, &h, body) {
        rigel_policy::ContentRead::Read(r) => Some(r),
        _ => None,
    }
}

/// True when a GraphQL document contains a `mutation` operation (subscriptions and queries
/// do not write). Unterminated strings count as a mutation (fail closed).
pub fn graphql_mutates(doc: &str) -> bool {
    let b: Vec<char> = doc.chars().collect();
    let (mut i, mut depth) = (0usize, 0i32);
    let mut word = String::new();
    let flush = |word: &mut String, depth: i32| -> bool {
        let hit = depth == 0 && word == "mutation";
        word.clear();
        hit
    };
    while i < b.len() {
        let c = b[i];
        match c {
            '#' => {
                if flush(&mut word, depth) {
                    return true;
                }
                while i < b.len() && b[i] != '\n' {
                    i += 1;
                }
            }
            '"' => {
                if flush(&mut word, depth) {
                    return true;
                }
                if b[i..].starts_with(&['"', '"', '"']) {
                    i += 3;
                    while i < b.len() && !b[i..].starts_with(&['"', '"', '"']) {
                        i += 1;
                    }
                    if i >= b.len() {
                        return true;
                    }
                    i += 2;
                } else {
                    i += 1;
                    while i < b.len() && b[i] != '"' {
                        if b[i] == '\\' {
                            i += 1;
                        }
                        i += 1;
                    }
                    if i >= b.len() {
                        return true;
                    }
                }
            }
            '{' | '(' | '[' => {
                if flush(&mut word, depth) {
                    return true;
                }
                depth += 1;
            }
            '}' | ')' | ']' => {
                if flush(&mut word, depth) {
                    return true;
                }
                depth -= 1;
            }
            c if c.is_alphanumeric() || c == '_' => word.push(c),
            _ => {
                if flush(&mut word, depth) {
                    return true;
                }
            }
        }
        i += 1;
    }
    flush(&mut word, depth) || depth != 0
}

/// What a request's scripts say they can do (a text scan: it may over-report, never hides
/// the named calls).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScriptWrites {
    /// `rigel.sendRequest` / `send_request` / `rigel.send` / `rigel.request(...)`.
    pub send: bool,
    /// `rigel.db` / `rigel.redis`.
    pub db: bool,
    /// `rigel.messages` / `publish`.
    pub publish: bool,
}

/// The names a script reaches the scripting API by: `rigel` and its Postman alias `pm`
/// (the same object).
const API_NAMES: [&str; 2] = ["rigel.", "pm."];

/// Whether lowercased script text `l` uses `rigel.<member>` or `pm.<member>`.
fn uses(l: &str, member: &str) -> bool {
    API_NAMES
        .iter()
        .any(|api| l.contains(&format!("{api}{member}")))
}

impl ScriptWrites {
    /// Scan script `code`.
    pub fn scan(code: &str) -> Self {
        let l = code.to_ascii_lowercase();
        Self {
            // `rigel.send(...)` / `rigel.request(...)` are the code-first client
            // (`pm.rigel.send` contains `rigel.send(` too).
            send: l.contains("sendrequest")
                || l.contains("send_request")
                || uses(&l, "send(")
                || uses(&l, "request("),
            db: uses(&l, "db") || uses(&l, "redis"),
            publish: uses(&l, "messages") || l.contains("publish"),
        }
    }

    /// Scan every script of `s`.
    pub fn of_scripts(s: &Scripts) -> Self {
        let mut f = Self::default();
        for sc in [&s.pre_request, &s.tests, &s.setup, &s.teardown]
            .into_iter()
            .flatten()
        {
            let o = Self::scan(&sc.code);
            f.send |= o.send;
            f.db |= o.db;
            f.publish |= o.publish;
        }
        f
    }

    /// Union with the scripts of `folders` (the item's ancestors).
    pub fn with_folders(mut self, folders: &[&Folder]) -> Self {
        for fo in folders {
            let o = Self::of_scripts(&fo.scripts);
            self.send |= o.send;
            self.db |= o.db;
            self.publish |= o.publish;
        }
        self
    }

    /// Any capability at all?
    pub fn any(&self) -> bool {
        self.send || self.db || self.publish
    }
}

/// The writes `req` would perform, and what its scripts may do. `method`, `headers` (resolved
/// key/value pairs) and `url` are the item's resolved HTTP parts (ignored for other kinds).
/// Unknown shapes count as writes (fail closed).
pub fn writes_of(
    req: &Request,
    method: &str,
    headers: &[(String, String)],
    url: &str,
    scripts: ScriptWrites,
) -> Vec<WriteAction> {
    let mut out = Vec::new();
    match req.kind {
        RequestKind::Http | RequestKind::Graphql => {
            let eff = effective_method(method, headers, url);
            // ADR 0047: a GraphQL query (subscriptions and mutations are writes) or a SQL read
            // to a known statement API is a read; anything else not GET/HEAD/OPTIONS writes.
            let writes = http_is_write(&eff)
                && classified_read_model(&eff, url, headers, &req.body).is_none();
            if writes {
                out.push(WriteAction {
                    what: describe_http(&eff, url),
                    key: origin_key(url).map_or(WriteKey::Other, |o| WriteKey::Http(eff, o)),
                });
            }
        }
        RequestKind::Db => {
            if let Some(d) = &req.db
                && rigel_db::classify(&d.sql, rigel_db::Dialect::Generic).is_write()
            {
                out.push(WriteAction {
                    what: format!(
                        "database write on connection `{}`",
                        if d.connection.is_empty() {
                            "(default)"
                        } else {
                            &d.connection
                        }
                    ),
                    key: WriteKey::Db,
                });
            }
        }
        RequestKind::Message => {
            if let Some(m) = &req.message
                && m.publish.is_some()
            {
                out.push(WriteAction {
                    what: format!("publish a message to {}", m.source),
                    key: WriteKey::Publish,
                });
            }
        }
        RequestKind::Kafka => {
            if let Some(k) = &req.kafka
                && k.consume.is_none()
            {
                out.push(WriteAction {
                    what: format!("produce a Kafka record to topic `{}`", k.topic),
                    key: WriteKey::Publish,
                });
            }
        }
        RequestKind::Mail => out.push(WriteAction {
            what: "send an e-mail".to_owned(),
            key: WriteKey::Publish,
        }),
        RequestKind::Grpc => out.push(WriteAction {
            what: "gRPC call".to_owned(),
            key: WriteKey::Other,
        }),
        RequestKind::Websocket | RequestKind::Socketio => out.push(WriteAction {
            what: "send WebSocket messages".to_owned(),
            key: WriteKey::Other,
        }),
        RequestKind::GraphqlWs => {
            let mutates = req.websocket.as_ref().is_some_and(|w| {
                w.messages
                    .iter()
                    .any(|m| m.body.to_ascii_lowercase().contains("mutation"))
            });
            if mutates {
                out.push(WriteAction {
                    what: "send a GraphQL mutation over WebSocket".to_owned(),
                    key: WriteKey::Other,
                });
            }
        }
        RequestKind::Sse | RequestKind::Manual => return out,
    }
    let name = &req.name;
    if scripts.db {
        out.push(WriteAction {
            what: format!(
                "scripts of `{name}` use rigel.db/rigel.redis and may write to databases"
            ),
            key: WriteKey::Db,
        });
    }
    if scripts.publish {
        out.push(WriteAction {
            what: format!("scripts of `{name}` may publish messages"),
            key: WriteKey::Other,
        });
    }
    if scripts.send {
        out.push(WriteAction {
            what: format!("scripts of `{name}` may send other requests, to any allowed host"),
            key: WriteKey::Other,
        });
    }
    out
}

/// The approval prompt for a set of writes: counts, up to five distinct actions, the
/// environment and who asked. Never a body or secret.
pub fn prompt(actions: &[WriteAction], env: Option<&str>, client: &str, scope: &str) -> String {
    let mut distinct: Vec<(&str, usize)> = Vec::new();
    for a in actions {
        match distinct.iter_mut().find(|(w, _)| *w == a.what) {
            Some((_, n)) => *n += 1,
            None => distinct.push((&a.what, 1)),
        }
    }
    let shown: Vec<String> = distinct
        .iter()
        .take(5)
        .map(|(w, n)| {
            if *n > 1 {
                format!("{w} (x{n})")
            } else {
                (*w).to_owned()
            }
        })
        .collect();
    let more = distinct.len().saturating_sub(5);
    let list = shown.join("; ");
    let more = if more > 0 {
        format!("; and {more} more")
    } else {
        String::new()
    };
    format!(
        "Allow the agent ({client}) to change data in environment `{}`? {scope} contains {} \
         write action(s): {list}{more}. Other writes, and more of these than listed, are \
         refused. Nothing is sent until you approve.",
        env.unwrap_or("none"),
        actions.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> Vec<(String, String)> {
        Vec::new()
    }

    #[test]
    fn http_methods_classified() {
        assert!(!http_is_write("get"));
        assert!(!http_is_write(""));
        assert!(!http_is_write("OPTIONS"));
        assert!(http_is_write("post"));
        assert!(http_is_write("DELETE"));
    }

    #[test]
    fn description_has_no_query_or_userinfo() {
        let d = describe_http(
            "post",
            "https://u:p@api.example.com:8443/orders?token=abc#x",
        );
        assert_eq!(d, "POST api.example.com:8443/orders");
    }

    #[test]
    fn read_only_http_is_not_a_write() {
        let r = Request::new("a", "GET", "http://h/x");
        let s = ScriptWrites::default();
        assert!(writes_of(&r, "GET", &none(), "http://h/x", s).is_empty());
        let r = Request::new("a", "POST", "http://h/x");
        let w = writes_of(&r, "POST", &none(), "http://h/x", s);
        assert_eq!(w[0].what, "POST h/x");
    }

    #[test]
    fn method_override_headers_and_query_count() {
        let h = vec![("X-HTTP-Method-Override".to_owned(), "delete".to_owned())];
        assert_eq!(effective_method("GET", &h, "http://h/x"), "DELETE");
        assert_eq!(
            effective_method("GET", &none(), "http://h/x?_method=put"),
            "PUT"
        );
        let h = vec![("X-Method-Override".to_owned(), "{{m}}".to_owned())];
        assert_eq!(effective_method("GET", &h, "http://h/x"), "POST");
        let h = vec![("X-HTTP-Method".to_owned(), "GET".to_owned())];
        assert_eq!(effective_method("GET", &h, "http://h/x"), "GET");
        let r = Request::new("a", "GET", "http://h/x");
        assert_eq!(
            writes_of(
                &r,
                "GET",
                &[("x-http-method".into(), "PATCH".into())],
                "http://h/x",
                ScriptWrites::default()
            )
            .len(),
            1
        );
    }

    #[test]
    fn graphql_operation_types() {
        assert!(!graphql_mutates("{ viewer { id } }"));
        assert!(!graphql_mutates(
            "query Q($a: Int) { x(a: $a) { mutation } }"
        ));
        assert!(!graphql_mutates("subscription S { ticks }"));
        assert!(graphql_mutates("mutation M { addX { id } }"));
        assert!(graphql_mutates("query A { a }\n# c\nmutation B { b }"));
        assert!(!graphql_mutates("query { a(s: \"mutation\") }"));
        assert!(graphql_mutates("mutation { a(s: \"unterminated) }"));
    }

    /// ADR 0047: a POST whose content is a read asks for no approval; one that is not, does.
    #[test]
    fn classified_reads_are_not_writes() {
        let s = ScriptWrites::default();
        let post = |body: Body, url: &str| {
            let mut r = Request::new("a", "POST", url);
            r.body = body;
            writes_of(&r, "POST", &none(), url, s)
        };
        let gql = |q: &str| Body::Graphql {
            query: q.into(),
            variables: None,
        };
        assert!(post(gql("query { a }"), "http://h/graphql").is_empty());
        assert_eq!(post(gql("subscription { a }"), "http://h/graphql").len(), 1);
        assert_eq!(post(gql("mutation { a }"), "http://h/graphql").len(), 1);
        let sql = |stmt: &str| Body::Json {
            text: serde_json::json!({ "statement": stmt }).to_string(),
        };
        let dbx = "https://x.cloud.databricks.com/api/2.0/sql/statements";
        assert!(post(sql("SELECT 1"), dbx).is_empty());
        assert_eq!(post(sql("DELETE FROM t"), dbx).len(), 1);
        // Unresolved: the approval asks; the run guard judges the resolved statement.
        assert_eq!(post(sql("SELECT {{x}}"), dbx).len(), 1);
        // A method override makes even a query a write.
        let mut r = Request::new("a", "POST", "http://h/graphql");
        r.body = gql("query { a }");
        let h = vec![("X-HTTP-Method-Override".to_owned(), "DELETE".to_owned())];
        assert_eq!(writes_of(&r, "POST", &h, "http://h/graphql", s).len(), 1);
        let hdr = |k: &str, v: &str| rigel_script::Header {
            key: k.into(),
            value: v.into(),
        };
        let body = br#"{"query": "{ a }"}"#;
        assert_eq!(
            classified_read(
                "POST",
                "http://h/g",
                &[hdr("Content-Type", "application/json")],
                Some(body)
            ),
            Some("graphql:query".to_owned())
        );
        assert_eq!(classified_read("POST", "http://h/g", &[], None), None);
    }

    #[test]
    fn scope_limits_method_origin_and_count() {
        let a = vec![
            WriteAction {
                what: "x".into(),
                key: WriteKey::Http("POST".into(), "http://h:80".into()),
            };
            2
        ];
        let mut s = WriteScope::of(&a, false);
        assert!(s.take_http("post", "http://h/a"));
        assert!(!s.take_http("DELETE", "http://h/a"), "other method");
        assert!(!s.take_http("POST", "http://other/a"), "other host");
        assert!(s.take_http("POST", "http://h/b"));
        assert!(!s.take_http("POST", "http://h/c"), "approved count used up");
        assert!(!s.take_publish());
        assert!(!s.db_ok());
        let mut u = WriteScope::unlimited();
        assert!(u.take_http("DELETE", "http://z/") && u.take_publish() && u.db_ok());
    }

    #[test]
    fn scripts_are_scanned() {
        assert!(ScriptWrites::scan("pm.sendRequest({})").send);
        assert!(ScriptWrites::scan("pm.db.exec('x')").db);
        assert!(ScriptWrites::scan("pm.messages.publish(x)").publish);
        assert!(!ScriptWrites::scan("pm.test('x', () => {})").any());
    }

    #[test]
    fn rigel_forms_are_scanned_like_pm() {
        for (pm, rigel) in [
            ("pm.sendRequest({})", "rigel.sendRequest({})"),
            ("pm.db.exec('x')", "rigel.db.exec('x')"),
            ("pm.redis.set('k', 'v')", "rigel.redis.set('k', 'v')"),
            ("pm.messages.publish(x)", "rigel.messages.publish(x)"),
            ("pm.send_request({})", "rigel.send_request({})"),
            ("pm.db.query('x')", "rigel.db.query('x')"),
        ] {
            assert_eq!(ScriptWrites::scan(pm), ScriptWrites::scan(rigel), "{rigel}");
            assert!(ScriptWrites::scan(rigel).any(), "{rigel}");
        }
        assert!(ScriptWrites::scan("rigel.db.exec('x')").db);
        assert!(ScriptWrites::scan("rigel.redis.del('k')").db);
        assert!(ScriptWrites::scan("rigel.messages.publish(x)").publish);
        assert!(ScriptWrites::scan("rigel.sendRequest({})").send);
        // The Rigel extensions that send HTTP.
        assert!(ScriptWrites::scan("await rigel.send('users/create')").send);
        assert!(ScriptWrites::scan("pm.rigel.send('users/create')").send);
        assert!(ScriptWrites::scan("rigel.request({method: 'POST'})").send);
        // Reading the current request or testing is not a write.
        assert!(
            !ScriptWrites::scan(
                "rigel.test('x', () => rigel.expect(rigel.request.method).to.eql('GET'))"
            )
            .any()
        );
    }
}
