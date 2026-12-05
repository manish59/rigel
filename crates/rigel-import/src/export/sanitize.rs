//! Exports never carry credentials (ADR 0029): before any export the collection is
//! copied with every secret blanked.
//!
//! Blanked: auth credentials (usernames, passwords, tokens, keys, client and consumer
//! secrets, private keys), values of credential headers (`Authorization`, `Cookie`,
//! API-key headers) and query parameters (`api_key`, `access_token`, …), and the
//! values of variables that are marked secret or whose name says they hold a
//! credential (`password`, `token`, `api_key`, `username`, …), in the collection and
//! in every environment. A value that is only a reference is kept: `{{variable}}`
//! templates and secret references (`keychain://…`), so the export still says where
//! the value comes from. Request bodies are exported as they are.

use rigel_model::{Auth, Collection, Environment, Folder, Item, KeyValue, Request, Variable};
use serde_json::Value;

/// Auth fields that hold a credential (in the serialized form of [`Auth`]).
const AUTH_FIELDS: [&str; 18] = [
    "username",
    "password",
    "token",
    "value",
    "client_secret",
    "secret",
    "secret_key",
    "access_key",
    "session_token",
    "consumer_secret",
    "token_secret",
    "refresh_token",
    "access_token",
    "client_token",
    "private_key",
    "user",
    // Hawk: the key and its id (an API key's `key` is the header name; see below).
    "hawk:key",
    "hawk:id",
];

/// Header names whose value is a credential (lowercase).
const SECRET_HEADERS: [&str; 9] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "x-api-key",
    "api-key",
    "apikey",
    "x-auth-token",
    "x-access-token",
    "x-csrf-token",
];

/// Words in a variable, parameter or header name that mean "credential" (lowercase,
/// `-` and `_` removed before matching).
const SECRET_WORDS: [&str; 12] = [
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "apikey",
    "privatekey",
    "username",
    "credential",
    "sessionid",
    "clientsecret",
    "accesskey",
];

/// True when `v` only points at where the value comes from (kept in exports).
pub fn is_reference_value(v: &str) -> bool {
    let t = v.trim();
    t.is_empty() || t.contains("{{") || rigel_model::is_reference(t)
}

/// True when a variable, header or parameter named `name` holds a credential.
pub fn is_secret_name(name: &str) -> bool {
    let n: String = name
        .chars()
        .filter(|c| *c != '-' && *c != '_' && *c != ' ')
        .flat_map(char::to_lowercase)
        .collect();
    // Where a credential is fetched from is not one (`token_url`, `auth_endpoint`).
    let locator = ["url", "uri", "endpoint", "path", "host"]
        .iter()
        .any(|s| n.ends_with(s));
    !locator && (n == "user" || n == "auth" || SECRET_WORDS.iter().any(|w| n.contains(w)))
}

#[derive(Default)]
struct Cx {
    /// Where something was blanked (for one summary warning).
    blanked: Vec<String>,
}

impl Cx {
    fn note(&mut self, what: String) {
        if !self.blanked.contains(&what) {
            self.blanked.push(what);
        }
    }

    fn auth(&mut self, a: &mut Auth, at: &str) {
        let Ok(mut v) = serde_json::to_value(&*a) else {
            return;
        };
        let hawk = v.get("type").and_then(Value::as_str) == Some("hawk");
        let mut changed = false;
        if let Some(obj) = v.as_object_mut() {
            for (k, val) in obj.iter_mut() {
                let field = if hawk && (k == "key" || k == "id") {
                    format!("hawk:{k}")
                } else {
                    k.clone()
                };
                if !AUTH_FIELDS.contains(&field.as_str()) {
                    continue;
                }
                if let Value::String(s) = val
                    && !is_reference_value(s)
                {
                    s.clear();
                    changed = true;
                }
            }
        }
        if changed && let Ok(back) = serde_json::from_value(v) {
            *a = back;
            self.note(format!("auth credentials ({at})"));
        }
    }

    fn pairs(&mut self, kv: &mut [KeyValue], headers: bool, at: &str) {
        for p in kv {
            let name = p.key.to_ascii_lowercase();
            let secret =
                (headers && SECRET_HEADERS.contains(&name.as_str())) || is_secret_name(&p.key);
            if secret && !is_reference_value(&p.value) {
                p.value.clear();
                self.note(format!(
                    "{} \"{}\" ({at})",
                    if headers { "header" } else { "parameter" },
                    p.key
                ));
            }
        }
    }

    fn vars(&mut self, vars: &mut [Variable], at: &str) {
        for v in vars {
            if (v.secret || is_secret_name(&v.key)) && !is_reference_value(&v.value) {
                v.value.clear();
                self.note(format!("variable \"{}\" ({at})", v.key));
            }
        }
    }

    fn request(&mut self, r: &mut Request) {
        let at = r.name.clone();
        self.auth(&mut r.auth, &at);
        self.pairs(&mut r.headers, true, &at);
        self.pairs(&mut r.params, false, &at);
        // The URL repeats the query parameters.
        if let Some((base, query)) = r.url.split_once('?') {
            let (query, frag) = match query.split_once('#') {
                Some((q, f)) => (q, Some(f)),
                None => (query, None),
            };
            let mut hit = false;
            let parts: Vec<String> = query
                .split('&')
                .map(|kv| match kv.split_once('=') {
                    Some((k, v)) if is_secret_name(k) && !is_reference_value(v) => {
                        hit = true;
                        format!("{k}=")
                    }
                    _ => kv.to_owned(),
                })
                .collect();
            if hit {
                self.note(format!("URL parameters ({at})"));
                r.url = format!(
                    "{base}?{}{}",
                    parts.join("&"),
                    frag.map(|f| format!("#{f}")).unwrap_or_default()
                );
            }
        }
    }

    fn folder(&mut self, f: &mut Folder) {
        let at = if f.name.is_empty() {
            "collection".to_owned()
        } else {
            f.name.clone()
        };
        self.auth(&mut f.auth, &at);
        for it in &mut f.items {
            match it {
                Item::Folder(sub) => self.folder(sub),
                Item::Request(r) => self.request(&mut r.request),
            }
        }
    }

    fn warning(self) -> Vec<String> {
        if self.blanked.is_empty() {
            return vec![];
        }
        let n = self.blanked.len();
        let shown: Vec<&str> = self.blanked.iter().take(5).map(String::as_str).collect();
        vec![format!(
            "secrets are left blank: {}{}",
            shown.join(", "),
            if n > 5 {
                format!(" and {} more", n - 5)
            } else {
                String::new()
            }
        )]
    }
}

/// A copy of `c` with every credential blanked, and one warning saying what was.
pub fn collection_without_secrets(c: &Collection) -> (Collection, Vec<String>) {
    let mut c = c.clone();
    let mut cx = Cx::default();
    cx.auth(&mut c.meta.auth, "collection");
    cx.vars(&mut c.meta.variables, "collection");
    cx.folder(&mut c.root);
    for e in &mut c.environments {
        let at = format!("environment {}", e.name);
        cx.vars(&mut e.variables, &at);
    }
    (c, cx.warning())
}

/// A copy of `r` with every credential blanked, and one warning saying what was.
pub fn request_without_secrets(r: &Request) -> (Request, Vec<String>) {
    let mut r = r.clone();
    let mut cx = Cx::default();
    cx.request(&mut r);
    (r, cx.warning())
}

/// A copy of `e` with every credential blanked, and one warning saying what was.
pub fn environment_without_secrets(e: &Environment) -> (Environment, Vec<String>) {
    let mut e = e.clone();
    let mut cx = Cx::default();
    let at = format!("environment {}", e.name);
    cx.vars(&mut e.variables, &at);
    (e, cx.warning())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rigel_model::{RequestItem, Variable};

    /// Values a test seeds; none may appear in any export.
    pub const SEEDS: [&str; 8] = [
        "s3cr3t-pass",
        "alice-the-user",
        "tok-abcdef",
        "api-key-123",
        "cookie-session-9",
        "aws-secret-xyz",
        "env-secret-777",
        "coll-secret-555",
    ];

    /// A collection with a credential everywhere one can be.
    pub fn seeded() -> Collection {
        let mut c = crate::empty_collection("Seeded");
        c.meta.auth = Auth::Basic {
            username: "alice-the-user".into(),
            password: "s3cr3t-pass".into(),
        };
        c.meta.variables = vec![
            Variable {
                key: "token".into(),
                value: "coll-secret-555".into(),
                secret: true,
                ..Default::default()
            },
            Variable {
                key: "base".into(),
                value: "https://api.test".into(),
                ..Default::default()
            },
        ];
        let mut r = Request::new("Get", "GET", "{{base}}/x?api_key=api-key-123");
        r.auth = Auth::Bearer {
            token: "tok-abcdef".into(),
        };
        r.headers = vec![
            KeyValue::new("Cookie", "cookie-session-9"),
            KeyValue::new("X-Trace", "keep-me"),
            KeyValue::new("X-Api-Key", "{{api_key}}"),
        ];
        r.params = vec![KeyValue::new("api_key", "api-key-123")];
        let mut r2 = Request::new("Signed", "POST", "{{base}}/y");
        r2.auth = Auth::AwsSigV4(rigel_model::AwsSigV4Auth {
            access_key: "{{aws_key}}".into(),
            secret_key: "aws-secret-xyz".into(),
            region: "eu-west-1".into(),
            service: "execute-api".into(),
            ..Default::default()
        });
        let item = |r: Request| {
            Item::Request(RequestItem {
                path: String::new(),
                request: r,
            })
        };
        c.root.items = vec![
            item(r),
            Item::Folder(Folder {
                name: "Sub".into(),
                seq: 2,
                path: "sub".into(),
                auth: Auth::Inherit,
                scripts: Default::default(),
                items: vec![item(r2)],
            }),
        ];
        c.environments.push(Environment {
            name: "Dev".into(),
            color: None,
            variables: vec![
                Variable {
                    key: "password".into(),
                    value: "env-secret-777".into(),
                    ..Default::default()
                },
                Variable {
                    key: "base".into(),
                    value: "https://dev.test".into(),
                    ..Default::default()
                },
            ],
        });
        c
    }

    #[test]
    fn blanks_every_credential_and_keeps_references() {
        let (c, w) = collection_without_secrets(&seeded());
        let dump = format!("{c:?}");
        for s in SEEDS {
            assert!(!dump.contains(s), "{s} survived: {dump}");
        }
        assert!(dump.contains("keep-me"));
        assert!(dump.contains("{{api_key}}") && dump.contains("{{aws_key}}"));
        assert!(dump.contains("https://dev.test") && dump.contains("eu-west-1"));
        assert_eq!(w.len(), 1);
        assert!(w[0].starts_with("secrets are left blank"), "{w:?}");
        let (_, none) = collection_without_secrets(&crate::empty_collection("x"));
        assert!(none.is_empty());
    }

    #[test]
    fn secret_names() {
        for n in [
            "password",
            "DB_PASSWORD",
            "api-key",
            "accessToken",
            "username",
            "user",
        ] {
            assert!(is_secret_name(n), "{n}");
        }
        for n in [
            "base_url",
            "region",
            "X-Trace",
            "userId_count",
            "token_url",
            "auth_endpoint",
        ] {
            assert!(!is_secret_name(n), "{n}");
        }
    }
}
