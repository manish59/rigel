//! Pure checks used by the validator: literal secrets, SQL placeholders, script languages.
//! Nothing here ever returns a secret value; findings name the field or key only.

use rigel_model::{Auth, KeyValue, Request};
use serde_json::Value;

/// Auth fields (in the serialized form of [`Auth`]) that hold a credential (ADR 0030 layer 1).
const AUTH_SECRET_FIELDS: &[&str] = &[
    "password",
    "token",
    "client_secret",
    "secret",
    "secret_key",
    "session_token",
    "consumer_secret",
    "token_secret",
    "refresh_token",
    "access_token",
    "client_token",
    "private_key",
];

/// Header names whose value is a credential (lowercase).
const SECRET_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "x-api-key",
    "api-key",
    "apikey",
    "x-auth-token",
    "x-access-token",
];

/// Words in a key name that mean "credential" (ADR 0030 layer 3), compared with `_`, `-` and
/// spaces removed, lowercase.
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "apikey",
    "accesskey",
    "privatekey",
    "clientsecret",
    "credential",
    "session",
    "cookie",
    "signature",
];

/// Script hooks a `[scripts]` table may hold.
pub(crate) const HOOKS: [&str; 4] = ["pre_request", "tests", "setup", "teardown"];

/// Script languages Rigel runs.
pub(crate) const LANGS: [&str; 2] = ["python", "js"];

/// Database kinds the built-in drivers know (SQL and NoSQL, with aliases).
pub(crate) const DB_KINDS: &[&str] = &[
    "postgres",
    "postgresql",
    "mysql",
    "mariadb",
    "sqlite",
    "mssql",
    "sqlserver",
    "mongodb",
    "mongo",
    "redis",
    "dynamodb",
    "dynamo",
];

/// Message source kinds (`<kind>:<target>`).
pub(crate) const SOURCE_KINDS: &[&str] = &[
    "kafka",
    "sqs",
    "sns",
    "redis",
    "mqtt",
    "amqp",
    "nats",
    "pubsub",
    "servicebus",
];

/// True when `v` is empty or only says where a value comes from (`{{var}}`, `vault://…`).
pub(crate) fn is_reference(v: &str) -> bool {
    let t = v.trim();
    t.is_empty() || t.contains("{{") || rigel_model::is_reference(t)
}

/// True when a key named `name` holds a credential (layer 3). Locators (`token_url`,
/// `session_endpoint`) are not credentials.
pub(crate) fn is_secret_name(name: &str) -> bool {
    let n: String = name
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    let locator = [
        "url", "uri", "endpoint", "path", "host", "id", "name", "ttl",
    ]
    .iter()
    .any(|s| n.ends_with(s));
    !locator && SECRET_WORDS.iter().any(|w| n.contains(w))
}

/// Dotted fields of `auth` holding a literal credential.
pub(crate) fn auth_literals(auth: &Auth, at: &str) -> Vec<String> {
    let Ok(Value::Object(obj)) = serde_json::to_value(auth) else {
        return Vec::new();
    };
    let hawk = obj.get("type").and_then(Value::as_str) == Some("hawk");
    obj.iter()
        .filter(|(k, v)| {
            let secret = AUTH_SECRET_FIELDS.contains(&k.as_str()) || (hawk && *k == "key");
            secret && v.as_str().is_some_and(|s| !is_reference(s))
        })
        .map(|(k, _)| format!("{at}.{k}"))
        .collect()
}

/// `headers` / `params` entries holding a literal credential: `(field, key name)`.
pub(crate) fn pair_literals(kv: &[KeyValue], headers: bool, at: &str) -> Vec<(String, String)> {
    kv.iter()
        .enumerate()
        .filter(|(_, p)| {
            let lower = p.key.to_ascii_lowercase();
            let secret =
                (headers && SECRET_HEADERS.contains(&lower.as_str())) || is_secret_name(&p.key);
            secret
                && !is_reference(&p.value)
                && !rigel_secretscan::is_paging_cursor(&p.key, &p.value)
        })
        .map(|(i, p)| (format!("{at}[{i}]"), p.key.clone()))
        .collect()
}

/// Every literal credential written into a request: `(field, what, search text for the line)`.
pub(crate) fn request_literals(r: &Request) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = auth_literals(&r.auth, "auth")
        .into_iter()
        .map(|f| {
            let leaf = f.rsplit('.').next().unwrap_or(&f).to_owned();
            (f, leaf)
        })
        .collect();
    for (f, key) in pair_literals(&r.headers, true, "headers") {
        out.push((format!("{f} ({key})"), key));
    }
    for (f, key) in pair_literals(&r.params, false, "params") {
        out.push((format!("{f} ({key})"), key));
    }
    if let Some((_, query)) = r.url.split_once('?') {
        for kv in query.split('&') {
            if let Some((k, v)) = kv.split_once('=')
                && is_secret_name(k)
                && !is_reference(v)
                && !rigel_secretscan::is_paging_cursor(k, v)
            {
                out.push((format!("url query parameter `{k}`"), format!("{k}=")));
            }
        }
    }
    if rigel_model::connection::url_password(&r.url).is_some_and(|p| !is_reference(p)) {
        out.push(("url (password in the URL)".into(), "url".into()));
    }
    for m in rigel_model::kinds::item_credentials(r.kafka.as_ref(), r.message.as_ref()) {
        let key = if m.contains("sasl_password") {
            "sasl_password"
        } else if m.contains("address") {
            "address"
        } else {
            "secret"
        };
        out.push((m, key.into()));
    }
    out
}

/// True for a document statement (`SELECT {json}` for MongoDB, Redis, DynamoDB), where
/// `{{variables}}` are inserted as escaped JSON strings (same rule as the engine).
pub(crate) fn is_document_statement(sql: &str) -> bool {
    sql.trim_start()
        .trim_start_matches(|c: char| c.is_ascii_alphabetic())
        .trim_start()
        .starts_with('{')
}

/// SQL text with string literals, quoted identifiers and comments blanked out.
fn strip_sql(sql: &str) -> String {
    let b = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'\'' || c == b'"' || c == b'`' {
            let q = c;
            i += 1;
            while i < b.len() {
                if b[i] == q {
                    // Doubled quote: an escaped quote inside the literal.
                    if i + 1 < b.len() && b[i + 1] == q {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i += 1;
            out.push(' ');
        } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
        } else {
            out.push(c as char);
            i += 1;
        }
    }
    out
}

/// Placeholder style of a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Style {
    /// `$1`, `$2` (PostgreSQL; SQLite accepts it too).
    Dollar,
    /// `?` (MySQL, SQLite).
    Question,
    /// `@P1` (SQL Server).
    AtP,
}

/// The number of parameters a SQL statement expects and its placeholder style (`None` when
/// it has no placeholder).
pub(crate) fn sql_placeholders(sql: &str) -> (usize, Option<Style>) {
    let s = strip_sql(sql);
    let b = s.as_bytes();
    let (mut dollar, mut atp, mut q) = (0usize, 0usize, 0usize);
    let mut i = 0;
    let number = |mut j: usize| -> (usize, usize) {
        let start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        (s[start..j].parse().unwrap_or(0), j)
    };
    while i < b.len() {
        match b[i] {
            b'$' => {
                let (n, j) = number(i + 1);
                dollar = dollar.max(n);
                i = j.max(i + 1);
            }
            b'@' if matches!(b.get(i + 1), Some(b'P' | b'p')) => {
                let (n, j) = number(i + 2);
                atp = atp.max(n);
                i = j.max(i + 1);
            }
            b'?' => {
                q += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if dollar > 0 {
        (dollar, Some(Style::Dollar))
    } else if atp > 0 {
        (atp, Some(Style::AtP))
    } else if q > 0 {
        (q, Some(Style::Question))
    } else {
        (0, None)
    }
}

/// The placeholder a driver kind expects, as text for hints.
pub(crate) fn placeholder_for(kind: &str) -> &'static str {
    match kind {
        "mysql" | "mariadb" | "sqlite" => "?",
        "mssql" | "sqlserver" => "@P1",
        _ => "$1",
    }
}

/// Whether `style` works with driver `kind` (unknown kinds: anything goes).
pub(crate) fn style_fits(kind: &str, style: Style) -> bool {
    match kind {
        "postgres" | "postgresql" => style == Style::Dollar,
        "mysql" | "mariadb" => style == Style::Question,
        "mssql" | "sqlserver" => style == Style::AtP,
        "sqlite" => matches!(style, Style::Question | Style::Dollar),
        _ => true,
    }
}

/// Names a script sets at run time (`.set("name", …)` in JS or Python).
pub(crate) fn script_sets(text: &str, out: &mut std::collections::BTreeSet<String>) {
    let mut rest = text;
    while let Some(i) = rest.find(".set(") {
        rest = &rest[i + 5..];
        let r = rest.trim_start();
        let Some(q) = r.chars().next().filter(|c| matches!(c, '"' | '\'' | '`')) else {
            continue;
        };
        let body = &r[1..];
        if let Some(end) = body.find(q)
            && end > 0
            && end <= 200
        {
            out.insert(body[..end].to_owned());
        }
    }
}

/// Every `{{name}}` in the strings of `v`.
pub(crate) fn placeholders_in(v: &Value, out: &mut std::collections::BTreeSet<String>) {
    match v {
        Value::String(s) if s.contains("{{") => rigel_model::env::placeholders(s, out),
        Value::Array(a) => a.iter().for_each(|x| placeholders_in(x, out)),
        Value::Object(m) => m.values().for_each(|x| placeholders_in(x, out)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_counted_outside_literals() {
        assert_eq!(
            sql_placeholders("SELECT * FROM t WHERE a = $1 AND b = $2"),
            (2, Some(Style::Dollar))
        );
        assert_eq!(
            sql_placeholders("SELECT '?' , \"x?\" FROM t WHERE a = ? -- why?\n AND b = ?"),
            (2, Some(Style::Question))
        );
        assert_eq!(
            sql_placeholders("SELECT * FROM t WHERE a = @P1 OR b = @p2"),
            (2, Some(Style::AtP))
        );
        assert_eq!(sql_placeholders("SELECT 1"), (0, None));
        assert!(is_document_statement("SELECT {\"op\": \"get\"}"));
        assert!(!is_document_statement("SELECT * FROM t"));
    }

    #[test]
    fn secret_names() {
        for n in ["password", "api_key", "API-KEY", "clientSecret", "session"] {
            assert!(is_secret_name(n), "{n}");
        }
        for n in [
            "token_url",
            "username",
            "base_url",
            "order_id",
            "session_id",
        ] {
            assert!(!is_secret_name(n), "{n}");
        }
    }

    #[test]
    fn literal_credentials_in_requests() {
        let mut r = Request::new("x", "GET", "https://u:pw@h/x?api_key=abc&page=2");
        r.auth = Auth::Bearer {
            token: "literal".into(),
        };
        r.headers = vec![
            KeyValue::new("Authorization", "{{auth}}"),
            KeyValue::new("X-Api-Key", "k"),
        ];
        let found: Vec<String> = request_literals(&r).into_iter().map(|x| x.0).collect();
        assert!(found.iter().any(|f| f == "auth.token"), "{found:?}");
        assert!(
            found.iter().any(|f| f.starts_with("headers[1]")),
            "{found:?}"
        );
        assert!(
            !found.iter().any(|f| f.starts_with("headers[0]")),
            "{found:?}"
        );
        assert!(found.iter().any(|f| f.contains("api_key")), "{found:?}");
        assert!(found.iter().any(|f| f.contains("password in the URL")));
    }
}
