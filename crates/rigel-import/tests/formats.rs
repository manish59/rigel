use std::path::PathBuf;

use rigel_import::bruno::{self, BrunoImporter};
use rigel_import::har::{self, HarImporter, HarOptions};
use rigel_import::insomnia::InsomniaImporter;
use rigel_import::postman_env::PostmanEnvImporter;
use rigel_import::{ImportError, Importer};
use rigel_model::*;

const HAR: &str = include_str!("fixtures/har/sample.har");
const INS_V4: &str = include_str!("fixtures/insomnia/v4.json");
const INS_V4_YAML: &str = include_str!("fixtures/insomnia/v4.yaml");
const INS_V5: &str = include_str!("fixtures/insomnia/v5.yaml");
const PM_ENV: &str = include_str!("fixtures/postman/env.json");

fn req(c: &Collection, name: &str) -> Request {
    c.flatten()
        .into_iter()
        .find(|(_, r)| r.request.name == name)
        .unwrap_or_else(|| panic!("no request {name}"))
        .1
        .request
        .clone()
}

fn folder<'a>(f: &'a Folder, name: &str) -> &'a Folder {
    f.items
        .iter()
        .find_map(|i| match i {
            Item::Folder(f) if f.name == name => Some(f),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no folder {name}"))
}

fn has_warning(w: &[String], needle: &str) -> bool {
    w.iter().any(|w| w.contains(needle))
}

// ---- HAR --------------------------------------------------------------------

#[test]
fn har_groups_by_host_and_cleans_requests() {
    let imp = HarImporter.import(HAR).unwrap();
    let c = &imp.collection;
    assert_eq!(c.meta.name, "Shop session");
    let hosts: Vec<_> = c
        .root
        .items
        .iter()
        .map(|i| match i {
            Item::Folder(f) => f.name.as_str(),
            Item::Request(_) => "?",
        })
        .collect();
    assert_eq!(
        hosts,
        ["api.example.com", "login.example.org", "cdn.example.com"]
    );

    let get = req(c, "GET /users");
    assert_eq!(get.url, "https://api.example.com/users");
    assert_eq!(
        get.params,
        [KeyValue::new("page", "2"), KeyValue::new("q", "a%20b")]
    );
    let header_names: Vec<_> = get.headers.iter().map(|h| h.key.as_str()).collect();
    assert_eq!(header_names, ["Accept", "Cookie"]);
    assert_eq!(get.headers[1].value, "sid=abc; theme=dark");

    let post = c
        .flatten()
        .into_iter()
        .find(|(_, r)| r.request.method == "POST" && r.request.url.ends_with("/users"))
        .unwrap()
        .1
        .request
        .clone();
    assert_eq!(
        post.body,
        Body::Json {
            text: "{\"name\":\"ada\"}".into()
        }
    );
    // Content-Length dropped, Cookie header kept (not duplicated).
    assert!(post.headers.iter().all(|h| h.key != "Content-Length"));
    assert_eq!(post.headers.iter().filter(|h| h.key == "Cookie").count(), 1);

    let token = req(c, "POST /token");
    assert_eq!(
        token.body,
        Body::FormUrlencoded {
            fields: vec![KeyValue::new("u", "ada"), KeyValue::new("p", "x y")]
        }
    );

    let up = req(c, "POST /upload");
    assert_eq!(
        up.body,
        Body::Multipart {
            parts: vec![
                MultipartPart {
                    key: "title".into(),
                    value: "hi".into(),
                    file: None,
                    enabled: true,
                    ..MultipartPart::text("", "")
                },
                MultipartPart {
                    key: "file".into(),
                    value: String::new(),
                    file: Some("a.png".into()),
                    enabled: true,
                    content_type: Some("image/png".into()),
                    ..MultipartPart::text("", "")
                },
            ]
        }
    );
    // Stale multipart boundary header is removed.
    assert!(up.headers.is_empty());
    assert!(has_warning(&imp.warnings, "file upload \"file\""));
    assert_eq!(c.flatten().len(), 6);
}

#[test]
fn har_can_drop_static_assets() {
    let imp = har::import_with(HAR, HarOptions { drop_static: true }).unwrap();
    assert_eq!(imp.collection.flatten().len(), 4);
    assert!(has_warning(&imp.warnings, "2 static asset"));
    // cdn host had only a static asset, so no folder for it.
    assert!(
        !imp.collection
            .root
            .items
            .iter()
            .any(|i| matches!(i, Item::Folder(f) if f.name == "cdn.example.com"))
    );
}

#[test]
fn har_errors() {
    assert!(matches!(
        HarImporter.import("{\"log\":{}}"),
        Err(ImportError::Invalid { format: "har", .. })
    ));
    assert!(HarImporter.import("nope").is_err());
}

// ---- Insomnia ---------------------------------------------------------------

#[test]
fn insomnia_v4_json() {
    let imp = InsomniaImporter.import(INS_V4).unwrap();
    let c = &imp.collection;
    assert_eq!(c.meta.name, "Pet Store");
    assert_eq!(c.meta.description.as_deref(), Some("Demo workspace"));

    // Base environment becomes collection variables, nested keys flattened.
    let vars: Vec<_> = c
        .meta
        .variables
        .iter()
        .map(|v| (v.key.as_str(), v.value.as_str()))
        .collect();
    assert_eq!(
        vars,
        [
            ("base_url", "https://api.example.com"),
            ("creds.user", "ada"),
            ("creds.pass", "pw"),
            ("ids", "[1,2]"),
        ]
    );
    // Sub-environment, with the template converted.
    assert_eq!(c.environments.len(), 1);
    assert_eq!(c.environments[0].name, "Dev");
    assert_eq!(c.environments[0].variables[1].value, "{{creds.pass}}");

    // Ordering by metaSortKey: folder (-200) first, then Login, Upload, Gql.
    let order: Vec<_> = c
        .root
        .items
        .iter()
        .map(|i| match i {
            Item::Folder(f) => f.name.clone(),
            Item::Request(r) => r.request.name.clone(),
        })
        .collect();
    assert_eq!(order, ["Pets", "Login", "Upload", "Gql"]);
    let pets = folder(&c.root, "Pets");
    assert_eq!(
        pets.auth,
        Auth::Bearer {
            token: "{{token}}".into()
        }
    );
    let names: Vec<_> = pets
        .items
        .iter()
        .map(|i| match i {
            Item::Request(r) => r.request.name.as_str(),
            Item::Folder(_) => "?",
        })
        .collect();
    assert_eq!(names, ["List pets", "Create pet"]);

    let create = req(c, "Create pet");
    assert_eq!(create.url, "{{base_url}}/pets");
    assert_eq!(
        create.params,
        [
            KeyValue::new("dry", "1"),
            KeyValue::new("tag", "a%20b"),
            KeyValue {
                enabled: false,
                ..KeyValue::new("off", "1")
            },
        ]
    );
    assert_eq!(create.headers[0].value, "{% uuid 'v4' %}");
    assert!(!create.headers[1].enabled);
    assert_eq!(
        create.body,
        Body::Json {
            text: "{\"name\": \"{{creds.user}}\"}".into()
        }
    );
    assert_eq!(
        create.auth,
        Auth::Basic {
            username: "{{creds.user}}".into(),
            password: "{{creds.pass}}".into()
        }
    );
    assert!(!create.settings.follow_redirects);
    assert_eq!(create.docs.as_deref(), Some("Creates a pet"));

    assert_eq!(req(c, "List pets").auth, Auth::Inherit);
    assert_eq!(req(c, "List pets").body, Body::None);

    let login = req(c, "Login");
    assert_eq!(
        login.body,
        Body::FormUrlencoded {
            fields: vec![
                KeyValue::new("u", "ada"),
                KeyValue {
                    enabled: false,
                    ..KeyValue::new("p", "pw")
                }
            ]
        }
    );
    let Auth::OAuth2(o) = login.auth else {
        panic!("oauth2")
    };
    assert_eq!(o.grant, OAuth2Grant::ClientCredentials);
    assert_eq!(o.token_url, "{{base_url}}/token");
    assert_eq!(o.scope.as_deref(), Some("read"));

    let upload = req(c, "Upload");
    assert_eq!(
        upload.auth,
        Auth::ApiKey {
            key: "X-Key".into(),
            value: "k".into(),
            location: ApiKeyLocation::Query
        }
    );
    let Body::Multipart { parts } = upload.body else {
        panic!("multipart")
    };
    assert_eq!(parts[1].file.as_deref(), Some("/tmp/a.bin"));

    let gql = req(c, "Gql");
    assert_eq!(
        gql.body,
        Body::Graphql {
            query: "{ me { id } }".into(),
            variables: Some("{\"a\":1}".into())
        }
    );
    assert_eq!(
        gql.auth,
        Auth::Digest(DigestAuth {
            username: "u".into(),
            password: "p".into()
        })
    );

    // Nothing dropped silently.
    assert!(has_warning(&imp.warnings, "template tag {% uuid 'v4' %}"));
    assert!(has_warning(&imp.warnings, "grpc_request"));
    assert!(has_warning(&imp.warnings, "folder environment variables"));
}

#[test]
fn insomnia_v4_yaml() {
    let imp = InsomniaImporter.import(INS_V4_YAML).unwrap();
    let c = &imp.collection;
    assert_eq!(c.meta.name, "YAML Space");
    assert_eq!(req(c, "Ping").url, "{{host}}/ping");
    assert_eq!(c.meta.variables[0].value, "https://yaml.example.com");
    assert!(InsomniaImporter.detect(INS_V4_YAML));
}

#[test]
fn insomnia_v5_yaml() {
    let imp = InsomniaImporter.import(INS_V5).unwrap();
    let c = &imp.collection;
    assert_eq!(c.meta.name, "V5 Collection");
    assert_eq!(c.meta.description.as_deref(), Some("v5 description"));
    // sortKey: Health (-3) before Users (-2).
    let Item::Request(first) = &c.root.items[0] else {
        panic!("request first")
    };
    assert_eq!(first.request.name, "Health");
    assert!(!first.request.settings.follow_redirects);
    let users = folder(&c.root, "Users");
    assert_eq!(
        users.auth,
        Auth::Bearer {
            token: "{{token}}".into()
        }
    );
    let get = req(c, "Get user");
    assert_eq!(get.url, "{{base}}/users/1");
    assert_eq!(get.headers, [KeyValue::new("Accept", "application/json")]);
    assert_eq!(
        get.scripts.pre_request.as_ref().map(|s| s.code.as_str()),
        Some("console.log('hi')")
    );
    assert_eq!(c.meta.variables.len(), 2);
    assert_eq!(c.environments[0].name, "Prod");
    assert!(has_warning(&imp.warnings, "insomnia.*"));
}

#[test]
fn insomnia_rejects_garbage() {
    assert!(InsomniaImporter.import("{\"_type\":\"export\"}").is_err());
    assert!(
        InsomniaImporter
            .import("{\"resources\":[{\"_type\":\"request\"}]}")
            .is_err()
    );
}

// ---- Bruno ------------------------------------------------------------------

fn bruno_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bruno/shop")
}

#[test]
fn bruno_directory() {
    let imp = bruno::import_dir(&bruno_dir()).unwrap();
    let c = &imp.collection;
    assert_eq!(c.meta.name, "Shop (Bruno)");
    assert_eq!(
        c.meta.auth,
        Auth::Bearer {
            token: "{{token}}".into()
        }
    );
    assert_eq!(
        c.meta.scripts.pre_request.as_ref().map(|s| s.code.as_str()),
        Some("bru.setVar(\"a\", \"b\");")
    );

    // Upload (seq 1) before the Users folder (seq 2); the gRPC file is skipped.
    assert_eq!(c.root.items.len(), 2);
    let Item::Request(up) = &c.root.items[0] else {
        panic!("upload first")
    };
    assert_eq!(up.request.name, "Upload");
    assert_eq!(up.request.auth, Auth::None);
    assert_eq!(
        up.request.body,
        Body::Multipart {
            parts: vec![
                MultipartPart {
                    key: "title".into(),
                    value: "hello".into(),
                    file: None,
                    enabled: true,
                    ..MultipartPart::text("", "")
                },
                MultipartPart {
                    key: "file".into(),
                    value: String::new(),
                    file: Some("./a.png".into()),
                    enabled: true,
                    ..MultipartPart::text("", "")
                },
            ]
        }
    );

    let users = folder(&c.root, "Users");
    assert_eq!(users.seq, 2);
    let get = req(c, "Get user");
    assert_eq!(get.method, "GET");
    assert_eq!(get.url, "{{base}}/users/:id");
    assert_eq!(
        get.params,
        [
            KeyValue::new("verbose", "true"),
            KeyValue {
                enabled: false,
                ..KeyValue::new("x", "1")
            }
        ]
    );
    assert_eq!(get.path_vars, [KeyValue::new("id", "42")]);
    assert!(!get.headers[1].enabled);
    assert_eq!(get.docs.as_deref(), Some("Fetch one user."));
    assert!(
        get.scripts
            .tests
            .as_ref()
            .is_some_and(|s| s.code.contains("expect(res.status)"))
    );

    let create = req(c, "Create user");
    assert_eq!(create.seq, 2);
    assert_eq!(
        create.body,
        Body::Json {
            text: "{\n  \"name\": \"ada\"\n}".into()
        }
    );
    assert_eq!(
        create.auth,
        Auth::Basic {
            username: "ada".into(),
            password: "{{pw}}".into()
        }
    );
    assert!(
        create
            .scripts
            .tests
            .as_ref()
            .is_some_and(|s| s.code.contains("bru.setVar(\"id\""))
    );

    assert_eq!(c.environments.len(), 1);
    let env = &c.environments[0];
    assert_eq!(env.name, "local");
    assert_eq!(
        env.variables,
        [
            Variable {
                description: Default::default(),
                key: "base".into(),
                value: "http://localhost:3000".into(),
                secret: false,
                enabled: true,
                ..Default::default()
            },
            Variable {
                description: Default::default(),
                key: "disabled".into(),
                value: "x".into(),
                secret: false,
                enabled: false,
                ..Default::default()
            },
            Variable {
                description: Default::default(),
                key: "token".into(),
                value: String::new(),
                secret: true,
                enabled: true,
                ..Default::default()
            },
            Variable {
                description: Default::default(),
                key: "pw".into(),
                value: String::new(),
                secret: true,
                enabled: true,
                ..Default::default()
            },
        ]
    );

    assert!(has_warning(&imp.warnings, "headers set on a collection"));
    assert!(has_warning(&imp.warnings, "`assert` block"));
    assert!(has_warning(&imp.warnings, "`vars:pre-request` block"));
    assert!(has_warning(&imp.warnings, "grpc.bru"));
    assert!(has_warning(&imp.warnings, "`bru`/`req`/`res`"));
}

#[test]
fn bruno_single_file_and_errors() {
    let src = std::fs::read_to_string(bruno_dir().join("users/get-user.bru")).unwrap();
    assert!(BrunoImporter.detect(&src));
    let imp = BrunoImporter.import(&src).unwrap();
    assert_eq!(imp.collection.flatten().len(), 1);

    assert!(BrunoImporter.import("meta {\n  name: x\n").is_err());
    assert!(BrunoImporter.import("garbage").is_err());
    assert!(bruno::import_dir(&bruno_dir().join("users")).is_err());
}

// ---- Postman environment ----------------------------------------------------

#[test]
fn postman_environment_import() {
    let imp = PostmanEnvImporter.import(PM_ENV).unwrap();
    let env = &imp.collection.environments[0];
    assert_eq!(env.name, "Staging");
    assert_eq!(
        env.variables,
        [
            Variable {
                description: Default::default(),
                key: "baseUrl".into(),
                value: "https://staging.example.com".into(),
                secret: false,
                enabled: true,
                ..Default::default()
            },
            // Secret values are blanked and flagged.
            Variable {
                description: Default::default(),
                key: "token".into(),
                value: String::new(),
                secret: true,
                enabled: true,
                ..Default::default()
            },
            Variable {
                description: Default::default(),
                key: "old".into(),
                value: "x".into(),
                secret: false,
                enabled: false,
                ..Default::default()
            },
            Variable {
                description: Default::default(),
                key: "retries".into(),
                value: "3".into(),
                secret: false,
                enabled: true,
                ..Default::default()
            },
        ]
    );
    assert!(has_warning(&imp.warnings, "\"token\" is secret"));
    assert!(!format!("{env:?}").contains("s3cret"));
    assert!(PostmanEnvImporter.import("{}").is_err());
}

// ---- auto-detection ---------------------------------------------------------

#[test]
fn auto_detect_new_formats() {
    let id = |s: &str| {
        rigel_import::importers()
            .into_iter()
            .find(|i| i.detect(s))
            .map(|i| i.id())
    };
    assert_eq!(id(HAR), Some("har"));
    assert_eq!(id(INS_V4), Some("insomnia"));
    assert_eq!(id(INS_V5), Some("insomnia"));
    assert_eq!(id(PM_ENV), Some("postman-env"));
    assert_eq!(id("meta {\n  name: x\n}\n"), Some("bruno"));
    assert_eq!(
        id(include_str!("fixtures/postman/v21.json")),
        Some("postman")
    );
    assert!(rigel_import::import(HAR, None).is_ok());
}

// ---- Real-world shapes (Stripe's official collection, DevTools copies, old Insomnia)

#[test]
fn postman_detected_when_info_is_last() {
    // Stripe's official collection puts `info` (with the schema URL) at the end.
    let pad = "x".repeat(6000);
    let input = format!(
        r#"{{"item":[{{"name":"Get","request":{{"method":"GET","url":"https://api.example.com/{pad}"}}}}],
            "info":{{"name":"Late","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"}}}}"#
    );
    let got = rigel_import::import(&input, None).unwrap();
    assert_eq!(got.collection.meta.name, "Late");
    // A JSON file that merely mentions the URL without items is not Postman.
    assert!(
        rigel_import::import(
            r#"{"note":"schema.getpostman.com/json/collection"}"#,
            Some("postman")
        )
        .is_err()
    );
}

#[test]
fn har_single_request_object_imports() {
    let one = r#"{"method":"POST","httpVersion":"HTTP/1.1","url":"https://api.example.com/a","headers":[{"name":"X-K","value":"1"}]}"#;
    let got = rigel_import::import(one, None).unwrap();
    let r = req(&got.collection, "POST /a");
    assert_eq!(r.method, "POST");
    // An entry with neither log nor method/url still fails.
    assert!(HarImporter.import(r#"{"foo":1}"#).is_err());
}

#[test]
fn insomnia_v2_without_workspace_and_v1_message() {
    let v2 = r#"{"_type":"export","__export_format":2,"resources":[
        {"_id":"fld_1","parentId":"wrk_missing","_type":"request_group","name":"Users"},
        {"_id":"req_1","parentId":"fld_1","_type":"request","name":"List","method":"GET","url":"https://x.test/u"}]}"#;
    let got = InsomniaImporter.import(v2).unwrap();
    let f = folder(&got.collection.root, "Users");
    assert_eq!(f.items.len(), 1);

    let v1 = r#"{"_type":"export","__export_format":1,"items":[]}"#;
    let err = InsomniaImporter.import(v1).unwrap_err().to_string();
    assert!(err.contains("export again"), "{err}");
}
