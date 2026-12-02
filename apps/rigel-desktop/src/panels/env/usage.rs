//! "Where is this variable used": scan a collection for `{{name}}`.

use rigel_app_core::state::variables::find_spans;
use rigel_model::{Collection, Folder, Item, Request, Script};

/// One place a variable is referenced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    /// Request file path (collection-relative), or the folder path for
    /// folder/collection level auth and scripts. Empty for the root.
    pub path: String,
    /// Display name of the request or folder.
    pub owner: String,
    /// Which part: `url`, `headers`, `body`, `auth`, `scripts.pre_request`, ...
    pub field: String,
    /// The line that mentions it (trimmed, capped).
    pub snippet: String,
    /// True if `path` is a request that can be opened in a tab.
    pub is_request: bool,
}

/// Find every reference to variable `name` in `col`.
pub fn find_usages(col: &Collection, name: &str) -> Vec<Usage> {
    let mut out = Vec::new();
    folder(&col.root, name, &mut out);
    out
}

fn folder(f: &Folder, name: &str, out: &mut Vec<Usage>) {
    let owner = if f.path.is_empty() {
        "Collection".to_owned()
    } else {
        f.name.clone()
    };
    let mut hit = |field: &str, text: &str, script: bool| {
        if let Some(snippet) = mention(text, name, script) {
            out.push(Usage {
                path: f.path.clone(),
                owner: owner.clone(),
                field: field.to_owned(),
                snippet,
                is_request: false,
            });
        }
    };
    if let Ok(v) = serde_json::to_value(&f.auth) {
        walk("auth", &v, &mut |l, t| hit(l, t, false));
    }
    scripts(&f.scripts.pre_request, "scripts.pre_request", &mut hit);
    scripts(&f.scripts.tests, "scripts.tests", &mut hit);
    for item in &f.items {
        match item {
            Item::Folder(sub) => folder(sub, name, out),
            Item::Request(r) => request(&r.path, &r.request, name, out),
        }
    }
}

fn scripts(s: &Option<Script>, field: &str, hit: &mut impl FnMut(&str, &str, bool)) {
    if let Some(s) = s {
        hit(field, &s.code, true);
    }
}

fn request(path: &str, r: &Request, name: &str, out: &mut Vec<Usage>) {
    let mut hit = |field: &str, text: &str, script: bool| {
        if let Some(snippet) = mention(text, name, script) {
            out.push(Usage {
                path: path.to_owned(),
                owner: r.name.clone(),
                field: field.to_owned(),
                snippet,
                is_request: true,
            });
        }
    };
    hit("url", &r.url, false);
    for (label, v) in [
        ("params", serde_json::to_value(&r.params)),
        ("path_vars", serde_json::to_value(&r.path_vars)),
        ("headers", serde_json::to_value(&r.headers)),
        ("body", serde_json::to_value(&r.body)),
        ("auth", serde_json::to_value(&r.auth)),
    ] {
        if let Ok(v) = v {
            walk(label, &v, &mut |l, t| hit(l, t, false));
        }
    }
    scripts(&r.scripts.pre_request, "scripts.pre_request", &mut hit);
    scripts(&r.scripts.tests, "scripts.tests", &mut hit);
}

/// Visit every string leaf of a JSON value with `label` (the top-level field).
fn walk(label: &str, v: &serde_json::Value, f: &mut impl FnMut(&str, &str)) {
    match v {
        serde_json::Value::String(s) => f(label, s),
        serde_json::Value::Array(a) => a.iter().for_each(|x| walk(label, x, f)),
        serde_json::Value::Object(m) => m.values().for_each(|x| walk(label, x, f)),
        _ => {}
    }
}

/// A snippet if `text` references `name` as `{{name}}`; scripts also count
/// a quoted `"name"` / `'name'` (as in `pm.environment.get("name")`).
fn mention(text: &str, name: &str, script: bool) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let spans = find_spans(text);
    let at = spans.iter().find(|s| s.name == name).map(|s| s.start);
    let at = at.or_else(|| {
        script
            .then(|| {
                [format!("\"{name}\""), format!("'{name}'")]
                    .iter()
                    .filter_map(|q| text.find(q.as_str()))
                    .min()
            })
            .flatten()
    })?;
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = text[line_start..line_end].trim();
    let mut s: String = line.chars().take(120).collect();
    if line.chars().count() > 120 {
        s.push('…');
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{Auth, Body, CollectionMeta, KeyValue, RequestItem, Scripts};

    fn col() -> Collection {
        let mut get = Request::new("Get user", "GET", "{{base_url}}/users/{{ id }}");
        get.headers = vec![KeyValue::new("Authorization", "Bearer {{token}}")];
        let mut post = Request::new("Create", "POST", "{{base_url}}/users");
        post.body = Body::Json {
            text: "{\n  \"name\": \"x\",\n  \"tenant\": \"{{tenant}}\"\n}".into(),
        };
        post.auth = Auth::Bearer {
            token: "{{token}}".into(),
        };
        post.scripts = Scripts {
            pre_request: Some(Script {
                lang: Default::default(),
                code: "const t = pm.environment.get('tenant');".into(),
            }),
            tests: None,
            ..Default::default()
        };
        let sub = Folder {
            name: "Users".into(),
            seq: 0,
            path: "users".into(),
            auth: Auth::Bearer {
                token: "{{token}}".into(),
            },
            scripts: Scripts::default(),
            items: vec![Item::Request(RequestItem {
                path: "users/create.req.toml".into(),
                request: post,
            })],
        };
        Collection {
            meta: CollectionMeta {
                network: Default::default(),
                name: "c".into(),
                format: 1,
                description: None,
                variables: vec![],
                auth: Auth::Inherit,
                scripts: Scripts::default(),
                git: Default::default(),
            },
            root: Folder {
                name: "c".into(),
                seq: 0,
                path: String::new(),
                auth: Auth::Inherit,
                scripts: Scripts::default(),
                items: vec![
                    Item::Request(RequestItem {
                        path: "get.req.toml".into(),
                        request: get,
                    }),
                    Item::Folder(sub),
                ],
            },
            environments: vec![],
        }
    }

    #[test]
    fn finds_url_and_header_with_spaces() {
        let u = find_usages(&col(), "id");
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].field, "url");
        assert_eq!(u[0].path, "get.req.toml");
        assert!(u[0].is_request);
    }

    #[test]
    fn finds_across_fields_and_folders() {
        let u = find_usages(&col(), "token");
        let fields: Vec<_> = u
            .iter()
            .map(|x| (x.path.as_str(), x.field.as_str()))
            .collect();
        assert!(fields.contains(&("get.req.toml", "headers")));
        assert!(fields.contains(&("users/create.req.toml", "auth")));
        assert!(fields.contains(&("users", "auth")));
        assert_eq!(u.len(), 3);
    }

    #[test]
    fn body_snippet_is_the_matching_line() {
        let u = find_usages(&col(), "tenant");
        let body = u.iter().find(|x| x.field == "body").unwrap();
        assert!(body.snippet.contains("tenant"));
        assert!(!body.snippet.contains('\n'));
    }

    #[test]
    fn scripts_match_quoted_names_only_in_scripts() {
        let u = find_usages(&col(), "tenant");
        assert!(u.iter().any(|x| x.field == "scripts.pre_request"));
        // A quoted name in a URL is not a reference.
        assert!(mention("\"tenant\"", "tenant", false).is_none());
        assert!(mention("\"tenant\"", "tenant", true).is_some());
    }

    #[test]
    fn unknown_or_empty_name_has_no_usages() {
        assert!(find_usages(&col(), "nope").is_empty());
        assert!(find_usages(&col(), "").is_empty());
    }
}
