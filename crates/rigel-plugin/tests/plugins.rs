//! End-to-end plugin tests against the checked-in example fixtures
//! (`examples/plugins/prebuilt`, rebuilt with `scripts/build-example-plugins.sh`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rigel_db::{ConnectionSpec, Database, DbValue, Registry, WritePolicy};
use rigel_plugin::{
    Capabilities, FsAccess, Limits, PluginError, PluginManager, PluginStore, SecretProvider,
    SignRequest, import_with,
};
use serde_json::json;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../examples/plugins/prebuilt/{name}"))
}

fn store() -> (tempfile::TempDir, PluginStore) {
    let dir = tempfile::tempdir().unwrap();
    let s = PluginStore::at(dir.path().join("plugins"));
    (dir, s)
}

fn install(s: &PluginStore, name: &str) {
    s.install_path(&fixture(&format!("{name}.wasm")), None)
        .unwrap();
}

fn no_secrets() -> SecretProvider {
    Arc::new(|_| None)
}

fn grant_all(s: &PluginStore, id: &str) {
    let req = s.get(id).unwrap().manifest.capabilities;
    s.grant(id, &req).unwrap();
}

#[test]
fn install_list_info_remove() {
    let (_d, s) = store();
    install(&s, "toy-db");
    let (list, problems) = s.list().unwrap();
    assert!(problems.is_empty());
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].manifest.id, "toy-db");
    assert!(list[0].missing.is_empty());
    s.remove("toy-db").unwrap();
    assert!(matches!(s.get("toy-db"), Err(PluginError::NotFound(_))));
    assert!(matches!(s.remove("toy-db"), Err(PluginError::NotFound(_))));
}

#[test]
fn sha256_mismatch_is_refused() {
    let (_d, s) = store();
    let manifest = std::fs::read_to_string(fixture("toy-db.toml")).unwrap();
    let mut wasm = std::fs::read(fixture("toy-db.wasm")).unwrap();
    // Wrong expected hash from the caller.
    let err = s
        .install_bytes(&manifest, &wasm, Some(&"0".repeat(64)))
        .unwrap_err();
    assert!(matches!(err, PluginError::Sha256Mismatch { .. }), "{err}");
    // Tampered bytes against the manifest hash.
    wasm.push(0);
    let err = s.install_bytes(&manifest, &wasm, None).unwrap_err();
    assert!(matches!(err, PluginError::Sha256Mismatch { .. }), "{err}");
    assert!(
        s.list().unwrap().0.is_empty(),
        "nothing installed on failure"
    );
}

#[test]
fn garbage_wasm_is_refused_even_with_matching_hash() {
    let (_d, s) = store();
    let junk = b"not wasm at all";
    let manifest = format!(
        "id = \"junk\"\nversion = \"0.1.0\"\nkinds = [\"script\"]\nsha256 = \"{}\"\n",
        rigel_plugin::sha256_hex(junk)
    );
    let err = s.install_bytes(&manifest, junk, None).unwrap_err();
    assert!(matches!(err, PluginError::Load { .. }), "{err}");
}

#[tokio::test]
async fn url_install_requires_sha256() {
    let (_d, s) = store();
    let err = s
        .install_url("https://example.invalid/p.wasm", None)
        .await
        .unwrap_err();
    assert!(matches!(err, PluginError::MissingSha256));
}

#[tokio::test]
async fn url_install_with_sha() {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    let wasm = std::fs::read(fixture("csv-importer.wasm")).unwrap();
    let manifest = std::fs::read(fixture("csv-importer.toml")).unwrap();
    Mock::given(path("/p/csv.wasm"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(wasm.clone()))
        .mount(&server)
        .await;
    Mock::given(path("/p/csv.toml"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(manifest))
        .mount(&server)
        .await;
    let (_d, s) = store();
    let url = format!("{}/p/csv.wasm", server.uri());
    let err = s
        .install_url(&url, Some(&"f".repeat(64)))
        .await
        .unwrap_err();
    assert!(matches!(err, PluginError::Sha256Mismatch { .. }), "{err}");
    let out = s
        .install_url(&url, Some(&rigel_plugin::sha256_hex(&wasm)))
        .await
        .unwrap();
    assert_eq!(out.id, "csv-requests");
}

#[tokio::test]
async fn example_driver_through_the_db_registry() {
    let (_d, s) = store();
    install(&s, "toy-db");
    let mut mgr = PluginManager::load_with(&s, Limits::default(), no_secrets());
    assert!(mgr.problems.is_empty(), "{:?}", mgr.problems);
    let mut registry = Registry::with_builtin();
    mgr.register_databases(&mut registry);
    assert!(registry.kinds().contains(&"toydb".to_string()));

    let mut spec = ConnectionSpec::new("toydb");
    spec.database = Some("demo".into());
    spec.max_rows = 1000;
    let db = Database::open(&registry, &spec, WritePolicy::default())
        .await
        .unwrap();

    // 600 rows cross several 256-row batches.
    let r = db.query("SELECT 600", &[], None).await.unwrap();
    assert_eq!(r.columns.len(), 2);
    assert_eq!(r.rows.len(), 600);
    assert_eq!(r.rows[599][0], DbValue::Int(599));
    assert_eq!(r.rows[7][1], DbValue::Text("row-7".into()));
    assert!(!r.truncated);

    // max_rows truncates.
    let opts = rigel_db::QueryOptions {
        max_rows: 10,
        ..Default::default()
    };
    let r = db.query("SELECT 600", &[], Some(opts)).await.unwrap();
    assert_eq!(r.rows.len(), 10);
    assert!(r.truncated);

    // Plugin errors surface as query errors, and the connection stays usable.
    let err = db.query("SELECT bogus", &[], None).await.unwrap_err();
    assert!(err.to_string().contains("bad row count"), "{err}");
    assert_eq!(
        db.query("SELECT version", &[], None)
            .await
            .unwrap()
            .rows
            .len(),
        1
    );

    let schema = db.raw().schema().await.unwrap();
    assert_eq!(schema.databases, vec!["demo".to_string()]);
    assert_eq!(schema.schemas[0].tables[0].name, "numbers");
    db.raw().ping().await.unwrap();
    db.raw().close().await.unwrap();
}

#[tokio::test]
async fn plugin_cannot_shadow_a_builtin_kind() {
    let (_d, s) = store();
    install(&s, "toy-db");
    let mut mgr = PluginManager::load_with(&s, Limits::default(), no_secrets());
    let mut registry = Registry::new();
    mgr.register_databases(&mut registry);
    assert!(registry.get("toydb").is_ok());
    // Registering again reports a problem instead of replacing.
    mgr.register_databases(&mut registry);
    assert_eq!(mgr.problems.len(), 1);
}

#[test]
fn example_importer_through_the_import_registry() {
    let (_d, s) = store();
    install(&s, "csv-importer");
    let mut mgr = PluginManager::load_with(&s, Limits::default(), no_secrets());
    let importers = mgr.plugin_importers();
    assert_eq!(importers.len(), 1);
    let input =
        "rigel-csv\nGET,https://a.test/users,List users\nPOST,https://a.test/users\nbad line\n";
    // Auto-detect: built-ins do not claim it, the plugin does.
    let imported = import_with(&importers, input, None).unwrap();
    assert_eq!(imported.collection.root.items.len(), 2);
    assert_eq!(imported.warnings.len(), 1);
    // Explicit id.
    assert!(import_with(&importers, input, Some("csv-requests")).is_ok());
    // Built-ins still work through the same entry point.
    assert!(import_with(&importers, "curl https://x.test", None).is_ok());
    // Unknown input lists the plugin formats too.
    let err = import_with(&importers, "???", None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("csv-requests"), "{err}");
    // A plugin error is an import error, not a panic.
    assert!(import_with(&importers, "rigel-csv\n", Some("csv-requests")).is_err());
}

#[test]
fn auth_plugin_needs_its_grants() {
    let (_d, s) = store();
    install(&s, "toy-auth");
    let secrets: SecretProvider = Arc::new(|n| (n == "TOY_AUTH_SECRET").then(|| "s3cret".into()));
    let req = SignRequest {
        method: "GET".into(),
        url: "https://a.test/x".into(),
        ..Default::default()
    };

    let mgr = PluginManager::load_with(&s, Limits::default(), secrets.clone());
    let err = mgr.auth_scheme("toy-auth").unwrap().sign(&req).unwrap_err();
    assert!(err.to_string().contains("not granted"), "{err}");

    grant_all(&s, "toy-auth");
    let mgr = PluginManager::load_with(&s, Limits::default(), secrets);
    let headers = mgr.auth_scheme("toy-auth").unwrap().sign(&req).unwrap();
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "X-Toy-Signature" && v.len() == 16)
    );
    let ts: u64 = headers
        .iter()
        .find(|(k, _)| k == "X-Toy-Timestamp")
        .unwrap()
        .1
        .parse()
        .unwrap();
    assert!(ts > 1_700_000_000_000);
}

fn probe(
    limits: Limits,
    grant: Option<Capabilities>,
) -> (tempfile::TempDir, rigel_plugin::PluginScript) {
    let (d, s) = store();
    install(&s, "probe");
    if let Some(g) = grant {
        s.grant("probe", &g).unwrap();
    }
    let mgr = PluginManager::load_with(&s, limits, no_secrets());
    assert!(mgr.problems.is_empty(), "{:?}", mgr.problems);
    let lib = mgr.script_library("probe").unwrap();
    (d, lib)
}

#[test]
fn script_functions_are_listed_and_callable() {
    let (_d, lib) = probe(Limits::default(), None);
    assert!(lib.functions().contains(&"echo".to_string()));
    assert_eq!(lib.call("echo", &json!({"a": 1})).unwrap(), json!({"a": 1}));
    assert!(lib.call("nope", &json!({})).is_err());
}

#[tokio::test]
async fn network_is_denied_unless_granted() {
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_string("hello"))
        .mount(&server)
        .await;
    let url = server.uri(); // http://127.0.0.1:<port>
    let alias = url.replace("127.0.0.1", "localhost");

    let u = url.clone();
    let (a, denied) = tokio::task::spawn_blocking(move || {
        let (_d, lib) = probe(Limits::default(), None);
        (u.clone(), lib.call("http_get", &json!({"url": u})))
    })
    .await
    .unwrap();
    let err = denied.unwrap_err().to_string();
    assert!(err.contains("not granted"), "{a}: {err}");
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "no request left the sandbox"
    );

    // Granted 127.0.0.1 only: the server works, `localhost` (same machine) does not.
    let caps = Capabilities {
        network: vec!["127.0.0.1".into()],
        ..Default::default()
    };
    let (ok, other) = tokio::task::spawn_blocking(move || {
        let (_d, lib) = probe(Limits::default(), Some(caps));
        (
            lib.call("http_get", &json!({"url": url})),
            lib.call("http_get", &json!({"url": alias})),
        )
    })
    .await
    .unwrap();
    assert_eq!(ok.unwrap(), json!({"status": 200, "body": "hello"}));
    assert!(other.unwrap_err().to_string().contains("not granted"));
}

#[test]
fn filesystem_is_denied_unless_granted() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join("hello.txt"), "hi there").unwrap();

    let (_d, lib) = probe(Limits::default(), None);
    let err = lib
        .call("read_file", &json!({"path": "hello.txt"}))
        .unwrap_err();
    assert!(matches!(err, PluginError::Guest { .. }), "{err}");
    let abs = data.path().join("hello.txt");
    assert!(
        lib.call("read_file", &json!({"path": abs.to_str().unwrap()}))
            .is_err()
    );
    assert!(
        lib.call("read_file", &json!({"path": "/etc/hosts"}))
            .is_err()
    );

    let caps = Capabilities {
        filesystem: Some(FsAccess {
            dir: Some(data.path().to_owned()),
            write: false,
        }),
        ..Default::default()
    };
    let (_d2, lib) = probe(Limits::default(), Some(caps));
    assert_eq!(
        lib.call("read_file", &json!({"path": "hello.txt"}))
            .unwrap(),
        json!("hi there")
    );
    // Still confined to the granted directory.
    assert!(
        lib.call("read_file", &json!({"path": "/etc/hosts"}))
            .is_err()
    );
    assert!(
        lib.call("read_file", &json!({"path": "../hello.txt"}))
            .is_err()
    );
}

#[test]
fn env_time_and_random_are_denied_unless_granted() {
    let (_d, lib) = probe(Limits::default(), None);
    assert_eq!(
        lib.call("env", &json!({"name": "PATH"})).unwrap(),
        json!(null)
    );
    assert!(
        lib.call("now", &json!({}))
            .unwrap_err()
            .to_string()
            .contains("not granted")
    );
    assert!(
        lib.call("random", &json!({}))
            .unwrap_err()
            .to_string()
            .contains("not granted")
    );

    let caps = Capabilities {
        env: vec!["PATH".into()],
        time: true,
        random: true,
        ..Default::default()
    };
    let (_d, lib) = probe(Limits::default(), Some(caps));
    assert!(
        lib.call("env", &json!({"name": "PATH"}))
            .unwrap()
            .is_string()
    );
    assert!(lib.call("now", &json!({})).unwrap().as_u64().unwrap() > 1_700_000_000_000);
    assert_eq!(
        lib.call("random", &json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        8
    );
}

#[test]
fn infinite_loop_is_stopped_by_fuel() {
    let limits = Limits {
        fuel: 5_000_000,
        ..Limits::default()
    };
    let (_d, lib) = probe(limits, None);
    let err = lib.call("spin", &json!({})).unwrap_err();
    assert!(matches!(err, PluginError::Trap { .. }), "{err}");
    assert!(err.to_string().contains("fuel"), "{err}");
    // Next call still works (fresh instance).
    assert!(lib.call("echo", &json!(1)).is_ok());
}

#[test]
fn infinite_loop_is_stopped_by_wall_clock() {
    let limits = Limits {
        wall: Duration::from_millis(300),
        ..Limits::default()
    };
    let (_d, lib) = probe(limits, None);
    let t = std::time::Instant::now();
    let err = lib.call("spin", &json!({})).unwrap_err();
    assert!(err.to_string().contains("wall-clock"), "{err}");
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[test]
fn memory_cap_is_enforced() {
    let limits = Limits {
        memory: 16 * 1024 * 1024,
        ..Limits::default()
    };
    let (_d, lib) = probe(limits, None);
    assert!(lib.call("alloc", &json!({"mb": 1})).is_ok());
    let err = lib.call("alloc", &json!({"mb": 64})).unwrap_err();
    assert!(matches!(err, PluginError::Trap { .. }), "{err}");
}

#[test]
fn a_trap_is_an_error_not_a_host_crash() {
    let (_d, lib) = probe(Limits::default(), None);
    let err = lib.call("trap", &json!({})).unwrap_err();
    assert!(matches!(err, PluginError::Trap { .. }), "{err}");
    assert_eq!(
        lib.call("echo", &json!("still alive")).unwrap(),
        json!("still alive")
    );
}

#[test]
fn changed_capabilities_need_re_consent() {
    let (_d, s) = store();
    install(&s, "probe");
    let granted = Capabilities {
        network: vec!["127.0.0.1".into()],
        time: true,
        ..Default::default()
    };
    s.grant("probe", &granted).unwrap();
    assert!(s.get("probe").unwrap().missing.network.is_empty());
    assert!(
        s.get("probe").unwrap().missing.filesystem.is_some(),
        "fs was never granted"
    );

    // Same wasm, new manifest requesting one more host and dropping `time`.
    let manifest = std::fs::read_to_string(fixture("probe.toml")).unwrap();
    let updated = manifest
        .replace(
            "network = [\"127.0.0.1\"]",
            "network = [\"127.0.0.1\", \"api.evil.test\"]",
        )
        .replace("time = true\n", "")
        .replace("version = \"0.1.0\"", "version = \"0.2.0\"");
    assert_ne!(manifest, updated);
    let wasm = std::fs::read(fixture("probe.wasm")).unwrap();
    let out = s.install_bytes(&updated, &wasm, None).unwrap();
    assert!(out.updated);
    assert_eq!(out.needs_consent.network, vec!["api.evil.test".to_string()]);

    let p = s.get("probe").unwrap();
    assert_eq!(p.manifest.version, "0.2.0");
    assert_eq!(
        p.granted.network,
        vec!["127.0.0.1".to_string()],
        "old grant kept"
    );
    assert!(!p.granted.time, "no longer requested, no longer granted");
    assert_eq!(p.missing.network, vec!["api.evil.test".to_string()]);

    // The un-consented host is denied at runtime.
    let mgr = PluginManager::load_with(&s, Limits::default(), no_secrets());
    let lib = mgr.script_library("probe").unwrap();
    let err = lib
        .call("http_get", &json!({"url": "http://api.evil.test/"}))
        .unwrap_err();
    assert!(err.to_string().contains("not granted"), "{err}");

    // Consent, then it is covered.
    let consent = Capabilities {
        network: out.needs_consent.network.clone(),
        ..Default::default()
    };
    s.grant("probe", &consent).unwrap();
    assert!(s.get("probe").unwrap().missing.network.is_empty());
}

#[test]
fn cannot_grant_what_was_not_requested() {
    let (_d, s) = store();
    install(&s, "toy-db");
    let err = s
        .grant(
            "toy-db",
            &Capabilities {
                network: vec!["x.test".into()],
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(matches!(err, PluginError::Denied(_)), "{err}");
    let err = s
        .grant(
            "toy-db",
            &Capabilities {
                time: true,
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(matches!(err, PluginError::Denied(_)), "{err}");
}

#[test]
fn revoke_and_remove_clear_grants() {
    let (_d, s) = store();
    install(&s, "probe");
    grant_all_probe(&s);
    s.revoke(
        "probe",
        Some(&Capabilities {
            time: true,
            ..Default::default()
        }),
    )
    .unwrap();
    let p = s.get("probe").unwrap();
    assert!(!p.granted.time && p.granted.random);
    s.revoke("probe", None).unwrap();
    assert!(s.get("probe").unwrap().granted.is_empty());
    grant_all_probe(&s);
    s.remove("probe").unwrap();
    install(&s, "probe");
    assert!(
        s.get("probe").unwrap().granted.is_empty(),
        "grants do not survive removal"
    );
}

fn grant_all_probe(s: &PluginStore) {
    let dir = std::env::temp_dir();
    let mut req = s.get("probe").unwrap().manifest.capabilities;
    req.filesystem.as_mut().unwrap().dir = Some(dir);
    s.grant("probe", &req).unwrap();
}
