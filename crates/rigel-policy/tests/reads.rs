//! ADR 0047: reads sent as POST under `read_only` rules, and the level rule for
//! `[[read_requests]]`.

use std::sync::Arc;

use rigel_engine::single::SendGuard;
use rigel_policy::{
    ContentRead, Decision, Level, Location, Policy, PolicyError, PolicyGuard, RunContext,
    SendContext, classify_http,
};
use rigel_script::Header;

const RO: &str = "version = 1\n[[rule]]\nid = \"ro\"\nenvs = [\"prod\"]\nread_only = true\n";
const ES: &str = "[[read_requests]]\nid = \"es-search\"\nmethods = [\"POST\"]\n\
                  hosts = [\"search.internal.example\"]\npaths = [\"/*/_search\"]\n";
const SEARCH: &str = "https://search.internal.example/logs/_search";

fn pol(text: &str, level: Level) -> Policy {
    Policy::parse(text, level).unwrap()
}

fn json_h() -> Vec<Header> {
    vec![Header {
        key: "Content-Type".into(),
        value: "application/json".into(),
    }]
}

fn guard(p: Policy) -> PolicyGuard {
    PolicyGuard::new(Arc::new(p), Some("prod".into()), None)
}

/// A send judged with its content, as the guard sees it.
fn decide(p: &Policy, url: &str, body: &str) -> (Decision, Option<String>) {
    let mut c = SendContext::new("POST", url);
    c.environment = Some("prod");
    c.content = classify_http("POST", url, &[], Some(body.as_bytes()));
    p.evaluate_send_explained(&c)
}

#[test]
fn graphql_query_passes_read_only_and_mutation_does_not() {
    let g = guard(pol(RO, Level::Org));
    let url = "https://api.example/graphql";
    let q = br#"{"query": "query { viewer { id } }"}"#;
    assert!(g.check_request("POST", url, &json_h(), Some(q)).is_ok());
    let m = br#"{"query": "mutation { delete }"}"#;
    let e = g
        .check_request("POST", url, &json_h(), Some(m))
        .unwrap_err();
    assert!(e.contains("not classifiable as a read"), "{e}");
    assert!(e.contains("[[read_requests]]"), "{e}");
    // Without the content (plain `check`) a POST is a write, as before.
    assert!(g.check("POST", url).is_err());
    let log = g.audit();
    assert_eq!(log[0].decision, "allow");
    assert_eq!(log[0].read_as.as_deref(), Some("graphql:query"));
    assert!(log[1].decision.starts_with("deny org/ro"), "{:?}", log[1]);
    assert_eq!(log[1].read_as, None);
}

#[test]
fn sql_select_passes_read_only() {
    let g = guard(pol(RO, Level::Org));
    let url = "https://x.cloud.databricks.com/api/2.0/sql/statements";
    let b = br#"{"statement": "SELECT count(*) FROM orders", "warehouse_id": "w"}"#;
    assert!(g.check_request("POST", url, &json_h(), Some(b)).is_ok());
    assert_eq!(
        g.audit()[0].read_as.as_deref(),
        Some("sql:select:databricks")
    );
    let w = br#"{"statement": "UPDATE orders SET x = 1"}"#;
    assert!(g.check_request("POST", url, &json_h(), Some(w)).is_err());
}

#[test]
fn a_classified_read_does_not_lift_other_effects() {
    // deny_methods, confirm and host rules still judge the literal method and host.
    let p = pol(
        &format!(
            "{RO}[[rule]]\nid = \"no-post\"\nmethods = [\"POST\"]\nhosts = [\"bad.example\"]\n\
             deny_methods = [\"POST\"]\n[[rule]]\nid = \"c\"\nenvs = [\"prod\"]\nmethods = [\"POST\"]\nconfirm = true\n"
        ),
        Level::Org,
    );
    let q = r#"{"query": "{ a }"}"#;
    assert!(matches!(
        decide(&p, "https://ok.example/graphql", q).0,
        Decision::Confirm(_)
    ));
    assert!(matches!(
        decide(&p, "https://bad.example/graphql", q).0,
        Decision::Deny(_)
    ));
    // An explicit allow_methods without read_only is not relaxed.
    let p = pol(
        "version = 1\n[[rule]]\nid = \"m\"\nallow_methods = [\"GET\"]\n",
        Level::Org,
    );
    assert!(matches!(
        decide(&p, "https://ok.example/graphql", q).0,
        Decision::Deny(_)
    ));
}

#[test]
fn read_requests_relax_read_only_of_the_same_level() {
    let p = pol(&format!("{RO}{ES}"), Level::Org);
    let (d, why) = decide(&p, SEARCH, r#"{"query": {"match_all": {}}}"#);
    assert_eq!(d, Decision::Allow);
    assert_eq!(why.as_deref(), Some("policy:org/es-search"));
    // Other host, other path, other method: still refused.
    assert!(matches!(
        decide(
            &p,
            "https://search.internal.example/logs/_delete_by_query",
            "{}"
        )
        .0,
        Decision::Deny(_)
    ));
    assert!(matches!(
        decide(&p, "https://other.example/logs/_search", "{}").0,
        Decision::Deny(_)
    ));
    let mut c = SendContext::new("PUT", SEARCH);
    c.environment = Some("prod");
    c.content = classify_http("PUT", SEARCH, &[], Some(b"{}"));
    assert!(matches!(p.evaluate_send(&c), Decision::Deny(_)));
}

#[test]
fn read_requests_need_the_headers_and_no_method_override() {
    let p = pol(&format!("{RO}{ES}"), Level::Org);
    // Content not inspected (a caller that only knows method and URL): no relief.
    let mut c = SendContext::new("POST", SEARCH);
    c.environment = Some("prod");
    assert!(matches!(p.evaluate_send(&c), Decision::Deny(_)));
    let g = guard(p);
    let h = vec![Header {
        key: "X-HTTP-Method-Override".into(),
        value: "DELETE".into(),
    }];
    assert!(g.check_request("POST", SEARCH, &h, Some(b"{}")).is_err());
    assert!(g.check_request("POST", SEARCH, &[], Some(b"{}")).is_ok());
}

/// The level rule: an entry relaxes only `read_only` rules of its own level or a lower one.
#[test]
fn a_lower_level_cannot_relax_a_higher_read_only() {
    let org_ro = pol(RO, Level::Org);
    let local_es = pol(&format!("version = 1\n{ES}"), Level::Local);
    let team_es = pol(&format!("version = 1\n{ES}"), Level::Team);
    let body = r#"{"size": 1}"#;
    for parts in [
        vec![org_ro.clone(), local_es.clone()],
        vec![local_es.clone(), org_ro.clone()],
        vec![org_ro.clone(), team_es.clone()],
    ] {
        let m = Policy::merge(parts);
        let (d, _) = decide(&m, SEARCH, body);
        let Decision::Deny(r) = d else {
            panic!("a lower-level entry relaxed an org rule")
        };
        assert_eq!(r.rule, "org/ro");
    }
    // A higher level relaxes a lower one, and a local file relaxes its own local rules.
    let local_ro = pol(RO, Level::Local);
    let org_es = pol(&format!("version = 1\n{ES}"), Level::Org);
    let m = Policy::merge(vec![local_ro.clone(), org_es]);
    assert_eq!(
        decide(&m, SEARCH, body).1.as_deref(),
        Some("policy:org/es-search")
    );
    let m = Policy::merge(vec![local_ro, local_es.clone()]);
    assert_eq!(
        decide(&m, SEARCH, body).1.as_deref(),
        Some("policy:local/es-search")
    );
    // Org and local read_only together: the local entry relaxes only the local rule.
    let m = Policy::merge(vec![org_ro, pol(&format!("{RO}{ES}"), Level::Local)]);
    assert!(matches!(decide(&m, SEARCH, body).0, Decision::Deny(r) if r.rule == "org/ro"));
}

#[test]
fn read_requests_are_validated() {
    for bad in [
        "version = 1\n[[read_requests]]\nid = \"a\"\nmethods = [\"POST\"]\nhosts = [\"h\"]\npaths = [\"/x\"]\nbogus = 1\n",
        "version = 1\n[[read_requests]]\nid = \"a\"\nmethods = [\"POST\"]\nhosts = [\"h\"]\npaths = [\"/x\"]\nallow = true\n",
    ] {
        assert!(
            matches!(Policy::parse(bad, Level::Org), Err(PolicyError::Parse(_))),
            "{bad}"
        );
    }
    for bad in [
        "version = 1\n[[read_requests]]\nid = \"a\"\nhosts = [\"h\"]\npaths = [\"/x\"]\n",
        "version = 1\n[[read_requests]]\nid = \"a\"\nmethods = [\"POST\"]\npaths = [\"/x\"]\n",
        "version = 1\n[[read_requests]]\nid = \"a\"\nmethods = [\"POST\"]\nhosts = [\"h\"]\n",
        "version = 1\n[[read_requests]]\nid = \"a\"\nmethods = [\"POST\"]\nhosts = [\"h\"]\npaths = [\"x\"]\n",
        "version = 1\n[[read_requests]]\nid = \"\"\nmethods = [\"POST\"]\nhosts = [\"h\"]\npaths = [\"/x\"]\n",
        "version = 1\n[[read_requests]]\nid = \"a\"\nmethods = [\"BAD M\"]\nhosts = [\"h\"]\npaths = [\"/x\"]\n",
        "version = 1\n[[read_requests]]\nid = \"a\"\nmethods = [\"POST\"]\nhosts = [\"10.0.0.0/8\"]\npaths = [\"/x\"]\n",
        "version = 1\n[[read_requests]]\nid = \"a\"\nmethods = [\"POST\"]\nhosts = [\"h\"]\npaths = [\"/x\"]\n\
         [[read_requests]]\nid = \"a\"\nmethods = [\"POST\"]\nhosts = [\"h\"]\npaths = [\"/y\"]\n",
    ] {
        assert!(
            matches!(Policy::parse(bad, Level::Org), Err(PolicyError::Invalid(_))),
            "{bad}"
        );
    }
    let p = pol(&format!("version = 1\n{ES}"), Level::Team);
    assert_eq!(p.read_requests()[0].id, "team/es-search");
}

fn collection(body: rigel_model::Body, url: &str) -> rigel_model::Collection {
    let meta: rigel_model::CollectionMeta = toml::from_str("name = \"shop\"").unwrap();
    let mut r = rigel_model::Request::new("Q", "POST", url);
    r.body = body;
    rigel_model::Collection {
        root: rigel_model::Folder {
            name: "shop".into(),
            seq: 0,
            path: String::new(),
            auth: meta.auth.clone(),
            scripts: meta.scripts.clone(),
            items: vec![rigel_model::Item::Request(rigel_model::RequestItem {
                path: "q".into(),
                request: r,
            })],
        },
        meta,
        environments: vec![],
    }
}

#[test]
fn preflight_classifies_saved_requests() {
    let p = pol(RO, Level::Org);
    let run = |c: &rigel_model::Collection| {
        let ctx = RunContext {
            environment: Some("prod"),
            collection: Some("shop"),
            location: Location::Local,
            requests: rigel_policy::run_facts(c, None, &Default::default()),
        };
        (p.evaluate_run(&ctx), p.run_reads(&ctx))
    };
    let gql = collection(
        rigel_model::Body::Graphql {
            query: "query { a }".into(),
            variables: None,
        },
        "https://api.example/graphql",
    );
    let (d, reads) = run(&gql);
    assert_eq!(d, Decision::Allow);
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].1, "graphql:query");
    let m = collection(
        rigel_model::Body::Graphql {
            query: "mutation { a }".into(),
            variables: None,
        },
        "https://api.example/graphql",
    );
    assert!(matches!(run(&m).0, Decision::Deny(_)));
    // A statement with an unresolved variable is left to the per-send guard.
    let t = collection(
        rigel_model::Body::Json {
            text: r#"{"statement": "SELECT * FROM t WHERE id = {{id}}"}"#.into(),
        },
        "https://x/api/2.0/sql/statements",
    );
    assert_eq!(run(&t).0, Decision::Allow);
    assert!(matches!(
        rigel_policy::run_facts(&t, None, &Default::default())[0].content,
        ContentRead::Deferred
    ));
}

/// End to end through the engine: the guard sees the body it sends, so a GraphQL query goes
/// out under `read_only` and a mutation never reaches the server.
#[tokio::test]
async fn the_engine_hands_the_body_to_the_guard() {
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let api = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&api)
        .await;
    let url = format!("{}/graphql", api.uri());
    let dir = tempfile::tempdir().unwrap();
    for (doc, sent) in [("query { a }", 1), ("mutation { a }", 0)] {
        let c = collection(
            rigel_model::Body::Graphql {
                query: doc.into(),
                variables: None,
            },
            &url,
        );
        let g = Arc::new(guard(pol(RO, Level::Org)));
        let opts = rigel_engine::RunOptions {
            base_dir: dir.path().to_owned(),
            guard: Some(g.clone()),
            ..Default::default()
        };
        let summary = rigel_engine::Runner::default().run(&c, &opts, |_| {}).await;
        let got = api.received_requests().await.unwrap().len();
        api.reset().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .mount(&api)
            .await;
        assert_eq!(got, sent, "{doc}: {:#?}", summary.results);
        let log = g.audit();
        if sent == 1 {
            assert_eq!(log[0].read_as.as_deref(), Some("graphql:query"), "{log:?}");
        } else {
            assert!(log[0].decision.starts_with("deny org/ro"), "{log:?}");
        }
    }
}
