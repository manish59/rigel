//! The engine resolves secret-variable references before the run: once per run, only for
//! variables marked secret, with the values registered for masking and failures that name
//! the reference but never a value.

use std::path::Path;
use std::sync::Arc;

use rigel_engine::{HttpClient, RunOptions, Runner, SecretResolver, SendOptions};
use rigel_model::fs::{load_collection, save_collection_meta, save_request};
use rigel_model::{Auth, CollectionMeta, Request, Scripts, Variable};
use rigel_script::Engines;
use rigel_secrets::providers::vault::VaultConfig;
use rigel_secrets::{Config, SecretsResolver};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn var(key: &str, value: &str, secret: bool) -> Variable {
    Variable {
        description: Default::default(),
        key: key.into(),
        value: value.into(),
        secret,
        enabled: true,
        ..Default::default()
    }
}

fn write_collection(root: &Path, base: &str) {
    save_collection_meta(
        root,
        &CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "Refs".into(),
            format: 1,
            description: None,
            auth: Auth::Bearer {
                token: "{{token}}".into(),
            },
            scripts: Scripts::default(),
        },
    )
    .unwrap();
    rigel_model::project::save_project(
        root,
        &rigel_model::project::ProjectMeta {
            name: "Refs".into(),
            id: "refs".into(),
            ..Default::default()
        },
    )
    .unwrap();
    rigel_model::fs::save_environment(
        root,
        &rigel_model::Environment {
            name: "dev".into(),
            variables: vec![
                var("base", base, false),
                var("token", "vault://secret/data/app#api_token", true),
                // Not marked secret: stays a literal even though it looks like a reference.
                var("note", "vault://secret/data/app#ignored", false),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let r = Request::new("Me", "GET", "{{base}}/me");
    save_request(&root.join("me.req.toml"), &r).unwrap();
}

/// Saving blanks secret values, so put the reference back after loading.
fn load(root: &Path) -> rigel_model::Collection {
    let mut c = load_collection(root).unwrap();
    for v in c.environments[0]
        .variables
        .iter_mut()
        .filter(|v| v.key == "token")
    {
        v.value = "vault://secret/data/app#api_token".into();
    }
    c
}

fn resolver(vault: &MockServer) -> Arc<SecretsResolver> {
    Arc::new(
        SecretsResolver::new(Config {
            vault: VaultConfig {
                addr: Some(vault.uri()),
                token: Some("s.t".into()),
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap(),
    )
}

#[tokio::test]
async fn run_resolves_once_per_run_and_registers_the_value_for_masking() {
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/me"))
        .and(header("authorization", "Bearer tok-from-vault-123"))
        .respond_with(ResponseTemplate::new(200))
        .expect(3)
        .mount(&api)
        .await;
    let vault = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/secret/data/app"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"data": {"api_token": "tok-from-vault-123"}, "metadata": {}}
        })))
        .expect(1)
        .mount(&vault)
        .await;

    let dir = tempfile::tempdir().unwrap();
    write_collection(dir.path(), &api.uri());
    let collection = load(dir.path());
    let opts = RunOptions {
        iterations: 3,
        base_dir: dir.path().to_owned(),
        environment: collection.environments.first().cloned(),
        secret_resolver: Some(resolver(&vault) as Arc<dyn SecretResolver>),
        ..Default::default()
    };
    let runner = Runner::new(HttpClient::new(None), Engines::default());
    let (summary, runtime) = runner.run_full(&collection, &opts, |_| {}).await;
    assert!(summary.success(), "{:?}", summary.results);
    assert_eq!(summary.results.len(), 3);
    assert!(
        runtime.secrets.iter().any(|s| s == "tok-from-vault-123"),
        "resolved value must be registered for masking"
    );
}

#[tokio::test]
async fn run_failure_names_the_reference_but_not_any_value() {
    let api = MockServer::start().await;
    let vault = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "errors": ["denied; the token was tok-from-vault-123"]
        })))
        .mount(&vault)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write_collection(dir.path(), &api.uri());
    let collection = load(dir.path());
    let opts = RunOptions {
        base_dir: dir.path().to_owned(),
        environment: collection.environments.first().cloned(),
        secret_resolver: Some(resolver(&vault) as Arc<dyn SecretResolver>),
        ..Default::default()
    };
    let runner = Runner::new(HttpClient::new(None), Engines::default());
    let summary = runner.run(&collection, &opts, |_| {}).await;
    assert!(!summary.success());
    assert!(summary.results.is_empty(), "no request may run");
    let err = summary.hooks[0].error.clone().unwrap();
    assert!(
        err.contains("vault://secret/data/app#api_token") && err.contains("403"),
        "{err}"
    );
    assert!(!err.contains("tok-from-vault-123"), "{err}");
    let json = serde_json::to_string(&summary).unwrap();
    assert!(!json.contains("tok-from-vault-123"));
}

#[tokio::test]
async fn send_one_resolves_too() {
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/me"))
        .and(header("authorization", "Bearer tok-from-vault-123"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&api)
        .await;
    let vault = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"data": {"api_token": "tok-from-vault-123"}, "metadata": {}}
        })))
        .expect(1)
        .mount(&vault)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write_collection(dir.path(), &api.uri());
    let collection = load(dir.path());
    let item = collection.flatten().into_iter().next().unwrap().1.clone();
    let out = rigel_engine::send_one(
        &HttpClient::new(None),
        &Arc::new(Engines::default()),
        &collection,
        &item.path,
        &item.request,
        &SendOptions {
            base_dir: dir.path().to_owned(),
            environment: collection.environments.first().cloned(),
            secret_resolver: Some(resolver(&vault) as Arc<dyn SecretResolver>),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(out.result.status, Some(200), "{:?}", out.result.error);
    assert!(
        out.runtime
            .secrets
            .iter()
            .any(|s| s == "tok-from-vault-123")
    );
    // The non-secret look-alike is untouched.
    assert_eq!(
        out.variables.environment.get("note").map(String::as_str),
        Some("vault://secret/data/app#ignored")
    );
}

#[tokio::test]
async fn restricted_trust_never_fetches_references() {
    let vault = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&vault)
        .await;
    let api = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    write_collection(dir.path(), &api.uri());
    let collection = load(dir.path());
    let opts = RunOptions {
        base_dir: dir.path().to_owned(),
        environment: collection.environments.first().cloned(),
        trust: rigel_engine::Trust::Restricted,
        secret_resolver: Some(resolver(&vault) as Arc<dyn SecretResolver>),
        ..Default::default()
    };
    let runner = Runner::new(HttpClient::new(None), Engines::default());
    let summary = runner.run(&collection, &opts, |_| {}).await;
    assert!(!summary.success() && summary.results.is_empty());
    let err = summary.hooks[0].error.clone().unwrap();
    assert!(
        err.contains("not trusted") && err.contains("vault://"),
        "{err}"
    );
    assert!(api.received_requests().await.unwrap().is_empty());

    let item = collection.flatten().into_iter().next().unwrap().1.clone();
    let e = rigel_engine::send_one(
        &HttpClient::new(None),
        &Arc::new(Engines::default()),
        &collection,
        &item.path,
        &item.request,
        &SendOptions {
            base_dir: dir.path().to_owned(),
            environment: collection.environments.first().cloned(),
            trust: rigel_engine::Trust::Restricted,
            secret_resolver: Some(resolver(&vault) as Arc<dyn SecretResolver>),
            ..Default::default()
        },
    )
    .await
    .err()
    .unwrap();
    assert!(e.to_string().contains("not trusted"), "{e}");
}
