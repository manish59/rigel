//! End-to-end: NTLM type 1 -> 401 + type 2 -> type 3 -> 200 through the runner.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rigel_engine::{RunOptions, Runner};
use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, CollectionMeta, NtlmAuth, Request, Scripts};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request as WmRequest, ResponseTemplate};

/// Minimal type 2: Unicode + NTLM + target info (Domain/Server), no timestamp.
fn type2() -> Vec<u8> {
    let ti: Vec<u8> = [
        &[2u8, 0, 12, 0][..],
        &b"D\0o\0m\0a\0i\0n\0"[..],
        &[1, 0, 12, 0],
        &b"S\0e\0r\0v\0e\0r\0"[..],
        &[0, 0, 0, 0],
    ]
    .concat();
    let mut m = b"NTLMSSP\0".to_vec();
    m.extend_from_slice(&2u32.to_le_bytes());
    m.extend_from_slice(&[0, 0, 0, 0, 56, 0, 0, 0]);
    m.extend_from_slice(&0x0088_0205u32.to_le_bytes());
    m.extend_from_slice(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
    m.extend_from_slice(&[0; 8]);
    m.extend_from_slice(&(ti.len() as u16).to_le_bytes());
    m.extend_from_slice(&(ti.len() as u16).to_le_bytes());
    m.extend_from_slice(&56u32.to_le_bytes());
    m.extend_from_slice(&[0; 8]);
    m.extend(ti);
    m
}

fn message_type(auth: &str) -> Option<u32> {
    let b = STANDARD.decode(auth.strip_prefix("NTLM ")?).ok()?;
    Some(u32::from_le_bytes(b.get(8..12)?.try_into().ok()?))
}

#[tokio::test]
async fn ntlm_handshake_succeeds() {
    let server = MockServer::start().await;
    let challenge = format!("NTLM {}", STANDARD.encode(type2()));
    Mock::given(method("GET"))
        .and(path("/secret"))
        .respond_with(move |req: &WmRequest| {
            let auth = req
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            match message_type(auth) {
                Some(1) => {
                    ResponseTemplate::new(401).insert_header("WWW-Authenticate", challenge.as_str())
                }
                Some(3) => ResponseTemplate::new(200).set_body_string("welcome"),
                _ => ResponseTemplate::new(401).insert_header("WWW-Authenticate", "NTLM"),
            }
        })
        .mount(&server)
        .await;

    let dir = project_dir();
    save_collection_meta(
        dir.path(),
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "Ntlm".into(),
            format: 1,
            description: None,
            auth: Auth::None,
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    let mut r = Request::new("Secret", "GET", format!("{}/secret", server.uri()));
    r.seq = 1;
    r.auth = Auth::Ntlm(NtlmAuth {
        username: "User".into(),
        password: "Password".into(),
        domain: "Domain".into(),
        workstation: "COMPUTER".into(),
    });
    save_request(&dir.path().join("secret.req.toml"), &r).unwrap();

    let collection = rigel_model::fs::load_collection(dir.path()).unwrap();
    let opts = RunOptions {
        base_dir: dir.path().to_owned(),
        ..Default::default()
    };
    let summary = Runner::default().run(&collection, &opts, |_| {}).await;
    assert_eq!(summary.results.len(), 1);
    assert_eq!(
        summary.results[0].status,
        Some(200),
        "{:#?}",
        summary.results
    );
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
