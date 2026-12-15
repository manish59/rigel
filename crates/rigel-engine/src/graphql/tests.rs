use super::*;

const JSON: &str = include_str!("starwars.json");
const SDL: &str = include_str!("starwars.graphql");

fn intro() -> Schema {
    Schema::from_introspection(&serde_json::from_str(JSON).unwrap()).unwrap()
}

/// Completions for `src` where `|` marks the cursor.
fn comp(schema: &Schema, src: &str) -> Vec<String> {
    let at = src.find('|').unwrap();
    let text = src.replace('|', "");
    complete(schema, &text, at)
        .items
        .into_iter()
        .map(|c| c.label)
        .collect()
}

fn diags(schema: &Schema, text: &str) -> Vec<(String, String)> {
    validate(schema, text)
        .into_iter()
        .map(|d| (text[d.range].to_owned(), d.message))
        .collect()
}

#[test]
fn introspection_parses_types_fields_and_roots() {
    let s = intro();
    assert_eq!(s.query_type.as_deref(), Some("Query"));
    assert_eq!(s.mutation_type.as_deref(), Some("Mutation"));
    assert_eq!(s.subscription_type, None);
    let human = s.get("Human").unwrap();
    assert_eq!(human.kind, TypeKind::Object);
    assert_eq!(human.interfaces, ["Character"]);
    let height = human.field("height").unwrap();
    assert_eq!(height.ty.to_string(), "Float");
    assert_eq!(height.args[0].ty.to_string(), "LengthUnit");
    assert_eq!(height.args[0].default.as_deref(), Some("METER"));
    assert_eq!(
        human.field("mass").unwrap().deprecated.as_deref(),
        Some("No longer tracked")
    );
    assert_eq!(
        s.field("Character", "appearsIn").unwrap().ty.to_string(),
        "[Episode]!"
    );
    assert_eq!(s.get("Episode").unwrap().enum_values.len(), 3);
    assert_eq!(s.get("ReviewInput").unwrap().input_fields.len(), 2);
    assert_eq!(s.get("SearchResult").unwrap().possible_types.len(), 2);
    assert_eq!(s.directives.len(), 3);
    assert_eq!(
        s.get("Character").unwrap().description.as_deref(),
        Some("A character in the saga")
    );
}

#[test]
fn introspection_accepts_bare_schema_and_rejects_junk() {
    let v: Value = serde_json::from_str(JSON).unwrap();
    let bare = v["data"].clone();
    assert!(Schema::from_introspection(&bare).is_ok());
    assert!(Schema::from_introspection(&serde_json::json!({"data": {}})).is_err());
}

#[test]
fn sdl_matches_introspection() {
    let a = intro();
    let b = Schema::from_sdl(SDL).unwrap();
    assert_eq!(b.query_type, a.query_type);
    assert_eq!(b.mutation_type, a.mutation_type);
    for name in [
        "Character",
        "Human",
        "Droid",
        "Episode",
        "LengthUnit",
        "SearchResult",
        "ReviewInput",
        "Review",
        "Query",
        "Mutation",
    ] {
        let (x, y) = (a.get(name).unwrap(), b.get(name).unwrap());
        assert_eq!(x.kind, y.kind, "{name}");
        assert_eq!(x.fields, y.fields, "{name} fields");
        assert_eq!(x.input_fields, y.input_fields, "{name} inputs");
        assert_eq!(x.enum_values, y.enum_values, "{name} enums");
        let (mut p, mut q) = (x.possible_types.clone(), y.possible_types.clone());
        p.sort();
        q.sort();
        assert_eq!(p, q, "{name} possible");
    }
    assert!(b.directives.iter().any(|d| d.name == "cached"));
}

#[test]
fn sdl_subset_and_extend() {
    let s = Schema::from_sdl(
        r#"
        # comment
        """Doc"""
        scalar Json
        type Query { a(x: Int = 3, y: [String!]!): Json! b: [Q2] @deprecated }
        extend type Query { c: Int }
        type Q2 { z: ID }
        enum E { A @deprecated(reason: "old") B }
        union U = | Q2 | Query
        input I { a: Int = 1 b: [I!] }
        directive @d(a: Int) repeatable on FIELD | QUERY
    "#,
    )
    .unwrap();
    assert_eq!(s.query_type.as_deref(), Some("Query"));
    let q = s.get("Query").unwrap();
    assert_eq!(q.fields.len(), 3);
    assert_eq!(q.field("a").unwrap().args[1].ty.to_string(), "[String!]!");
    assert_eq!(q.field("a").unwrap().args[0].default.as_deref(), Some("3"));
    assert_eq!(q.field("b").unwrap().deprecated.as_deref(), Some(""));
    assert_eq!(s.get("Json").unwrap().description.as_deref(), Some("Doc"));
    assert_eq!(
        s.get("E").unwrap().enum_values[0].deprecated.as_deref(),
        Some("old")
    );
    assert_eq!(s.get("U").unwrap().possible_types, ["Q2", "Query"]);
    assert_eq!(s.get("I").unwrap().input_fields.len(), 2);
    assert!(s.get("Int").is_some());
    let d = s.directives.iter().find(|d| d.name == "d").unwrap();
    assert_eq!(d.locations, ["FIELD", "QUERY"]);
}

#[test]
fn sdl_garbage_does_not_panic() {
    for src in [
        "type {",
        "}}} union",
        "enum E { ",
        "directive @",
        "type A { b(",
        "\"\"\"x",
    ] {
        let _ = Schema::from_sdl(src);
    }
}

#[test]
fn type_ref_parse_and_display() {
    let t = TypeRef::parse("[Foo!]!").unwrap();
    assert_eq!(t.to_string(), "[Foo!]!");
    assert_eq!(t.named(), "Foo");
    assert!(t.is_non_null());
    assert!(TypeRef::parse("[Foo").is_none() || TypeRef::parse("Foo Bar").is_none());
}

#[test]
fn search_types_ranks_prefix_first() {
    let s = intro();
    let names: Vec<_> = s
        .search_types("re")
        .iter()
        .map(|t| t.name.clone())
        .collect();
    assert_eq!(names[0], "Review");
    assert!(names.contains(&"ReviewInput".to_owned()));
    assert!(names.contains(&"SearchResult".to_owned()));
    assert!(s.search_types("").len() >= 10);
}

// ---- completion ----

#[test]
fn completes_root_fields() {
    let s = intro();
    let got = comp(&s, "{ | }");
    assert!(got.contains(&"hero".to_owned()));
    assert!(got.contains(&"__typename".to_owned()));
    assert_eq!(comp(&s, "{ hu| }"), ["human"]);
}

#[test]
fn completes_nested_fields_with_type_info() {
    let s = intro();
    let text = "query { human(id: 1) { | } }";
    let at = text.find('|').unwrap();
    let r = complete(&s, &text.replace('|', ""), at);
    let home = r.items.iter().find(|c| c.label == "homePlanet").unwrap();
    assert_eq!(home.detail, "String");
    assert_eq!(home.kind, CompletionKind::Field);
    let friends = r.items.iter().find(|c| c.label == "friends").unwrap();
    assert_eq!(friends.detail, "[Character]");
    // Deprecated fields sort last.
    assert_eq!(
        r.items.iter().position(|c| c.label == "mass").unwrap(),
        r.items
            .iter()
            .rposition(|c| !c.label.starts_with("__"))
            .unwrap()
    );
    assert!(
        r.items
            .iter()
            .find(|c| c.label == "mass")
            .unwrap()
            .deprecated
    );
}

#[test]
fn completion_range_covers_word_and_skips_used_fields() {
    let s = intro();
    let text = "{ human(id: 1) { name na } }";
    let at = text.find("na }").unwrap() + 2;
    let r = complete(&s, text, at);
    assert_eq!(&text[r.start..r.end], "na");
    assert!(r.items.iter().all(|c| c.label != "name"));
}

#[test]
fn field_with_required_args_inserts_placeholders() {
    let s = intro();
    let text = "{ hum }";
    let r = complete(&s, text, 5);
    assert_eq!(r.items[0].insert, "human(id: )");
}

#[test]
fn completes_through_aliases_and_inline_fragments() {
    let s = intro();
    assert!(comp(&s, "{ h: hero { ... on Droid { | } } }").contains(&"primaryFunction".to_owned()));
    assert!(comp(&s, "{ hero { ... on Human { hom| } } }").contains(&"homePlanet".to_owned()));
    // Interfaces offer the shared fields.
    let got = comp(&s, "{ hero { | } }");
    assert!(got.contains(&"name".to_owned()) && !got.contains(&"homePlanet".to_owned()));
}

#[test]
fn completes_arguments_without_used_ones() {
    let s = intro();
    assert_eq!(comp(&s, "mutation { createReview(| ) { stars } }").len(), 2);
    assert_eq!(
        comp(&s, "mutation { createReview(episode: JEDI, | ) { stars } }"),
        ["review"]
    );
    let got = comp(&s, "{ human(i|) { id } }");
    assert_eq!(got, ["id"]);
}

#[test]
fn completes_enum_values_and_variables_in_arguments() {
    let s = intro();
    assert_eq!(
        comp(&s, "{ hero(episode: |) { name } }"),
        ["NEWHOPE", "EMPIRE", "JEDI"]
    );
    let got = comp(&s, "{ hero(episode: E|) { name } }");
    assert_eq!(got[0], "EMPIRE", "prefix matches rank first: {got:?}");
    let q = "query($ep: Episode, $other: Int) { hero(episode: $|) { name } }";
    assert_eq!(comp(&s, q), ["ep", "other"]);
    let got = comp(&s, "query($ep: Episode) { hero(episode: |) { name } }");
    assert!(got.contains(&"$ep".to_owned()) && got.contains(&"JEDI".to_owned()));
}

#[test]
fn completes_fragments_types_and_directives() {
    let s = intro();
    let q = "fragment F on Human { id } { hero { ... | } }";
    let got = comp(&s, q);
    assert!(got.contains(&"F".to_owned()) && got.contains(&"on".to_owned()));
    let mut on = comp(&s, "{ hero { ... on | } }");
    on.sort();
    assert_eq!(on, ["Droid", "Human"].map(String::from));
    assert!(comp(&s, "fragment X on | { id }").contains(&"Query".to_owned()));
    assert!(comp(&s, "{ hero @|").contains(&"skip".to_owned()));
    assert!(comp(&s, "query ($a: |) { hero { id } }").contains(&"Episode".to_owned()));
}

#[test]
fn completion_on_broken_text_does_not_panic() {
    let s = intro();
    for src in [
        "",
        "{",
        "{ hero(",
        "query (",
        "{ hero { friends { | ",
        "{ ... ",
        "}}}|",
        "{ héro { | } }",
        "query Q($a: [Int!]! = [1, 2]) { human(id: \"x\") { | } }",
    ] {
        let _ = comp(&s, &format!("{src}|").replace("||", "|"));
    }
    let text = "{ é }";
    let _ = complete(&s, text, 3);
    let _ = complete(&s, text, 999);
}

// ---- validation ----

#[test]
fn valid_query_has_no_diagnostics() {
    let s = intro();
    let q = "query Q($ep: Episode) { hero(episode: $ep) { __typename name ... on Human { height(unit: FOOT) } friends { id } } ...F } fragment F on Droid { primaryFunction }";
    assert_eq!(diags(&s, q), []);
    assert_eq!(diags(&s, "{ __schema { types { name } } }"), []);
}

#[test]
fn flags_unknown_field_with_suggestion() {
    let s = intro();
    let d = diags(&s, "{ hero { nam } }");
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].0, "nam");
    assert!(
        d[0].1
            .contains("Cannot query field `nam` on type `Character`")
    );
    assert!(d[0].1.contains("Did you mean `name`?"));
}

#[test]
fn flags_unknown_argument() {
    let s = intro();
    let d = diags(&s, "{ human(id: 1, nope: 2) { id } }");
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].0, "nope");
    assert!(d[0].1.contains("Unknown argument `nope`"));
}

#[test]
fn flags_missing_required_argument() {
    let s = intro();
    let d = diags(&s, "{ human { id } }");
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].0, "human");
    assert!(d[0].1.contains("Missing required argument `id: ID!`"));
    // A default makes an argument optional; the nullable one is optional.
    assert_eq!(diags(&s, "{ human(id: 1) { height } hero { id } }"), []);
}

#[test]
fn flags_selection_problems_and_unknown_names() {
    let s = intro();
    let d = diags(&s, "{ hero }");
    assert!(d[0].1.contains("needs a selection"));
    let d = diags(&s, "{ human(id: 1) { id { x } } }");
    assert!(d[0].1.contains("has no subfields"));
    let d = diags(&s, "{ hero { ...Nope ... on Zed { id } } }");
    assert_eq!(d.len(), 2);
    assert_eq!(d[0].0, "Nope");
    assert_eq!(d[1].0, "Zed");
    let d = diags(&s, "{ nothing { a b } }");
    assert_eq!(d.len(), 1, "no cascade under an unknown field");
}

#[test]
fn validation_uses_operation_root_types() {
    let s = intro();
    assert_eq!(
        diags(
            &s,
            "mutation { createReview(review: {stars: 5}) { stars } }"
        ),
        []
    );
    let d = diags(&s, "mutation { hero { id } }");
    assert!(d[0].1.contains("on type `Mutation`"));
}

#[test]
fn validation_on_partial_text_is_stable() {
    let s = intro();
    for src in ["{ hero(", "{ hero { ", "query (", "{ a: }", "fragment"] {
        let _ = validate(&s, src);
    }
}

// ---- network ----

mod network {
    use super::*;
    use wiremock::matchers::{body_string_contains, header, method};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn request(url: String) -> Request {
        let mut r = Request::new("gql", "POST", url);
        r.headers.push(KeyValue::new("X-Test", "yes"));
        r.auth = rigel_model::Auth::Bearer {
            token: "tok".into(),
        };
        r
    }

    #[tokio::test]
    async fn fetches_with_request_headers_and_auth_then_caches() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("__schema"))
            .and(header("x-test", "yes"))
            .and(header("authorization", "Bearer tok"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(JSON, "application/json"))
            .expect(2)
            .mount(&server)
            .await;
        let client = HttpClient::default();
        let cache = SchemaCache::default();
        let req = request(server.uri());
        let s = cache
            .load(&client, &req, false, None, crate::Trust::Full)
            .await
            .unwrap();
        assert!(s.get("Human").is_some());
        // Cached: no second request.
        let again = cache
            .load(&client, &req, false, None, crate::Trust::Full)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&s, &again));
        // Manual refresh hits the server again.
        let fresh = cache
            .load(&client, &req, true, None, crate::Trust::Full)
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&s, &fresh));
        assert!(cache.get(&server.uri()).is_some());
        cache.remove(&server.uri());
        assert!(cache.get(&server.uri()).is_none());
    }

    #[tokio::test]
    async fn reports_graphql_errors_and_http_status() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"errors": [{"message": "introspection disabled"}]}),
            ))
            .mount(&server)
            .await;
        let err = fetch_schema(
            &HttpClient::default(),
            &request(server.uri()),
            None,
            crate::Trust::Full,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("introspection disabled"), "{err}");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503).set_body_string("down"))
            .mount(&server)
            .await;
        let err = fetch_schema(
            &HttpClient::default(),
            &request(server.uri()),
            None,
            crate::Trust::Full,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, GraphqlError::Status { status: 503, .. }),
            "{err}"
        );
    }

    /// RIGEL-AUDIT-083: a schema fetch asks the run's guard about the endpoint, so a policy
    /// that denies the host gets no introspection request (and no credentials).
    #[tokio::test]
    async fn schema_fetch_goes_through_the_guard() {
        #[derive(Debug)]
        struct DenyAll;
        impl crate::single::SendGuard for DenyAll {
            fn check(&self, m: &str, url: &str) -> Result<(), String> {
                Err(format!("{m} {url} denied"))
            }
        }
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(JSON, "application/json"))
            .expect(0)
            .mount(&server)
            .await;
        let g: Arc<dyn crate::single::SendGuard> = Arc::new(DenyAll);
        let err = fetch_schema(
            &HttpClient::default(),
            &request(server.uri()),
            Some(&g),
            crate::Trust::Full,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("denied"), "{err}");
    }
}
