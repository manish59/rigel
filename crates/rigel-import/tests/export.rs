use bytes::Bytes;
use rigel_engine::http::{HttpResponse, PreparedBody, PreparedPart, PreparedRequest, Timing};
use rigel_import::Importer;
use rigel_import::export;
use rigel_import::har::HarImporter;
use rigel_import::postman::PostmanImporter;
use rigel_import::postman_env::PostmanEnvImporter;
use rigel_model::*;
use rigel_script::Header;
use serde_json::Value;

const V21: &str = include_str!("fixtures/postman/v21.json");
const V20: &str = include_str!("fixtures/postman/v20.json");
const AUTH_ALL: &str = include_str!("fixtures/postman/auth_all.json");
const INS_V4: &str = include_str!("fixtures/insomnia/v4.json");
const HAR: &str = include_str!("fixtures/har/sample.har");

fn roundtrip(name: &str, src: &str) {
    let a = PostmanImporter.import(src).unwrap().collection;
    let exported = export::postman_with_warnings(&a);
    let b = PostmanImporter.import(&exported.text).unwrap();
    assert_eq!(a, b.collection, "{name}: collection changed in round trip");
    // Exporting again is stable.
    assert_eq!(
        export::postman(&b.collection),
        exported.text,
        "{name}: export is not idempotent"
    );
}

#[test]
fn postman_round_trips_existing_fixtures() {
    roundtrip("v21", V21);
    roundtrip("v20", V20);
    roundtrip("auth_all", AUTH_ALL);
}

#[test]
fn postman_round_trips_other_importers_output() {
    // Insomnia fixture exercises params, path-less urls, multipart files, graphql.
    let a = rigel_import::insomnia::InsomniaImporter
        .import(INS_V4)
        .unwrap()
        .collection;
    let text = export::postman(&a);
    let b = PostmanImporter.import(&text).unwrap().collection;
    assert_eq!(a.root, b.root);
    assert_eq!(a.meta.name, b.meta.name);

    let har = HarImporter.import(HAR).unwrap().collection;
    let b = PostmanImporter
        .import(&export::postman(&har))
        .unwrap()
        .collection;
    assert_eq!(har.root, b.root);
}

#[test]
fn postman_output_is_valid_v21() {
    let c = PostmanImporter.import(V21).unwrap().collection;
    let v: Value = serde_json::from_str(&export::postman(&c)).unwrap();
    assert!(
        v["info"]["schema"]
            .as_str()
            .unwrap()
            .contains("collection/v2.1.0")
    );
    let first = &v["item"][0];
    assert!(first["name"].is_string());
    // Requests carry a structured URL, not only a string.
    fn find_req(v: &Value) -> Option<&Value> {
        v.as_array()?.iter().find_map(|i| {
            if i.get("request").is_some() {
                Some(i)
            } else {
                find_req(&i["item"])
            }
        })
    }
    let r = find_req(&v["item"]).unwrap();
    assert!(r["request"]["url"]["raw"].is_string());
    assert!(r["request"]["url"]["host"].is_array());
}

#[test]
fn postman_export_warns_about_unrepresentable_things() {
    let mut c = PostmanImporter.import(V21).unwrap().collection;
    let mut r = Request::new("odd", "GET", "https://x.test/a");
    r.scripts.tests = Some(Script {
        lang: ScriptLang::Python,
        code: "print(1)".into(),
    });
    r.settings.timeout_ms = Some(500);
    r.settings.disabled_auto_headers = vec!["Content-Type".into()];
    r.body = Body::Raw {
        text: "x".into(),
        content_type: Some("application/x-custom".into()),
    };
    r.auth = Auth::OAuth1(OAuth1Auth {
        placement: OAuth1Placement::Body,
        ..Default::default()
    });
    c.root.items.push(Item::Request(RequestItem {
        path: String::new(),
        request: r,
    }));
    c.environments.push(Environment {
        color: Default::default(),
        name: "e".into(),
        variables: vec![Variable {
            description: Default::default(),
            key: "tok".into(),
            value: "topsecret".into(),
            secret: true,
            enabled: true,
        }],
        hosts: Default::default(),
    });
    let e = export::postman_with_warnings(&c);
    for needle in [
        "not JavaScript",
        "timeout",
        "disabled automatic headers",
        "application/x-custom",
        "body placement",
        "environment(s)",
    ] {
        assert!(
            e.warnings.iter().any(|w| w.contains(needle)),
            "missing warning {needle}: {:?}",
            e.warnings
        );
    }
    assert!(!e.text.contains("topsecret"));
}

#[test]
fn postman_environment_round_trip() {
    let env = Environment {
        color: Default::default(),
        name: "Prod".into(),
        variables: vec![
            Variable {
                description: Default::default(),
                key: "a".into(),
                value: "1".into(),
                secret: false,
                enabled: true,
            },
            Variable {
                description: Default::default(),
                key: "b".into(),
                value: "off".into(),
                secret: false,
                enabled: false,
            },
            Variable {
                description: Default::default(),
                key: "key".into(),
                value: "hunter2".into(),
                secret: true,
                enabled: true,
            },
        ],
        hosts: Default::default(),
    };
    let e = export::postman_environment_with_warnings(&env);
    assert!(!e.text.contains("hunter2"));
    assert_eq!(e.warnings.len(), 1);
    let back = PostmanEnvImporter.import(&e.text).unwrap().collection;
    let got = &back.environments[0];
    assert_eq!(got.name, "Prod");
    assert_eq!(got.variables[0], env.variables[0]);
    assert_eq!(got.variables[1], env.variables[1]);
    assert_eq!(
        got.variables[2],
        Variable {
            value: String::new(),
            ..env.variables[2].clone()
        }
    );
}

fn h(k: &str, v: &str) -> Header {
    Header {
        key: k.into(),
        value: v.into(),
    }
}

fn response(status: u16, body: &'static [u8]) -> HttpResponse {
    HttpResponse {
        status,
        status_text: "OK".into(),
        http_version: "HTTP/1.1".into(),
        final_url: "https://api.example.com/x".into(),
        headers: vec![
            h("Content-Type", "application/json"),
            h("Set-Cookie", "sid=1; Path=/; HttpOnly"),
            h("Location", "https://api.example.com/y"),
        ],
        body: Bytes::from_static(body),
        spool: None,
        request: None,
        timing: Timing {
            headers_ms: 30,
            total_ms: 50,
            ..Timing::default()
        },
    }
}

#[test]
fn har_export_structure() {
    let get = PreparedRequest {
        method: "GET".into(),
        url: "https://api.example.com/users?page=2&q=a%20b".into(),
        headers: vec![h("Accept", "*/*"), h("Cookie", "a=1; b=2")],
        body: PreparedBody::None,
    };
    let post = PreparedRequest {
        method: "POST".into(),
        url: "https://api.example.com/login".into(),
        headers: vec![h("Content-Type", "application/x-www-form-urlencoded")],
        body: PreparedBody::Bytes(Bytes::from_static(b"u=ada&p=x%20y")),
    };
    let upload = PreparedRequest {
        method: "PUT".into(),
        url: "https://api.example.com/up".into(),
        headers: vec![],
        body: PreparedBody::Multipart(vec![
            PreparedPart {
                key: "t".into(),
                value: Bytes::from_static(b"v"),
                ..PreparedPart::default()
            },
            PreparedPart {
                key: "f".into(),
                value: Bytes::from_static(b"\xff\x00"),
                file_name: Some("a.bin".into()),
                ..PreparedPart::default()
            },
        ]),
    };
    let text = export::har::har_at(
        &[
            (get, response(200, b"{\"ok\":true}")),
            (post, response(201, b"\xff\xfe")),
            (upload, response(204, b"")),
        ],
        1_709_164_800_123,
    );
    let v: Value = serde_json::from_str(&text).unwrap();
    let log = &v["log"];
    assert_eq!(log["version"], "1.2");
    assert_eq!(log["creator"]["name"], "Rigel");
    let e = log["entries"].as_array().unwrap();
    assert_eq!(e.len(), 3);
    assert_eq!(e[0]["startedDateTime"], "2024-02-29T00:00:00.123Z");
    assert_eq!(e[0]["time"], 50);
    assert_eq!(e[0]["timings"]["wait"], 30);
    assert_eq!(e[0]["timings"]["receive"], 20);
    assert_eq!(e[0]["request"]["queryString"][1]["value"], "a b");
    assert_eq!(e[0]["request"]["cookies"][1]["name"], "b");
    assert_eq!(e[0]["response"]["status"], 200);
    assert_eq!(e[0]["response"]["content"]["text"], "{\"ok\":true}");
    assert_eq!(e[0]["response"]["cookies"][0]["name"], "sid");
    assert_eq!(e[0]["response"]["redirectURL"], "https://api.example.com/y");
    // Form body has parsed params; binary response is base64.
    assert_eq!(e[1]["request"]["postData"]["params"][1]["value"], "x y");
    assert_eq!(e[1]["response"]["content"]["encoding"], "base64");
    assert_eq!(e[1]["response"]["content"]["text"], "//4=");
    // Multipart parts: text value and a file name.
    let params = &e[2]["request"]["postData"]["params"];
    assert_eq!(params[0]["value"], "v");
    assert_eq!(params[1]["fileName"], "a.bin");
}

#[test]
fn har_export_round_trips_through_har_import() {
    let req = PreparedRequest {
        method: "POST".into(),
        url: "https://api.example.com/users?page=2".into(),
        headers: vec![h("Content-Type", "application/json"), h("X-A", "1")],
        body: PreparedBody::Bytes(Bytes::from_static(b"{\"a\":1}")),
    };
    let text = export::har(&[(req, response(200, b"{}"))]);
    let imp = HarImporter.import(&text).unwrap();
    let r = &imp.collection.flatten()[0].1.request;
    assert_eq!(r.method, "POST");
    assert_eq!(r.url, "https://api.example.com/users");
    assert_eq!(r.params, [KeyValue::new("page", "2")]);
    assert_eq!(
        r.body,
        Body::Json {
            text: "{\"a\":1}".into()
        }
    );
    assert_eq!(r.headers.len(), 2);
}

#[test]
fn har_collection_export_and_reimport() {
    let c = PostmanImporter.import(V21).unwrap().collection;
    let text = export::har_collection(&c);
    let v: Value = serde_json::from_str(&text).unwrap();
    let n = v["log"]["entries"].as_array().unwrap().len();
    assert_eq!(n, c.flatten().len());
    let back = HarImporter.import(&text).unwrap();
    assert_eq!(back.collection.flatten().len(), n);
}

#[test]
fn postman_examples_export_and_round_trip() {
    let c = PostmanImporter.import(V21).unwrap().collection;
    let text = export::postman(&c);
    assert!(text.contains("\"code\": 204"));
    let b = PostmanImporter.import(&text).unwrap().collection;
    let got: Vec<_> = b
        .flatten()
        .into_iter()
        .flat_map(|(_, r)| r.request.examples.clone())
        .collect();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].name, "ok");
    assert_eq!(got[1].status, 204);
}

#[test]
fn postman_export_writes_rigel_as_pm_and_import_keeps_pm() {
    let mut c = rigel_import::empty_collection("Names");
    let mut r = Request::new("A", "GET", "https://x.test/a");
    r.scripts.pre_request = Some(Script {
        lang: ScriptLang::Js,
        code: "rigel.environment.set(\"t\", \"1\");".into(),
    });
    r.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: "rigel.test(\"rigel.test in a name stays\", () => {\n  rigel.expect(pm.response.code).to.equal(200); // rigel.x\n  pm.rigel.send(\"a\");\n});"
            .into(),
    });
    c.root.items = vec![Item::Request(RequestItem {
        path: "a.req.toml".into(),
        request: r,
    })];
    let text = export::postman(&c);
    let v: Value = serde_json::from_str(&text).unwrap();
    let exec = |i: usize| {
        v["item"][0]["event"][i]["script"]["exec"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(exec(0), "pm.environment.set(\"t\", \"1\");");
    assert_eq!(
        exec(1),
        "pm.test(\"rigel.test in a name stays\", () => {\n  pm.expect(pm.response.code).to.equal(200); // rigel.x\n  pm.rigel.send(\"a\");\n});"
    );
    assert!(!text.contains("rigel.environment") && !text.contains("rigel.expect"));
    // Importing it back keeps `pm.` as written.
    let back = PostmanImporter.import(&text).unwrap().collection;
    let Item::Request(it) = &back.root.items[0] else {
        panic!("{:?}", back.root.items)
    };
    assert_eq!(
        it.request.scripts.pre_request.as_ref().unwrap().code,
        "pm.environment.set(\"t\", \"1\");"
    );
    assert!(
        it.request
            .scripts
            .tests
            .as_ref()
            .unwrap()
            .code
            .starts_with("pm.test(")
    );
}
