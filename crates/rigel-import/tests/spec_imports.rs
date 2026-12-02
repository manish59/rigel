//! WSDL, RAML and GraphQL SDL importers.

use std::path::{Path, PathBuf};

use rigel_import::graphql_sdl::GraphqlSdlImporter;
use rigel_import::raml::RamlImporter;
use rigel_import::wsdl::WsdlImporter;
use rigel_import::{Imported, Importer};
use rigel_model::{Auth, Body, Request};

fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel)
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(fixture(rel)).unwrap()
}

fn requests(i: &Imported) -> Vec<(String, Request)> {
    i.collection
        .flatten()
        .into_iter()
        .map(|(folders, r)| {
            let mut p: Vec<String> = folders.iter().skip(1).map(|f| f.name.clone()).collect();
            p.push(r.request.name.clone());
            (p.join("/"), r.request.clone())
        })
        .collect()
}

fn find<'a>(reqs: &'a [(String, Request)], path_part: &str) -> &'a Request {
    &reqs
        .iter()
        .find(|(p, _)| p.contains(path_part))
        .unwrap_or_else(|| {
            panic!(
                "no request matching {path_part}: {:?}",
                reqs.iter().map(|r| &r.0).collect::<Vec<_>>()
            )
        })
        .1
}

fn header<'a>(r: &'a Request, name: &str) -> Option<&'a str> {
    r.headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn raw(r: &Request) -> &str {
    match &r.body {
        Body::Raw { text, .. } => text,
        other => panic!("not a raw body: {other:?}"),
    }
}

fn has(w: &[String], needle: &str) -> bool {
    w.iter().any(|w| w.contains(needle))
}

// ---- WSDL -----------------------------------------------------------------------

fn wsdl(rel: &str) -> Imported {
    WsdlImporter.import_file(&fixture(rel)).unwrap()
}

#[test]
fn wsdl_calculator_requests() {
    let i = wsdl("soap/calculator.wsdl");
    let reqs = requests(&i);
    assert_eq!(reqs.len(), 4);
    let add = find(&reqs, "Calculator/CalculatorSoap/Add");
    assert_eq!(add.method, "POST");
    assert_eq!(add.url, "http://www.dneonline.com/calculator.asmx");
    assert_eq!(header(add, "content-type"), Some("text/xml; charset=utf-8"));
    assert_eq!(
        header(add, "SOAPAction"),
        Some("\"http://tempuri.org/Add\"")
    );
    assert_eq!(add.docs.as_deref(), Some("Adds two integers."));
    let env = raw(add);
    assert!(env.contains("xmlns:soapenv=\"http://schemas.xmlsoap.org/soap/envelope/\""));
    assert!(env.contains("<ns1:intA>0</ns1:intA>"));
    assert!(env.contains("xmlns:ns1=\"http://tempuri.org/\""));
    rigel_engine::soap::parse_xml(env).unwrap();

    let add12 = find(&reqs, "CalculatorSoap12/Add");
    assert_eq!(
        header(add12, "content-type"),
        Some("application/soap+xml; charset=utf-8; action=\"http://tempuri.org/Add\"")
    );
    assert_eq!(header(add12, "SOAPAction"), None);
    assert!(raw(add12).contains("http://www.w3.org/2003/05/soap-envelope"));
}

#[test]
fn wsdl_samples_follow_types_and_imports() {
    let i = wsdl("soap/calculator.wsdl");
    let reqs = requests(&i);
    let env = raw(find(&reqs, "CalculatorSoap/Describe"));
    assert!(env.contains("version=\"string\""), "{env}");
    assert!(
        env.contains("<ns1:op>add</ns1:op>"),
        "enum first value: {env}"
    );
    assert!(env.contains("<!--Optional:-->"));
    assert!(env.contains("<ns1:when>2024-01-01T00:00:00Z</ns1:when>"));
    // Type from the imported common.xsd.
    assert!(env.contains("<amount>0.0</amount>"), "{env}");
    rigel_engine::soap::parse_xml(env).unwrap();
    // xsd:any is flagged, not silently dropped.
    assert!(has(&i.warnings, "xsd:any"), "{:?}", i.warnings);
}

#[test]
fn wsdl_rpc_encoded_warns_and_wraps() {
    let i = wsdl("soap/weather-rpc.wsdl");
    let reqs = requests(&i);
    assert_eq!(reqs.len(), 1);
    let r = find(&reqs, "WeatherService/WeatherPort/GetTemp");
    assert_eq!(header(r, "SOAPAction"), Some("\"urn:weather#GetTemp\""));
    let env = raw(r);
    assert!(env.contains("<ns1:GetTemp>"), "{env}");
    assert!(env.contains("<city>string</city>"));
    assert!(env.contains("<unit>string</unit>"));
    assert!(has(&i.warnings, "encoded"));
}

#[test]
fn wsdl2_endpoint_request() {
    let i = wsdl("soap/wsdl2.wsdl");
    let reqs = requests(&i);
    let r = find(&reqs, "GreetService/GreetEndpoint/greet");
    assert_eq!(r.url, "http://localhost:9000/greet");
    assert_eq!(
        header(r, "content-type"),
        Some("application/soap+xml; charset=utf-8; action=\"http://example.com/greet/greet\"")
    );
    assert!(raw(r).contains("<ns1:name>string</ns1:name>"));
}

#[test]
fn wsdl_import_escaping_root_is_refused() {
    let i = wsdl("soap/escape/escape.wsdl");
    assert_eq!(requests(&i).len(), 1);
    assert!(
        has(&i.warnings, "outside the import directory"),
        "{:?}",
        i.warnings
    );
    assert!(has(&i.warnings, "never fetched"), "{:?}", i.warnings);
}

#[test]
fn wsdl_string_input_never_reads_files() {
    let text = read("soap/calculator.wsdl");
    let i = WsdlImporter.import(&text).unwrap();
    // The inline schema still works; the xsd:import is reported, not followed.
    assert!(has(&i.warnings, "skipped"), "{:?}", i.warnings);
    assert_eq!(requests(&i).len(), 4);
}

#[test]
fn wsdl_detect_and_errors() {
    assert!(WsdlImporter.detect(&read("soap/calculator.wsdl")));
    assert!(WsdlImporter.detect(&read("soap/wsdl2.wsdl")));
    assert!(!WsdlImporter.detect("{\"openapi\":\"3.0.0\"}"));
    assert!(WsdlImporter.import("<a/>").is_err());
    assert!(WsdlImporter.import("<a>").is_err());
}

// ---- RAML -----------------------------------------------------------------------

fn raml() -> Imported {
    RamlImporter
        .import_file(&fixture("raml/library.raml"))
        .unwrap()
}

#[test]
fn raml_resources_and_folders() {
    let i = raml();
    let reqs = requests(&i);
    assert_eq!(reqs.len(), 9);
    let names: Vec<_> = reqs.iter().map(|r| r.0.as_str()).collect();
    assert!(names.contains(&"/books/GET /books"), "{names:?}");
    assert!(
        names.contains(&"/books//{bookId}/GET /books/{bookId}"),
        "{names:?}"
    );
    let by_id = find(&reqs, "GET /books/{bookId}");
    assert_eq!(by_id.url, "{{baseUri}}/books/:bookId");
    assert_eq!(by_id.path_vars[0].key, "bookId");
    assert_eq!(by_id.path_vars[0].value, "42");
    assert_eq!(i.collection.meta.name, "Library API");
    let base = i
        .collection
        .meta
        .variables
        .iter()
        .find(|v| v.key == "baseUri")
        .unwrap();
    assert_eq!(base.value, "https://api.example.com/v1");
}

#[test]
fn raml_traits_and_resource_types() {
    let i = raml();
    let reqs = requests(&i);
    let list = find(&reqs, "/books/GET /books");
    let q: Vec<_> = list
        .params
        .iter()
        .map(|p| (p.key.as_str(), p.value.as_str(), p.enabled))
        .collect();
    // From the method's parameterised trait, and from the resource type's `paged` trait.
    assert!(q.contains(&("q", "dune", true)), "{q:?}");
    assert!(q.contains(&("page", "1", true)), "{q:?}");
    assert!(q.contains(&("per_page", "20", false)), "{q:?}");
    // Optional resource-type method `post?` is applied because the resource defines post.
    let post = find(&reqs, "/books/POST /books");
    assert!(matches!(post.body, Body::Json { .. }));
}

#[test]
fn raml_bodies() {
    let i = raml();
    let reqs = requests(&i);
    let Body::Json { text } = &find(&reqs, "/books/POST /books").body else {
        panic!("json")
    };
    let v: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(v["title"], "string");
    assert_eq!(v["author"]["name"], "string");
    assert_eq!(v["tags"][0], "string");
    assert_eq!(v["published"], false);
    let Body::Json { text } = &find(&reqs, "PUT /books/{bookId}").body else {
        panic!("json example")
    };
    assert!(text.contains("\"Dune\""));
    assert!(matches!(
        find(&reqs, "POST /upload").body,
        Body::Multipart { .. }
    ));
    assert!(matches!(
        find(&reqs, "POST /login").body,
        Body::FormUrlencoded { .. }
    ));
    let Body::Raw { content_type, .. } = &find(&reqs, "PUT /upload").body else {
        panic!("xml")
    };
    assert_eq!(content_type.as_deref(), Some("application/xml"));
}

#[test]
fn raml_security_maps_to_auth() {
    let i = raml();
    assert!(matches!(i.collection.meta.auth, Auth::Basic { .. }));
    let reqs = requests(&i);
    assert!(matches!(find(&reqs, "POST /books").auth, Auth::OAuth2(_)));
    assert!(matches!(
        find(&reqs, "DELETE /books/{bookId}").auth,
        Auth::None
    ));
    assert!(matches!(
        &find(&reqs, "/reviews").auth,
        Auth::ApiKey { key, .. } if key == "X-Api-Key"
    ));
    assert!(has(&i.warnings, "x-custom"), "{:?}", i.warnings);
}

#[test]
fn raml_include_is_confined() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("api");
    std::fs::create_dir_all(root.join("examples")).unwrap();
    std::fs::write(root.join("examples/book.json"), "{\"title\": \"Included\"}").unwrap();
    std::fs::write(dir.path().join("secret.json"), "{\"s\": 1}").unwrap();
    let main = "#%RAML 1.0\ntitle: T\nbaseUri: http://x.test\n/a:\n  post:\n    body:\n      application/json:\n        example: !include examples/book.json\n/b:\n  post:\n    body:\n      application/json:\n        example: !include ../secret.json\n";
    std::fs::write(root.join("api.raml"), main).unwrap();
    let i = RamlImporter.import_file(&root.join("api.raml")).unwrap();
    let reqs = requests(&i);
    let Body::Json { text } = &find(&reqs, "POST /a").body else {
        panic!("json")
    };
    assert!(text.contains("Included"), "{text}");
    let Body::Json { text } = &find(&reqs, "POST /b").body else {
        panic!("json")
    };
    assert!(!text.contains("\"s\""), "{text}");
    assert!(
        has(&i.warnings, "outside the import directory"),
        "{:?}",
        i.warnings
    );
}

#[test]
fn raml_detect_and_errors() {
    assert!(RamlImporter.detect(&read("raml/library.raml")));
    assert!(!RamlImporter.detect("openapi: 3.0.0"));
    assert!(RamlImporter.import("#%RAML 0.8\ntitle: x\n").is_err());
}

// ---- GraphQL SDL ----------------------------------------------------------------

#[test]
fn sdl_requests_per_root_field() {
    let i = GraphqlSdlImporter
        .import(&read("graphql/shop.graphql"))
        .unwrap();
    let reqs = requests(&i);
    assert_eq!(reqs.len(), 6);
    let Body::Graphql { query, variables } = &find(&reqs, "Query/product").body else {
        panic!("graphql")
    };
    assert!(
        query.starts_with("query Product($id: ID!) {\n  product(id: $id) {"),
        "{query}"
    );
    assert!(query.contains("    name\n"));
    assert!(variables.as_deref().unwrap().contains("\"id\": \"id\""));
    // Defaulted args stay out of the variables JSON but are declared.
    let Body::Graphql { query, variables } = &find(&reqs, "Query/products").body else {
        panic!("graphql")
    };
    assert!(query.contains("$limit: Int = 10"));
    let v: serde_json::Value = serde_json::from_str(variables.as_deref().unwrap()).unwrap();
    assert_eq!(v["category"], "BOOKS");
    assert!(v.get("limit").is_none());
    // Mutation with an input object: required fields only.
    let Body::Graphql { query, variables } = &find(&reqs, "Mutation/createProduct").body else {
        panic!("graphql")
    };
    assert!(query.starts_with("mutation CreateProduct("));
    let v: serde_json::Value = serde_json::from_str(variables.as_deref().unwrap()).unwrap();
    assert_eq!(v["input"]["name"], "string");
    assert!(v["input"].get("dimensions").is_none());
    // Scalar-returning field has no selection set; union gets fragments.
    let Body::Graphql { query, .. } = &find(&reqs, "Mutation/deleteProduct").body else {
        panic!("graphql")
    };
    assert!(!query.contains("{\n    "), "{query}");
    let Body::Graphql { query, .. } = &find(&reqs, "Query/search").body else {
        panic!("graphql")
    };
    assert!(query.contains("... on Product {"));
    assert!(has(&i.warnings, "Subscription"));
    assert_eq!(reqs[0].1.url, "{{baseUrl}}/graphql");
}

#[test]
fn sdl_selection_depth_is_limited() {
    let i = GraphqlSdlImporter
        .import(&read("graphql/shop.graphql"))
        .unwrap();
    let reqs = requests(&i);
    let Body::Graphql { query, .. } = &find(&reqs, "Query/me").body else {
        panic!("graphql")
    };
    let max_indent = query
        .lines()
        .map(|l| l.len() - l.trim_start().len())
        .max()
        .unwrap();
    assert!(max_indent <= 10, "{query}");
}

#[test]
fn sdl_detect_and_registry() {
    let sdl = read("graphql/shop.graphql");
    assert!(GraphqlSdlImporter.detect(&sdl));
    assert!(!GraphqlSdlImporter.detect("{\"type Query\": 1}"));
    assert!(GraphqlSdlImporter.import("type Foo { a: Int }").is_err());
    let id = |s: &str| {
        rigel_import::importers()
            .into_iter()
            .find(|i| i.detect(s))
            .map(|i| i.id())
    };
    assert_eq!(id(&sdl), Some("graphql"));
    assert_eq!(id(&read("soap/calculator.wsdl")), Some("wsdl"));
    assert_eq!(id(&read("raml/library.raml")), Some("raml"));
    let imported = rigel_import::import(&sdl, None).unwrap();
    assert_eq!(imported.collection.flatten().len(), 6);
}
