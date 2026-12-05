//! Round trips: export, import with our importers, compare what the format holds.

use rigel_model::{
    ApiKeyLocation, Auth, Body, Collection, Environment, Folder, Item, KeyValue, MultipartPart,
    Request, RequestItem, Script, ScriptLang, Scripts, Variable,
};

use crate::empty_collection;

fn req(name: &str, method: &str, url: &str) -> Request {
    Request::new(name, method, url)
}

fn item(r: Request) -> Item {
    Item::Request(RequestItem {
        path: String::new(),
        request: r,
    })
}

fn sample() -> Collection {
    let mut c = empty_collection("Shop API");
    let mut list = req("List users", "GET", "{{baseUrl}}/users");
    list.params = vec![KeyValue::new("page", "2"), KeyValue::new("q", "a%20b")];
    list.headers = vec![KeyValue::new("X-Trace", "{{trace}}")];
    list.auth = Auth::Bearer {
        token: "{{token}}".into(),
    };
    let mut create = req("Create user", "POST", "{{baseUrl}}/users");
    create.body = Body::Json {
        text: "{\"name\": \"{{who}}\"}".into(),
    };
    create.auth = Auth::Basic {
        username: "u".into(),
        password: "p".into(),
    };
    let mut form = req("Login", "POST", "https://x.test/login");
    form.body = Body::FormUrlencoded {
        fields: vec![KeyValue::new("user", "ann"), KeyValue::new("pw", "s3")],
    };
    form.auth = Auth::ApiKey {
        key: "X-Key".into(),
        value: "k1".into(),
        location: ApiKeyLocation::Header,
    };
    let mut up = req("Upload", "PUT", "https://x.test/up");
    up.body = Body::Multipart {
        parts: vec![
            MultipartPart::text("title", "hello"),
            MultipartPart {
                file: Some("a.png".into()),
                ..MultipartPart::text("file", "")
            },
        ],
    };
    let folder = Folder {
        name: "Users".into(),
        seq: 1,
        path: String::new(),
        auth: Auth::Inherit,
        scripts: Scripts::default(),
        items: vec![item(list), item(create)],
    };
    c.root.items = vec![Item::Folder(folder), item(form), item(up)];
    c.meta.variables = vec![Variable {
        key: "baseUrl".into(),
        value: "https://api.test".into(),
        ..Default::default()
    }];
    c.environments = vec![Environment {
        name: "staging".into(),
        color: None,
        variables: vec![
            Variable {
                key: "token".into(),
                value: "tok".into(),
                ..Default::default()
            },
            Variable {
                key: "pw".into(),
                value: "hunter2".into(),
                secret: true,
                ..Default::default()
            },
        ],
    }];
    c
}

type Row = (String, String, Vec<(String, String)>, String, String);

fn rows(c: &Collection) -> Vec<Row> {
    c.flatten()
        .iter()
        .map(|(_, i)| {
            let r = &i.request;
            let mut url = r.url.clone();
            let q: Vec<String> = r
                .params
                .iter()
                .filter(|p| p.enabled)
                .map(|p| format!("{}={}", p.key, p.value))
                .collect();
            if !q.is_empty() {
                url = format!("{url}?{}", q.join("&"));
            }
            let mut headers: Vec<(String, String)> = r
                .headers
                .iter()
                .filter(|h| h.enabled)
                .map(|h| (h.key.clone(), h.value.clone()))
                .collect();
            headers.sort();
            let body = match &r.body {
                Body::None => "none".to_owned(),
                Body::Json { text } => format!("json:{text}"),
                Body::FormUrlencoded { fields } => format!("form:{}", fields.len()),
                Body::Multipart { parts } => format!("multipart:{}", parts.len()),
                other => format!("{other:?}"),
            };
            let auth = match &r.auth {
                Auth::Inherit => "inherit",
                Auth::None => "none",
                Auth::Basic { .. } => "basic",
                Auth::Bearer { .. } => "bearer",
                Auth::ApiKey { .. } => "apikey",
                _ => "other",
            };
            (r.method.clone(), url, headers, body, auth.to_owned())
        })
        .collect()
}

#[test]
fn insomnia_round_trip() {
    let c = sample();
    let out = super::insomnia_with_warnings(&c);
    let v: serde_json::Value = serde_json::from_str(&out.text).unwrap();
    assert_eq!(v["__export_format"], 4);
    assert!(out.text.contains("{{ _.baseUrl }}"));
    let back = crate::import(&out.text, None).unwrap().collection;
    assert_eq!(back.meta.name, "Shop API");
    assert_eq!(rows(&back), rows(&c));
    assert_eq!(back.environments.len(), 1);
    assert_eq!(back.environments[0].name, "staging");
    // Collection variables go into the environments on import (ADR 0030).
    assert!(back.meta.variables.is_empty());
    assert!(
        back.environments[0]
            .variables
            .iter()
            .any(|v| v.key == "baseUrl")
    );
    let tok = back.environments[0]
        .variables
        .iter()
        .find(|v| v.key == "token")
        .unwrap();
    assert_eq!(tok.value, "tok");
    // Secret exported blank, with a warning.
    let pw = back.environments[0]
        .variables
        .iter()
        .find(|v| v.key == "pw")
        .unwrap();
    assert!(pw.value.is_empty());
    assert!(out.warnings.iter().any(|w| w.contains("pw")));
    assert!(!out.text.contains("hunter2"));
}

#[test]
fn insomnia_warns_on_scripts_and_unsupported_auth() {
    let mut c = empty_collection("S");
    let mut r = req("A", "GET", "https://x.test");
    r.scripts.pre_request = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.x()".into(),
    });
    r.auth = Auth::Jwt(Default::default());
    c.root.items = vec![item(r)];
    let out = super::insomnia_with_warnings(&c);
    assert!(out.warnings.iter().any(|w| w.contains("scripts")));
    assert!(out.warnings.iter().any(|w| w.contains("jwt")));
}

#[test]
fn bruno_round_trip() {
    let c = sample();
    let dir = tempfile::tempdir().unwrap();
    let out = super::write_bruno(&c, dir.path()).unwrap();
    assert!(dir.path().join("bruno.json").is_file());
    assert!(dir.path().join("users/folder.bru").is_file());
    assert!(dir.path().join("environments/staging.bru").is_file());
    let back = crate::bruno::import_dir(dir.path()).unwrap().collection;
    assert_eq!(back.meta.name, "Shop API");
    assert_eq!(rows(&back), rows(&c));
    assert_eq!(back.environments.len(), 1);
    let env = &back.environments[0];
    assert!(
        env.variables
            .iter()
            .any(|v| v.key == "token" && v.value == "tok")
    );
    let pw = env.variables.iter().find(|v| v.key == "pw").unwrap();
    assert!(pw.secret && pw.value.is_empty());
    assert!(out.warnings.iter().any(|w| w.contains("pw")));
    // The secret value never reaches disk.
    let text = std::fs::read_to_string(dir.path().join("environments/staging.bru")).unwrap();
    assert!(!text.contains("hunter2"));
}

#[test]
fn bruno_keeps_multiline_bodies_and_scripts() {
    let mut c = empty_collection("M");
    let mut r = req("Big", "POST", "https://x.test");
    r.body = Body::Json {
        text: "{\n  \"a\": 1\n}".into(),
    };
    r.scripts.pre_request = Some(Script {
        lang: ScriptLang::Js,
        code: "const a = 1;\n\nlog(a);".into(),
    });
    r.headers = vec![KeyValue {
        enabled: false,
        ..KeyValue::new("X-Off", "1")
    }];
    c.root.items = vec![item(r)];
    let dir = tempfile::tempdir().unwrap();
    super::write_bruno(&c, dir.path()).unwrap();
    let back = crate::bruno::import_dir(dir.path()).unwrap().collection;
    let r = &back.flatten()[0].1.request;
    assert_eq!(
        r.body,
        Body::Json {
            text: "{\n  \"a\": 1\n}".into()
        }
    );
    assert_eq!(
        r.scripts.pre_request.as_ref().unwrap().code,
        "const a = 1;\n\nlog(a);"
    );
    assert!(!r.headers[0].enabled);
}

#[test]
fn curl_round_trip_and_comment_header() {
    let c = sample();
    let out = super::curl_with_warnings(&c, None);
    assert!(out.text.contains("# Users / List users"));
    assert!(out.text.contains("{{baseUrl}}/users"));
    let back = crate::import(&out.text, Some("curl")).unwrap().collection;
    let a = rows(&c);
    let b = rows(&back);
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(&b) {
        assert_eq!(x.0, y.0, "method");
        assert_eq!(x.1, y.1, "url");
        assert_eq!(x.3.split(':').next(), y.3.split(':').next(), "body kind");
    }
}

#[test]
fn curl_resolves_against_environment_but_not_secrets() {
    let mut c = sample();
    c.environments[0].variables.push(Variable {
        key: "who".into(),
        value: "ann".into(),
        ..Default::default()
    });
    c.environments[0].variables.push(Variable {
        key: "trace".into(),
        value: "t1".into(),
        secret: true,
        ..Default::default()
    });
    let env = c.environments[0].clone();
    let out = super::curl_with_warnings(&c, Some(&env));
    assert!(out.text.contains("https://api.test/users"));
    assert!(out.text.contains("Authorization: Bearer tok"));
    assert!(out.text.contains("\"name\": \"ann\""));
    assert!(out.text.contains("{{trace}}"));
    assert!(!out.text.contains("t1"));
    assert!(out.warnings.iter().any(|w| w.contains("trace")));
}

#[test]
fn curl_resolves_dynamic_variables_and_trims_json_newline() {
    let mut c = sample();
    let mut r = req("Make", "POST", "https://x.test/p");
    r.body = Body::Json {
        text: "{\"name\": \"{{$randomProductName}}\", \"id\": \"{{ $guid }}\"}\n".into(),
    };
    c.root.items = vec![item(r)];
    let env = c.environments[0].clone();
    let out = super::curl_with_warnings(&c, Some(&env));
    assert!(!out.text.contains("{{"), "{}", out.text);
    assert!(
        out.text.contains("\"}' \n") || out.text.contains("\"}'\n"),
        "{}",
        out.text
    );
    // Without an environment nothing is resolved.
    let out = super::curl_with_warnings(&c, None);
    assert!(out.text.contains("{{$randomProductName}}"), "{}", out.text);
}

#[test]
fn curl_quotes_single_quotes_and_warns_on_scripts() {
    let mut c = empty_collection("Q");
    let mut r = req("It's", "POST", "https://x.test");
    r.body = Body::Raw {
        text: "it's".into(),
        content_type: None,
    };
    r.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: "x".into(),
    });
    c.root.items = vec![item(r)];
    let out = super::curl_with_warnings(&c, None);
    assert!(out.text.contains(r"'it'\''s'"));
    assert!(out.warnings.iter().any(|w| w.contains("scripts")));
    let back = crate::import(&out.text, Some("curl")).unwrap().collection;
    let body = &back.flatten()[0].1.request.body;
    assert!(matches!(body, Body::Raw { text, .. } if text == "it's"));
}

#[test]
fn openapi_yaml_re_imports() {
    let c = sample();
    let json = super::openapi_with_warnings(&c);
    let yaml = super::openapi_yaml_with_warnings(&c);
    assert!(!yaml.text.trim_start().starts_with('{'));
    assert!(yaml.text.contains("openapi:"));
    let a = crate::import(&json.text, Some("openapi"))
        .unwrap()
        .collection;
    let b = crate::import(&yaml.text, Some("openapi"))
        .unwrap()
        .collection;
    let key = |c: &Collection| {
        let mut v: Vec<_> = c
            .flatten()
            .iter()
            .map(|(_, i)| (i.request.method.clone(), i.request.url.clone()))
            .collect();
        v.sort();
        v
    };
    assert_eq!(key(&a), key(&b));
    assert_eq!(key(&a).len(), 4);
}

#[test]
fn postman_environment_blanks_secrets() {
    let c = sample();
    let out = super::postman_environment_with_warnings(&c.environments[0]);
    assert!(!out.text.contains("hunter2"));
    assert!(out.warnings.iter().any(|w| w.contains("pw")));
    let back = crate::import(&out.text, None).unwrap();
    assert_eq!(back.collection.environments[0].name, "staging");
}
