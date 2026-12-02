//! Run hooks: `before_all`/`after_all` for the whole run and `setup`/`teardown`
//! scripts on the collection and on folders.
//!
//! Order for one run:
//!
//! ```text
//! before_all -> collection setup
//!   per iteration: [folder setup -> requests -> folder teardown] per folder entered
//! collection teardown -> after_all
//! ```
//!
//! Teardown and `after_all` always run (after failures, `--bail` and
//! cancellation). Their outcome is reported in [`HookResult`]s, separately
//! from request results.

use std::sync::Arc;

use rigel_model::{RequestSettings, Script};
use rigel_script::{
    ConsoleLine, Engines, Phase, ScriptInfo, ScriptInput, ScriptRequest, TestResult, TestStatus,
    VariableScopes,
};
use serde::{Deserialize, Serialize};

use crate::http::HttpClient;
use crate::single::{ExecParams, run_script};

/// Which hook ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookKind {
    /// Run-level, before everything.
    BeforeAll,
    /// Collection or folder setup.
    Setup,
    /// Collection or folder teardown.
    Teardown,
    /// Run-level, after everything.
    AfterAll,
}

/// Outcome of one hook execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookResult {
    /// Which hook.
    pub kind: HookKind,
    /// `run`, `collection`, or the folder path.
    pub scope: String,
    /// Iteration a folder hook ran in (0 for run and collection hooks).
    pub iteration: u32,
    /// True when the script finished without error or failed test.
    pub ok: bool,
    /// Script error, if any.
    pub error: Option<String>,
    /// `pm.test` results recorded by the hook.
    #[serde(default)]
    pub tests: Vec<TestResult>,
    /// Console output.
    #[serde(default)]
    pub console: Vec<ConsoleLine>,
    /// Database, message and mail steps the hook performed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<crate::steps::Step>,
}

/// Run one hook script. `vars` is updated so hooks can pass data (created
/// ids, tokens) to requests and to teardown.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_hook(
    http: &HttpClient,
    engines: &Arc<Engines>,
    kind: HookKind,
    scope: &str,
    script: &Script,
    vars: &mut VariableScopes,
    iteration: u32,
    p: &ExecParams<'_>,
) -> HookResult {
    let mut out = run_hook_inner(http, engines, kind, scope, script, vars, iteration, p).await;
    out.steps = p.steps.take();
    out
}

#[allow(clippy::too_many_arguments)]
async fn run_hook_inner(
    http: &HttpClient,
    engines: &Arc<Engines>,
    kind: HookKind,
    scope: &str,
    script: &Script,
    vars: &mut VariableScopes,
    iteration: u32,
    p: &ExecParams<'_>,
) -> HookResult {
    let info = ScriptInfo {
        request_name: format!("{kind:?} {scope}"),
        request_path: scope.to_owned(),
        iteration,
        iteration_count: p.iteration_count,
        environment_name: p.environment_name.clone(),
        run_id: p.run.run_id.clone(),
        seed: p.run.seed,
        stream: 0,
        choices: (*p.choices).clone(),
    };
    let input = Arc::new(ScriptInput {
        phase: Phase::PreRequest,
        variables: vars.clone(),
        request: ScriptRequest {
            method: "GET".into(),
            ..Default::default()
        },
        response: None,
        info: p.run.info_for(&info),
    });
    let mut out = HookResult {
        kind,
        scope: scope.to_owned(),
        iteration,
        ok: true,
        error: None,
        tests: vec![],
        console: vec![],
        steps: vec![],
    };
    if !p.run_scripts {
        p.log.warn(crate::single::SCRIPTS_SKIPPED);
        return out;
    }
    match run_script(http, engines, script, input, p, &RequestSettings::default()).await {
        Ok(o) => {
            *vars = o.variables;
            p.log.note_secrets(&p.secret_keys, vars);
            out.tests = o.tests;
            out.console = o.console;
            out.error = o.error;
        }
        Err(e) => out.error = Some(e.to_string()),
    }
    let failed_test = out.tests.iter().find(|t| t.status == TestStatus::Failed);
    if out.error.is_none()
        && let Some(t) = failed_test
    {
        out.error = Some(format!(
            "test {:?} failed: {}",
            t.name,
            t.error.as_deref().unwrap_or("")
        ));
    }
    out.ok = out.error.is_none();
    out
}
