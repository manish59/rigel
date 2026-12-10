//! Test one saved connection: connect, ping, close (read-only: a SQLite file is opened
//! read-only and never created), through the same paths as the Database
//! window (`database::conn::test`) and the protocol tabs (`conn_panel::test_table`). No gpui;
//! runs on the shared runtime, blocking work (files, keychain) on its blocking pool.
//!
//! Credentials come from the keychain of the connection's own collection and environment,
//! read-only: a missing one is reported, never asked for here. Errors are shown with every
//! credential value masked.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rigel_model::connection::Family;
use rigel_script::{VarMap, VariableScopes};

use super::list::{Folder, testable};
use crate::panels::database::conn::{self, DbContext};
use crate::panels::database::model as dbmodel;
use crate::panels::protocols::connections::{self, OpenError, Scope};

/// Longest one test may take, whatever the driver's own timeouts, so Test all never hangs.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Shown when a credential has no value in the keychain for that collection and environment.
pub const SIGN_IN: &str = "Sign in needed: click Edit to enter it";

/// Shown for a restricted (not trusted) collection.
pub const RESTRICTED: &str = "Trust this project to test its connections";

/// Shown for kinds without a connection test.
pub const NOT_AVAILABLE: &str = "Test not available for this kind";

/// What a test found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Still running (or waiting for a free slot).
    Running,
    /// Connected; the text says how fast.
    Ok(String),
    /// The real error, credentials masked.
    Failed(String),
    /// These secrets have no value in the keychain.
    SignIn(Vec<String>),
    /// The collection is not trusted: nothing was tried.
    Restricted,
    /// No test exists for the kind.
    NotAvailable,
}

impl Outcome {
    /// The line the window shows.
    pub fn text(&self) -> String {
        match self {
            Outcome::Running => "Testing…".into(),
            Outcome::Ok(m) => format!("✓ {m}"),
            Outcome::Failed(e) => format!("✗ {e}"),
            Outcome::SignIn(_) => SIGN_IN.into(),
            Outcome::Restricted => RESTRICTED.into(),
            Outcome::NotAvailable => NOT_AVAILABLE.into(),
        }
    }
}

/// One test to run.
#[derive(Clone)]
pub struct Target {
    /// Collection root.
    pub root: PathBuf,
    /// Folder of the connection.
    pub folder: Folder,
    /// Connection name.
    pub name: String,
    /// Its kind.
    pub kind: String,
    /// Environment whose values and keychain entries the test uses.
    pub env: Option<String>,
    /// The collection is fully trusted.
    pub trusted: bool,
    /// Variables to use; `None`: read the collection's own (blocking, on the pool).
    pub scopes: Option<VariableScopes>,
    /// The app's global variables (used when `scopes` is `None`).
    pub run_values: VarMap,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("root", &self.root)
            .field("name", &self.name)
            .field("env", &self.env)
            .finish_non_exhaustive()
    }
}

/// Variables of the collection at `root` in environment `env` (blocking: reads files and the
/// keychain for secret variables), the way the app builds them when the collection is open.
pub fn scopes_for(root: &Path, env: Option<&str>, run_values: &VarMap) -> VariableScopes {
    let mut envs = crate::app::load_envs(root);
    crate::panels::env::host::fill_workspace_secrets(root, &mut envs);
    let mut v = VariableScopes {
        local: run_values.clone(),
        ..VariableScopes::default()
    };
    if let Some(e) = env.and_then(|n| envs.iter().find(|e| e.name == n)) {
        for var in e.variables.iter().filter(|x| x.enabled) {
            v.environment.insert(var.key.clone(), var.value.clone());
        }
    }
    v
}

/// Values of the environment's secret variables among `refs` (the `{{var}}` names a
/// connection uses): they must never appear in an error shown here. Blocking (reads the
/// environment files); `scopes` already holds the secret values.
pub fn secret_ref_values(
    root: &Path,
    env: Option<&str>,
    scopes: &VariableScopes,
    refs: &[String],
) -> Vec<String> {
    let Some(env) = env else { return Vec::new() };
    crate::app::load_envs(root)
        .into_iter()
        .filter(|e| e.name == env)
        .flat_map(|e| e.variables)
        .filter(|v| v.secret && v.enabled && refs.contains(&v.key))
        .filter_map(|v| scopes.environment.get(&v.key).cloned())
        .collect()
}

/// The `{{var}}` names a connection table uses.
pub fn table_refs(table: &toml::Table) -> Vec<String> {
    let found = std::cell::RefCell::new(Vec::<String>::new());
    let mut copy = table.clone();
    rigel_model::connection::interpolate_table(&mut copy, &|s: &str| {
        let mut rest = s;
        while let Some(i) = rest.find("{{") {
            let Some(j) = rest[i + 2..].find("}}") else {
                break;
            };
            found
                .borrow_mut()
                .push(rest[i + 2..i + 2 + j].trim().to_owned());
            rest = &rest[i + 2 + j + 2..];
        }
        s.to_owned()
    });
    found.into_inner()
}

/// Replace every credential value (4+ characters) and anything credential-shaped in `text`.
pub fn mask(text: &str, secrets: &[String]) -> String {
    let long: Vec<String> = secrets
        .iter()
        .filter(|s| s.chars().count() >= 4)
        .cloned()
        .collect();
    let t = crate::panels::protocols::model::mask(text, &long);
    let t = rigel_secretscan::mask_credentials(&t, "***");
    t.split(' ')
        .map(|w| {
            if w.contains("://") {
                rigel_model::connection::redact_url(w)
            } else {
                w.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Run the test (bounded by [`TEST_TIMEOUT`]).
pub async fn run(t: Target) -> Outcome {
    if !testable(t.folder, &t.kind) {
        return Outcome::NotAvailable;
    }
    if !t.trusted {
        return Outcome::Restricted;
    }
    match tokio::time::timeout(TEST_TIMEOUT, inner(t)).await {
        Ok(o) => o,
        Err(_) => Outcome::Failed(format!(
            "No answer within {} s: is the server reachable from here?",
            TEST_TIMEOUT.as_secs()
        )),
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())
}

async fn inner(t: Target) -> Outcome {
    let scopes = match t.scopes.clone() {
        Some(s) => s,
        None => {
            let (root, env, g) = (t.root.clone(), t.env.clone(), t.run_values.clone());
            match blocking(move || scopes_for(&root, env.as_deref(), &g)).await {
                Ok(s) => s,
                Err(e) => return Outcome::Failed(e),
            }
        }
    };
    match t.folder {
        Folder::Databases => database(t, scopes).await,
        Folder::Service(f) => service(t, f, scopes).await,
    }
}

/// What the blocking part of a database test found.
enum DbPrep {
    Ready(Box<rigel_db::ConnectionConfig>, Vec<String>),
    Done(Outcome),
}

async fn database(t: Target, scopes: VariableScopes) -> Outcome {
    let ctx = DbContext {
        root: t.root.clone(),
        scopes,
        env_name: t.env.clone(),
        production: false,
        trusted: t.trusted,
    };
    let (c2, name, kind) = (ctx.clone(), t.name.clone(), t.kind.clone());
    let prep = blocking(move || {
        let cfg = match rigel_db::load_connection(&crate::project_ui::conns(&c2.root), &name) {
            Ok(c) => c,
            Err(e) => return DbPrep::Done(Outcome::Failed(e.to_string())),
        };
        let missing = conn::missing_credentials(&c2, &cfg);
        if !missing.is_empty() {
            return DbPrep::Done(Outcome::SignIn(missing));
        }
        let spec = match conn::resolve(&c2, &cfg, false) {
            Ok(s) => s,
            Err(e) => {
                return DbPrep::Done(Outcome::Failed(dbmodel::friendly_error(
                    &kind,
                    &e.to_string(),
                )));
            }
        };
        let mut secrets: Vec<String> = [&spec.user, &spec.password, &spec.url]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        secrets.extend(secret_ref_values(
            &c2.root,
            c2.env_name.as_deref(),
            &c2.scopes,
            &dbmodel::config_vars(&cfg),
        ));
        DbPrep::Ready(Box::new(cfg), secrets)
    })
    .await;
    let (cfg, secrets) = match prep {
        Ok(DbPrep::Ready(c, s)) => (c, s),
        Ok(DbPrep::Done(o)) => return o,
        Err(e) => return Outcome::Failed(e),
    };
    match conn::test(&ctx, &cfg).await {
        Ok(ms) => Outcome::Ok(format!("Connected in {ms} ms")),
        Err(e) => Outcome::Failed(mask(
            &dbmodel::friendly_error(&t.kind, &e.to_string()),
            &secrets,
        )),
    }
}

async fn service(t: Target, family: Family, scopes: VariableScopes) -> Outcome {
    let scope = Scope {
        root: Some(t.root.clone()),
        env: t.env.clone(),
        production: false,
        trusted: t.trusted,
        scopes,
    };
    let (name, kind) = (t.name.clone(), t.kind.clone());
    let res = blocking(move || {
        let store = crate::panels::env::secrets::default_store();
        let r = connections::resolve(&scope, store.as_ref(), family, &name, &kind)?;
        let mut secrets: Vec<String> = connections::named_secrets(&r.table)
            .iter()
            .filter_map(|n| connections::lookup(&scope, store.as_ref(), n))
            .collect();
        // Secret environment variables the file reaches through `{{var}}`.
        if let (Some(root), Ok((_, raw))) = (
            scope.root.as_deref(),
            rigel_model::connection::load(
                &crate::project_ui::conns(scope.root.as_deref().unwrap_or(Path::new(""))),
                family,
                &name,
            ),
        ) {
            secrets.extend(secret_ref_values(
                root,
                scope.env.as_deref(),
                &scope.scopes,
                &table_refs(&raw),
            ));
        }
        Ok::<_, OpenError>((r.table, secrets))
    })
    .await;
    let (table, secrets) = match res {
        Ok(Ok(x)) => x,
        Ok(Err(OpenError::SignIn(v))) => return Outcome::SignIn(v),
        Ok(Err(OpenError::Other(e))) => return Outcome::Failed(e),
        Err(e) => return Outcome::Failed(e),
    };
    let reach_only = matches!(family, Family::Storage | Family::Observability);
    let start = Instant::now();
    match crate::panels::protocols::conn_panel::test_table(t.kind.clone(), table, t.trusted).await {
        Ok(_) => {
            let ms = start.elapsed().as_millis();
            Outcome::Ok(if reach_only {
                format!("Reached in {ms} ms (TCP only)")
            } else {
                format!("Connected in {ms} ms")
            })
        }
        Err(e) => Outcome::Failed(mask(&e, &secrets)),
    }
}
