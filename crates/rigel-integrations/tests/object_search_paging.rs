//! Listing pagination and hostile-input cases for object storage, against fake servers.

mod common;

use std::time::Duration;

use common::ctx;
use rigel_integrations::config::{Context, StorageConfig};
use rigel_integrations::objects::{ObjectFilter, search_objects};
use rigel_integrations::storage::S3;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const T: Duration = Duration::from_secs(5);
const KEYS: [&str; 5] = ["a", "b", "c", "d", "e"];

fn query(req: &Request, name: &str) -> Option<String> {
    req.url
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

fn page(keys: &[&str], next: Option<&str>) -> ResponseTemplate {
    let mut body = String::from("<ListBucketResult>");
    for k in keys {
        body.push_str(&format!(
            "<Contents><Key>{k}</Key><Size>1</Size></Contents>"
        ));
    }
    body.push_str(&format!("<IsTruncated>{}</IsTruncated>", next.is_some()));
    if let Some(t) = next {
        body.push_str(&format!(
            "<NextContinuationToken>{t}</NextContinuationToken>"
        ));
    }
    body.push_str("</ListBucketResult>");
    ResponseTemplate::new(200).set_body_string(body)
}

/// Pages of two keys whatever `max-keys` says, resumed only by the continuation token.
fn two_per_page(req: &Request) -> ResponseTemplate {
    let at: usize = query(req, "continuation-token")
        .and_then(|t| t.strip_prefix("tok+/=").and_then(|n| n.parse().ok()))
        .unwrap_or(0);
    let max: usize = query(req, "max-keys")
        .and_then(|m| m.parse().ok())
        .unwrap_or(1000);
    let end = (at + max.min(2)).min(KEYS.len());
    let next = (end < KEYS.len()).then(|| format!("tok+/={end}"));
    page(&KEYS[at..end], next.as_deref())
}

fn client(uri: &str, extra: &str, ctx: &Context) -> S3 {
    let cfg: StorageConfig = toml::from_str(&format!(
        "kind = \"minio\"\nendpoint = \"{uri}\"\naccess_key = \"AKID\"\nsecret_key_var = \"MINIO_SECRET\"\n{extra}"
    ))
    .unwrap();
    S3::new(&cfg, ctx).unwrap()
}

async fn listing(
    f: impl Fn(&Request) -> ResponseTemplate + Send + Sync + 'static,
) -> (MockServer, S3, Context, tempfile::TempDir) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/bkt"))
        .respond_with(f)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let s3 = client(&server.uri(), "", &ctx);
    (server, s3, ctx, dir)
}

#[tokio::test]
async fn follows_continuation_tokens() {
    let (server, s3, ctx, _d) = listing(two_per_page).await;
    let r = search_objects(&s3, &ctx, "bkt", &ObjectFilter::default(), T)
        .await
        .unwrap();
    assert_eq!((r.scanned, r.truncated), (5, false));
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn exactly_max_scan_keys_is_not_truncated() {
    let (_s, s3, ctx, _d) = listing(two_per_page).await;
    let f = ObjectFilter {
        max_scan: 5,
        ..Default::default()
    };
    let r = search_objects(&s3, &ctx, "bkt", &f, T).await.unwrap();
    assert_eq!((r.scanned, r.truncated, r.stopped), (5, false, None));
}

#[tokio::test]
async fn a_server_ignoring_max_keys_is_capped() {
    let (_s, s3, ctx, _d) = listing(|_| page(&KEYS, None)).await;
    let f = ObjectFilter {
        max_scan: 3,
        ..Default::default()
    };
    let r = search_objects(&s3, &ctx, "bkt", &f, T).await.unwrap();
    assert_eq!(
        (r.scanned, r.matches.len(), r.truncated, r.stopped),
        (3, 3, true, Some("scan limit"))
    );
}

#[tokio::test]
async fn a_repeating_token_stops_the_search() {
    let (server, s3, ctx, _d) = listing(|_| page(&[], Some("same"))).await;
    let r = search_objects(&s3, &ctx, "bkt", &ObjectFilter::default(), T)
        .await
        .unwrap();
    assert_eq!((r.truncated, r.stopped), (true, Some("listing stalled")));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn an_unaddressable_key_is_skipped_and_reported() {
    let (server, s3, ctx, _d) = listing(|_| page(&["a/../x", "y"], None)).await;
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(200).insert_header("content-type", "text/plain"))
        .mount(&server)
        .await;
    let f = ObjectFilter {
        content_type: Some("text/plain".into()),
        ..Default::default()
    };
    let r = search_objects(&s3, &ctx, "bkt", &f, T).await.unwrap();
    assert_eq!(r.matches.len(), 1);
    assert_eq!(r.stopped, Some("a key could not be looked up"));
}

#[tokio::test]
async fn a_forbidden_head_is_an_error_even_if_the_key_says_not_found() {
    let (server, s3, ctx, _d) = listing(|_| page(&["not found.txt"], None)).await;
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let f = ObjectFilter {
        content_type: Some("text/plain".into()),
        ..Default::default()
    };
    let e = search_objects(&s3, &ctx, "bkt", &f, T).await.unwrap_err();
    assert!(e.contains("403"), "{e}");
}

#[tokio::test]
async fn bad_bucket_names_never_reach_any_host() {
    let real = MockServer::start().await;
    let other = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let host = other.uri().trim_start_matches("http://").to_owned();
    // Virtual-hosted style puts the bucket in the host name.
    let virt = client(&real.uri(), "path_style = false\n", &ctx);
    let path_style = client(&real.uri(), "", &ctx);
    let bad = [
        format!("{host}/#"),
        format!("{host}#"),
        format!("{host}?"),
        "..".to_owned(),
        ".".to_owned(),
        "a..b".to_owned(),
        "a@b".to_owned(),
        "a b".to_owned(),
        "%2e%2e".to_owned(),
        "-a".to_owned(),
    ];
    for bucket in &bad {
        for s3 in [&virt, &path_style] {
            let e = s3
                .run(&ctx, &json!({"op": "get", "bucket": bucket, "key": "k"}), T)
                .await
                .unwrap_err();
            assert!(e.contains("bucket name"), "{bucket}: {e}");
            let e = search_objects(s3, &ctx, bucket, &ObjectFilter::default(), T)
                .await
                .unwrap_err();
            assert!(e.contains("bucket name"), "{bucket}: {e}");
        }
    }
    assert!(real.received_requests().await.unwrap().is_empty());
    assert!(other.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn keys_with_dot_segments_cannot_leave_the_bucket() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let s3 = client(&server.uri(), "", &ctx);
    for key in ["../other/secret", "a/../../other/secret", "./k", "a/.."] {
        let e = s3
            .run(&ctx, &json!({"op": "get", "bucket": "bkt", "key": key}), T)
            .await
            .unwrap_err();
        assert!(e.contains("`.` or `..`"), "{key}: {e}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}
