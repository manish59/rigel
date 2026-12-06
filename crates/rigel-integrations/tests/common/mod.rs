#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;

use rigel_integrations::Integrations;
use rigel_integrations::config::Context;

/// Write `<root>/<rel>` (creating folders).
pub fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A context over `root` (made a project, so connections live in `connections/`) with the
/// test secrets set as environment variables.
pub fn ctx(root: &Path) -> Context {
    if !root.join(rigel_model::project::PROJECT_FILE).exists() {
        rigel_model::project::create_project(root, "test").unwrap();
    }
    let mut vars = rigel_script::VariableScopes::default();
    vars.environment
        .insert("MINIO_SECRET".into(), "s3cr3t".into());
    vars.environment.insert("TOKEN".into(), "tok123".into());
    vars.environment.insert("ES_PASSWORD".into(), "pw".into());
    Context {
        root: root.to_path_buf(),
        vars,
        scope: "test".into(),
        environment: None,
        store: None,
        production: false,
        allow_prod_writes: false,
        run_id: "run-1".into(),
        guard: None,
        artifacts_dir: root.join(".rigel").join("artifacts"),
    }
}

pub fn hub(ctx: Context) -> Arc<Integrations> {
    Integrations::new(ctx)
}
