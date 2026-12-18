//! Protocol runs and the evidence package (ADR 0041).
//!
//! [`run_protocol`] runs the collections that hold the project's validation items (so setup
//! requests such as a login still run), records every item with a `[validation]` table or
//! a manual step as a step, writes an evidence folder and returns it; [`sign_step`] records
//! a manual step's result later; [`verify`] re-hashes the folder.
//!
//! The folder holds `evidence.json`, `report.html`, `captures/*.json` (secrets masked with the
//! run store's masking), `log.jsonl` (append-only record of every write), screenshots of
//! manual steps and `SHA256SUMS` (same format as `sha256sum`) over every other file.
//! Production environments run read-only: nothing here ever enables writes.
//!
//! The hashes detect accidental or naive changes. They do not stop someone with write access
//! from changing the files and the manifest together: keep the [`fingerprint`] outside the
//! folder (ticket, commit, WORM storage).
//!
//! [`sign_step`] keeps the run-time fingerprint provable (RIGEL-AUDIT-006): before it
//! changes the folder it copies `SHA256SUMS` and `evidence.json` into `history/` and logs the
//! fingerprint it replaces. [`verify`] replays that chain back to the run, checks that each
//! signature changed only its own manual step, and reports the run-time fingerprint
//! ([`VerifyReport::run_fingerprint`]) to compare with the one recorded when the run ended.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rigel_engine::run_store::responses::{ResponseSink, mask_header, mask_text};
use rigel_engine::single::SendGuard;
use rigel_engine::{HttpClient, HttpResponse, RequestResult, RunOptions, Runner, Trust};
use rigel_model::{Collection, Environment, Phase, Requirement, Risk};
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
/// Folder of the manifests and records each [`sign_step`] replaced (`history/NNN-...`).
pub const HISTORY_DIR: &str = "history";
/// Name of the lock file [`sign_step`] holds while it changes the folder (never in the manifest).
pub const LOCK_FILE: &str = ".lock";
/// Largest response body kept in a capture file, in bytes.
pub const CAPTURE_CAP: usize = 256 * 1024;
/// Largest request body kept in a capture file, in bytes.
pub const REQUEST_CAP: usize = 64 * 1024;
/// Largest screenshot [`sign_step`] copies, in bytes.
pub const SCREENSHOT_CAP: u64 = 20 * 1024 * 1024;
/// Files every evidence folder must list in `SHA256SUMS`.
const CORE_FILES: [&str; 3] = [EVIDENCE_FILE, REPORT_FILE, LOG_FILE];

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
    /// An automated step that ran but no check (own or inherited test script) passed or
    /// failed, so nothing compared the response with the expected result: recorded as a
    /// failure with a `no-check` deviation (RIGEL-AUDIT-025).
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_check: bool,
    /// What actually happened, in one line.
    pub actual: String,
    /// Capture files (`captures/...`) of this step.
    #[serde(default)]
    pub captures: Vec<String>,
    /// The tester's record (manual steps once signed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual: Option<ManualRecord>,
    /// Values the step's scripts published with `rigel.evidence.publish(key, value)` (ADR
    /// 0045), secrets masked; report templates read them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub published: BTreeMap<String, Value>,
}

impl Step {
    /// True for a manual step.
    pub fn is_manual(&self) -> bool {
        self.kind == "manual"
    }
}

/// An item that ran only to prepare the others (a login, a fixture), not a validation step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupStep {
    /// Item path relative to the project root.
    pub path: String,
    /// `pass`, `fail` or `skipped`.
    pub status: String,
    /// What happened, in one line.
    pub detail: String,
}

/// A failed, errored, unchecked, not-run or setup-failed step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deviation {
    /// Step path.
    pub step: String,
    /// `failed`, `error`, `no-check`, `manual-failed`, `not-run` or `setup-failed`.
    pub kind: String,
    /// What was seen.
    pub detail: String,
}

/// One row of the traceability matrix as stored in the evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEntry {
    /// Requirement id.
    pub requirement: String,
    /// Paths of the steps that verify it, ordered IQ, OQ, PQ, then those without a phase.
    pub tests: Vec<String>,
    /// Phase (`IQ`, `OQ`, `PQ`, or empty when none) of each entry of `tests`, same order.
    #[serde(default)]
    pub phases: Vec<String>,
    /// `untested`, `not-run`, `pass` or `fail`.
    pub status: String,
}

/// The project's `.rigel/policy.toml`, when it exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyFile {
    /// Path relative to the project root.
    pub path: String,
    /// SHA-256 of the file.
    pub sha256: String,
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
    /// Uncommitted changes, no git or a personal overlay: this run is not evidence.
    pub dry_run: bool,
    /// Why this is a dry run (`uncommitted changes`, `not a git repository`,
    /// `git not installed`, `personal environment overlay applied`).
    #[serde(default)]
    pub dry_run_reason: Option<String>,
    /// A personal environment overlay (`environments/.local`) was applied.
    #[serde(default)]
    pub personal_overlay: bool,
    /// The freeze tag that points at this commit (`rigel protocol freeze`), `null` when the
    /// commit is not frozen.
    #[serde(default)]
    pub frozen_tag: Option<String>,
    /// The tag object id of that freeze tag (it changes if the tag is moved).
    #[serde(default)]
    pub frozen_tag_object: Option<String>,
    /// The protocol digest stored in that freeze tag.
    #[serde(default)]
    pub frozen_sha256: Option<String>,
    /// The protocol on disk does not match the digest stored in the freeze tag.
    #[serde(default)]
    pub frozen_digest_mismatch: bool,
    /// The freeze tag this run is compared with: the one on this commit, else the newest
    /// that is an ancestor of it.
    #[serde(default)]
    pub latest_freeze_tag: Option<String>,
    /// Requirement and test files changed since the newest freeze tag (committed or not).
    #[serde(default)]
    pub changed_since_freeze: Vec<String>,
    /// The project's governance policy file, when present.
    #[serde(default)]
    pub policy_file: Option<PolicyFile>,
    /// Environment name.
    pub environment: Option<String>,
    /// Who ran the protocol.
    pub tester: String,
    /// How the run was started when not by the tester directly, e.g.
    /// `mcp:claude-code 2.1 session 3f9a...` (the MCP client from the handshake).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executed_via: Option<String>,
    /// The `--folder` the run was limited to (only items below it were steps); absent for a
    /// run of the whole protocol (RIGEL-AUDIT-026).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Start (UTC, RFC 3339).
    pub started: String,
    /// End (UTC, RFC 3339).
    pub ended: String,
    /// Rigel version.
    pub tool_version: String,
    /// The git commit Rigel was built from (`unknown` for a build without git), so two builds
    /// of the same version can be told apart (RIGEL-AUDIT-029).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_build: Option<String>,
    /// SHA-256 of the running Rigel executable, to compare with the binary that was qualified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_sha256: Option<String>,
    /// The origins (`scheme://host:port`) every request of the run went to, setup included,
    /// secrets masked: shows when an environment named `qa` pointed somewhere else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    /// SHA-256 over the environments as applied (names, variable names, non-secret values,
    /// which variables were secret or came from the process): secret values never enter it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_sha256: Option<String>,
    /// The operating-system account that ran Rigel (next to the typed `tester` name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_user: Option<String>,
    /// The machine's host name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The requirements at that commit.
    pub requirements: Vec<Requirement>,
    /// Every step, in run order.
    pub steps: Vec<Step>,
    /// Items that ran to prepare the steps (logins, fixtures).
    #[serde(default)]
    pub setup: Vec<SetupStep>,
    /// Deviations: failed, errored or not-run steps, and failed setup items.
    pub deviations: Vec<Deviation>,
    /// Requirement to test matrix with the results.
    pub traceability: Vec<TraceEntry>,
}

impl Evidence {
    /// Whether the run is on a frozen protocol, and one plain line saying so: `Frozen
    /// protocol: <tag>`, the same with what changed since, or `Not frozen`.
    pub fn freeze_line(&self) -> (bool, String) {
        let Some(t) = &self.frozen_tag else {
            return (
                false,
                "Not frozen: this commit has no freeze tag".to_owned(),
            );
        };
        let mut problems = Vec::new();
        if !self.changed_since_freeze.is_empty() {
            let shown: Vec<&str> = self
                .changed_since_freeze
                .iter()
                .take(5)
                .map(String::as_str)
                .collect();
            let more = self.changed_since_freeze.len() - shown.len();
            problems.push(format!(
                "files changed since: {}{}",
                shown.join(", "),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                }
            ));
        }
        if self.frozen_digest_mismatch {
            problems.push("the protocol does not match the digest stored in the tag".to_owned());
        }
        if problems.is_empty() {
            (true, format!("Frozen protocol: {t}"))
        } else {
            (
                false,
                format!("Frozen protocol: {t}, but {}", problems.join("; ")),
            )
        }
    }

    /// Recompute `deviations` and `traceability` from `steps` and `setup`.
    pub fn refresh(&mut self) {
        let mut devs: Vec<Deviation> = self
            .steps
            .iter()
            .filter_map(|s| {
                let kind = match s.result {
                    StepResult::Fail if s.is_manual() => "manual-failed",
                    StepResult::Fail if s.errored => "error",
                    StepResult::Fail if s.no_check => "no-check",
                    StepResult::Fail => "failed",
                    StepResult::Skipped if !s.is_manual() => "not-run",
                    _ => return None,
                };
                Some(Deviation {
                    step: s.path.clone(),
                    kind: kind.to_owned(),
                    detail: s.actual.clone(),
                })
            })
            .collect();
        devs.extend(
            self.setup
                .iter()
                .filter(|s| s.status == "fail")
                .map(|s| Deviation {
                    step: s.path.clone(),
                    kind: "setup-failed".to_owned(),
                    detail: s.detail.clone(),
                }),
        );
        self.deviations = devs;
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
            .map(|r| {
                let mut tests: Vec<(Option<Phase>, String)> = r
                    .tests
                    .into_iter()
                    .map(|p| {
                        (
                            self.steps
                                .iter()
                                .find(|s| s.path == p)
                                .and_then(|s| s.phase),
                            p,
                        )
                    })
                    .collect();
                // Stable: IQ, OQ, PQ, then no phase (None sorts first, so rank it last).
                tests.sort_by_key(|(ph, _)| ph.map_or(u8::MAX, |p| p as u8));
                TraceEntry {
                    requirement: r.requirement,
                    phases: tests
                        .iter()
                        .map(|(ph, _)| ph.map_or("", |p| p.as_str()).to_owned())
                        .collect(),
                    tests: tests.into_iter().map(|(_, p)| p).collect(),
                    status: r.status.as_str().to_owned(),
                }
            })
            .collect();
    }

    /// True when nothing deviated from the expected results.
    pub fn ok(&self) -> bool {
        self.deviations.is_empty()
    }

    /// Manual steps nobody has signed yet.
    pub fn pending(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| s.result == StepResult::Pending)
            .count()
    }

    /// Requirements no step of this run verifies (a `--folder` run, or a requirement without
    /// a test): the run does not show that they are met (RIGEL-AUDIT-026).
    pub fn untested(&self) -> Vec<&str> {
        self.traceability
            .iter()
            .filter(|t| t.status == "untested")
            .map(|t| t.requirement.as_str())
            .collect()
    }

    /// `fail` (a deviation), `incomplete` (manual steps pending, requirements untested or a
    /// `--folder` run) or `pass`. A dry run is never evidence, whatever its verdict.
    pub fn verdict(&self) -> &'static str {
        if !self.ok() {
            "fail"
        } else if self.pending() > 0 || !self.untested().is_empty() || self.scope.is_some() {
            "incomplete"
        } else {
            "pass"
        }
    }

    /// The verdict in words: `DEVIATIONS FOUND (n)`, `INCOMPLETE: ...` parts, or
    /// `NO DEVIATIONS`.
    pub fn verdict_text(&self) -> String {
        let mut parts = Vec::new();
        if !self.ok() {
            parts.push(format!("DEVIATIONS FOUND ({})", self.deviations.len()));
        }
        if self.pending() > 0 {
            parts.push(format!(
                "INCOMPLETE: {} manual step(s) pending",
                self.pending()
            ));
        }
        let untested = self.untested();
        if !untested.is_empty() {
            parts.push(format!(
                "INCOMPLETE: requirement(s) not tested by this run: {}",
                untested.join(", ")
            ));
        }
        if let Some(f) = &self.scope {
            parts.push(format!("INCOMPLETE: partial run, only items below `{f}`"));
        }
        if parts.is_empty() {
            "NO DEVIATIONS".to_owned()
        } else {
            parts.join(" / ")
        }
    }

    /// `whole protocol`, or `partial: only items below <folder>`.
    pub fn scope_text(&self) -> String {
        match &self.scope {
            None => "whole protocol".to_owned(),
            Some(f) => format!("partial: only items below `{f}`"),
        }
    }
}

/// Git facts about the project folder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitState {
    /// `git rev-parse HEAD`, `None` when git is missing or the folder is not a repository.
    pub commit: Option<String>,
    /// `git status --porcelain --untracked-files=all` is empty (`.rigel/` is ignored: it
    /// holds local state and the evidence of earlier runs) and git ignores no protocol file
    /// (see [`ignored_protocol_files`]). Always false without a commit.
    pub clean_tree: bool,
    /// Why the tree does not count as clean: `git not installed`, `not a git repository`,
    /// `uncommitted changes` or `protocol files ignored by git: ...`.
    pub reason: Option<String>,
}

/// Ask `git` about the folder `root`. Blocking: call it off the async runtime.
///
/// Git reads the repository's configuration, and settings such as `core.fsmonitor` can run
/// programs, so this only runs after the trust check of [`run_protocol`].
pub fn git_state(root: &Path) -> GitState {
    let run = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
    };
    let head = match run(&["rev-parse", "HEAD"]) {
        Err(_) => {
            return GitState {
                reason: Some("git not installed".to_owned()),
                ..Default::default()
            };
        }
        Ok(o) if !o.status.success() => {
            return GitState {
                reason: Some("not a git repository".to_owned()),
                ..Default::default()
            };
        }
        Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
    };
    let clean = run(&[
        "status",
        "--porcelain",
        "--untracked-files=all",
        "--",
        ".",
        ":(exclude).rigel",
    ])
    .is_ok_and(|o| o.status.success() && o.stdout.is_empty());
    if !clean {
        return GitState {
            commit: (!head.is_empty()).then_some(head),
            clean_tree: false,
            reason: Some("uncommitted changes".to_owned()),
        };
    }
    // `git status` does not list ignored files, but the run loads them from disk
    // (RIGEL-AUDIT-027).
    let ignored = ignored_protocol_files(root);
    GitState {
        commit: (!head.is_empty()).then_some(head),
        clean_tree: ignored.is_empty(),
        reason: (!ignored.is_empty()).then(|| {
            let shown: Vec<&str> = ignored.iter().take(5).map(String::as_str).collect();
            let more = ignored.len() - shown.len();
            format!(
                "protocol files ignored by git: {}{}",
                shown.join(", "),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                }
            )
        }),
    }
}

/// Files that git ignores among what a protocol run loads: the collections (items, folder
/// files, scripts, data), `environments/` (personal overlays in `environments/.local` aside:
/// they are reported on their own), `requirements.toml` and `rigel-project.toml`. A run that
/// uses them is not reproducible from its commit (RIGEL-AUDIT-027). `.rigel/` folders and OS
/// clutter (`.DS_Store`, `Thumbs.db`, `desktop.ini`) are left out; an ignored folder is one
/// entry ending in `/`. Empty when git is missing. Blocking.
pub fn ignored_protocol_files(root: &Path) -> Vec<String> {
    const JUNK: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];
    let env_dir = rigel_model::fs::ENV_DIR;
    let local = format!("{env_dir}/{}", rigel_model::project::LOCAL_ENV_DIR);
    let mut specs: Vec<String> = vec![
        rigel_model::validation::REQUIREMENTS_FILE.to_owned(),
        rigel_model::project::PROJECT_FILE.to_owned(),
        env_dir.to_owned(),
    ];
    for dir in rigel_model::project::find_collections(root) {
        let rel = dir
            .strip_prefix(root)
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or_default();
        specs.push(if rel.is_empty() { ".".to_owned() } else { rel });
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "core.quotePath=false",
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--",
        ])
        .args(&specs)
        .output();
    let Ok(out) = out else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut files: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .filter(|p| {
            let t = p.trim_end_matches('/');
            !t.split('/').any(|c| c == ".rigel")
                && t != local
                && !t.starts_with(&format!("{local}/"))
                && !JUNK.contains(&t.rsplit('/').next().unwrap_or(t))
        })
        .map(str::to_owned)
        .collect();
    files.sort();
    files.dedup();
    files
}

/// Governance hooks of a protocol run (the CLI implements them with its policy engine).
pub trait PolicyHook: Send + Sync {
    /// Check the whole collection before anything is sent; `Err` carries every finding.
    fn preflight(&self, c: &Collection, env: Option<&Environment>) -> Result<(), String>;
    /// The guard every send of this collection is checked against.
    fn guard(&self, c: &Collection, env: Option<&Environment>) -> Arc<dyn SendGuard>;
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
    /// Recorded in the evidence as `executed_via` (the MCP client and session, when an agent
    /// started the run).
    pub executed_via: Option<String>,
    /// Evidence folder (default `<root>/.rigel/evidence/<UTC time>-<short commit>-<pid>`);
    /// it must not exist yet.
    pub out: Option<PathBuf>,
    /// Only items below this folder (or this item), relative to the project root, are steps.
    pub folder: Option<String>,
    /// Trust of the project: [`run_protocol`] refuses anything but [`Trust::Full`].
    pub trust: Trust,
    /// HTTP client.
    pub http: HttpClient,
    /// Secret store for named connection secrets (`None`: the OS keychain).
    pub store: Option<Arc<dyn rigel_secrets::SecretStore>>,
    /// Backend for websocket, gRPC and similar items (`None`: those items error).
    pub protocols: Option<Arc<dyn rigel_engine::protocol::ProtocolService>>,
    /// Governance policy (`None`: none applies).
    pub policy: Option<Arc<dyn PolicyHook>>,
    /// Refuse to run unless the commit carries a freeze tag (`rigel protocol freeze`).
    pub require_frozen: bool,
}

impl ProtocolOptions {
    /// Options with a 30 s HTTP client, **restricted** trust (set `trust` once the project is
    /// trusted) and no extras.
    pub fn new(root: impl Into<PathBuf>, tester: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            environment: None,
            tester: tester.into(),
            executed_via: None,
            out: None,
            folder: None,
            trust: Trust::Restricted,
            http: HttpClient::new(Some(Duration::from_secs(30))),
            store: None,
            protocols: None,
            policy: None,
            require_frozen: false,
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
    /// SHA-256 of `SHA256SUMS`: record it outside the folder.
    pub fingerprint: String,
}

/// One request and response kept for a capture file, unmasked until the run is over.
struct Captured {
    path: String,
    method: String,
    url: String,
    req_headers: Vec<(String, String)>,
    req_body: Option<String>,
    req_body_note: Option<&'static str>,
    status: Option<u16>,
    status_text: String,
    http_version: String,
    time_ms: u64,
    headers: Vec<(String, String)>,
    size: u64,
    sha256: Option<String>,
    body: Option<String>,
    truncated: bool,
    binary: bool,
    got_response: bool,
    error: Option<String>,
    tests: Vec<(String, String, Option<String>)>,
    /// Identities of key-signed OAuth 2.0 tokens the request used (ADR 0044): client id,
    /// key thumbprint and scope, never the key or the token.
    auth: Vec<rigel_engine::auth::oauth2::TokenIdentity>,
}

impl Captured {
    /// The capture file body, every string masked with `secrets`.
    fn to_json(&self, step: &str, secrets: &[String]) -> Value {
        let m = |s: &str| mask_text(s, secrets);
        let hdrs = |h: &[(String, String)]| -> Vec<Value> {
            h.iter()
                .map(|(k, v)| json!([k, mask_header(k, v, secrets)]))
                .collect()
        };
        let response = if self.got_response {
            json!({
                "status": self.status,
                "status_text": m(&self.status_text),
                "http_version": self.http_version,
                "time_ms": self.time_ms,
                "headers": hdrs(&self.headers),
                "size": self.size,
                "sha256": self.sha256,
                "body": self.body.as_deref().map(m),
                "body_truncated": self.truncated,
                "binary": self.binary,
            })
        } else {
            json!({ "status": self.status, "error": self.error.as_deref().map(m) })
        };
        json!({
            "step": step,
            "request": {
                "method": self.method,
                "url": m(&self.url),
                "headers": hdrs(&self.req_headers),
                "body": self.req_body.as_deref().map(m),
                "body_note": self.req_body_note,
            },
            "response": response,
            "tests": self.tests.iter().map(|(n, s, e)| json!({
                "name": m(n), "status": s, "error": e.as_deref().map(m),
            })).collect::<Vec<_>>(),
            "auth": self.auth.iter().map(|a| json!({
                "client_id": m(&a.client_id),
                "key_thumbprint": a.key_thumbprint,
                "scope": m(&a.scope),
            })).collect::<Vec<_>>(),
        })
    }
}

/// Collects the requests and responses of one collection's run.
struct CaptureSink {
    seen: Mutex<BTreeSet<String>>,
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
        if let Ok(mut seen) = self.seen.lock() {
            seen.extend(secrets.iter().cloned());
        }
        let mut c = Captured {
            path: result.path.clone(),
            method: result.method.clone(),
            url: result.url.clone(),
            req_headers: Vec::new(),
            req_body: None,
            req_body_note: None,
            status: result.status,
            status_text: result.status_text.clone(),
            http_version: String::new(),
            time_ms: result.time_ms,
            headers: Vec::new(),
            size: 0,
            sha256: None,
            body: None,
            truncated: false,
            binary: false,
            got_response: response.is_some(),
            error: result.error.clone(),
            tests: result
                .tests
                .iter()
                .map(|t| {
                    (
                        t.name.clone(),
                        serde_json::to_value(t.status)
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_owned))
                            .unwrap_or_default(),
                        t.error.clone(),
                    )
                })
                .collect(),
            auth: result
                .steps
                .iter()
                .filter_map(rigel_engine::auth::oauth2::TokenIdentity::from_step)
                .collect(),
        };
        if let Some(r) = response {
            c.status = Some(r.status);
            c.status_text = r.status_text.clone();
            c.http_version = r.http_version.clone();
            c.headers = r
                .headers
                .iter()
                .map(|h| (h.key.clone(), h.value.clone()))
                .collect();
            c.size = r.size();
            c.sha256 = Some(hex(&Sha256::digest(&r.body)));
            let (body, truncated, binary) = body_text(&r.body, CAPTURE_CAP);
            c.body = body;
            c.truncated = truncated;
            c.binary = binary;
            if let Some(req) = &r.request {
                c.req_headers = req
                    .headers
                    .iter()
                    .map(|h| (h.key.clone(), h.value.clone()))
                    .collect();
                match &req.body {
                    rigel_engine::PreparedBody::None => {}
                    rigel_engine::PreparedBody::Bytes(b) => {
                        let (text, _, binary) = body_text(b, REQUEST_CAP);
                        c.req_body = text;
                        if binary {
                            c.req_body_note = Some("binary body not captured");
                        } else if b.len() > REQUEST_CAP {
                            c.req_body_note = Some("body cut at 64 KiB");
                        }
                    }
                    rigel_engine::PreparedBody::Multipart(_) => {
                        c.req_body_note = Some("multipart body not captured");
                    }
                    rigel_engine::PreparedBody::File { .. } => {
                        c.req_body_note = Some("file body not captured");
                    }
                }
            }
        }
        if let Ok(mut caps) = self.caps.lock() {
            caps.push(c);
        }
    }
}

/// The body as text up to `cap` bytes: `(text, truncated, binary)`.
fn body_text(body: &[u8], cap: usize) -> (Option<String>, bool, bool) {
    let truncated = body.len() > cap;
    let head = &body[..body.len().min(cap)];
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

/// An item that is a step (has `[validation]` or is manual).
struct Planned {
    item: TestItem,
    kind: String,
    instructions: Option<String>,
}

/// One collection of the project.
struct CollPlan {
    dir: PathBuf,
    prefix: String,
    coll: Collection,
    /// It holds an automated step, so it runs (in full).
    run: bool,
    env: Option<Environment>,
    overrides: VarMap,
    secrets: Vec<String>,
}

/// Everything decided before the first send.
struct Plan {
    requirements: Vec<Requirement>,
    colls: Vec<CollPlan>,
    planned: Vec<Planned>,
    manual_paths: HashSet<String>,
    git: GitState,
    freeze: crate::freeze::FreezeStatus,
    protocol: String,
    env_name: Option<String>,
    overlay: bool,
    policy_file: Option<PolicyFile>,
    dir: PathBuf,
    started: String,
    executable_sha256: Option<String>,
    environment_sha256: Option<String>,
    os_user: Option<String>,
    host: Option<String>,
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

/// Load the project, resolve every environment, check the policy and create the evidence
/// folder: everything that can fail without losing results. Blocking.
fn plan(o: &ProtocolOptions) -> Result<Plan, String> {
    let requirements =
        rigel_model::validation::load_requirements(&o.root).map_err(|e| e.to_string())?;
    let mut colls = Vec::new();
    let mut planned: Vec<Planned> = Vec::new();
    let mut manual_paths = HashSet::new();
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
        let mut run = false;
        for (_, item) in coll.flatten() {
            let path = prefixed(&prefix, &item.path);
            if item.request.kind == rigel_model::RequestKind::Manual {
                manual_paths.insert(path.clone());
            }
            if let Some(t) = TestItem::from_request(path.clone(), &item.request) {
                let scoped = in_scope(&path, o.folder.as_deref());
                if scoped && !t.manual {
                    run = true;
                }
                if scoped {
                    planned.push(Planned {
                        kind: item.request.kind.as_str().to_owned(),
                        instructions: item.request.instructions.clone(),
                        item: t,
                    });
                }
            }
        }
        colls.push(CollPlan {
            dir,
            prefix,
            coll,
            run,
            env: None,
            overrides: VarMap::new(),
            secrets: Vec::new(),
        });
    }
    if planned.is_empty() {
        return Err(match &o.folder {
            Some(f) => format!("no item below `{f}` has a [validation] table or is a manual step"),
            None => "no item has a [validation] table or is a manual step".to_owned(),
        });
    }

    // Environments, personal overlay, secrets and policy: all before the first send.
    let mut env_name = o.environment.clone();
    let mut overlay = false;
    let mut env_hash = Sha256::new();
    let mut hashed_env = false;
    for c in colls.iter_mut().filter(|c| c.run) {
        let env = pick_environment(&c.dir, &c.coll, o.environment.as_deref())?;
        if let Some(e) = &env {
            env_name = Some(e.name.clone());
            if let Ok(ctx) = rigel_model::project::context_for(&c.dir) {
                let file = ctx
                    .local_env_dir()
                    .join(format!("{}.toml", rigel_model::fs::slugify(&e.name)));
                overlay |= file.is_file();
            }
        }
        c.overrides = secrets_from_process_env(env.as_ref());
        env_hash.update(env_fingerprint(&c.prefix, env.as_ref(), &c.overrides).as_bytes());
        hashed_env |= env.is_some();
        c.secrets = c.overrides.values().cloned().collect();
        if let Some(e) = &env {
            c.secrets.extend(
                e.variables
                    .iter()
                    .filter(|v| v.secret && !v.value.is_empty())
                    .map(|v| v.value.clone()),
            );
        }
        if let Some(p) = &o.policy {
            p.preflight(&c.coll, env.as_ref())?;
        }
        c.env = env;
    }

    let git = git_state(&o.root);
    let freeze = crate::freeze::status(&o.root);
    if o.require_frozen {
        let mut why = Vec::new();
        if let Some(e) = freeze.git_error.as_ref().or(freeze.error.as_ref()) {
            why.push(format!("git could not tell: {e}"));
        } else if freeze.frozen_tag.is_none() {
            why.push(match &freeze.latest {
                Some(l) => format!(
                    "this commit has no freeze tag (the latest before it is `{}`)",
                    l.name
                ),
                None => "this commit has no freeze tag".to_owned(),
            });
        }
        if !git.clean_tree && freeze.git_error.is_none() {
            why.push(format!(
                "the tree is not clean ({})",
                git.reason.as_deref().unwrap_or("uncommitted changes")
            ));
        }
        if freeze.frozen_tag.is_some() && !freeze.changed.is_empty() {
            why.push(format!(
                "protocol files changed since the freeze: {}",
                freeze.changed.join(", ")
            ));
        }
        if freeze.digest_mismatch {
            why.push("the protocol does not match the digest stored in the tag".to_owned());
        }
        if !why.is_empty() {
            return Err(format!(
                "--require-frozen: {}. Freeze the approved commit with \
                 `rigel protocol freeze <project> --tag <name>`, or run without --require-frozen",
                why.join("; ")
            ));
        }
    }
    let policy_path = o.root.join(".rigel").join("policy.toml");
    let policy_file = std::fs::read(&policy_path).ok().map(|b| PolicyFile {
        path: ".rigel/policy.toml".to_owned(),
        sha256: hex(&Sha256::digest(&b)),
    });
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
    // Hashed once per process: the running image does not change.
    static EXE_SHA: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let executable_sha256 = EXE_SHA
        .get_or_init(|| std::env::current_exe().ok().and_then(|p| file_sha256(&p)))
        .clone();
    let started_at = SystemTime::now();
    let dir = create_evidence_dir(o, &git, started_at)?;
    Ok(Plan {
        requirements,
        colls,
        planned,
        manual_paths,
        git,
        freeze,
        protocol,
        env_name,
        overlay,
        policy_file,
        dir,
        started: utc_rfc3339(started_at),
        executable_sha256,
        environment_sha256: hashed_env.then(|| hex(&env_hash.finalize())),
        os_user: os_user(),
        host: host_name(),
    })
}

/// One environment as applied, without secret values: the collection, the name, then each
/// variable (`name=value`, `name=<secret>`, `name=<process>` for values from the process).
fn env_fingerprint(prefix: &str, env: Option<&Environment>, overrides: &VarMap) -> String {
    let mut out = format!("collection {prefix}\n");
    let Some(e) = env else {
        out.push_str("no environment\n");
        return out;
    };
    let _ = writeln!(out, "environment {}", e.name);
    let mut vars: Vec<String> = e
        .variables
        .iter()
        .filter(|v| v.enabled)
        .map(|v| {
            if overrides.contains_key(&v.key) {
                format!("{}=<process>", v.key)
            } else if v.secret {
                format!("{}=<secret>", v.key)
            } else {
                format!("{}={}", v.key, v.value)
            }
        })
        .collect();
    vars.sort();
    for v in vars {
        let _ = writeln!(out, "{v}");
    }
    out
}

/// SHA-256 of a file, read in pieces.
fn file_sha256(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(hex(&h.finalize()))
}

/// The OS account name (`USER`, `USERNAME` or `LOGNAME`).
fn os_user() -> Option<String> {
    ["USER", "USERNAME", "LOGNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok())
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// The machine's host name (`hostname`, else `COMPUTERNAME` / `HOSTNAME`).
fn host_name() -> Option<String> {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|h| !h.is_empty())
        .or_else(|| {
            ["COMPUTERNAME", "HOSTNAME"]
                .iter()
                .find_map(|k| std::env::var(k).ok())
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        })
}

/// `scheme://host[:port]` of a URL (user info dropped); a URL without an authority (a file
/// path, `sqlite:...`) up to its query.
fn origin(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Some(url.split(['?', '#']).next().unwrap_or(url).to_owned());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if host.is_empty() {
        return Some(
            format!("{scheme}://{rest}")
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .to_owned(),
        );
    }
    Some(format!("{}://{host}", scheme.to_ascii_lowercase()))
}

/// Create the (new) evidence folder: `--out`, or a fresh name under `.rigel/evidence`.
fn create_evidence_dir(
    o: &ProtocolOptions,
    git: &GitState,
    at: SystemTime,
) -> Result<PathBuf, String> {
    let make = |dir: &Path| -> std::io::Result<()> {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::create_dir(dir)
    };
    if let Some(dir) = &o.out {
        return match make(dir) {
            Ok(()) => Ok(dir.clone()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
                "{} already exists: evidence is never overwritten, pick another --out",
                dir.display()
            )),
            Err(e) => Err(io_err(dir, e)),
        };
    }
    let short: String = git
        .commit
        .as_deref()
        .map_or("nogit".to_owned(), |c| c.chars().take(8).collect());
    let base = o.root.join(".rigel").join("evidence");
    let stem = format!("{}-{short}-{:x}", utc_stamp(at), std::process::id());
    for n in 0..100 {
        let name = if n == 0 {
            stem.clone()
        } else {
            format!("{stem}-{n}")
        };
        let dir = base.join(name);
        match make(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_err(&dir, e)),
        }
    }
    Err(format!(
        "could not find a free evidence folder name under {}",
        base.display()
    ))
}

/// Run the project's protocol and write the evidence folder.
///
/// Everything that can fail (loading, environments, policy preflight, creating the evidence
/// folder) happens before the first send, so a setup error never costs a run. The
/// collections that hold automated steps then run in full and in order, so login and setup
/// requests still run; items without `[validation]` are listed as `setup` in the evidence.
/// Manual items are recorded as `pending`. Returns the folder and the evidence;
/// [`Evidence::ok`] is false when any step deviated. Refuses a project whose trust is not
/// [`Trust::Full`].
pub async fn run_protocol(o: ProtocolOptions) -> Result<ProtocolRun, String> {
    if o.trust != Trust::Full {
        return Err(format!(
            "a protocol run executes the project's scripts, and {} is not trusted",
            o.root.display()
        ));
    }
    let o2 = o.clone();
    let mut p = tokio::task::spawn_blocking(move || plan(&o2))
        .await
        .map_err(|e| e.to_string())??;

    let mut secrets: Vec<String> = Vec::new();
    // Result and captures per project path, and the order the paths ran in.
    let mut results: BTreeMap<String, RequestResult> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut captures: BTreeMap<String, Vec<Captured>> = BTreeMap::new();
    let mut targets: BTreeSet<String> = BTreeSet::new();
    // Fixtures each collection started (ADR 0048), listed first in the setup.
    let mut fixture_setup: Vec<SetupStep> = Vec::new();
    for c in std::mem::take(&mut p.colls).into_iter().filter(|c| c.run) {
        secrets.extend(c.secrets.iter().cloned());
        let sink = Arc::new(CaptureSink {
            seen: Mutex::new(BTreeSet::new()),
            caps: Mutex::new(Vec::new()),
        });
        let (summary, fixtures) = run_collection(&o, &c, sink.clone()).await?;
        fixture_setup.extend(fixtures);
        for r in summary.results {
            let path = prefixed(&c.prefix, &r.path);
            if !results.contains_key(&path) {
                order.push(path.clone());
            }
            // A path that ran several times: the worst outcome wins.
            match results.get(&path) {
                Some(old) if old.failed() && !r.failed() => {}
                _ => {
                    results.insert(path, r);
                }
            }
        }
        if let Ok(seen) = sink.seen.lock() {
            secrets.extend(seen.iter().cloned());
        }
        if let Ok(mut caps) = sink.caps.lock() {
            for cap in caps.drain(..) {
                targets.extend(origin(&cap.url));
                captures
                    .entry(prefixed(&c.prefix, &cap.path))
                    .or_default()
                    .push(cap);
            }
        }
    }
    secrets.sort_unstable();
    secrets.dedup();

    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut steps = Vec::new();
    for pl in &p.planned {
        let it = &pl.item;
        let mut step = Step {
            path: it.path.clone(),
            name: mask_text(&it.name, &secrets),
            kind: pl.kind.clone(),
            verifies: it.verifies.clone(),
            risk: it.risk,
            phase: it.phase,
            expected: it.expected.clone(),
            instructions: pl.instructions.clone().filter(|i| !i.trim().is_empty()),
            result: StepResult::Pending,
            errored: false,
            no_check: false,
            actual: "manual step: waiting for a tester".to_owned(),
            captures: Vec::new(),
            manual: None,
            published: BTreeMap::new(),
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
                    // A step that nothing checked never passes (RIGEL-AUDIT-025).
                    step.no_check = !r.failed() && !checked(r);
                    step.result = if r.failed() || step.no_check {
                        StepResult::Fail
                    } else {
                        StepResult::Pass
                    };
                    let mut actual = actual_summary(r);
                    if step.no_check {
                        actual.push_str(
                            "; no check ran: nothing compared the response with the expected \
                             result (add a test script)",
                        );
                    }
                    step.actual = mask_text(&actual, &secrets);
                    step.published = r
                        .published
                        .iter()
                        .map(|(k, v)| (k.clone(), mask_json(v, &secrets)))
                        .collect();
                }
            }
            for c in captures.remove(&it.path).unwrap_or_default() {
                let name = format!("captures/{:02}-{}.json", files.len() + 1, slug(&it.path));
                let body = c.to_json(&it.path, &secrets);
                files.push((
                    name.clone(),
                    serde_json::to_vec_pretty(&body).map_err(|e| e.to_string())?,
                ));
                step.captures.push(name);
            }
        }
        steps.push(step);
    }
    // Everything else that ran: setup (logins, fixtures), in run order.
    let step_paths: HashSet<&str> = p.planned.iter().map(|x| x.item.path.as_str()).collect();
    let setup: Vec<SetupStep> = fixture_setup
        .into_iter()
        .chain(
            order
                .iter()
                .filter(|path| {
                    !step_paths.contains(path.as_str()) && !p.manual_paths.contains(*path)
                })
                .filter_map(|path| {
                    let r = results.get(path)?;
                    let (status, detail) = if r.skipped {
                        ("skipped", format!("skipped: {}", r.status_text))
                    } else if r.failed() {
                        ("fail", actual_summary(r))
                    } else {
                        ("pass", actual_summary(r))
                    };
                    Some(SetupStep {
                        path: path.clone(),
                        status: status.to_owned(),
                        detail: mask_text(&detail, &secrets),
                    })
                }),
        )
        .collect();

    let ended = utc_rfc3339(SystemTime::now());
    let dry_run_reason = p.git.reason.clone().or_else(|| {
        p.overlay
            .then(|| "personal environment overlay applied".to_owned())
    });
    let mut evidence = Evidence {
        schema: 1,
        protocol: p.protocol.clone(),
        commit: p.git.commit.clone(),
        clean_tree: p.git.clean_tree,
        dry_run: dry_run_reason.is_some(),
        dry_run_reason,
        personal_overlay: p.overlay,
        frozen_tag: p.freeze.frozen_tag.clone(),
        frozen_tag_object: p.freeze.frozen_object.clone(),
        frozen_sha256: p.freeze.frozen_sha256.clone(),
        frozen_digest_mismatch: p.freeze.digest_mismatch,
        latest_freeze_tag: p.freeze.latest.as_ref().map(|l| l.name.clone()),
        changed_since_freeze: p.freeze.changed.clone(),
        policy_file: p.policy_file.clone(),
        environment: p.env_name.clone(),
        tester: o.tester.clone(),
        executed_via: o.executed_via.clone(),
        scope: o
            .folder
            .as_deref()
            .map(|f| f.trim_matches('/'))
            .filter(|f| !f.is_empty())
            .map(str::to_owned),
        started: p.started.clone(),
        ended: ended.clone(),
        tool_version: env!("CARGO_PKG_VERSION").to_owned(),
        tool_build: Some(env!("RIGEL_GIT_COMMIT").to_owned()),
        executable_sha256: p.executable_sha256.clone(),
        targets: targets.iter().map(|t| mask_text(t, &secrets)).collect(),
        environment_sha256: p.environment_sha256.clone(),
        os_user: p.os_user.clone(),
        host: p.host.clone(),
        requirements: std::mem::take(&mut p.requirements),
        steps,
        setup,
        deviations: Vec::new(),
        traceability: Vec::new(),
    };
    evidence.refresh();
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
    let (d, ev) = (p.dir.clone(), evidence.clone());
    let fingerprint = tokio::task::spawn_blocking(move || {
        write_package(&d, &ev, &files, &log)?;
        fingerprint(&d)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(ProtocolRun {
        dir: p.dir,
        evidence,
        fingerprint,
    })
}

async fn run_collection(
    o: &ProtocolOptions,
    c: &CollPlan,
    sink: Arc<CaptureSink>,
) -> Result<(rigel_engine::RunSummary, Vec<SetupStep>), String> {
    let run_id = format!("protocol-{}", utc_stamp(SystemTime::now()));
    // The collection's folder fixtures (ADR 0048): started fresh for this run, stopped after.
    let dir = c.dir.clone();
    let planned = tokio::task::spawn_blocking(move || crate::fixtures::plan(&dir, None))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("fixtures: {e}"))?;
    let mut fixtures = crate::fixtures::FixtureSet::start(&c.dir, planned)
        .await
        .map_err(|e| format!("fixtures: {e}"))?;
    let fixture_setup: Vec<SetupStep> = fixtures
        .describe()
        .iter()
        .map(|f| SetupStep {
            path: prefixed(
                &c.prefix,
                &if f.folder.is_empty() {
                    rigel_model::fs::FOLDER_FILE.to_owned()
                } else {
                    format!("{}/{}", f.folder, rigel_model::fs::FOLDER_FILE)
                },
            ),
            status: "pass".to_owned(),
            detail: format!("started {}; stopped after the run", f.line()),
        })
        .collect();
    let run_values: VarMap = fixtures.run_values().into_iter().collect();
    let capture = fixtures.capture_service(Some(run_id.clone()));
    let guard = o.policy.as_ref().map(|p| p.guard(&c.coll, c.env.as_ref()));
    let hub_inputs = rigel_hubs::HubInputs {
        dir: &c.dir,
        environment: c.env.as_ref(),
        overrides: &c.overrides,
        run_values: &VarMap::new(),
        // A production environment stays read-only: writes are never enabled here.
        production: c
            .env
            .as_ref()
            .is_some_and(rigel_model::env::is_production_env),
        allow_prod_writes: false,
        allow_prod_publish: false,
        guard: guard.clone(),
        store: o.store.clone(),
    };
    let (db, msgs) = rigel_hubs::build_hubs(&hub_inputs);
    let integ = rigel_hubs::build_integrations(&hub_inputs, &run_id);
    let opts = RunOptions {
        environment: c.env.clone(),
        environment_overrides: c.overrides.clone(),
        iterations: 1,
        base_dir: c.dir.clone(),
        trust: o.trust,
        run_id: Some(run_id),
        db: db.clone().map(|h| h as Arc<dyn rigel_script::DbService>),
        messages: msgs
            .clone()
            .map(|h| h as Arc<dyn rigel_script::MessageService>),
        integrations: integ.map(|h| h as Arc<dyn rigel_script::IntegrationService>),
        protocols: o.protocols.clone(),
        guard,
        responses: Some(sink),
        capture,
        run_values,
        ..Default::default()
    };
    let runner = Runner::new(o.http.clone(), Engines::default());
    let summary = runner.run(&c.coll, &opts, |_| {}).await;
    if let Some(d) = db {
        d.close_all().await;
    }
    if let Some(m) = msgs {
        m.close_all().await;
    }
    fixtures.stop().await;
    Ok((summary, fixture_setup))
}

/// At least one check (a test of the item's own or an inherited script) passed or failed.
fn checked(r: &RequestResult) -> bool {
    r.tests
        .iter()
        .any(|t| t.status != rigel_script::TestStatus::Skipped)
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

/// Write the package into the (new, empty) folder `dir`: captures, `evidence.json`,
/// `report.html`, the log line, then `SHA256SUMS` last.
fn write_package(
    dir: &Path,
    ev: &Evidence,
    files: &[(String, Vec<u8>)],
    log: &Value,
) -> Result<(), String> {
    if !files.is_empty() {
        std::fs::create_dir_all(dir.join("captures")).map_err(|e| io_err(dir, e))?;
    }
    for (name, bytes) in files {
        write_atomic(&dir.join(name), bytes)?;
    }
    write_state(dir, ev)?;
    append_log(dir, log)?;
    write_sums(dir)
}

/// Write `bytes` to a temp name and rename it over `path`.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    let res = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(io_err(path, e));
    }
    Ok(())
}

fn append_log(dir: &Path, entry: &Value) -> Result<(), String> {
    let path = dir.join(LOG_FILE);
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| io_err(&path, e))?;
    writeln!(f, "{entry}").map_err(|e| io_err(&path, e))
}

/// Write `evidence.json` and `report.html` for `ev`.
fn write_state(dir: &Path, ev: &Evidence) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(ev).map_err(|e| e.to_string())?;
    let sha = hex(&Sha256::digest(&json));
    write_atomic(&dir.join(EVIDENCE_FILE), &json)?;
    write_atomic(
        &dir.join(REPORT_FILE),
        crate::protocol_report::render(ev, &sha).as_bytes(),
    )
}

/// Write `SHA256SUMS` over every file now in `dir`.
fn write_sums(dir: &Path) -> Result<(), String> {
    let (files, bad) = list_files(dir)?;
    if let Some(b) = bad.first() {
        return Err(format!("{}: not a regular file", dir.join(b).display()));
    }
    let mut sums = String::new();
    for rel in files {
        let bytes = std::fs::read(dir.join(&rel)).map_err(|e| io_err(&dir.join(&rel), e))?;
        let _ = writeln!(sums, "{}  {rel}", hex(&Sha256::digest(&bytes)));
    }
    write_atomic(&dir.join(SUMS_FILE), sums.as_bytes())
}

/// Regular files below `dir` except the manifest and the lock, and the entries that are not
/// regular files (symlinks and the like, never followed): relative, `/`-separated, sorted.
fn list_files(dir: &Path) -> Result<(Vec<String>, Vec<String>), String> {
    fn walk(
        base: &Path,
        cur: &Path,
        files: &mut Vec<String>,
        bad: &mut Vec<String>,
    ) -> Result<(), String> {
        for e in std::fs::read_dir(cur).map_err(|e| io_err(cur, e))? {
            let e = e.map_err(|e| io_err(cur, e))?;
            let p = e.path();
            // The entry's own type: a symlink is not followed.
            let ft = e.file_type().map_err(|e| io_err(&p, e))?;
            let rel = p
                .strip_prefix(base)
                .map_err(|e| e.to_string())?
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if ft.is_dir() {
                walk(base, &p, files, bad)?;
            } else if ft.is_file() {
                if rel != SUMS_FILE && rel != LOCK_FILE {
                    files.push(rel);
                }
            } else {
                bad.push(rel);
            }
        }
        Ok(())
    }
    let (mut files, mut bad) = (Vec::new(), Vec::new());
    walk(dir, dir, &mut files, &mut bad)?;
    files.sort();
    bad.sort();
    Ok((files, bad))
}

/// SHA-256 of `SHA256SUMS` in `dir`: record it outside the folder (a ticket, a commit, WORM
/// storage) so a later change of the whole folder can be noticed.
pub fn fingerprint(dir: &Path) -> Result<String, String> {
    let p = dir.join(SUMS_FILE);
    let b = std::fs::read(&p).map_err(|e| io_err(&p, e))?;
    Ok(hex(&Sha256::digest(&b)))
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
    /// Files listed but gone (or core files that are not listed).
    pub missing: Vec<String>,
    /// Files present but not listed.
    pub extra: Vec<String>,
    /// Symlinks and other entries that are not regular files.
    pub unsafe_entries: Vec<String>,
    /// Files that could not be read.
    pub errors: Vec<String>,
    /// SHA-256 of `SHA256SUMS` itself.
    pub fingerprint: String,
    /// The freeze tag recorded in `evidence.json` (`None`: not frozen, or unreadable).
    pub frozen_tag: Option<String>,
    /// One plain line about the freeze of the run (see [`Evidence::freeze_line`]); `None`
    /// when `evidence.json` cannot be read as evidence.
    pub freeze_line: Option<String>,
    /// The fingerprint the folder had when the run ended, recovered through the signature
    /// history: compare it with the one recorded then. `None` when a signature predates the
    /// history (folders signed by Rigel before 1.0).
    pub run_fingerprint: Option<String>,
    /// Manual-step signatures recorded in `log.jsonl`.
    pub signatures: usize,
    /// Reports added after the run (`rigel protocol report`, ADR 0045).
    pub reports: usize,
    /// Problems in the signature history: a replaced manifest or record that does not match,
    /// or a signature that changed more than its own manual step.
    pub chain: Vec<String>,
    /// The run was a dry run (not evidence), from `evidence.json`; `None` when unreadable.
    /// Integrity says nothing about the run's result (RIGEL-AUDIT-060).
    pub dry_run: Option<bool>,
    /// Why it was a dry run.
    pub dry_run_reason: Option<String>,
    /// The run's verdict (`pass`, `fail`, `incomplete`, see [`Evidence::verdict`]).
    pub verdict: Option<String>,
    /// The verdict in words (see [`Evidence::verdict_text`]).
    pub verdict_text: Option<String>,
    /// The tester name recorded in the evidence (as typed).
    pub tester: Option<String>,
}

impl VerifyReport {
    /// Nothing wrong with any file.
    pub fn ok(&self) -> bool {
        self.mismatched.is_empty()
            && self.missing.is_empty()
            && self.extra.is_empty()
            && self.unsafe_entries.is_empty()
            && self.errors.is_empty()
            && self.chain.is_empty()
    }

    /// The report as text: `OK ...` or one line per problem file, then the fingerprint.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        if self.ok() {
            let _ = writeln!(
                out,
                "OK: {} files match {SUMS_FILE} (file integrity only; the run's result is below)",
                self.checked
            );
        }
        for f in &self.mismatched {
            let _ = writeln!(out, "MISMATCH {f}");
        }
        for f in &self.missing {
            let _ = writeln!(out, "MISSING  {f}");
        }
        for f in &self.extra {
            let _ = writeln!(out, "EXTRA    {f}");
        }
        for f in &self.unsafe_entries {
            let _ = writeln!(out, "UNSAFE   {f} (not a regular file)");
        }
        for f in &self.errors {
            let _ = writeln!(out, "ERROR    {f}");
        }
        for f in &self.chain {
            let _ = writeln!(out, "HISTORY  {f}");
        }
        let _ = writeln!(out, "fingerprint: {}", self.fingerprint);
        if self.signatures + self.reports > 0 {
            let changes = if self.reports == 0 {
                format!("{} signature(s)", self.signatures)
            } else {
                format!(
                    "{} signature(s) and {} report(s)",
                    self.signatures, self.reports
                )
            };
            match &self.run_fingerprint {
                Some(f) => {
                    let _ = writeln!(
                        out,
                        "run fingerprint: {f} (before {changes}; compare with the one recorded when the run ended)"
                    );
                }
                None => {
                    let _ = writeln!(
                        out,
                        "run fingerprint: cannot be proven (signed before Rigel kept a signature \
                         history); do not accept the folder on its current fingerprint alone"
                    );
                }
            }
        }
        if let Some(l) = &self.freeze_line {
            let _ = writeln!(out, "{}", lower_first(l));
        }
        if self.dry_run == Some(true) {
            let _ = writeln!(
                out,
                "DRY RUN: NOT EVIDENCE ({})",
                self.dry_run_reason
                    .as_deref()
                    .unwrap_or("uncommitted changes")
            );
        }
        if let Some(v) = &self.verdict_text {
            let _ = writeln!(out, "verdict: {v}");
        }
        if let Some(t) = &self.tester {
            let _ = writeln!(out, "tester: {t} (name as typed)");
        }
        out
    }
}

/// Re-hash every file of the evidence folder `dir` against `SHA256SUMS`.
///
/// `Err` only when the manifest itself cannot be read or is malformed; everything else is
/// reported in the [`VerifyReport`]. Symlinks are never followed. Blocking: call it from
/// `spawn_blocking` in async code.
pub fn verify(dir: &Path) -> Result<VerifyReport, String> {
    let sums_path = dir.join(SUMS_FILE);
    let raw = std::fs::read(&sums_path).map_err(|e| io_err(&sums_path, e))?;
    let text = String::from_utf8(raw.clone()).map_err(|_| format!("{SUMS_FILE}: not UTF-8"))?;
    let mut listed: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (h, rel) = line
            .split_once("  ")
            .ok_or_else(|| format!("{SUMS_FILE}: malformed line `{line}`"))?;
        let safe = !rel.starts_with('/')
            && !rel.contains(['\\', ':'])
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
        fingerprint: hex(&Sha256::digest(&raw)),
        ..Default::default()
    };
    for core in CORE_FILES {
        if !listed.contains_key(core) {
            report
                .missing
                .push(format!("{core} (not listed in {SUMS_FILE})"));
        }
    }
    for (rel, want) in &listed {
        // No component of a listed path may be a symlink.
        let mut cur = dir.to_path_buf();
        let mut linked = false;
        for part in rel.split('/') {
            cur.push(part);
            match std::fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => {
                    linked = true;
                    break;
                }
                _ => {}
            }
        }
        if linked {
            report.unsafe_entries.push(rel.clone());
            continue;
        }
        match std::fs::read(dir.join(rel)) {
            Ok(b) if hex(&Sha256::digest(&b)) == *want => {}
            Ok(_) => report.mismatched.push(rel.clone()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => report.missing.push(rel.clone()),
            Err(e) => report.errors.push(format!("{rel}: {e}")),
        }
    }
    let (files, bad) = list_files(dir)?;
    for rel in files {
        if !listed.contains_key(&rel) {
            report.extra.push(rel);
        }
    }
    report.unsafe_entries.extend(bad);
    let ev = match std::fs::read(dir.join(EVIDENCE_FILE)) {
        Ok(b) => match serde_json::from_slice::<Evidence>(&b) {
            Ok(e) => Some(e),
            Err(e) => {
                report
                    .errors
                    .push(format!("{EVIDENCE_FILE}: not readable as evidence: {e}"));
                None
            }
        },
        // A missing record is already reported as a missing core file.
        Err(_) => None,
    };
    if let Some(e) = &ev {
        check_referenced(e, &listed, &mut report);
    }
    if let Some(e) = &ev {
        report.dry_run = Some(e.dry_run);
        report.dry_run_reason = e.dry_run_reason.clone();
        report.verdict = Some(e.verdict().to_owned());
        report.verdict_text = Some(e.verdict_text());
        report.tester = Some(e.tester.clone());
    }
    report.frozen_tag = ev.as_ref().and_then(|e| e.frozen_tag.clone());
    report.freeze_line = ev.map(|e| e.freeze_line().1);
    check_history(dir, &mut report);
    check_report(dir, &mut report);
    Ok(report)
}

/// Every capture and screenshot `evidence.json` names must be listed in `SHA256SUMS` (a listed
/// file that is gone is already `missing`): deleting a file together with its manifest line
/// must not verify (RIGEL-AUDIT-024).
fn check_referenced(ev: &Evidence, listed: &BTreeMap<String, String>, report: &mut VerifyReport) {
    let named = ev.steps.iter().flat_map(|s| {
        s.captures
            .iter()
            .chain(s.manual.as_ref().and_then(|m| m.screenshot.as_ref()))
    });
    let mut seen = BTreeSet::new();
    for rel in named {
        if !listed.contains_key(rel) && seen.insert(rel.as_str()) {
            report.missing.push(format!(
                "{rel} (named in {EVIDENCE_FILE}, not listed in {SUMS_FILE})"
            ));
        }
    }
}

/// `report.html` must be what this Rigel renders from `evidence.json`, so the page a reviewer
/// reads cannot be edited apart from the record (RIGEL-AUDIT-006). Folders written by another
/// Rigel version are not re-rendered (the page's layout may differ), but their report must
/// still carry the SHA-256 of this `evidence.json` (RIGEL-AUDIT-024).
fn check_report(dir: &Path, report: &mut VerifyReport) {
    let (Ok(json), Ok(html)) = (
        std::fs::read(dir.join(EVIDENCE_FILE)),
        std::fs::read(dir.join(REPORT_FILE)),
    ) else {
        return;
    };
    let Ok(ev) = serde_json::from_slice::<Evidence>(&json) else {
        return;
    };
    let sha = hex(&Sha256::digest(&json));
    if ev.tool_version != env!("CARGO_PKG_VERSION") {
        if !String::from_utf8_lossy(&html).contains(&sha) {
            report.chain.push(format!(
                "{REPORT_FILE} does not carry the SHA-256 of {EVIDENCE_FILE} (not the report of this record)"
            ));
        }
        return;
    }
    let want = crate::protocol_report::render(&ev, &sha);
    if want.as_bytes() != html.as_slice() {
        report.chain.push(format!(
            "{REPORT_FILE} is not the report of {EVIDENCE_FILE} (edited apart from the record)"
        ));
    }
}

/// Log lines (`what`) that change a sealed folder through the history: a manual-step
/// signature and an added report (ADR 0045).
const CHANGE_KINDS: [&str; 2] = ["sign-step", "report"];

/// The `what` of a log line when it is a change ([`CHANGE_KINDS`]).
fn change_kind(line: &str) -> Option<&'static str> {
    let e: Value = serde_json::from_str(line).ok()?;
    let what = e["what"].as_str()?;
    CHANGE_KINDS.into_iter().find(|k| *k == what)
}

/// A change line of the log: (log before it, replaced fingerprint, kind, signed step, line).
type Change = (String, Option<String>, &'static str, Option<String>, Value);

/// Replay the change history (RIGEL-AUDIT-006, ADR 0045): each `sign-step` or `report` log line
/// names the fingerprint it replaced, and `history/NNN-SHA256SUMS` and
/// `history/NNN-evidence.json` hold what the folder was before that change. Every replaced
/// manifest must hash to the logged fingerprint and still match the files that never change
/// (captures, screenshots, earlier reports, the log up to that line, the replaced record).
/// Each signature may change only its own manual step, and its line's `who`, `at` and
/// `detail` must match the manual record it wrote (RIGEL-AUDIT-076); a report may only add its
/// own PDF and never changes `evidence.json`. Sets `signatures`, `reports`, `run_fingerprint`
/// and `chain`.
fn check_history(dir: &Path, report: &mut VerifyReport) {
    let log = match std::fs::read_to_string(dir.join(LOG_FILE)) {
        Ok(l) => l,
        // A missing log is already reported as a missing core file.
        Err(_) => return,
    };
    let mut prefix = String::new();
    let mut changes: Vec<Change> = Vec::new();
    for line in log.lines() {
        if let Some(kind) = change_kind(line) {
            let e: Value = serde_json::from_str(line).unwrap_or_default();
            changes.push((
                prefix.clone(),
                e["prev_fingerprint"].as_str().map(str::to_owned),
                kind,
                e["step"].as_str().map(str::to_owned),
                e,
            ));
        }
        prefix.push_str(line);
        prefix.push('\n');
    }
    report.signatures = changes.iter().filter(|c| c.2 == "sign-step").count();
    report.reports = changes.iter().filter(|c| c.2 == "report").count();
    // A change appends its line and re-seals, so a changed folder ends with its latest change:
    // anything after it is covered only by the regenerable SHA256SUMS.
    if !changes.is_empty() {
        let after_last = log
            .lines()
            .rev()
            .take_while(|l| change_kind(l).is_none())
            .filter(|l| !l.trim().is_empty())
            .count();
        if after_last > 0 {
            report.chain.push(format!(
                "{after_last} line(s) in {LOG_FILE} come after the latest signature or report; \
                 only a signature or a report appends to a changed record"
            ));
        }
    }
    if changes.is_empty() {
        report.run_fingerprint = Some(report.fingerprint.clone());
        return;
    }
    let legacy = changes
        .iter()
        .filter(|(_, fp, kind, step, _)| fp.is_none() || (*kind == "sign-step" && step.is_none()))
        .count();
    if legacy > 0 {
        // Signed before the history existed: nothing to replay. A folder that mixes both
        // kinds, has a history folder, or was written by a Rigel that keeps the history
        // cannot have such lines, so they are a downgrade, not an old folder.
        let version = std::fs::read(dir.join(EVIDENCE_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice::<Evidence>(&b).ok())
            .map(|e| e.tool_version);
        if legacy < changes.len()
            || dir.join(HISTORY_DIR).exists()
            || version.as_deref() == Some(env!("CARGO_PKG_VERSION"))
        {
            report.chain.push(format!(
                "{legacy} sign-step line(s) in {LOG_FILE} have no history link, but this \
                 folder keeps a signature history"
            ));
        }
        return;
    }
    let sha = |b: &[u8]| hex(&Sha256::digest(b));
    let mut records: Vec<Vec<u8>> = Vec::with_capacity(changes.len() + 1);
    let mut replaced: Vec<Vec<u8>> = Vec::with_capacity(changes.len());
    for (n, (log_before, fp, kind, _, _)) in changes.iter().enumerate() {
        let what = if *kind == "report" {
            "report"
        } else {
            "signature"
        };
        let fp = fp.as_deref().unwrap_or_default();
        let sums_rel = format!("{HISTORY_DIR}/{n:03}-{SUMS_FILE}");
        let ev_rel = format!("{HISTORY_DIR}/{n:03}-{EVIDENCE_FILE}");
        let (Ok(sums), Ok(ev)) = (
            std::fs::read(dir.join(&sums_rel)),
            std::fs::read(dir.join(&ev_rel)),
        ) else {
            report.chain.push(format!(
                "{what} {}: {sums_rel} or {ev_rel} is missing",
                n + 1
            ));
            return;
        };
        if sha(&sums) != fp {
            report.chain.push(format!(
                "{what} {}: {sums_rel} is not the manifest the log says it replaced",
                n + 1
            ));
        }
        for line in String::from_utf8_lossy(&sums).lines() {
            let Some((want, rel)) = line.split_once("  ") else {
                report.chain.push(format!("{sums_rel}: malformed line"));
                continue;
            };
            let have = match rel {
                EVIDENCE_FILE => Some(sha(&ev)),
                LOG_FILE => Some(sha(log_before.as_bytes())),
                // Re-rendered from evidence.json by every signature.
                REPORT_FILE => continue,
                _ if rel.split('/').any(|c| c == ".." || c.is_empty()) => None,
                _ => std::fs::read(dir.join(rel)).ok().map(|b| sha(&b)),
            };
            if have.as_deref() != Some(want) {
                report.chain.push(format!(
                    "{what} {}: {rel} differs from the {sums_rel} it replaced",
                    n + 1
                ));
            }
        }
        if n == 0 {
            report.run_fingerprint = Some(fp.to_owned());
        }
        records.push(ev);
        replaced.push(sums);
    }
    match std::fs::read(dir.join(EVIDENCE_FILE)) {
        Ok(cur) => records.push(cur),
        Err(_) => return,
    }
    for (n, (_, _, kind, step, line)) in changes.iter().enumerate() {
        if *kind == "report" {
            if records[n] != records[n + 1] {
                report.chain.push(format!(
                    "report {}: {EVIDENCE_FILE} changed; a report never changes a result",
                    n + 1
                ));
            }
            if let Err(e) = report_line_ok(dir, line, &replaced[n]) {
                report.chain.push(format!("report {}: {e}", n + 1));
            }
            continue;
        }
        let step = step.as_deref().unwrap_or_default();
        if let Err(e) = only_signed(&records[n], &records[n + 1], step) {
            report
                .chain
                .push(format!("signature {} ({step}): {e}", n + 1));
        }
        if let Err(e) = line_matches_record(line, &records[n + 1], step) {
            report
                .chain
                .push(format!("signature {} ({step}): {e}", n + 1));
        }
    }
}

/// Keys of a `report` log line ([`add_report`]).
const REPORT_KEYS: [&str; 10] = [
    "at",
    "what",
    "prev_fingerprint",
    "template",
    "template_sha256",
    "assets",
    "rigel_version",
    "output",
    "output_sha256",
    "pdfa",
];

/// Whether `name` can be a report's file name: `report*.pdf` at the top of the folder.
fn report_name_ok(name: &str) -> bool {
    name.starts_with("report")
        && name.ends_with(".pdf")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A `report` line has exactly the keys [`add_report`] writes, names a `report*.pdf` that the
/// manifest it replaced did not list (a report only adds), and that file's hash.
fn report_line_ok(dir: &Path, line: &Value, replaced_sums: &[u8]) -> Result<(), String> {
    let keys_ok = line.as_object().is_some_and(|o| {
        o.len() == REPORT_KEYS.len() && REPORT_KEYS.iter().all(|k| o.contains_key(*k))
    });
    if !keys_ok {
        return Err(format!(
            "the {LOG_FILE} line has keys other than the ones a report writes"
        ));
    }
    let out = line["output"].as_str().unwrap_or_default();
    if !report_name_ok(out) {
        return Err(format!("`{out}` is not a report file name"));
    }
    let listed_before = String::from_utf8_lossy(replaced_sums)
        .lines()
        .any(|l| l.split_once("  ").is_some_and(|(_, rel)| rel == out));
    if listed_before {
        return Err(format!(
            "{out} existed before the report: a report only adds files"
        ));
    }
    let have = std::fs::read(dir.join(out))
        .map(|b| hex(&Sha256::digest(&b)))
        .map_err(|e| format!("{out}: {e}"))?;
    if line["output_sha256"].as_str() != Some(have.as_str()) {
        return Err(format!("{out} is not the file the {LOG_FILE} line records"));
    }
    Ok(())
}

/// The sign-step log line must say what the record it produced says: `who` is the manual
/// record's tester, `at` its time, and `detail` the `<step> = <verdict>[, <screenshot>]` that
/// [`sign_step`] writes (RIGEL-AUDIT-076). The latest line is otherwise covered only by the
/// current `SHA256SUMS`, which anyone with write access can regenerate; this ties it to the
/// manual record, which the history and [`only_signed`] already check.
fn line_matches_record(line: &Value, after: &[u8], step: &str) -> Result<(), String> {
    let after: Evidence =
        serde_json::from_slice(after).map_err(|e| format!("the next record: {e}"))?;
    let m = after
        .steps
        .iter()
        .find(|s| s.path == step)
        .and_then(|s| s.manual.as_ref())
        .ok_or("the step has no manual record")?;
    let verdict = match m.result {
        ManualResult::Pass => "pass",
        ManualResult::Fail => "fail",
    };
    let detail = format!(
        "{step} = {verdict}{}",
        m.screenshot
            .as_deref()
            .map_or(String::new(), |s| format!(", {s}"))
    );
    // Exactly the keys `sign_step` writes: an added key would be covered only by the
    // regenerable SHA256SUMS on the latest line.
    const KEYS: [&str; 6] = ["at", "who", "what", "step", "prev_fingerprint", "detail"];
    let keys_ok = line
        .as_object()
        .is_some_and(|o| o.len() == KEYS.len() && KEYS.iter().all(|k| o.contains_key(*k)));
    if !keys_ok {
        return Err(format!(
            "the {LOG_FILE} line has keys other than the ones a signature writes"
        ));
    }
    for (field, want) in [
        ("who", m.tester.as_str()),
        ("at", m.at.as_str()),
        ("detail", detail.as_str()),
    ] {
        if line[field].as_str() != Some(want) {
            return Err(format!(
                "the {LOG_FILE} line's `{field}` does not match the signed record"
            ));
        }
    }
    Ok(())
}

/// `after` must be `before` with only the manual step `step` signed (its result, `actual` and
/// manual record set) and the derived deviations and traceability recomputed.
fn only_signed(before: &[u8], after: &[u8], step: &str) -> Result<(), String> {
    let before: Evidence =
        serde_json::from_slice(before).map_err(|e| format!("the replaced record: {e}"))?;
    let after_ev: Evidence =
        serde_json::from_slice(after).map_err(|e| format!("the next record: {e}"))?;
    let idx = before
        .steps
        .iter()
        .position(|s| s.path == step)
        .ok_or("the step is not in the replaced record")?;
    let (old, new) = (&before.steps[idx], after_ev.steps.get(idx));
    let Some(new) = new.filter(|n| n.path == step) else {
        return Err("the steps were reordered".to_owned());
    };
    let Some(m) = new.manual.as_ref() else {
        return Err("the step has no manual record".to_owned());
    };
    if !old.is_manual() || old.manual.is_some() {
        return Err("the step was not an unsigned manual step".to_owned());
    }
    let mut expected = before.clone();
    let s = &mut expected.steps[idx];
    s.result = match m.result {
        ManualResult::Pass => StepResult::Pass,
        ManualResult::Fail => StepResult::Fail,
    };
    s.actual = new.actual.clone();
    s.manual = Some(m.clone());
    expected.refresh();
    let after_v: Value = serde_json::from_slice(after).map_err(|e| e.to_string())?;
    if serde_json::to_value(&expected).map_err(|e| e.to_string())? != after_v {
        return Err("the signature changed more than this manual step".to_owned());
    }
    Ok(())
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

/// An exclusive lock on an evidence folder, removed on drop.
struct DirLock(PathBuf);

impl DirLock {
    fn take(dir: &Path) -> Result<Self, String> {
        let p = dir.join(LOCK_FILE);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&p)
        {
            Ok(_) => Ok(Self(p)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
                "another change to this evidence folder is in progress ({} exists); if no \
                 other sign-step is running, delete that file and try again",
                p.display()
            )),
            Err(e) => Err(io_err(&p, e)),
        }
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Removes a half-written file unless disarmed.
struct Cleanup(Vec<PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for p in self.0.drain(..) {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Lock the evidence folder `dir` and check it verifies; returns the lock and `evidence.json`.
/// Every change after the run starts here.
fn lock_verified(dir: &Path) -> Result<(DirLock, String), String> {
    let lock = DirLock::take(dir)?;
    let report = verify(dir)?;
    if !report.ok() {
        return Err(format!(
            "the evidence folder fails verification, refusing to change it:\n{}",
            report.to_text()
        ));
    }
    let ev_path = dir.join(EVIDENCE_FILE);
    let text = std::fs::read_to_string(&ev_path).map_err(|e| io_err(&ev_path, e))?;
    Ok((lock, text))
}

/// Copy the current `SHA256SUMS` and `evidence.json` (`text`) into `history/NNN-*` before a
/// change, NNN counting the earlier changes. Returns the fingerprint replaced and NNN; the
/// copies are removed again (through `cleanup`) if the change does not complete.
fn keep_history(dir: &Path, text: &str, cleanup: &mut Cleanup) -> Result<(String, usize), String> {
    let prev_sums_path = dir.join(SUMS_FILE);
    let prev_sums = std::fs::read(&prev_sums_path).map_err(|e| io_err(&prev_sums_path, e))?;
    let prev_fingerprint = hex(&Sha256::digest(&prev_sums));
    let log = std::fs::read_to_string(dir.join(LOG_FILE)).unwrap_or_default();
    let before = log.lines().filter(|l| change_kind(l).is_some()).count();
    let history = dir.join(HISTORY_DIR);
    match std::fs::symlink_metadata(&history) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
            return Err(format!(
                "{HISTORY_DIR}/ in the evidence folder is not a plain folder"
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&history).map_err(|e| io_err(&history, e))?;
        }
        Err(e) => return Err(io_err(&history, e)),
    }
    for (name, bytes) in [
        (SUMS_FILE, prev_sums.as_slice()),
        (EVIDENCE_FILE, text.as_bytes()),
    ] {
        let p = history.join(format!("{before:03}-{name}"));
        if p.exists() {
            return Err(format!(
                "{} already exists in the evidence folder",
                p.display()
            ));
        }
        write_atomic(&p, bytes)?;
        cleanup.0.push(p);
    }
    Ok((prev_fingerprint, before))
}

/// Record the result of a manual step in the evidence folder `dir`.
///
/// Takes an exclusive lock (`.lock`) around verify, read and write, so two signatures never
/// overwrite each other. Refuses a folder that fails [`verify`], a step that is not manual or
/// does not exist, and a step that already has a record. Writes `evidence.json` and
/// `report.html`, appends to `log.jsonl`, and rewrites `SHA256SUMS` last. Blocking: call it
/// from `spawn_blocking` in async code.
pub fn sign_step(dir: &Path, o: SignOptions) -> Result<Evidence, String> {
    if o.tester.trim().is_empty() {
        return Err("a tester name is required".to_owned());
    }
    let (_lock, text) = lock_verified(dir)?;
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
    // The screenshot goes to a temp name first and takes its final name last.
    let mut staged: Option<(PathBuf, PathBuf, String)> = None;
    let mut cleanup = Cleanup(Vec::new());
    if let Some(src) = &o.screenshot {
        let ext: String = src
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or_else(|| "bin".to_owned());
        let rel = format!("screenshots/{:02}-{}.{ext}", idx + 1, slug(&o.step));
        let shots = dir.join("screenshots");
        match std::fs::symlink_metadata(&shots) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                return Err("screenshots/ in the evidence folder is not a plain folder".to_owned());
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&shots).map_err(|e| io_err(&shots, e))?;
            }
            Err(e) => return Err(io_err(&shots, e)),
        }
        let fin = dir.join(&rel);
        if fin.exists() {
            return Err(format!("{rel} already exists in the evidence folder"));
        }
        let tmp = dir.join(format!("screenshots/.{:02}-{}.tmp", idx + 1, slug(&o.step)));
        let mut input = std::fs::File::open(src).map_err(|e| io_err(src, e))?;
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| io_err(&tmp, e))?;
        cleanup.0.push(tmp.clone());
        let copied = std::io::copy(&mut (&mut input).take(SCREENSHOT_CAP + 1), &mut out)
            .map_err(|e| io_err(&tmp, e))?;
        if copied > SCREENSHOT_CAP {
            return Err(format!(
                "{}: the screenshot must be at most {} MiB",
                src.display(),
                SCREENSHOT_CAP / (1024 * 1024)
            ));
        }
        drop(out);
        staged = Some((tmp, fin, rel));
    }
    let screenshot = staged.as_ref().map(|(_, _, rel)| rel.clone());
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
    // Keep what this signature replaces, so the run-time fingerprint stays provable.
    let (prev_fingerprint, _) = keep_history(dir, &text, &mut cleanup)?;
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
    write_state(dir, &ev)?;
    if let Some((tmp, fin, _)) = &staged {
        std::fs::rename(tmp, fin).map_err(|e| io_err(fin, e))?;
        cleanup.0.retain(|p| p != tmp);
    }
    append_log(
        dir,
        &json!({
            "at": at,
            "who": tester,
            "what": "sign-step",
            "step": o.step,
            "prev_fingerprint": prev_fingerprint,
            "detail": format!(
                "{} = {verdict}{}",
                o.step,
                screenshot.map_or(String::new(), |s| format!(", {s}"))
            ),
        }),
    )?;
    write_sums(dir)?;
    cleanup.0.clear();
    Ok(ev)
}

// ---------------------------------------------------------------------------------------
// Add a PDF report (ADR 0045)

/// What [`add_report`] renders.
#[derive(Debug, Clone, Default)]
pub struct ReportOptions {
    /// A Typst template (`reports/*.typ` of the project); `None` for the built-in one.
    pub template: Option<PathBuf>,
    /// Write PDF/A-2b.
    pub pdfa: bool,
}

/// What [`add_report`] added to the folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportOutcome {
    /// The PDF's name inside the folder (`report.pdf`, `report-<template>.pdf`, ...).
    pub output: String,
    /// SHA-256 of the PDF.
    pub sha256: String,
    /// The template as recorded in the log (`builtin:default` or `reports/<name>.typ`).
    pub template: String,
    /// SHA-256 of the template.
    pub template_sha256: String,
    /// PDF/A-2b.
    pub pdfa: bool,
    /// Typst warnings.
    pub warnings: Vec<String>,
    /// The folder's fingerprint after the report (SHA-256 of `SHA256SUMS`).
    pub fingerprint: String,
}

/// `report` or `report-<template stem>`, file-name safe.
fn report_base(template: Option<&Path>) -> String {
    let Some(stem) = template.and_then(|t| t.file_stem()) else {
        return "report".to_owned();
    };
    let clean: String = stem
        .to_string_lossy()
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("report-{clean}")
}

/// Render a PDF report of the evidence folder `dir` and add it to the folder, provably.
///
/// Like [`sign_step`]: takes the folder's lock, refuses a folder that fails [`verify`], keeps
/// the current `SHA256SUMS` and `evidence.json` in `history/`, writes the PDF (a new file:
/// `report.pdf`, `report-<template>.pdf`, or with `-NNN` when that name is taken), appends a
/// `report` line to `log.jsonl` (template and its hash, the template-folder files it read,
/// Rigel version, output and its hash) and rewrites `SHA256SUMS` last. It never changes
/// `evidence.json`, so no result can change. Blocking and CPU-heavy: call it from
/// `spawn_blocking` in async code.
pub fn add_report(dir: &Path, o: ReportOptions) -> Result<ReportOutcome, String> {
    let (_lock, text) = lock_verified(dir)?;
    let log = std::fs::read_to_string(dir.join(LOG_FILE)).unwrap_or_default();
    let legacy = log.lines().any(|l| {
        change_kind(l).is_some()
            && serde_json::from_str::<Value>(l).is_ok_and(|e| e["prev_fingerprint"].is_null())
    });
    if legacy {
        return Err(
            "this folder was signed before Rigel kept a change history; a report cannot be \
             added provably"
                .to_owned(),
        );
    }
    let changes = log.lines().filter(|l| change_kind(l).is_some()).count();
    let base = report_base(o.template.as_deref());
    let mut output = format!("{base}.pdf");
    if std::fs::symlink_metadata(dir.join(&output)).is_ok() {
        output = format!("{base}-{changes:03}.pdf");
    }
    if std::fs::symlink_metadata(dir.join(&output)).is_ok() {
        return Err(format!(
            "{output} already exists in the evidence folder; a report never replaces a file"
        ));
    }
    let r = crate::report_pdf::render(dir, o.template.as_deref(), o.pdfa)?;
    let sha256 = hex(&Sha256::digest(&r.pdf));
    let mut cleanup = Cleanup(Vec::new());
    let (prev_fingerprint, _) = keep_history(dir, &text, &mut cleanup)?;
    let out_path = dir.join(&output);
    write_atomic(&out_path, &r.pdf)?;
    cleanup.0.push(out_path);
    append_log(
        dir,
        &json!({
            "at": utc_rfc3339(SystemTime::now()),
            "what": "report",
            "prev_fingerprint": prev_fingerprint,
            "template": r.template,
            "template_sha256": r.template_sha256,
            "assets": r.assets.iter().map(|(p, h)| json!({"path": p, "sha256": h})).collect::<Vec<_>>(),
            "rigel_version": env!("CARGO_PKG_VERSION"),
            "output": output,
            "output_sha256": sha256,
            "pdfa": o.pdfa,
        }),
    )?;
    write_sums(dir)?;
    cleanup.0.clear();
    Ok(ReportOutcome {
        output,
        sha256,
        template: r.template,
        template_sha256: r.template_sha256,
        pdfa: o.pdfa,
        warnings: r.warnings,
        fingerprint: fingerprint(dir)?,
    })
}

// ---------------------------------------------------------------------------------------
// Small helpers

fn is_false(b: &bool) -> bool {
    !*b
}

/// `v` with every string (keys included) masked with `secrets`.
fn mask_json(v: &Value, secrets: &[String]) -> Value {
    match v {
        Value::String(s) => Value::String(mask_text(s, secrets)),
        Value::Array(a) => Value::Array(a.iter().map(|x| mask_json(x, secrets)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (mask_text(k, secrets), mask_json(x, secrets)))
                .collect(),
        ),
        other => other.clone(),
    }
}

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

/// `Frozen protocol: x` -> `frozen protocol: x` (the verify output is lower-case).
fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_lowercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_records_the_key_identity_not_the_key() {
        let result: RequestResult = serde_json::from_value(serde_json::json!({
            "iteration": 0, "path": "a.req.toml", "name": "a", "method": "GET",
            "url": "https://api.test/a", "status": 200, "status_text": "OK", "time_ms": 1,
            "size": 0,
            "steps": [{
                "kind": "auth", "name": "oauth2_token", "target": "app-1", "at_ms": 0,
                "duration_ms": 0, "ok": true,
                "outcome": "key x5t#S256:abc; scope https://graph.example/.default"
            }]
        }))
        .unwrap();
        let sink = CaptureSink {
            seen: Mutex::new(BTreeSet::new()),
            caps: Mutex::new(Vec::new()),
        };
        sink.record(&result, None, &[]);
        let caps = sink.caps.lock().unwrap();
        let v = caps[0].to_json("a", &[]);
        assert_eq!(v["auth"][0]["client_id"], "app-1");
        assert_eq!(v["auth"][0]["key_thumbprint"], "x5t#S256:abc");
        assert_eq!(v["auth"][0]["scope"], "https://graph.example/.default");
    }

    #[test]
    fn traceability_and_report_order_by_phase() {
        let step = |path: &str, phase: Option<&str>| {
            let mut v = serde_json::json!({
                "path": path, "name": path, "kind": "http", "verifies": ["REQ-001"],
                "result": "pass", "actual": "ok"
            });
            if let Some(p) = phase {
                v["phase"] = p.into();
            }
            v
        };
        let mut ev: Evidence = serde_json::from_value(serde_json::json!({
            "schema": 1, "protocol": "p", "commit": null, "clean_tree": true, "dry_run": false,
            "environment": null, "tester": "t", "started": "s", "ended": "e",
            "tool_version": "v",
            "requirements": [{"id": "REQ-001", "text": "r", "risk": "low"}],
            "steps": [step("c.req.toml", Some("PQ")), step("n.req.toml", None),
                      step("a.req.toml", Some("IQ")), step("b.req.toml", Some("OQ"))],
            "deviations": [], "traceability": []
        }))
        .unwrap();
        ev.refresh();
        let row = &ev.traceability[0];
        assert_eq!(
            row.tests,
            ["a.req.toml", "b.req.toml", "c.req.toml", "n.req.toml"]
        );
        assert_eq!(row.phases, ["IQ", "OQ", "PQ", ""]);
        let html = crate::protocol_report::render(&ev, "x");
        let at = |n: &str| html.find(&format!("[{n}]")).unwrap_or(usize::MAX);
        assert!(at("IQ") < at("OQ") && at("OQ") < at("PQ"));
        let pos = |n: &str| {
            html.rfind(&format!("<br><span class=\"mono\">{n}</span>"))
                .unwrap()
        };
        assert!(pos("a.req.toml") < pos("b.req.toml"));
        assert!(pos("b.req.toml") < pos("c.req.toml"));
        assert!(pos("c.req.toml") < pos("n.req.toml"));
    }

    /// RIGEL-AUDIT-026: untested requirements and `--folder` runs are never a pass.
    #[test]
    fn verdict_is_incomplete_for_untested_or_partial_runs() {
        let mut ev: Evidence = serde_json::from_value(serde_json::json!({
            "schema": 1, "protocol": "p", "commit": null, "clean_tree": true, "dry_run": false,
            "environment": null, "tester": "t", "started": "s", "ended": "e",
            "tool_version": "v",
            "requirements": [{"id": "REQ-001", "text": "r", "risk": "low"},
                             {"id": "REQ-002", "text": "r", "risk": "low"}],
            "steps": [{"path": "a.req.toml", "name": "a", "kind": "http",
                       "verifies": ["REQ-001"], "result": "pass", "actual": "ok"}],
            "deviations": [], "traceability": []
        }))
        .unwrap();
        ev.refresh();
        assert_eq!(ev.untested(), ["REQ-002"]);
        assert_eq!(ev.verdict(), "incomplete");
        assert!(ev.verdict_text().contains("REQ-002"));
        ev.requirements.pop();
        ev.refresh();
        assert_eq!(ev.verdict(), "pass");
        assert_eq!(ev.verdict_text(), "NO DEVIATIONS");
        ev.scope = Some("a".into());
        assert_eq!(ev.verdict(), "incomplete");
        assert!(ev.verdict_text().contains("partial run"));
        // Old evidence without the field still reads, as a whole-protocol run.
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["scope"], "a");
        ev.scope = None;
        assert!(serde_json::to_value(&ev).unwrap().get("scope").is_none());
    }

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
    fn origins_drop_paths_and_user_info() {
        assert_eq!(
            origin("HTTPS://u:p@api.example.com:8443/x?y=1").as_deref(),
            Some("https://api.example.com:8443")
        );
        assert_eq!(
            origin("http://127.0.0.1:4010").as_deref(),
            Some("http://127.0.0.1:4010")
        );
        assert_eq!(
            origin("sqlite:///tmp/a.db?mode=ro").as_deref(),
            Some("sqlite:///tmp/a.db")
        );
        assert_eq!(origin("").as_deref(), None);
    }

    #[test]
    fn folder_scope() {
        assert!(in_scope("a/b.req.toml", Some("a")));
        assert!(in_scope("a", Some("a/")));
        assert!(!in_scope("ab/c", Some("a")));
        assert!(in_scope("x", None));
    }
}
