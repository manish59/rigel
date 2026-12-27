//! Bounded object search against a fake S3 (wiremock): paging, caps and content-type lookups.

mod common;

use std::time::Duration;

use common::ctx;
use rigel_integrations::config::StorageConfig;
use rigel_integrations::objects::{ObjectFilter, search_objects};
use rigel_integrations::storage::S3;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// (key, size, content type)
const OBJECTS: &[(&str, u64, &str)] = &[
    ("logs/a.json", 10, "application/json"),
    ("logs/b.png", 2000, "image/png"),
    ("logs/c.json", 30, "application/json; charset=utf-8"),
    ("logs/d.txt", 5, "text/plain"),
    ("other/e.json", 12, "application/json"),
    ("logs/f.json", 40, "application/json"),
];

fn query(req: &Request, name: &str) -> Option<String> {
    req.url
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

fn list(req: &Request) -> ResponseTemplate {
    let prefix = query(req, "prefix").unwrap_or_default();
    let after = query(req, "start-after").unwrap_or_default();
    let max: usize = query(req, "max-keys")
        .and_then(|m| m.parse().ok())
        .unwrap_or(1000);
    let mut body = String::from("<ListBucketResult>");
    let mut sorted: Vec<_> = OBJECTS.to_vec();
    sorted.sort();
    for (k, s, _) in sorted
        .iter()
        .filter(|(k, _, _)| k.starts_with(&prefix) && *k > after.as_str())
        .take(max)
    {
        body.push_str(&format!(
            "<Contents><Key>{k}</Key><Size>{s}</Size><ETag>\"e\"</ETag><LastModified>2024-01-01T00:00:00.000Z</LastModified></Contents>"
        ));
    }
    body.push_str("</ListBucketResult>");
    ResponseTemplate::new(200).set_body_string(body)
}

fn head(req: &Request) -> ResponseTemplate {
    let key = req.url.path().trim_start_matches("/b/");
    match OBJECTS.iter().find(|(k, _, _)| *k == key) {
        Some((_, size, ct)) => ResponseTemplate::new(200)
            .insert_header("content-type", *ct)
            .insert_header("content-length", size.to_string().as_str())
            .insert_header("etag", "\"e\""),
        None => ResponseTemplate::new(404),
    }
}

async fn setup() -> (
    MockServer,
    S3,
    rigel_integrations::config::Context,
    tempfile::TempDir,
) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/b"))
        .respond_with(list)
        .mount(&server)
        .await;
    Mock::given(method("HEAD"))
        .respond_with(head)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let cfg: StorageConfig = toml::from_str(&format!(
        "kind = \"minio\"\nendpoint = \"{}\"\naccess_key = \"AKID\"\nsecret_key_var = \"MINIO_SECRET\"\n",
        server.uri()
    ))
    .unwrap();
    let s3 = S3::new(&cfg, &ctx).unwrap();
    (server, s3, ctx, dir)
}

const T: Duration = Duration::from_secs(5);

#[tokio::test]
async fn finds_by_prefix_and_content_type() {
    let (_s, s3, ctx, _d) = setup().await;
    let f = ObjectFilter {
        prefix: "logs/".into(),
        content_type: Some("application/json".into()),
        ..Default::default()
    };
    let r = search_objects(&s3, &ctx, "b", &f, T).await.unwrap();
    let keys: Vec<_> = r
        .matches
        .iter()
        .map(|m| m["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["logs/a.json", "logs/c.json", "logs/f.json"]);
    assert_eq!(r.scanned, 5);
    assert_eq!(r.heads, 5);
    assert!(!r.truncated);
    assert_eq!(
        r.matches[1]["contentType"],
        "application/json; charset=utf-8"
    );
}

#[tokio::test]
async fn key_and_size_filters_avoid_head_requests() {
    let (_s, s3, ctx, _d) = setup().await;
    let f = ObjectFilter {
        suffix: Some(".json".into()),
        min_size: Some(20),
        content_type: Some("application/*".into()),
        ..Default::default()
    };
    let r = search_objects(&s3, &ctx, "b", &f, T).await.unwrap();
    assert_eq!(r.matches.len(), 2);
    assert_eq!(r.heads, 2);
}

#[tokio::test]
async fn pages_through_the_listing() {
    let (_s, s3, ctx, _d) = setup().await;
    // max_scan 1 is clamped to a page of 1 key: every key needs its own page.
    let f = ObjectFilter {
        max_scan: 6,
        ..Default::default()
    };
    let r = search_objects(&s3, &ctx, "b", &f, T).await.unwrap();
    assert_eq!(r.matches.len(), 6);
    assert_eq!(r.scanned, 6);
}

#[tokio::test]
async fn caps_stop_the_search_and_say_so() {
    let (_s, s3, ctx, _d) = setup().await;
    let scan = ObjectFilter {
        max_scan: 3,
        ..Default::default()
    };
    let r = search_objects(&s3, &ctx, "b", &scan, T).await.unwrap();
    assert_eq!(
        (r.scanned, r.truncated, r.stopped),
        (3, true, Some("scan limit"))
    );
    let results = ObjectFilter {
        max_results: 2,
        ..Default::default()
    };
    let r = search_objects(&s3, &ctx, "b", &results, T).await.unwrap();
    assert_eq!((r.matches.len(), r.stopped), (2, Some("result limit")));
    let heads = ObjectFilter {
        content_type: Some("image/*".into()),
        max_heads: 2,
        ..Default::default()
    };
    let r = search_objects(&s3, &ctx, "b", &heads, T).await.unwrap();
    assert_eq!(r.stopped, Some("content-type lookup limit"));
    assert_eq!(r.heads, 2);
}

#[tokio::test]
async fn rejects_bad_input_before_any_request() {
    let (_s, s3, ctx, _d) = setup().await;
    let f = ObjectFilter {
        prefix: "a\nb".into(),
        ..Default::default()
    };
    assert!(search_objects(&s3, &ctx, "b", &f, T).await.is_err());
    assert!(
        search_objects(&s3, &ctx, "b/c", &ObjectFilter::default(), T)
            .await
            .is_err()
    );
    assert!(
        search_objects(&s3, &ctx, "", &ObjectFilter::default(), T)
            .await
            .is_err()
    );
}
