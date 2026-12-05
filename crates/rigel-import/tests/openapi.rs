use std::path::PathBuf;

use rigel_import::openapi::OpenApiImporter;
use rigel_import::{Importer, import};
use rigel_model::*;

fn fx(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/openapi")
        .join(name)
}

fn load(name: &str) -> rigel_import::Imported {
    OpenApiImporter.import_file(&fx(name)).unwrap()
}

fn req(c: &Collection, name: &str) -> Request {
    c.flatten()
        .into_iter()
        .find(|(_, r)| r.request.name == name)
        .unwrap_or_else(|| panic!("no request {name}"))
        .1
        .request
        .clone()
}

fn folder_names(c: &Collection) -> Vec<String> {
    c.root
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Folder(f) => Some(f.name.clone()),
            _ => None,
        })
        .collect()
}

fn has_warning(w: &[String], needle: &str) -> bool {
    w.iter().any(|m| m.contains(needle))
}

fn json_body(r: &Request) -> serde_json::Value {
    match &r.body {
        Body::Json { text } => serde_json::from_str(text).unwrap(),
        other => panic!("not json: {other:?}"),
    }
}

#[test]
fn petstore_structure_and_urls() {
    let imp = load("petstore30.yaml");
    let c = &imp.collection;
    assert_eq!(c.meta.name, "Swagger Petstore");
    assert!(
        c.meta
            .description
            .as_deref()
            .unwrap()
            .contains("Version: 1.0.0")
    );
    let base = c
        .meta
        .variables
        .iter()
        .find(|v| v.key == "baseUrl")
        .unwrap();
    assert_eq!(base.value, "https://api.petstore.example.com/v1");
    assert_eq!(
        folder_names(c),
        ["pets", "store", "upload", "feed", "cookie-auth", "oidc"]
    );

    let list = req(c, "List all pets");
    assert_eq!(list.method, "GET");
    assert_eq!(list.url, "{{baseUrl}}/pets");
    let limit = list.params.iter().find(|p| p.key == "limit").unwrap();
    assert_eq!((limit.value.as_str(), limit.enabled), ("20", false));
    let tag = list
        .params
        .iter()
        .find(|p| p.key == "tag%20filter")
        .unwrap();
    assert_eq!((tag.value.as_str(), tag.enabled), ("a%26b", true));
    assert_eq!(list.headers.len(), 2); // Accept skipped; X-Request-Id + Cookie
    assert!(!list.headers[0].enabled);
    let cookie = list.headers.iter().find(|h| h.key == "Cookie").unwrap();
    assert_eq!(
        (cookie.value.as_str(), cookie.enabled),
        ("session=abc", true)
    );

    let show = req(c, "showPetById");
    assert_eq!(show.url, "{{baseUrl}}/pets/:petId");
    assert_eq!(show.path_vars, vec![KeyValue::new("petId", "42")]);
    assert_eq!(show.auth, Auth::None);
    assert!(show.docs.as_deref().unwrap().starts_with("**Deprecated**"));
    assert_eq!(list.auth, Auth::Inherit);
}

#[test]
fn petstore_auth_and_bodies() {
    let imp = load("petstore30.yaml");
    let c = &imp.collection;
    assert_eq!(
        c.meta.auth,
        Auth::ApiKey {
            key: "X-API-Key".into(),
            value: "{{apiKey}}".into(),
            location: ApiKeyLocation::Header
        }
    );
    let create = req(c, "createPet");
    let Auth::OAuth2(o) = &create.auth else {
        panic!("{:?}", create.auth)
    };
    assert_eq!(o.grant, OAuth2Grant::AuthorizationCode);
    assert_eq!(o.token_url, "https://auth.example.com/token");
    assert_eq!(
        o.auth_url.as_deref(),
        Some("https://auth.example.com/authorize")
    );
    assert_eq!(o.scope.as_deref(), Some("write:pets"));
    // required first, readOnly skipped, allOf merged, enum first.
    let body = json_body(&create);
    let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["name", "tag", "born", "status", "owner"]);
    assert_eq!(body["name"], "Rex");
    assert_eq!(body["status"], "available");
    assert_eq!(body["owner"]["email"], "user@example.com");
    assert_eq!(body["owner"]["vip"], true);

    let order = req(c, "Place order");
    let Body::FormUrlencoded { fields } = &order.body else {
        panic!()
    };
    assert_eq!(fields.len(), 2);
    assert!(fields[0].enabled && !fields[1].enabled);

    let up = req(c, "POST /upload");
    let Body::Multipart { parts } = &up.body else {
        panic!()
    };
    assert!(parts[0].file.is_some() && parts[0].enabled);
    assert!(parts[1].file.is_none() && !parts[1].enabled);

    let feed = req(c, "PUT /feed");
    let Body::Raw { text, content_type } = &feed.body else {
        panic!()
    };
    assert_eq!(content_type.as_deref(), Some("application/xml"));
    assert_eq!(text, "<feed>\n  <title>Hi &amp; bye</title>\n</feed>\n");

    let oidc = req(c, "GET /oidc");
    let Auth::OAuth2(o) = &oidc.auth else {
        panic!()
    };
    assert_eq!(o.grant, OAuth2Grant::AuthorizationCode);
    assert_eq!(o.scope.as_deref(), Some("openid"));

    let vars: Vec<&str> = c.meta.variables.iter().map(|v| v.key.as_str()).collect();
    assert!(vars.contains(&"apiKey") && vars.contains(&"clientId"));
    assert!(
        c.meta
            .variables
            .iter()
            .find(|v| v.key == "apiKey")
            .unwrap()
            .secret
    );
}

#[test]
fn petstore_warnings() {
    let w = load("petstore30.yaml").warnings;
    assert!(has_warning(&w, "additional server"), "{w:?}");
    assert!(has_warning(&w, "callback"), "{w:?}");
    assert!(has_warning(&w, "apiKey in `cookie`"), "{w:?}");
    assert!(has_warning(&w, "OpenID Connect"), "{w:?}");
}

#[test]
fn openapi31_webhooks_and_types() {
    let imp = load("webhooks31.json");
    assert!(has_warning(&imp.warnings, "webhook"), "{:?}", imp.warnings);
    assert!(has_warning(&imp.warnings, "newEvent"));
    let r = req(&imp.collection, "sendEvent");
    assert_eq!(r.url, "{{baseUrl}}/events");
    let body = json_body(&r);
    let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["kind", "note", "tags"]);
    assert_eq!(body["kind"], "created");
    assert_eq!(body["note"], "string");
    assert_eq!(body["tags"], serde_json::json!(["string"]));
}

#[test]
fn swagger2() {
    let imp = load("swagger2.json");
    let c = &imp.collection;
    let base = c
        .meta
        .variables
        .iter()
        .find(|v| v.key == "baseUrl")
        .unwrap();
    assert_eq!(base.value, "https://legacy.example.com/api");
    assert!(matches!(c.meta.auth, Auth::Basic { .. }));
    let get = req(c, "Get user");
    assert_eq!(get.path_vars, vec![KeyValue::new("id", "u1")]);
    assert_eq!(get.params[0].value, "false");
    let Auth::OAuth2(o) = &get.auth else { panic!() };
    assert_eq!(o.grant, OAuth2Grant::ClientCredentials);
    assert_eq!(o.scope.as_deref(), Some("read"));
    let put = req(c, "PUT /users/{id}");
    let b = json_body(&put);
    assert_eq!(b["id"], 0);
    assert_eq!(b.as_object().unwrap().keys().next().unwrap(), "id");
    let Body::Multipart { parts } = &req(c, "POST /avatar").body else {
        panic!()
    };
    assert!(parts[0].file.is_some());
    let Body::FormUrlencoded { fields } = &req(c, "POST /login").body else {
        panic!()
    };
    assert_eq!(fields[0].key, "user");
}

#[test]
fn cyclic_schema_terminates() {
    let imp = load("cyclic.yaml");
    let r = req(&imp.collection, "POST /nodes");
    let body = json_body(&r);
    // Depth is bounded: walk down `parent` until it disappears.
    let mut depth = 0;
    let mut cur = &body;
    while let Some(p) = cur.get("parent") {
        depth += 1;
        cur = p;
    }
    assert!((1..=3).contains(&depth), "depth {depth}");
    assert_eq!(body["value"], "string");
    let base = imp
        .collection
        .meta
        .variables
        .iter()
        .find(|v| v.key == "baseUrl")
        .unwrap();
    assert_eq!(base.value, "http://localhost:8080");
}

#[test]
fn multi_file_refs() {
    let imp = load("multi/main.yaml");
    assert!(imp.warnings.is_empty(), "{:?}", imp.warnings);
    let c = &imp.collection;
    let post = req(c, "POST /pets");
    let b = json_body(&post);
    assert_eq!(b["name"], "Rex");
    assert_eq!(b["category"]["title"], "dogs");
    assert_eq!(b["size"], 5);
    let get = req(c, "GET /pets");
    assert_eq!(get.params[0].key, "limit");
    assert_eq!(get.params[0].value, "5");
}

/// `import_path` (shared by the CLI and the desktop) reads OpenAPI from the file, so
/// relative refs resolve, and imports a Bruno folder; a folder with another format is refused.
#[test]
fn import_path_resolves_refs_and_reads_folders() {
    let path = fx("multi/main.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    let imp = rigel_import::import_path(&path, &text, None).unwrap();
    assert!(imp.warnings.is_empty(), "{:?}", imp.warnings);
    assert_eq!(
        json_body(&req(&imp.collection, "POST /pets"))["name"],
        "Rex"
    );

    let bru = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bruno/shop");
    let imp = rigel_import::import_path(&bru, "", None).unwrap();
    assert!(!imp.collection.flatten().is_empty());
    assert!(rigel_import::import_path(&bru, "", Some("postman")).is_err());
}

#[test]
fn relative_refs_without_a_path_warn() {
    let text = std::fs::read_to_string(fx("multi/main.yaml")).unwrap();
    let imp = OpenApiImporter.import(&text).unwrap();
    assert!(
        has_warning(&imp.warnings, "needs a file path"),
        "{:?}",
        imp.warnings
    );
}

#[test]
fn detection_and_dispatch() {
    let yaml = std::fs::read_to_string(fx("petstore30.yaml")).unwrap();
    let json = std::fs::read_to_string(fx("swagger2.json")).unwrap();
    assert!(OpenApiImporter.detect(&yaml));
    assert!(OpenApiImporter.detect(&json));
    assert!(!OpenApiImporter.detect("curl https://x.test"));
    assert!(!OpenApiImporter.detect("{\"info\": {\"name\": \"p\"}}"));
    assert_eq!(
        import(&yaml, None).unwrap().collection.meta.name,
        "Swagger Petstore"
    );
    assert!(OpenApiImporter.import("openapi: 2\nfoo: 1").is_err());
    assert!(OpenApiImporter.import("[1]").is_err());
}

#[test]
fn round_trip_through_disk() {
    for name in [
        "petstore30.yaml",
        "webhooks31.json",
        "swagger2.json",
        "cyclic.yaml",
    ] {
        let imp = load(name);
        let dir = tempfile::tempdir().unwrap();
        fs::save_collection(dir.path(), &imp.collection).unwrap();
        let back = fs::load_collection(dir.path()).unwrap();
        let norm = |c: &Collection| {
            let mut v: Vec<Request> = c
                .flatten()
                .into_iter()
                .map(|(_, r)| r.request.clone())
                .collect();
            v.sort_by(|x, y| x.name.cmp(&y.name));
            for r in &mut v {
                r.seq = 0;
            }
            v
        };
        assert_eq!(norm(&imp.collection), norm(&back), "{name}");
        assert_eq!(imp.collection.meta.variables, back.meta.variables, "{name}");
        assert_eq!(imp.collection.meta.auth, back.meta.auth, "{name}");
    }
}
