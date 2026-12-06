//! Exact bytes on the wire for every body mode, received by a local server.

use std::path::Path;

use rigel_engine::multipart::boundary_of;
use rigel_engine::{RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, Body, Collection, CollectionMeta, KeyValue, MultipartPart, Request};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request as WmRequest, ResponseTemplate};

fn collection(dir: &Path, r: Request) -> Collection {
    let meta = CollectionMeta {
        git: Default::default(),
        network: Default::default(),
        name: "Wire".into(),
        format: 1,
        description: None,
        auth: Auth::None,
        scripts: Default::default(),
    };
    save_collection_meta(dir, &meta).unwrap();
    let mut r = r;
    r.seq = 1;
    save_request(&dir.join("r.req.toml"), &r).unwrap();
    rigel_model::fs::load_collection(dir).unwrap()
}

/// Send `body` and return what the server received.
async fn send(dir: &Path, body: Body) -> WmRequest {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let mut r = Request::new("a", "POST", format!("{}/x", server.uri()));
    r.body = body;
    let c = collection(dir, r);
    let opts = RunOptions {
        base_dir: dir.to_owned(),
        trust: rigel_engine::Trust::Full,
        environment: Some(rigel_model::Environment {
            name: "local".into(),
            variables: vec![rigel_model::Variable {
                key: "who".into(),
                value: "Ada".into(),
                enabled: true,
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let sum = Runner::default().run(&c, &opts, |_| {}).await;
    assert_eq!(sum.results[0].error, None);
    assert_eq!(sum.results[0].status, Some(200));
    server.received_requests().await.unwrap().remove(0)
}

fn header(r: &WmRequest, name: &str) -> String {
    r.headers
        .get(name)
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default()
}

fn boundary(r: &WmRequest) -> String {
    boundary_of(&header(r, "content-type")).expect("multipart boundary")
}

#[tokio::test]
async fn multipart_text_and_json_part() {
    let dir = project_dir();
    let mut json = MultipartPart::text("meta", r#"{"n":"{{who}}"}"#);
    json.content_type = Some("application/json".into());
    let mut hdr = MultipartPart::text("note", "hi");
    hdr.headers = vec![KeyValue::new("X-Trace", "7")];
    let mut off = MultipartPart::text("skipped", "no");
    off.enabled = false;
    let got = send(
        dir.path(),
        Body::Multipart {
            parts: vec![
                MultipartPart::text("title", "Hello {{who}}"),
                json,
                hdr,
                off,
            ],
        },
    )
    .await;
    let b = boundary(&got);
    let want = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nHello Ada\r\n\
         --{b}\r\nContent-Disposition: form-data; name=\"meta\"\r\nContent-Type: application/json\r\n\r\n{{\"n\":\"Ada\"}}\r\n\
         --{b}\r\nContent-Disposition: form-data; name=\"note\"\r\nX-Trace: 7\r\n\r\nhi\r\n\
         --{b}--\r\n"
    );
    assert_eq!(String::from_utf8(got.body.clone()).unwrap(), want);
    assert_eq!(header(&got, "content-length"), want.len().to_string());
}

#[tokio::test]
async fn multipart_two_files_same_key_and_filename_override() {
    let dir = project_dir();
    std::fs::write(dir.path().join("a.png"), [0x89, b'P', b'N', b'G', 0, 255]).unwrap();
    std::fs::write(dir.path().join("b.txt"), "bee").unwrap();
    let mut files = MultipartPart::file("docs", "a.png");
    files.more_files = vec!["b.txt".into()];
    let mut renamed = MultipartPart::file("one", "b.txt");
    renamed.file_name = Some("r\u{e9}sum\u{e9} \"x\".txt".into());
    renamed.content_type = Some("text/x-custom".into());
    let got = send(
        dir.path(),
        Body::Multipart {
            parts: vec![files, renamed],
        },
    )
    .await;
    let b = boundary(&got);
    let mut want: Vec<u8> = Vec::new();
    want.extend(
        format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"docs\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .bytes(),
    );
    want.extend([0x89, b'P', b'N', b'G', 0, 255]);
    want.extend(
        format!(
            "\r\n--{b}\r\nContent-Disposition: form-data; name=\"docs\"; filename=\"b.txt\"\r\nContent-Type: text/plain\r\n\r\nbee\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"one\"; filename=\"r_sum_ %22x%22.txt\"; filename*=UTF-8''r%C3%A9sum%C3%A9%20%22x%22.txt\r\nContent-Type: text/x-custom\r\n\r\nbee\r\n\
             --{b}--\r\n"
        )
        .bytes(),
    );
    assert_eq!(got.body, want);
    assert_eq!(header(&got, "content-length"), want.len().to_string());
    assert!(header(&got, "transfer-encoding").is_empty());
}

#[tokio::test]
async fn large_file_streams_with_content_length() {
    let dir = project_dir();
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let got = send(
        dir.path(),
        Body::Multipart {
            parts: vec![MultipartPart::file("f", "big.bin")],
        },
    )
    .await;
    assert_eq!(header(&got, "content-length"), got.body.len().to_string());
    let at = got.body.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    assert_eq!(&got.body[at..at + data.len()], &data[..]);
}

#[tokio::test]
async fn binary_body_with_content_type() {
    let dir = project_dir();
    std::fs::write(dir.path().join("p.bin"), [1u8, 2, 3, 0, 255]).unwrap();
    let got = send(
        dir.path(),
        Body::Binary {
            path: "p.bin".into(),
            content_type: Some("application/x-thing".into()),
        },
    )
    .await;
    assert_eq!(got.body, [1u8, 2, 3, 0, 255]);
    assert_eq!(header(&got, "content-type"), "application/x-thing");
    assert_eq!(header(&got, "content-length"), "5");

    let got = send(
        dir.path(),
        Body::Binary {
            path: "p.bin".into(),
            content_type: None,
        },
    )
    .await;
    assert_eq!(header(&got, "content-type"), "application/octet-stream");
}

#[tokio::test]
async fn urlencoded_special_characters() {
    let dir = project_dir();
    let mut off = KeyValue::new("off", "1");
    off.enabled = false;
    let got = send(
        dir.path(),
        Body::FormUrlencoded {
            fields: vec![
                KeyValue::new("q", "a b&c=d/\u{e9}~*"),
                KeyValue::new("who", "{{who}}"),
                off,
            ],
        },
    )
    .await;
    assert_eq!(
        String::from_utf8(got.body.clone()).unwrap(),
        "q=a+b%26c%3Dd%2F%C3%A9%7E*&who=Ada"
    );
    assert_eq!(
        header(&got, "content-type"),
        "application/x-www-form-urlencoded"
    );
}

#[tokio::test]
async fn raw_with_custom_content_type() {
    let dir = project_dir();
    let got = send(
        dir.path(),
        Body::Raw {
            text: "a,b\n1,2".into(),
            content_type: Some("text/csv".into()),
        },
    )
    .await;
    assert_eq!(got.body, b"a,b\n1,2");
    assert_eq!(header(&got, "content-type"), "text/csv");
}

/// A temporary folder that is a Rigel project (bare `rigel-project.toml`; ADR 0030), so
/// collections saved in it load.
fn project_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    rigel_model::project::save_project(
        dir.path(),
        &rigel_model::project::ProjectMeta {
            name: "t".into(),
            id: "t".into(),
            ..Default::default()
        },
    )
    .unwrap();
    dir
}
