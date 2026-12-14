//! `rigel update check|apply` against a local signed manifest (debug-only key and URL
//! overrides; release builds ignore them).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output};

use rigel_update::keys;
use rigel_update::manifest::{Asset, AssetKind, Channel, Manifest, SCHEMA};
use rigel_update::platform::{self, Product};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn serve(server: &MockServer, seed: &str, version: &str) {
    let mut assets = BTreeMap::new();
    assets.insert(
        platform::target_key(Product::Cli, None),
        Asset {
            url: format!("{}/dl/rigel.tar.gz", server.uri()),
            sha256: "a".repeat(64),
            size: 10,
            kind: AssetKind::TarGz,
        },
    );
    let m = Manifest {
        schema: SCHEMA,
        channel: Channel::Stable,
        version: version.into(),
        pub_date: "2026-12-01T00:00:00Z".into(),
        notes: "- better".into(),
        min_supported: None,
        assets,
    };
    let bytes = m.to_bytes().unwrap();
    let sig = keys::sign(seed, &bytes).unwrap();
    Mock::given(method("GET"))
        .and(path("/latest-stable.json"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/latest-stable.json.sig"))
        .respond_with(ResponseTemplate::new(200).set_body_string(sig))
        .mount(server)
        .await;
}

fn rigel(args: &[&str], server: &MockServer, public: &str, policy: &Path) -> Output {
    rigel_isolated()
        .args(args)
        .env("RIGEL_UPDATE_TEST_PUBKEY", public)
        .env("RIGEL_UPDATE_BASE_URL", server.uri())
        .env("RIGEL_UPDATE_POLICY", policy)
        .output()
        .unwrap()
}

fn json(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&o.stdout)))
}

#[tokio::test]
async fn check_reports_an_update_with_exit_10() {
    let server = MockServer::start().await;
    let (seed, public) = keys::keygen().unwrap();
    serve(&server, &seed, "99.0.0").await;
    let dir = tempfile::tempdir().unwrap();
    let none = dir.path().join("none.toml");

    let o = rigel(&["update", "check", "--json"], &server, &public, &none);
    assert_eq!(
        o.status.code(),
        Some(10),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v = json(&o);
    assert_eq!(v["command"], "update");
    assert_eq!(v["exit_code"], 10);
    assert_eq!(v["data"]["latest"], "99.0.0");
    assert_eq!(v["data"]["update_available"], true);
    assert_eq!(v["data"]["install"], "Development build");

    // Human output names the version.
    let o = rigel(&["update", "check"], &server, &public, &none);
    assert_eq!(o.status.code(), Some(10));
    assert!(String::from_utf8_lossy(&o.stdout).contains("Update available: 99.0.0"));

    // A development build never replaces itself.
    let o = rigel(&["update", "apply", "--json"], &server, &public, &none);
    assert_eq!(o.status.code(), Some(4));
    assert!(
        json(&o)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("development build")
    );
}

#[tokio::test]
async fn wrong_key_fails_closed() {
    let server = MockServer::start().await;
    let (seed, _) = keys::keygen().unwrap();
    let (_, other) = keys::keygen().unwrap();
    serve(&server, &seed, "99.0.0").await;
    let dir = tempfile::tempdir().unwrap();
    let o = rigel(
        &["update", "check", "--json"],
        &server,
        &other,
        &dir.path().join("x.toml"),
    );
    assert_eq!(o.status.code(), Some(4));
    let msg = json(&o)["error"]["message"].as_str().unwrap().to_owned();
    assert!(msg.contains("not signed by a Rigel release key"), "{msg}");
}

#[tokio::test]
async fn up_to_date_exits_0_and_policy_can_disable() {
    let server = MockServer::start().await;
    let (seed, public) = keys::keygen().unwrap();
    serve(&server, &seed, env!("CARGO_PKG_VERSION")).await;
    let dir = tempfile::tempdir().unwrap();
    let policy = dir.path().join("policy.toml");

    let o = rigel(&["update", "check", "--json"], &server, &public, &policy);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(json(&o)["data"]["update_available"], false);

    std::fs::write(&policy, "[updates]\nenabled = false\n").unwrap();
    let o = rigel(&["update", "check", "--json"], &server, &public, &policy);
    assert_eq!(o.status.code(), Some(4));
    let msg = json(&o)["error"]["message"].as_str().unwrap().to_owned();
    assert!(msg.contains("turned off updates"), "{msg}");
}

/// `rigel` with config, data and cache directories of this test process only, so tests never
/// write to the developer's trust store, history or vault (RIGEL-AUDIT-053).
fn rigel_isolated() -> Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"));
    c
}
