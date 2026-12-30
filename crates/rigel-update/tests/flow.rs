//! End-to-end update flow against a local wiremock server: signed manifest, tampering,
//! wrong key, schema, downgrade, pin, channel, download integrity and resume.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rigel_update::check::{CheckConfig, Proxy, Verdict, check};
use rigel_update::download::{Progress, download};
use rigel_update::keys::{self, TrustedKeys};
use rigel_update::manifest::{Asset, AssetKind, Channel, Manifest, SCHEMA};
use rigel_update::{Product, UpdateError, Version};
use sha2::{Digest, Sha256};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TARGET: &str = "cli-linux-x86_64";

fn payload() -> Vec<u8> {
    (0..200_000u32).map(|i| (i % 251) as u8).collect()
}

fn sha(b: &[u8]) -> String {
    rigel_update::hex::encode(&Sha256::digest(b))
}

fn manifest(server: &MockServer, version: &str, channel: Channel, body: &[u8]) -> Manifest {
    let mut assets = BTreeMap::new();
    assets.insert(
        TARGET.to_owned(),
        Asset {
            url: format!("{}/dl/rigel.tar.gz", server.uri()),
            sha256: sha(body),
            size: body.len() as u64,
            kind: AssetKind::TarGz,
        },
    );
    Manifest {
        schema: SCHEMA,
        channel,
        version: version.into(),
        pub_date: "2026-12-01T00:00:00Z".into(),
        notes: "## What's new\n- faster".into(),
        min_supported: Some("1.0.0".into()),
        assets,
    }
}

async fn publish(server: &MockServer, channel: Channel, bytes: Vec<u8>, sig: String) {
    let file = channel.manifest_file();
    Mock::given(method("GET"))
        .and(path(format!("/{file}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/{file}.sig")))
        .respond_with(ResponseTemplate::new(200).set_body_string(sig))
        .mount(server)
        .await;
}

struct Fixture {
    server: MockServer,
    seed: String,
    public: String,
}

async fn fixture() -> Fixture {
    let (seed, public) = keys::keygen().unwrap();
    Fixture {
        server: MockServer::start().await,
        seed,
        public,
    }
}

impl Fixture {
    async fn signed(&self, m: &Manifest) {
        let bytes = m.to_bytes().unwrap();
        let sig = keys::sign(&self.seed, &bytes).unwrap();
        publish(&self.server, m.channel, bytes, sig).await;
    }

    fn config(&self, current: &str, channel: Channel) -> CheckConfig {
        CheckConfig {
            product: Product::Cli,
            current: current.parse().unwrap(),
            channel,
            pin: None,
            base_url: Some(self.server.uri()),
            target: TARGET.into(),
            keys: TrustedKeys::from_base64(&[&self.public]).unwrap(),
            proxy: Proxy::None,
            timeout: Duration::from_secs(5),
        }
    }
}

fn available(v: Result<Verdict, UpdateError>) -> rigel_update::Release {
    match v {
        Ok(Verdict::Available(r)) => r,
        other => panic!("expected an update, got {other:?}"),
    }
}

#[tokio::test]
async fn signed_manifest_offers_the_update() {
    let f = fixture().await;
    f.signed(&manifest(&f.server, "1.3.0", Channel::Stable, &payload()))
        .await;
    let r = available(check(&f.config("1.2.0", Channel::Stable)).await);
    assert_eq!(r.version.to_string(), "1.3.0");
    assert!(!r.required && !r.downgrade);
    assert!(r.notes.contains("faster"));
    // Below min_supported the update is required.
    let r = available(check(&f.config("0.9.0", Channel::Stable)).await);
    assert!(r.required);
    // Same version: up to date.
    assert!(matches!(
        check(&f.config("1.3.0", Channel::Stable)).await,
        Ok(Verdict::UpToDate { note: None, .. })
    ));
}

#[tokio::test]
async fn tampered_manifest_is_rejected() {
    let f = fixture().await;
    let m = manifest(&f.server, "1.3.0", Channel::Stable, &payload());
    let bytes = m.to_bytes().unwrap();
    let sig = keys::sign(&f.seed, &bytes).unwrap();
    // An attacker swaps the hash after signing.
    let text = String::from_utf8(bytes)
        .unwrap()
        .replace(&sha(&payload()), &"0".repeat(64));
    publish(&f.server, Channel::Stable, text.into_bytes(), sig).await;
    assert_eq!(
        check(&f.config("1.2.0", Channel::Stable)).await,
        Err(UpdateError::Signature)
    );
}

#[tokio::test]
async fn wrong_key_is_rejected() {
    let f = fixture().await;
    f.signed(&manifest(&f.server, "1.3.0", Channel::Stable, &payload()))
        .await;
    let mut c = f.config("1.2.0", Channel::Stable);
    let (_, other) = keys::keygen().unwrap();
    c.keys = TrustedKeys::from_base64(&[&other]).unwrap();
    assert_eq!(check(&c).await, Err(UpdateError::Signature));
    // A build without keys trusts nothing and does not even ask.
    c.keys = TrustedKeys::default();
    assert_eq!(check(&c).await, Err(UpdateError::NoKeys));
}

#[tokio::test]
async fn unknown_schema_is_rejected() {
    let f = fixture().await;
    let body = br#"{"schema": 2, "version": "9.9.9"}"#.to_vec();
    let sig = keys::sign(&f.seed, &body).unwrap();
    publish(&f.server, Channel::Stable, body, sig).await;
    assert_eq!(
        check(&f.config("1.2.0", Channel::Stable)).await,
        Err(UpdateError::Schema(2))
    );
}

#[tokio::test]
async fn downgrade_is_rejected_unless_pinned() {
    let f = fixture().await;
    f.signed(&manifest(&f.server, "1.1.0", Channel::Stable, &payload()))
        .await;
    match check(&f.config("1.2.0", Channel::Stable)).await {
        Ok(Verdict::UpToDate { note: Some(n), .. }) => assert!(n.contains("older"), "{n}"),
        other => panic!("expected a refused downgrade, got {other:?}"),
    }
    // Policy pins 1.1.0: the downgrade is allowed.
    let mut c = f.config("1.2.0", Channel::Stable);
    c.pin = Some("1.1.0".parse().unwrap());
    let r = available(check(&c).await);
    assert!(r.downgrade);
}

#[tokio::test]
async fn pin_is_honored() {
    let f = fixture().await;
    f.signed(&manifest(&f.server, "1.4.0", Channel::Stable, &payload()))
        .await;
    let mut c = f.config("1.2.0", Channel::Stable);
    c.pin = Some(Version::new(1, 2, 0));
    // Pinned to the running version: no update even though 1.4.0 exists.
    match check(&c).await {
        Ok(Verdict::UpToDate { note: Some(n), .. }) => assert!(n.contains("1.2.0"), "{n}"),
        other => panic!("{other:?}"),
    }
    // Pinned to a version the mirror does not offer: nothing to do.
    c.pin = Some(Version::new(1, 3, 0));
    assert!(matches!(check(&c).await, Ok(Verdict::UpToDate { .. })));
    // Pinned to exactly what is offered: update.
    c.pin = Some(Version::new(1, 4, 0));
    assert_eq!(available(check(&c).await).version, Version::new(1, 4, 0));
}

#[tokio::test]
async fn channel_switch_reads_the_other_manifest() {
    let f = fixture().await;
    f.signed(&manifest(&f.server, "1.3.0", Channel::Stable, &payload()))
        .await;
    f.signed(&manifest(
        &f.server,
        "1.4.0-beta.1",
        Channel::Beta,
        &payload(),
    ))
    .await;
    assert_eq!(
        available(check(&f.config("1.2.0", Channel::Stable)).await)
            .version
            .to_string(),
        "1.3.0"
    );
    assert_eq!(
        available(check(&f.config("1.2.0", Channel::Beta)).await)
            .version
            .to_string(),
        "1.4.0-beta.1"
    );
}

#[tokio::test]
async fn manifest_for_the_wrong_channel_is_rejected() {
    let f = fixture().await;
    // A validly signed stable manifest served at the beta URL.
    let m = manifest(&f.server, "1.3.0", Channel::Stable, &payload());
    let bytes = m.to_bytes().unwrap();
    let sig = keys::sign(&f.seed, &bytes).unwrap();
    publish(&f.server, Channel::Beta, bytes, sig).await;
    assert!(matches!(
        check(&f.config("1.2.0", Channel::Beta)).await,
        Err(UpdateError::Channel { .. })
    ));
}

#[tokio::test]
async fn missing_platform_asset_and_http_errors() {
    let f = fixture().await;
    let mut m = manifest(&f.server, "1.3.0", Channel::Stable, &payload());
    m.assets.clear();
    m.assets.insert(
        "cli-windows-x86_64".into(),
        Asset {
            url: "https://example.com/x.zip".into(),
            sha256: "a".repeat(64),
            size: 1,
            kind: AssetKind::Zip,
        },
    );
    f.signed(&m).await;
    assert_eq!(
        check(&f.config("1.2.0", Channel::Stable)).await,
        Err(UpdateError::NoAsset(TARGET.into()))
    );
    // Nothing published for beta: an HTTP error, not a crash.
    assert!(matches!(
        check(&f.config("1.2.0", Channel::Beta)).await,
        Err(UpdateError::Http { status: 404, .. })
    ));
}

#[tokio::test]
async fn download_verifies_hash_and_size() {
    let f = fixture().await;
    let body = payload();
    let m = manifest(&f.server, "1.3.0", Channel::Stable, &body);
    let asset = m.assets[TARGET].clone();
    let dir = tempfile::tempdir().unwrap();
    let http = rigel_update::check::client(&Proxy::None, "test", None).unwrap();

    // Tampered file: same size, one byte changed.
    let mut evil = body.clone();
    evil[1000] ^= 1;
    Mock::given(method("GET"))
        .and(path("/dl/rigel.tar.gz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(evil))
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
    let dest = dir.path().join("rigel.tar.gz");
    let p = Progress::default();
    assert!(matches!(
        download(&http, &asset, &dest, &p).await,
        Err(UpdateError::Hash { .. })
    ));
    assert!(!dest.exists(), "a bad download is not kept");
    assert!(!dir.path().join("rigel.tar.gz.part").exists());
    assert_eq!(
        p.stage(),
        rigel_update::download::Stage::Verifying,
        "a full download moves on to verifying"
    );

    // Too long: stopped at the declared size.
    let mut long = body.clone();
    long.extend_from_slice(b"extra");
    Mock::given(method("GET"))
        .and(path("/dl/rigel.tar.gz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(long))
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
    assert!(matches!(
        download(&http, &asset, &dest, &p).await,
        Err(UpdateError::Size { .. })
    ));

    // The real file.
    Mock::given(method("GET"))
        .and(path("/dl/rigel.tar.gz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body.clone()))
        .mount(&f.server)
        .await;
    let got = download(&http, &asset, &dest, &p).await.unwrap();
    assert_eq!(std::fs::read(got).unwrap(), body);
    assert_eq!(p.done.load(Ordering::Relaxed), body.len() as u64);
    assert!((p.fraction() - 1.0).abs() < f32::EPSILON);
}

#[tokio::test]
async fn download_resumes_a_partial_file() {
    let f = fixture().await;
    let body = payload();
    let m = manifest(&f.server, "1.3.0", Channel::Stable, &body);
    let asset = m.assets[TARGET].clone();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("rigel.tar.gz");
    std::fs::write(dir.path().join("rigel.tar.gz.part"), &body[..50_000]).unwrap();
    Mock::given(method("GET"))
        .and(path("/dl/rigel.tar.gz"))
        .and(header("range", "bytes=50000-"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(body[50_000..].to_vec()))
        .expect(1)
        .mount(&f.server)
        .await;
    let http = rigel_update::check::client(&Proxy::None, "test", None).unwrap();
    let got = download(&http, &asset, &dest, &Progress::default())
        .await
        .unwrap();
    assert_eq!(std::fs::read(got).unwrap(), body);
}

#[tokio::test]
async fn cancel_keeps_the_partial_file() {
    let f = fixture().await;
    let body = payload();
    let m = manifest(&f.server, "1.3.0", Channel::Stable, &body);
    Mock::given(method("GET"))
        .and(path("/dl/rigel.tar.gz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .mount(&f.server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let p = Progress::default();
    p.cancel.store(true, Ordering::Relaxed);
    let http = rigel_update::check::client(&Proxy::None, "test", None).unwrap();
    assert_eq!(
        download(&http, &m.assets[TARGET], &dir.path().join("r.tar.gz"), &p).await,
        Err(UpdateError::Cancelled)
    );
    assert!(dir.path().join("r.tar.gz.part").exists());
}

#[tokio::test]
async fn insecure_asset_urls_are_refused() {
    let f = fixture().await;
    let mut m = manifest(&f.server, "1.3.0", Channel::Stable, &payload());
    if let Some(a) = m.assets.get_mut(TARGET) {
        a.url = "http://downloads.example.com/rigel.tar.gz".into();
    }
    f.signed(&m).await;
    assert!(matches!(
        check(&f.config("1.2.0", Channel::Stable)).await,
        Err(UpdateError::Insecure(_))
    ));
}
