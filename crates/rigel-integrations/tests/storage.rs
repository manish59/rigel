//! `pm.storage` against a fake S3 (wiremock): signed requests, content, metadata, listing,
//! write policy and error mapping. The signature itself is checked against the published AWS
//! vectors in the unit tests.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use common::{ctx, hub, write};
use serde_json::{Value, json};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

type Store = Arc<Mutex<BTreeMap<String, (Vec<u8>, String, BTreeMap<String, String>)>>>;

/// An in-memory S3 that rejects requests that are not SigV4 signed for `us-east-1`/`s3`.
#[derive(Clone, Default)]
struct FakeS3 {
    objects: Store,
    auths: Arc<Mutex<Vec<String>>>,
}

impl Respond for FakeS3 {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let h = |n: &str| {
            req.headers
                .get(n)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned()
        };
        let auth = h("authorization");
        if !auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDTEST/")
            || !auth.contains("/us-east-1/s3/aws4_request")
            || !auth.contains("SignedHeaders=")
            || h("x-amz-date").len() != 16
            || h("x-amz-content-sha256").len() != 64
        {
            return ResponseTemplate::new(403).set_body_string(
                "<Error><Code>SignatureDoesNotMatch</Code><Message>bad signature</Message></Error>",
            );
        }
        self.auths.lock().unwrap().push(auth);
        let path = req.url.path().trim_start_matches('/').to_owned();
        let (bucket, key) = path
            .split_once('/')
            .map_or((path.as_str(), ""), |(b, k)| (b, k));
        let full = format!("{bucket}/{}", percent(key));
        let mut objs = self.objects.lock().unwrap();
        match req.method.as_str() {
            "PUT" => {
                let meta = req
                    .headers
                    .iter()
                    .filter_map(|(k, v)| {
                        k.as_str()
                            .strip_prefix("x-amz-meta-")
                            .map(|n| (n.to_owned(), v.to_str().unwrap_or("").to_owned()))
                    })
                    .collect();
                objs.insert(full, (req.body.clone(), h("content-type"), meta));
                ResponseTemplate::new(200).insert_header("etag", "\"etag-1\"")
            }
            "GET" if key.is_empty() => {
                let prefix = req
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == "prefix")
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default();
                let mut xml = String::from("<ListBucketResult>");
                for (k, (b, _, _)) in objs.iter() {
                    if let Some(name) = k.strip_prefix(&format!("{bucket}/"))
                        && name.starts_with(&prefix)
                    {
                        xml += &format!(
                            "<Contents><Key>{name}</Key><Size>{}</Size><ETag>&quot;e&quot;</ETag></Contents>",
                            b.len()
                        );
                    }
                }
                ResponseTemplate::new(200).set_body_string(xml + "</ListBucketResult>")
            }
            "GET" | "HEAD" => match objs.get(&full) {
                None => ResponseTemplate::new(404).set_body_string(
                    "<Error><Code>NoSuchKey</Code><Message>nope</Message></Error>",
                ),
                Some((body, ct, meta)) => {
                    let mut t = ResponseTemplate::new(200)
                        .insert_header("content-type", ct.as_str())
                        .insert_header("etag", "\"etag-1\"")
                        .insert_header("last-modified", "Wed, 01 Jan 2025 00:00:00 GMT");
                    for (k, v) in meta {
                        t = t.insert_header(format!("x-amz-meta-{k}").as_str(), v.as_str());
                    }
                    if req.method.as_str() == "GET" {
                        t.set_body_bytes(body.clone())
                    } else {
                        t.insert_header("content-length", body.len().to_string().as_str())
                    }
                }
            },
            "DELETE" => {
                objs.remove(&full);
                ResponseTemplate::new(204)
            }
            _ => ResponseTemplate::new(405),
        }
    }
}

fn percent(s: &str) -> String {
    s.replace("%20", " ")
}

async fn setup(allow_writes: bool) -> (MockServer, FakeS3, tempfile::TempDir) {
    let server = MockServer::start().await;
    let fake = FakeS3::default();
    Mock::given(any())
        .respond_with(fake.clone())
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/storage/minio.toml",
        &format!(
            "kind = \"minio\"\nendpoint = \"{}\"\nregion = \"us-east-1\"\naccess_key = \"AKIDTEST\"\nsecret_key_var = \"MINIO_SECRET\"\nallow_writes = {allow_writes}\n",
            server.uri()
        ),
    );
    (server, fake, dir)
}

async fn call(h: &rigel_integrations::Integrations, arg: Value) -> Result<Value, String> {
    h.dispatch("storage", arg, std::time::Duration::from_secs(5))
        .await
}

#[tokio::test]
async fn put_get_head_list_exists_delete_round_trip_with_signed_requests() {
    let (_s, fake, dir) = setup(true).await;
    let h = hub(ctx(dir.path()));
    let put = call(
        &h,
        json!({"op": "put", "conn": "minio", "bucket": "uploads", "key": "orders/7 a.json",
        "body": "{\"id\":7}", "content_type": "application/json", "metadata": {"Order": "7"}}),
    )
    .await
    .unwrap();
    assert_eq!(put["etag"], "etag-1");

    let got = call(
        &h,
        json!({"op": "get", "conn": "minio", "bucket": "uploads", "key": "orders/7 a.json"}),
    )
    .await
    .unwrap();
    assert_eq!(got["text"], "{\"id\":7}");
    assert_eq!(got["contentType"], "application/json");
    assert_eq!(got["metadata"]["order"], "7");
    assert_eq!(got["etag"], "etag-1");
    assert_eq!(got["lastModified"], "Wed, 01 Jan 2025 00:00:00 GMT");
    assert_eq!(got["truncated"], false);

    let head = call(
        &h,
        json!({"op": "head", "conn": "minio", "bucket": "uploads", "key": "orders/7 a.json"}),
    )
    .await
    .unwrap();
    assert_eq!(head["size"], 8);
    assert_eq!(head["contentType"], "application/json");

    assert_eq!(
        call(
            &h,
            json!({"op": "exists", "conn": "minio", "bucket": "uploads", "key": "orders/7 a.json"})
        )
        .await
        .unwrap(),
        json!(true)
    );
    assert_eq!(
        call(
            &h,
            json!({"op": "exists", "conn": "minio", "bucket": "uploads", "key": "nope"})
        )
        .await
        .unwrap(),
        json!(false)
    );

    let list = call(
        &h,
        json!({"op": "list", "conn": "minio", "bucket": "uploads", "prefix": "orders/"}),
    )
    .await
    .unwrap();
    assert_eq!(list[0]["key"], "orders/7 a.json");
    assert_eq!(list[0]["size"], 8);

    call(
        &h,
        json!({"op": "delete", "conn": "minio", "bucket": "uploads", "key": "orders/7 a.json"}),
    )
    .await
    .unwrap();
    assert_eq!(
        call(
            &h,
            json!({"op": "exists", "conn": "minio", "bucket": "uploads", "key": "orders/7 a.json"})
        )
        .await
        .unwrap(),
        json!(false)
    );
    assert!(
        fake.auths.lock().unwrap().len() >= 8,
        "every request was signed"
    );
}

#[tokio::test]
async fn get_of_a_missing_object_is_a_clear_not_found() {
    let (_s, _f, dir) = setup(false).await;
    let h = hub(ctx(dir.path()));
    let e = call(
        &h,
        json!({"op": "get", "conn": "minio", "bucket": "b", "key": "gone"}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("s3://b/gone not found (404 NoSuchKey)"), "{e}");
}

#[tokio::test]
async fn writes_need_allow_writes_and_production_needs_the_flag() {
    let (_s, fake, dir) = setup(false).await;
    let h = hub(ctx(dir.path()));
    let e = call(
        &h,
        json!({"op": "put", "conn": "minio", "bucket": "b", "key": "k", "body": "x"}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("read-only") && e.contains("allow_writes"), "{e}");
    let e = call(
        &h,
        json!({"op": "delete", "conn": "minio", "bucket": "b", "key": "k"}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("read-only"), "{e}");
    assert!(fake.objects.lock().unwrap().is_empty());

    let (_s2, _f2, dir2) = setup(true).await;
    let mut c = ctx(dir2.path());
    c.production = true;
    let h = hub(c.clone());
    let e = call(
        &h,
        json!({"op": "put", "conn": "minio", "bucket": "b", "key": "k", "body": "x"}),
    )
    .await
    .unwrap_err();
    assert!(
        e.contains("production") && e.contains("--allow-prod-writes"),
        "{e}"
    );
    c.allow_prod_writes = true;
    let h = hub(c);
    call(
        &h,
        json!({"op": "put", "conn": "minio", "bucket": "b", "key": "k", "body": "x"}),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn large_objects_are_cut_at_max_bytes() {
    let (_s, _f, dir) = setup(true).await;
    let h = hub(ctx(dir.path()));
    call(
        &h,
        json!({"op": "put", "conn": "minio", "bucket": "b", "key": "big", "body": "0123456789"}),
    )
    .await
    .unwrap();
    let got = call(
        &h,
        json!({"op": "get", "conn": "minio", "bucket": "b", "key": "big", "max_bytes": 4}),
    )
    .await
    .unwrap();
    assert_eq!(got["text"], "0123");
    assert_eq!(got["truncated"], true);
}

#[tokio::test]
async fn bad_credentials_surface_the_stores_error_and_secrets_are_required() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(403).set_body_string(
            "<Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>",
        ))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "connections/storage/s.toml",
        &format!(
            "kind = \"minio\"\nendpoint = \"{}\"\naccess_key = \"A\"\nsecret_key_var = \"MINIO_SECRET\"\n",
            server.uri()
        ),
    );
    let h = hub(ctx(dir.path()));
    let e = call(
        &h,
        json!({"op": "get", "conn": "s", "bucket": "b", "key": "k"}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("403 AccessDenied: Access Denied"), "{e}");

    write(
        dir.path(),
        "connections/storage/nosecret.toml",
        "kind = \"minio\"\nendpoint = \"http://localhost:1\"\naccess_key = \"A\"\nsecret_key_var = \"NOT_SET_ANYWHERE_XYZ\"\n",
    );
    let e = call(
        &h,
        json!({"op": "get", "conn": "nosecret", "bucket": "b", "key": "k"}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("secret `NOT_SET_ANYWHERE_XYZ` not found"), "{e}");
    let e = call(
        &h,
        json!({"op": "get", "conn": "../etc", "bucket": "b", "key": "k"}),
    )
    .await
    .unwrap_err();
    assert!(e.contains("invalid connection name"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_checks_a_file_the_app_wrote_eventually() {
    use rigel_script::js::QuickJsEngine;
    use rigel_script::{
        Limits, Phase, ScriptEngine, ScriptHost, ScriptInfo, ScriptInput, ScriptRequest,
        TestStatus, VariableScopes,
    };

    #[derive(Debug)]
    struct Host(Arc<rigel_integrations::Integrations>);
    impl ScriptHost for Host {
        fn integration(
            &self,
            kind: &str,
            arg: Value,
            t: std::time::Duration,
        ) -> Result<Value, String> {
            rigel_script::IntegrationService::call(&*self.0, kind, arg, t)
        }
    }

    let (_s, fake, dir) = setup(true).await;
    let h = hub(ctx(dir.path()));
    // The "app" writes the report a moment after the request returns.
    let objects = fake.objects.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        objects.lock().unwrap().insert(
            "reports/daily.json".into(),
            (
                b"{\"rows\":3}".to_vec(),
                "application/json".into(),
                BTreeMap::new(),
            ),
        );
    });
    let host = Arc::new(Host(h));
    let out = tokio::task::spawn_blocking(move || {
        let input = ScriptInput {
            phase: Phase::Test,
            variables: VariableScopes::default(),
            request: ScriptRequest::default(),
            response: None,
            info: ScriptInfo::default(),
        };
        QuickJsEngine
            .run_with_host(
                r#"
                pm.test("report appears", async () => {
                    const f = await pm.storage.waitFor("minio", "reports", "daily.json", { timeout: 3000, interval: 50 });
                    pm.expect(f.contentType).to.equal("application/json");
                    pm.expect(f.json().rows).to.equal(3);
                });
                "#,
                &input,
                &Limits::default(),
                Some(host as Arc<dyn ScriptHost>),
            )
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(out.error, None);
    assert_eq!(
        out.tests[0].status,
        TestStatus::Passed,
        "{:?}",
        out.tests[0].error
    );
}
