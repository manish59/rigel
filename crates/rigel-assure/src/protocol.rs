//! Protocol runs and the evidence package (ADR 0041).
//!
//! [`run_protocol`] runs every item of a project (or one folder) that carries a `[validation]`
//! table or is a manual step, writes an evidence folder and returns it; [`sign_step`] records
//! a manual step's result later; [`verify`] re-hashes the folder.
//!
//! The folder holds `evidence.json`, `report.html`, `captures/*.json` (secrets masked with the
//! run store's masking), `log.jsonl` (append-only record of every write), screenshots of
//! manual steps and `SHA256SUMS` (same format as `sha256sum`) over every other file.
//! Production environments run read-only: nothing here ever enables writes.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rigel_engine::run_store::responses::{ResponseSink, mask_header, mask_text};
use rigel_engine::single::SendGuard;
use rigel_engine::{HttpClient, HttpResponse, RequestResult, RunOptions, Runner, Trust};
use rigel_model::{Collection, Phase, Requirement, Risk};
use rigel_script::{Engines, VarMap};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::local::{pick_environment, secrets_from_process_env};
use crate::trace::{TestItem, TestResult, traceability};

/// Name of the evidence record inside the folder.
pub const EVIDENCE_FILE: &str = "evidence.json";
/// Name of the printable report inside the folder.
pub const REPORT_FILE: &str = "report.html";
/// Name of the hash manifest (`sha256sum` format) inside the folder.
pub const SUMS_FILE: &str = "SHA256SUMS";
/// Name of the append-only log of writes inside the folder.
pub const LOG_FILE: &str = "log.jsonl";
/// Largest response body kept in a capture file, in bytes.
pub const CAPTURE_CAP: usize = 256 * 1024;
/// Largest screenshot [`sign_step`] copies, in bytes.
pub const SCREENSHOT_CAP: u64 = 20 * 1024 * 1024;

/// The outcome of one step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepResult {
    /// Passed.
    Pass,
    /// Failed or errored.
    Fail,
    /// An automated step that did not run.
    Skipped,
    /// A manual step nobody has signed yet.
    Pending,
}

/// A person's verdict on a manual step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ManualResult {
    /// The step passed.
    Pass,
    /// The step failed.
    Fail,
}

impl ManualResult {
    /// Parse `pass` or `fail`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pass" => Some(Self::Pass),
            "fail" => Some(Self::Fail),
            _ => None,
        }
    }
}

/// The record a person leaves on a manual step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualRecord {
    /// Verdict.
    pub result: ManualResult,
    /// Who did it.
    pub tester: String,
    /// When (UTC, RFC 3339).
    pub at: String,
    /// Free-text comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Screenshot file inside the evidence folder (`screenshots/...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<String>,
}

/// One step of the protocol run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// Item path relative to the project root, `/`-separated.
    pub path: String,
    /// Display name.
    pub name: String,
    /// Item kind (`http`, `db`, `manual`, ...).
    pub kind: String,
    /// Requirement ids it verifies.
    pub verifies: Vec<String>,
    /// Risk of the test.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<Risk>,
    /// Qualification phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<Phase>,
    /// Expected result in plain English.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    /// What a person must do (manual steps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Outcome.
    pub result: StepResult,
    /// The run errored (no response, script error) rather than failing a check.
    #[serde(default)]
    pub errored: bool,
    /// What actually happened, in one line.
    pub actual: String,
    /// Capture files (`captures/...`) of this step.
    #[serde(default)]
    pub captures: Vec<String>,
    /// The tester's record (manual steps once signed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual: Option<ManualRecord>,
}

impl Step {
    /// True for a manual step.
    pub fn is_manual(&self) -> bool {
        self.kind == "manual"
    }
}

/// A failed or errored step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deviation {
    /// Step path.
    pub step: String,
    /// `failed`, `error` or `manual-failed`.
    pub kind: String,
    /// What was seen.
    pub detail: String,
}

/// One row of the traceability matrix as stored in the evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEntry {
    /// Requirement id.
    pub requirement: String,
    /// Paths of the steps that verify it.
    pub tests: Vec<String>,
    /// `untested`, `not-run`, `pass` or `fail`.
    pub status: String,
}

/// The evidence record (`evidence.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// Format version of this file.
    pub schema: u32,
    /// Protocol name (the project's name).
    pub protocol: String,
    /// `git rev-parse HEAD`, `null` outside a git repository.
    pub commit: Option<String>,
    /// `git status --porcelain` was empty.
    pub clean_tree: bool,
    /// Uncommitted changes (or no git): this run is not evidence.
    pub dry_run: bool,
    /// Environment name.
    pub environment: Option<String>,
    /// Who ran the protocol.
    pub tester: String,
    /// Start (UTC, RFC 3339).
    pub started: String,
    /// End (UTC, RFC 3339).
    pub ended: String,
    /// Rigel version.
    pub tool_version: String,
    /// The requirements at that commit.
    pub requirements: Vec<Requirement>,
    /// Every step, in run order.
    pub steps: Vec<Step>,
    /// Failed or errored steps.
    pub deviations: Vec<Deviation>,
    /// Requirement to test matrix with the results.
    pub traceability: Vec<TraceEntry>,
}

impl Evidence {
    /// Recompute `deviations` and `traceability` from `steps`.
    pub fn refresh(&mut self) {
        self.deviations = self
            .steps
            .iter()
            .filter(|s| s.result == StepResult::Fail)
            .map(|s| Deviation {
                step: s.path.clone(),
                kind: if s.is_manual() {
                    "manual-failed"
                } else if s.errored {
                    "error"
                } else {
                    "failed"
                }
                .to_owned(),
                detail: s.actual.clone(),
            })
            .collect();
        let items: Vec<TestItem> = self
            .steps
            .iter()
            .map(|s| TestItem {
                path: s.path.clone(),
                name: s.name.clone(),
                manual: s.is_manual(),
                verifies: s.verifies.clone(),
                risk: s.risk,
                phase: s.phase,
                expected: s.expected.clone(),
            })
            .collect();
        let results: BTreeMap<String, TestResult> = self
            .steps
            .iter()
            .map(|s| {
                let r = match s.result {
                    StepResult::Pass => TestResult::Pass,
                    StepResult::Fail => TestResult::Fail,
                    StepResult::Skipped | StepResult::Pending => TestResult::Skipped,
                };
                (s.path.clone(), r)
            })
            .collect();
        self.traceability = traceability(&self.requirements, &items, Some(&results))
            .rows
            .into_iter()
            .map(|r| TraceEntry {
                requirement: r.requirement,
                tests: r.tests,
                status: r.status.as_str().to_owned(),
            })
            .collect();
    }

    /// True when nothing deviated from the expected results.
    pub fn ok(&self) -> bool {
        self.deviations.is_empty()
    }
}

/// Git facts about the project folder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitState {
    /// `git rev-parse HEAD`, `None` when git is missing or the folder is not a repository.
    pub commit: Option<String>,
    /// `git status --porcelain` is empty (`.rigel/` is ignored: it holds local state and the
    /// evidence of earlier runs). Always false without a commit.
    pub clean_tree: bool,
}

/// Ask `git` about the folder `root`. Blocking: call it off the async runtime.
pub fn git_state(root: &Path) -> GitState {
    let run = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
    };
    let commit = run(&["rev-parse", "HEAD"])
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());
    let clean_tree = commit.is_some()
        && run(&["status", "--porcelain", "--", ".", ":(exclude).rigel"])
            .is_some_and(|o| o.stdout.is_empty());
    GitState { commit, clean_tree }
}

/// What [`run_protocol`] needs.
#[derive(Clone)]
pub struct ProtocolOptions {
    /// Project root (holds `requirements.toml` and the collections).
    pub root: PathBuf,
    /// Environment name (default: the project's selected one).
    pub environment: Option<String>,
    /// Who runs the protocol.
    pub tester: String,
    /// Evidence folder (default `<root>/.rigel/evidence/<UTC timestamp>-<short commit>`);
    /// it must not exist yet.
    pub out: Option<PathBuf>,
    /// Only items below this folder (or this item), relative to the project root.
    pub folder: Option<String>,
    /// Trust of the project; a restricted run skips scripts, so callers should refuse it.
    pub trust: Trust,
    /// HTTP client.
    pub http: HttpClient,
    /// Secret store for named connection secrets (`None`: the OS keychain).
    pub store: Option<Arc<dyn rigel_secrets::SecretStore>>,
    /// Backend for websocket, gRPC and similar items (`None`: those items error).
    pub protocols: Option<Arc<dyn rigel_engine::protocol::ProtocolService>>,
    /// Policy guard every send is checked against.
    pub guard: Option<Arc<dyn SendGuard>>,
}

impl ProtocolOptions {
    /// Options with a 30 s HTTP client, full trust and no extras.
    pub fn new(root: impl Into<PathBuf>, tester: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            environment: None,
            tester: tester.into(),
            out: None,
            folder: None,
            trust: Trust::Full,
            http: HttpClient::new(Some(Duration::from_secs(30))),
            store: None,
            protocols: None,
            guard: None,
        }
    }
}

/// A finished protocol run.
#[derive(Debug, Clone)]
pub struct ProtocolRun {
    /// The evidence folder.
    pub dir: PathBuf,
    /// What was written to `evidence.json`.
    pub evidence: Evidence,
}

/// One response kept for a capture file.
struct Captured {
    path: String,
    request: Value,
    response: Value,
    tests: Value,
}

/// Collects the responses of one collection's run, masked.
struct CaptureSink {
    secrets: Vec<String>,
    caps: Mutex<Vec<Captured>>,
}

impl std::fmt::Debug for CaptureSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the secrets.
        f.debug_struct("CaptureSink").finish_non_exhaustive()
    }
}

impl ResponseSink for CaptureSink {
    fn record(&self, result: &RequestResult, response: Option<&HttpResponse>, secrets: &[String]) {
        if result.skipped {
            return;
        }
        let mut all = self.secrets.clone();
        all.extend(secrets.iter().cloned());
        all.sort_unstable();
        all.dedup();
        let request = json!({
            "method": result.method,
            "url": mask_text(&result.url, &all),
        });
        let tests: Vec<Value> = result
            .tests
            .iter()
            .map(|t| {
                json!({
                    "name": mask_text(&t.name, &all),
                    "status": serde_json::to_value(t.status).unwrap_or(Value::Null),
                    "error": t.error.as_deref().map(|e| mask_text(e, &all)),
                })
            })
            .collect();
        let response = match response {
            None => json!({
                "status": result.status,
                "error": result.error.as_deref().map(|e| mask_text(e, &all)),
            }),
            Some(r) => {
                let headers: Vec<Value> = r
                    .headers
                    .iter()
                    .map(|h| json!([h.key, mask_header(&h.key, &h.value, &all)]))
                    .collect();
                let (body, truncated, binary) = body_text(&r.body);
                json!({
                    "status": r.status,
                    "status_text": mask_text(&r.status_text, &all),
                    "http_version": r.http_version,
                    "time_ms": result.time_ms,
                    "headers": headers,
                    "size": r.size(),
                    "sha256": hex(&Sha256::digest(&r.body)),
                    "body": body.map(|b| mask_text(&b, &all)),
                    "body_truncated": truncated,
                    "binary": binary,
                })
            }
        };
        if let Ok(mut caps) = self.caps.lock() {
            caps.push(Captured {
                path: result.path.clone(),
                request,
                response,
                tests: Value::Array(tests),
            });
        }
    }
}

/// The body as text up to [`CAPTURE_CAP`]: `(text, truncated, binary)`.
fn body_text(body: &[u8]) -> (Option<String>, bool, bool) {
    let truncated = body.len() > CAPTURE_CAP;
    let head = &body[..body.len().min(CAPTURE_CAP)];
    let text = match std::str::from_utf8(head) {
        Ok(t) => Some(t),
        Err(e) if truncated && e.error_len().is_none() => {
            std::str::from_utf8(&head[..e.valid_up_to()]).ok()
        }
        Err(_) => None,
    };
    match text {
        Some(t) if !t.contains('\0') => (Some(t.to_owned()), truncated, false),
        _ => (None, truncated, true),
    }
}

/// An item to run or to record.
struct Planned {
    /// Collection folder.
    dir: PathBuf,
    /// Path inside the collection.
    item_path: String,
    item: TestItem,
    kind: String,
    instructions: Option<String>,
}

fn prefixed(prefix: &str, path: &str) -> String {
    if prefix.is_empty() {
        path.to_owned()
    } else {
        format!("{prefix}/{path}")
    }
}

fn in_scope(path: &str, folder: Option<&str>) -> bool {
    match folder
        .map(|f| f.trim_matches('/'))
        .filter(|f| !f.is_empty())
    {
        None => true,
        Some(f) => path == f || path.starts_with(&format!("{f}/")),
    }
}

/// Run the project's protocol and write the evidence folder.
///
/// Automated items run through the engine as `rigel run` does (trust, hubs, connection
/// policy); manual items are recorded as `pending`. Returns the folder and the evidence;
/// [`Evidence::ok`] is false when any step deviated.
pub async fn run_protocol(o: ProtocolOptions) -> Result<ProtocolRun, String> {
    let requirements =
        rigel_model::validation::load_requirements(&o.root).map_err(|e| e.to_string())?;
    let mut collections = Vec::new();
    for dir in rigel_model::project::find_collections(&o.root) {
        let coll = rigel_model::fs::load_collection(&dir).map_err(|e| e.to_string())?;
        let prefix = dir
            .strip_prefix(&o.root)
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or_default();
        collections.push((dir, prefix, coll));
    }
    let mut planned: Vec<Planned> = Vec::new();
    for (dir, prefix, coll) in &collections {
        for (_, item) in coll.flatten() {
            let path = prefixed(prefix, &item.path);
            if !in_scope(&path, o.folder.as_deref()) {
                continue;
            }
            if let Some(t) = TestItem::from_request(path, &item.request) {
                planned.push(Planned {
                    dir: dir.clone(),
                    item_path: item.path.clone(),
                    kind: item.request.kind.as_str().to_owned(),
                    instructions: item.request.instructions.clone(),
                    item: t,
                });
            }
        }
    }
    if planned.is_empty() {
        return Err(match &o.folder {
            Some(f) => format!("no item below `{f}` has a [validation] table or is a manual step"),
            None => "no item has a [validation] table or is a manual step".to_owned(),
        });
    }

    let root = o.root.clone();
    let git = tokio::task::spawn_blocking(move || git_state(&root))
        .await
        .map_err(|e| e.to_string())?;
    let started = utc_rfc3339(SystemTime::now());
    let mut env_name = o.environment.clone();
    let mut secrets: Vec<String> = Vec::new();
    // Result and captures per project path.
    let mut results: BTreeMap<String, RequestResult> = BTreeMap::new();
    let mut captures: BTreeMap<String, Vec<Captured>> = BTreeMap::new();

    for (dir, prefix, coll) in &collections {
        let paths: Vec<String> = planned
            .iter()
            .filter(|p| &p.dir == dir && !p.item.manual)
            .map(|p| p.item_path.clone())
            .collect();
        if paths.is_empty() {
            continue;
        }
        let env = pick_environment(dir, coll, o.environment.as_deref())?;
        if let Some(e) = &env {
            env_name = Some(e.name.clone());
        }
        let overrides = secrets_from_process_env(env.as_ref());
        let mut sec: Vec<String> = overrides.values().cloned().collect();
        if let Some(e) = &env {
            sec.extend(
                e.variables
                    .iter()
                    .filter(|v| v.secret && !v.value.is_empty())
                    .map(|v| v.value.clone()),
            );
        }
        secrets.extend(sec.iter().cloned());
        let sink = Arc::new(CaptureSink {
            secrets: sec,
            caps: Mutex::new(Vec::new()),
        });
        let summary = run_collection(&o, dir, coll, env, overrides, paths, sink.clone()).await?;
        for r in summary.results {
            let p = prefixed(prefix, &r.path);
            // A path that ran several times: the worst outcome wins.
            match results.get(&p) {
                Some(old) if old.failed() && !r.failed() => {}
                _ => {
                    results.insert(p, r);
                }
            }
        }
        let mut caps = sink.caps.lock().map_err(|e| e.to_string())?;
        for c in caps.drain(..) {
            captures
                .entry(prefixed(prefix, &c.path))
                .or_default()
                .push(c);
        }
    }
    secrets.sort_unstable();
    secrets.dedup();

    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut steps = Vec::new();
    for p in &planned {
        let it = &p.item;
        let mut step = Step {
            path: it.path.clone(),
            name: mask_text(&it.name, &secrets),
            kind: p.kind.clone(),
            verifies: it.verifies.clone(),
            risk: it.risk,
            phase: it.phase,
            expected: it.expected.clone(),
            instructions: p.instructions.clone().filter(|i| !i.trim().is_empty()),
            result: StepResult::Pending,
            errored: false,
            actual: "manual step: waiting for a tester".to_owned(),
            captures: Vec::new(),
            manual: None,
        };
        if !it.manual {
            match results.get(&it.path) {
                None => {
                    step.result = StepResult::Skipped;
                    step.actual = "not run".to_owned();
                }
                Some(r) if r.skipped => {
                    step.result = StepResult::Skipped;
                    step.actual = mask_text(&format!("skipped: {}", r.status_text), &secrets);
                }
                Some(r) => {
                    step.errored = r.error.is_some();
                    step.result = if r.failed() {
                        StepResult::Fail
                    } else {
                        StepResult::Pass
                    };
                    step.actual = mask_text(&actual_summary(r), &secrets);
                }
            }
            for c in captures.remove(&it.path).unwrap_or_default() {
                let name = format!("captures/{:02}-{}.json", files.len() + 1, slug(&it.path));
                let body = json!({
                    "step": it.path,
                    "request": c.request,
                    "response": c.response,
                    "tests": c.tests,
                });
                files.push((
                    name.clone(),
                    serde_json::to_vec_pretty(&body).map_err(|e| e.to_string())?,
                ));
                step.captures.push(name);
            }
        }
        steps.push(step);
    }
    let ended = utc_rfc3339(SystemTime::now());
    let protocol = rigel_model::project::load_project(&o.root)
        .map(|p| p.name)
        .ok()
        .filter(|n| !n.trim().is_empty())
        .or_else(|| {
            o.root
                .canonicalize()
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        })
        .unwrap_or_else(|| "protocol".to_owned());
    let mut evidence = Evidence {
        schema: 1,
        protocol,
        commit: git.commit.clone(),
        clean_tree: git.clean_tree,
        dry_run: !git.clean_tree,
        environment: env_name,
        tester: o.tester.clone(),
        started,
        ended: ended.clone(),
        tool_version: env!("CARGO_PKG_VERSION").to_owned(),
        requirements,
        steps,
        deviations: Vec::new(),
        traceability: Vec::new(),
    };
    evidence.refresh();

    let dir = match &o.out {
        Some(d) => d.clone(),
        None => {
            let short: String = git
                .commit
                .as_deref()
                .map_or("nogit".to_owned(), |c| c.chars().take(8).collect());
            o.root
                .join(".rigel")
                .join("evidence")
                .join(format!("{}-{short}", utc_stamp(SystemTime::now())))
        }
    };
    let log = json!({
        "at": ended,
        "who": o.tester,
        "what": "protocol run",
        "detail": format!(
            "{} steps, {} deviations",
            evidence.steps.len(),
            evidence.deviations.len()
        ),
    });
    let (d, ev) = (dir.clone(), evidence.clone());
    tokio::task::spawn_blocking(move || write_package(&d, &ev, &files, &log))
        .await
        .map_err(|e| e.to_string())??;
    Ok(ProtocolRun { dir, evidence })
}

async fn run_collection(
    o: &ProtocolOptions,
    dir: &Path,
    coll: &Collection,
    env: Option<rigel_model::Environment>,
    overrides: VarMap,
    paths: Vec<String>,
    sink: Arc<CaptureSink>,
) -> Result<rigel_engine::RunSummary, String> {
    let run_id = format!("protocol-{}", utc_stamp(SystemTime::now()));
    let hub_inputs = rigel_hubs::HubInputs {
        dir,
        environment: env.as_ref(),
        overrides: &overrides,
        run_values: &VarMap::new(),
        // A production environment stays read-only: writes are never enabled here.
        production: env
            .as_ref()
            .is_some_and(rigel_model::env::is_production_env),
        allow_prod_writes: false,
        allow_prod_publish: false,
        guard: o.guard.clone(),
        store: o.store.clone(),
    };
    let (db, msgs) = rigel_hubs::build_hubs(&hub_inputs);
    let integ = rigel_hubs::build_integrations(&hub_inputs, &run_id);
    let opts = RunOptions {
        environment: env.clone(),
        environment_overrides: overrides.clone(),
        iterations: 1,
        selection: paths,
        base_dir: dir.to_path_buf(),
        trust: o.trust,
        run_id: Some(run_id),
        db: db.clone().map(|h| h as Arc<dyn rigel_script::DbService>),
        messages: msgs
            .clone()
            .map(|h| h as Arc<dyn rigel_script::MessageService>),
        integrations: integ.map(|h| h as Arc<dyn rigel_script::IntegrationService>),
        protocols: o.protocols.clone(),
        guard: o.guard.clone(),
        responses: Some(sink),
        ..Default::default()
    };
    let runner = Runner::new(o.http.clone(), Engines::default());
    let summary = runner.run(coll, &opts, |_| {}).await;
    if let Some(d) = db {
        d.close_all().await;
    }
    if let Some(m) = msgs {
        m.close_all().await;
    }
    Ok(summary)
}

/// One line on what a request did.
fn actual_summary(r: &RequestResult) -> String {
    let mut out = String::new();
    if let Some(e) = &r.error {
        let _ = write!(out, "error: {e}");
    } else {
        match r.status {
            Some(s) => {
                let _ = write!(out, "HTTP {s} {} in {} ms", r.status_text, r.time_ms);
            }
            None => out.push_str("no response"),
        }
    }
    let failed: Vec<&rigel_script::TestResult> = r
        .tests
        .iter()
        .filter(|t| t.status == rigel_script::TestStatus::Failed)
        .collect();
    if !r.tests.is_empty() {
        let _ = write!(
            out,
            "; {} of {} checks passed",
            r.tests.len() - failed.len(),
            r.tests.len()
        );
    }
    for t in failed {
        let _ = write!(out, "; failed: {}", t.name);
        if let Some(e) = &t.error {
            let _ = write!(out, " ({e})");
        }
    }
    out
}

/// A file-name-safe form of an item path.
fn slug(path: &str) -> String {
    let mut s = String::new();
    for c in path.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    let s: String = s.trim_matches('-').chars().take(60).collect();
    if s.is_empty() { "step".to_owned() } else { s }
}

// ---------------------------------------------------------------------------------------
// Writing the package

fn io_err(path: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

/// Create `dir` (it must not exist) and write the whole package.
fn write_package(
    dir: &Path,
    ev: &Evidence,
    files: &[(String, Vec<u8>)],
    log: &Value,
) -> Result<(), String> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    }
    match std::fs::create_dir(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(format!(
                "{} already exists: evidence is never overwritten, pick another --out",
                dir.display()
            ));
        }
        Err(e) => return Err(io_err(dir, e)),
    }
    if !files.is_empty() {
        std::fs::create_dir_all(dir.join("captures")).map_err(|e| io_err(dir, e))?;
    }
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes).map_err(|e| io_err(&dir.join(name), e))?;
    }
    append_log(dir, log)?;
    finalize(dir, ev)
}

fn append_log(dir: &Path, entry: &Value) -> Result<(), String> {
    use std::io::Write;
    let path = dir.join(LOG_FILE);
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| io_err(&path, e))?;
    writeln!(f, "{entry}").map_err(|e| io_err(&path, e))
}

/// Write `evidence.json`, `report.html` and `SHA256SUMS` for the current state of `dir`.
fn finalize(dir: &Path, ev: &Evidence) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(ev).map_err(|e| e.to_string())?;
    let sha = hex(&Sha256::digest(&json));
    write_file(&dir.join(EVIDENCE_FILE), &json)?;
    write_file(
        &dir.join(REPORT_FILE),
        crate::protocol_report::render(ev, &sha).as_bytes(),
    )?;
    let mut sums = String::new();
    for rel in list_files(dir)? {
        let bytes = std::fs::read(dir.join(&rel)).map_err(|e| io_err(&dir.join(&rel), e))?;
        let _ = writeln!(sums, "{}  {rel}", hex(&Sha256::digest(&bytes)));
    }
    write_file(&dir.join(SUMS_FILE), sums.as_bytes())
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| io_err(path, e))
}

/// Every file below `dir` except the manifest, relative and `/`-separated, sorted.
fn list_files(dir: &Path) -> Result<Vec<String>, String> {
    fn walk(base: &Path, cur: &Path, out: &mut Vec<String>) -> Result<(), String> {
        for e in std::fs::read_dir(cur).map_err(|e| io_err(cur, e))? {
            let e = e.map_err(|e| io_err(cur, e))?;
            let p = e.path();
            let ft = e.file_type().map_err(|e| io_err(&p, e))?;
            if ft.is_dir() {
                walk(base, &p, out)?;
            } else if ft.is_file() {
                let rel = p
                    .strip_prefix(base)
                    .map_err(|e| e.to_string())?
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                if rel != SUMS_FILE {
                    out.push(rel);
                }
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out)?;
    out.sort();
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// Verify

/// The result of [`verify`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct VerifyReport {
    /// Files listed in `SHA256SUMS`.
    pub checked: usize,
    /// Files whose hash differs.
    pub mismatched: Vec<String>,
    /// Files listed but gone.
    pub missing: Vec<String>,
    /// Files present but not listed.
    pub extra: Vec<String>,
}

impl VerifyReport {
    /// Nothing mismatched, missing or extra.
    pub fn ok(&self) -> bool {
        self.mismatched.is_empty() && self.missing.is_empty() && self.extra.is_empty()
    }

    /// The report as text: `OK ...` or one line per problem file.
    pub fn to_text(&self) -> String {
        if self.ok() {
            return format!("OK: {} files match {SUMS_FILE}\n", self.checked);
        }
        let mut out = String::new();
        for f in &self.mismatched {
            let _ = writeln!(out, "MISMATCH {f}");
        }
        for f in &self.missing {
            let _ = writeln!(out, "MISSING  {f}");
        }
        for f in &self.extra {
            let _ = writeln!(out, "EXTRA    {f}");
        }
        out
    }
}

/// Re-hash every file of the evidence folder `dir` against `SHA256SUMS`.
///
/// `Err` only when the manifest itself cannot be read; tampering is reported in the
/// [`VerifyReport`]. Blocking: call it from `spawn_blocking` in async code.
pub fn verify(dir: &Path) -> Result<VerifyReport, String> {
    let sums_path = dir.join(SUMS_FILE);
    let text = std::fs::read_to_string(&sums_path).map_err(|e| io_err(&sums_path, e))?;
    let mut listed: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (h, rel) = line
            .split_once("  ")
            .ok_or_else(|| format!("{SUMS_FILE}: malformed line `{line}`"))?;
        let safe = !rel.starts_with('/')
            && !rel.contains('\\')
            && rel
                .split('/')
                .all(|c| !c.is_empty() && c != "." && c != "..");
        if !safe {
            return Err(format!("{SUMS_FILE}: unsafe path `{rel}`"));
        }
        listed.insert(rel.to_owned(), h.to_ascii_lowercase());
    }
    let mut report = VerifyReport {
        checked: listed.len(),
        ..Default::default()
    };
    for (rel, want) in &listed {
        match std::fs::read(dir.join(rel)) {
            Ok(b) if hex(&Sha256::digest(&b)) == *want => {}
            Ok(_) => report.mismatched.push(rel.clone()),
            Err(_) => report.missing.push(rel.clone()),
        }
    }
    for rel in list_files(dir)? {
        if !listed.contains_key(&rel) {
            report.extra.push(rel);
        }
    }
    Ok(report)
}

// ---------------------------------------------------------------------------------------
// Sign a manual step

/// What [`sign_step`] records.
#[derive(Debug, Clone)]
pub struct SignOptions {
    /// Path of the manual step (as in `evidence.json`).
    pub step: String,
    /// Verdict.
    pub result: ManualResult,
    /// Who did the step.
    pub tester: String,
    /// Free-text comment.
    pub comment: Option<String>,
    /// Screenshot to copy into the evidence folder.
    pub screenshot: Option<PathBuf>,
}

/// Record the result of a manual step in the evidence folder `dir`.
///
/// Refuses a folder that fails [`verify`], a step that is not manual or does not exist, and
/// a step that already has a record. Updates `evidence.json`, `report.html`, the
/// traceability and `SHA256SUMS`, and appends to `log.jsonl`. Blocking: call it from
/// `spawn_blocking` in async code.
pub fn sign_step(dir: &Path, o: SignOptions) -> Result<Evidence, String> {
    if o.tester.trim().is_empty() {
        return Err("a tester name is required".to_owned());
    }
    let report = verify(dir)?;
    if !report.ok() {
        return Err(format!(
            "the evidence folder fails verification, refusing to change it:\n{}",
            report.to_text()
        ));
    }
    let ev_path = dir.join(EVIDENCE_FILE);
    let text = std::fs::read_to_string(&ev_path).map_err(|e| io_err(&ev_path, e))?;
    let mut ev: Evidence =
        serde_json::from_str(&text).map_err(|e| format!("{EVIDENCE_FILE}: {e}"))?;
    let idx = ev
        .steps
        .iter()
        .position(|s| s.path == o.step)
        .ok_or_else(|| format!("no step `{}` in this evidence", o.step))?;
    if !ev.steps[idx].is_manual() {
        return Err(format!(
            "`{}` is an automated step, not a manual one",
            o.step
        ));
    }
    if ev.steps[idx].manual.is_some() {
        return Err(format!(
            "`{}` already has a recorded result; evidence is never changed",
            o.step
        ));
    }
    let screenshot = match &o.screenshot {
        None => None,
        Some(src) => {
            let meta = std::fs::metadata(src).map_err(|e| io_err(src, e))?;
            if !meta.is_file() || meta.len() > SCREENSHOT_CAP {
                return Err(format!(
                    "{}: the screenshot must be a file of at most {} MiB",
                    src.display(),
                    SCREENSHOT_CAP / (1024 * 1024)
                ));
            }
            let ext: String = src
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
                .unwrap_or_else(|| "bin".to_owned());
            let rel = format!("screenshots/{}.{ext}", slug(&o.step));
            std::fs::create_dir_all(dir.join("screenshots")).map_err(|e| io_err(dir, e))?;
            let dst = dir.join(&rel);
            if dst.exists() {
                return Err(format!("{rel} already exists in the evidence folder"));
            }
            std::fs::copy(src, &dst).map_err(|e| io_err(&dst, e))?;
            Some(rel)
        }
    };
    let at = utc_rfc3339(SystemTime::now());
    let comment = o
        .comment
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(|c| mask_text(c, &[]));
    let tester = o.tester.trim().to_owned();
    let verdict = match o.result {
        ManualResult::Pass => "pass",
        ManualResult::Fail => "fail",
    };
    let step = &mut ev.steps[idx];
    step.result = match o.result {
        ManualResult::Pass => StepResult::Pass,
        ManualResult::Fail => StepResult::Fail,
    };
    step.actual = format!(
        "manual: {verdict} by {tester} at {at}{}",
        comment
            .as_deref()
            .map_or(String::new(), |c| format!(": {c}"))
    );
    step.manual = Some(ManualRecord {
        result: o.result,
        tester: tester.clone(),
        at: at.clone(),
        comment,
        screenshot: screenshot.clone(),
    });
    ev.refresh();
    append_log(
        dir,
        &json!({
            "at": at,
            "who": tester,
            "what": "sign-step",
            "detail": format!(
                "{} = {verdict}{}",
                o.step,
                screenshot.map_or(String::new(), |s| format!(", {s}"))
            ),
        }),
    )?;
    finalize(dir, &ev)?;
    Ok(ev)
}

// ---------------------------------------------------------------------------------------
// Small helpers

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// `(year, month, day, hour, minute, second)` in UTC.
fn civil(t: SystemTime) -> (i64, u32, u32, u32, u32, u32) {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        (rem % 3600 / 60) as u32,
        (rem % 60) as u32,
    )
}

/// `2026-12-10T12:34:56Z`.
pub fn utc_rfc3339(t: SystemTime) -> String {
    let (y, mo, d, h, mi, s) = civil(t);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// `20261210T123456Z`, for folder names.
fn utc_stamp(t: SystemTime) -> String {
    let (y, mo, d, h, mi, s) = civil(t);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_times() {
        let t = UNIX_EPOCH + Duration::from_secs(1_781_094_896);
        assert_eq!(utc_rfc3339(t), "2026-06-10T12:34:56Z");
        assert_eq!(utc_stamp(UNIX_EPOCH), "19700101T000000Z");
        // A leap day.
        let t = UNIX_EPOCH + Duration::from_secs(1_709_164_800);
        assert_eq!(utc_rfc3339(t), "2024-02-29T00:00:00Z");
    }

    #[test]
    fn slugs_are_file_safe() {
        assert_eq!(slug("a/B c.req.toml"), "a-b-c-req-toml");
        assert_eq!(slug("///"), "step");
    }

    #[test]
    fn folder_scope() {
        assert!(in_scope("a/b.req.toml", Some("a")));
        assert!(in_scope("a", Some("a/")));
        assert!(!in_scope("ab/c", Some("a")));
        assert!(in_scope("x", None));
    }
}
