//! Profiles that point at a local fake API server.

use std::sync::Arc;

use rigel_k8s::{AddOptions, ConnectOptions, Prepared, ProfileStore, Session, Source};
use rigel_secrets::MemoryStore;

pub fn kubeconfig(server: &str) -> String {
    format!(
        "apiVersion: v1\nkind: Config\ncurrent-context: fake\n\
         clusters: [{{name: c, cluster: {{server: '{server}'}}}}]\n\
         contexts: [{{name: fake, context: {{cluster: c, user: u, namespace: shop}}}}]\n\
         users: [{{name: u, user: {{token: sekret-token}}}}]\n"
    )
}

pub fn source(text: &str, allow_exec: bool, allow_write: bool) -> Source {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("profile.yaml");
    std::fs::write(&file, text).unwrap();
    let store = ProfileStore::new(dir.path().join("cfg"), Arc::new(MemoryStore::new()));
    let options = AddOptions {
        allow_exec,
        allow_write,
        approve_programs: true,
        ..Default::default()
    };
    store
        .add("t", &Prepared::read(&file).unwrap(), options)
        .unwrap();
    store.source("t").unwrap()
}

pub async fn session(server: &str, allow_exec: bool, allow_write: bool) -> Session {
    let source = source(&kubeconfig(server), allow_exec, allow_write);
    Session::connect(&source, ConnectOptions::default())
        .await
        .unwrap()
}

pub fn pod(name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": "shop", "uid": "u1"},
        "spec": {"containers": [{"name": "app", "image": "web:1"}], "nodeName": "n1"},
        "status": {"phase": "Running", "containerStatuses": [
            {"name": "app", "ready": true, "restartCount": 2, "image": "web:1", "imageID": "",
             "state": {"running": {}}}]}
    })
}
