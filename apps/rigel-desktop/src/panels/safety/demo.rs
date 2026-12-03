//! Screenshot demo for the Safety window (`RIGEL_SAFETY_DEMO=1` with
//! `--demo` and `RIGEL_OPEN_TOOL=<policy|trust|secrets|scan|plugins|tokens>`):
//! fills the throwaway demo collection and stores so every tab has content.
//! Nothing here touches a real collection, keychain or config directory.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use rigel_engine::auth::TokenCache;

use super::{SafetyView, Section, policy, secrets};

/// True when the demo seeding is requested.
pub fn wanted() -> bool {
    std::env::var_os("RIGEL_SAFETY_DEMO").is_some()
}

/// Fill the demo collection `root` and the token cache (once per process).
pub fn seed(root: &Path, tokens: &TokenCache) {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::fs::create_dir_all(root.join(".rigel"));
    let _ = std::fs::write(policy::policy_path(root), policy::TEMPLATE);
    for (name, reference) in [
        ("db_password", "vault://secret/data/app#db_password"),
        ("api_key", "aws-sm://prod/payments#api_key"),
        ("region", "env://PATH"),
        ("webhook_secret", "azure-kv://acme-vault/webhook-secret"),
    ] {
        let _ = secrets::set_reference(root, None, name, reference);
    }
    // A fake credential, built at runtime so the source is not a finding itself.
    let fake = format!("ghp_{}", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6");
    let _ = std::fs::write(
        root.join("legacy-webhook.req.toml"),
        format!(
            "name = \"Legacy webhook\"\nmethod = \"POST\"\nurl = \"https://hooks.example.com/notify\"\n\n[[headers]]\nkey = \"Authorization\"\nvalue = \"token {fake}\"\n"
        ),
    );
    let idp =
        "https://login.acme.example/oauth/token\nweb-app\nclient_credentials\nread write\n\n\nab12";
    tokens.put(idp, "eyJhbGciOiJSUzI1NiJ9.demo-access-token", None);
    tokens.put(
        format!("{idp}#refresh"),
        "demo-refresh-token-0123456789",
        None,
    );
    let idp2 = "https://auth.example.org/token\nmobile\nauthorization_code\nopenid\n\n\ncd34";
    tokens.put(
        idp2,
        "demo-access-token-two",
        Some(std::time::Instant::now() + std::time::Duration::from_secs(1500)),
    );
    if let Some(store) = crate::trust::store() {
        let base = std::env::temp_dir().join("rigel-safety-demo");
        for d in ["acme-api", "partner-sandbox"] {
            let p = base.join(d);
            let _ = std::fs::create_dir_all(&p);
            let _ = store.trust(&p);
        }
    }
    if std::env::var_os("RIGEL_PLUGIN_DIR").is_some() {
        let probe = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/plugins/prebuilt/probe.wasm");
        let _ = rigel_plugin::PluginStore::default_store().install_path(&probe, None);
        let csv = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/plugins/prebuilt/csv-importer.wasm");
        let _ = rigel_plugin::PluginStore::default_store().install_path(&csv, None);
    }
}

/// Do what a user would do on `section`, so the screenshot shows a result.
pub fn drive(view: &mut SafetyView, section: Section, cx: &mut gpui::Context<SafetyView>) {
    match section {
        Section::Policy => view.explain_run(cx),
        Section::Secrets => view.verify_secrets(cx),
        Section::Scan => view.run_scan(cx),
        _ => {}
    }
}
