//! Running one claimed job in isolation: its own temp directory, HTTP client and cookie jar,
//! governed by policy, with every secret value redacted from what leaves the runner.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rigel_engine::single::{SendGuard, Trust};
use rigel_engine::{HttpClient, RunOptions, Runner};
use rigel_model::{Collection, Environment, ProxyMode};
use rigel_policy::{Level, Location, Policy, PolicyGuard, RequestFacts, RunContext, Severity};
use rigel_script::{Engines, Limits, TestStatus, VarMap};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use crate::report;

/// A job as claimed from the server.
#[derive(Deserialize)]
pub struct Job {
    /// Job id.
    pub id: uuid::Uuid,
    /// Attempt number.
    pub attempt: i32,
    /// Snapshot hash.
    pub snapshot: String,
    /// Environment name.
    #[serde(default)]
    pub environment: Option<String>,
    /// Submitter's options.
    #[serde(default)]
    pub options: Value,
    /// Secret values, valid for this job only.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    /// Seconds the attempt may run.
    pub deadline_secs: u64,
    /// Workspace marked trusted for scripts on runners.
    #[serde(default)]
    pub trusted: bool,
    /// Label used for the policy location `runner:<label>`.
    pub location_label: String,
    /// Org policy TOML.
    #[serde(default)]
    pub policy_toml: String,
}

/// An uploaded file.
#[derive(Serialize)]
pub struct ArtifactOut {
    /// File name.
    pub name: String,
    /// `json`, `junit`, `html`, `log`.
    pub kind: String,
    /// Base64 content.
    pub data_b64: String,
}

/// What to report back.
pub struct Outcome {
    /// `succeeded`, `failed`, `error` or `cancelled`.
    pub outcome: &'static str,
    /// Failure reason.
    pub error: Option<String>,
    /// Failure class.
    pub error_kind: Option<String>,
    /// Run summary.
    pub summary: Option<Value>,
    /// Reports.
    pub artifacts: Vec<ArtifactOut>,
}

impl Outcome {
    fn failed(kind: &str, msg: impl Into<String>) -> Self {
        Outcome {
            outcome: "failed",
            error: Some(msg.into()),
            error_kind: Some(kind.into()),
            summary: None,
            artifacts: vec![],
        }
    }
}

/// Runner-local settings that apply to every job.
#[derive(Clone, Default)]
pub struct ExecConfig {
    /// Policy files merged with the org policy (they can only restrict further).
    pub policy_files: Vec<PathBuf>,
    /// Parent directory for per-job temp dirs (default: the system temp dir).
    pub work_dir: Option<PathBuf>,
}

/// Replace every secret value in `s`, raw or encoded (JSON, percent, HTML/XML:
/// the forms every masker shares), with `***`.
pub fn redact(s: &str, secrets: &[&str]) -> String {
    redact_forms(s, &forms_of(secrets))
}

/// Every encoded form of every non-empty secret, longest first.
fn forms_of(secrets: &[&str]) -> Vec<String> {
    let mut forms: Vec<String> = secrets
        .iter()
        .filter(|v| !v.is_empty())
        .flat_map(|v| rigel_engine::run_store::responses::secret_forms(v))
        .collect();
    forms.sort_by_key(|v| std::cmp::Reverse(v.len()));
    forms.dedup();
    forms
}

/// Replace each of `forms` (from [`forms_of`]) in `s` with `***`.
fn redact_forms(s: &str, forms: &[String]) -> String {
    let mut out = s.to_string();
    for v in forms {
        if out.contains(v.as_str()) {
            out = out.replace(v.as_str(), "***");
        }
    }
    out
}

fn safe_rel(p: &str) -> bool {
    !p.is_empty()
        && !p.starts_with('/')
        && !p.contains('\\')
        && !p.contains('\0')
        && p.chars().nth(1) != Some(':')
        && p.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
}

/// Unpack a snapshot bundle into `root`, refusing paths that could escape it.
pub fn write_bundle(root: &Path, bytes: &[u8]) -> Result<()> {
    #[derive(Deserialize)]
    struct Bundle {
        files: BTreeMap<String, String>,
    }
    let b: Bundle = serde_json::from_slice(bytes).context("snapshot is not a valid bundle")?;
    for (p, content) in &b.files {
        if !safe_rel(p) {
            bail!("unsafe path in snapshot: {p:?}");
        }
        let dest = root.join(p);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, content)?;
    }
    Ok(())
}

fn substitute(text: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = text.to_owned();
    for _ in 0..5 {
        if !out.contains("{{") {
            break;
        }
        let mut next = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(i) = rest.find("{{") {
            next.push_str(&rest[..i]);
            let tail = &rest[i + 2..];
            match tail.find("}}") {
                Some(j) => {
                    let key = tail[..j].trim();
                    match vars.get(key) {
                        Some(v) => next.push_str(v),
                        None => {
                            next.push_str("{{");
                            next.push_str(&tail[..j]);
                            next.push_str("}}");
                        }
                    }
                    rest = &tail[j + 2..];
                }
                None => {
                    next.push_str(&rest[i..]);
                    rest = "";
                }
            }
        }
        next.push_str(rest);
        if next == out {
            break;
        }
        out = next;
    }
    out
}

/// What the run would send, for the policy pre-flight.
fn facts(
    c: &Collection,
    env: Option<&Environment>,
    extra: &BTreeMap<String, String>,
) -> Vec<RequestFacts> {
    let mut vars = BTreeMap::new();
    if let Some(e) = env {
        for v in e.variables.iter().filter(|v| v.enabled && !v.secret) {
            vars.insert(v.key.clone(), v.value.clone());
        }
    }
    vars.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
    let coll_proxy = c
        .meta
        .network
        .as_ref()
        .is_some_and(|n| n.proxy.mode == ProxyMode::Custom);
    c.flatten()
        .into_iter()
        .map(|(anc, item)| {
            let r = &item.request;
            let auth = Collection::effective_auth(&anc, r);
            RequestFacts {
                name: item.path.clone(),
                method: r.method.clone(),
                url: substitute(&r.url, &vars),
                timeout_ms: r.settings.timeout_ms,
                verify_tls: r.settings.verify_tls,
                request_proxy: coll_proxy
                    || r.settings
                        .network
                        .as_ref()
                        .is_some_and(|n| n.proxy.mode == ProxyMode::Custom),
                has_auth: !matches!(auth, rigel_model::Auth::None | rigel_model::Auth::Inherit),
                content: rigel_policy::content_of(r, &vars),
            }
        })
        .collect()
}

fn load_policy(cfg: &ExecConfig, org_toml: &str) -> Result<Option<Arc<Policy>>> {
    let mut parts = Vec::new();
    for f in &cfg.policy_files {
        parts.push(rigel_policy::load_file(f, Level::Org)?);
    }
    if !org_toml.trim().is_empty() {
        parts.push(Policy::parse(org_toml, Level::Org).context("org policy")?);
    }
    let merged = Policy::merge(parts);
    Ok((!merged.is_empty()).then(|| Arc::new(merged)))
}

fn opt_u64(o: &Value, k: &str) -> Option<u64> {
    o.get(k).and_then(Value::as_u64)
}

/// Run `job` on `bundle`. Progress lines go to `lines`; setting `cancel` stops the run
/// after the current request. Never panics on hostile input: every failure becomes an
/// [`Outcome`].
pub async fn execute(
    job: &Job,
    bundle: &[u8],
    cfg: &ExecConfig,
    lines: UnboundedSender<String>,
    cancel: Arc<AtomicBool>,
) -> Outcome {
    let secret_values: Vec<String> = job.secrets.values().cloned().collect();
    let say = {
        let lines = lines.clone();
        let refs: Vec<&str> = secret_values.iter().map(String::as_str).collect();
        let forms = forms_of(&refs);
        move |s: String| {
            let _ = lines.send(redact_forms(&s, &forms));
        }
    };

    // Per-job scratch space, removed on drop; nothing is shared between jobs.
    let tmp = match cfg.work_dir.as_ref() {
        Some(d) => tempfile::Builder::new().prefix("rigel-job-").tempdir_in(d),
        None => tempfile::Builder::new().prefix("rigel-job-").tempdir(),
    };
    let tmp = match tmp {
        Ok(t) => t,
        Err(e) => {
            return Outcome {
                outcome: "error",
                error: Some(format!("cannot create work dir: {e}")),
                error_kind: Some("infrastructure".into()),
                summary: None,
                artifacts: vec![],
            };
        }
    };
    let root = tmp.path().to_path_buf();
    if let Err(e) = write_bundle(&root, bundle) {
        return Outcome::failed("snapshot", format!("{e:#}"));
    }
    let collection = match rigel_model::fs::load_collection(&root) {
        Ok(c) => c,
        Err(e) => return Outcome::failed("snapshot", format!("cannot load collection: {e}")),
    };
    let environment = match &job.environment {
        None => None,
        Some(name) => match collection.environment(name) {
            Some(e) => Some(e.clone()),
            None => {
                return Outcome::failed("config", format!("no environment named {name:?}"));
            }
        },
    };
    let env_name = environment.as_ref().map(|e| e.name.clone());
    let coll_name = collection.meta.name.clone();

    let mut extra: BTreeMap<String, String> = BTreeMap::new();
    if let Some(m) = job.options.get("env_vars").and_then(Value::as_object) {
        for (k, v) in m {
            if let Some(s) = v.as_str() {
                extra.insert(k.clone(), s.to_string());
            }
        }
    }

    // Governance: location, then every request the run may send, before anything is sent.
    let policy = match load_policy(cfg, &job.policy_toml) {
        Ok(p) => p,
        Err(e) => return Outcome::failed("policy", format!("policy cannot be loaded: {e:#}")),
    };
    let mut guard: Option<Arc<PolicyGuard>> = None;
    let mut limits = rigel_policy::Limits::default();
    if let Some(p) = &policy {
        let ctx = RunContext {
            environment: env_name.as_deref(),
            collection: Some(&coll_name),
            location: Location::Runner(job.location_label.clone()),
            requests: facts(&collection, environment.as_ref(), &extra),
        };
        // Nobody can approve a confirmation on a runner: anything short of Allow refuses.
        let findings = p.run_findings(&ctx);
        if !findings.is_empty() {
            let mut msg = String::from("policy refused this run");
            for f in &findings {
                let what = match f.severity {
                    Severity::Deny => "blocked",
                    Severity::Confirm => "needs confirmation (unavailable on a runner)",
                };
                msg.push_str(&format!(
                    "\n  {}{what}: {}",
                    f.request
                        .as_ref()
                        .map(|r| format!("{r}: "))
                        .unwrap_or_default(),
                    f.reason
                ));
            }
            say(msg.clone());
            return Outcome::failed("policy", msg);
        }
        limits = p.limits(env_name.as_deref(), Some(&coll_name));
        guard = Some(Arc::new(PolicyGuard::new(
            p.clone(),
            env_name.clone(),
            Some(coll_name.clone()),
        )));
    }

    let mut overrides = VarMap::new();
    for (k, v) in &extra {
        overrides.insert(k.clone(), v.clone());
    }
    for (k, v) in &job.secrets {
        overrides.insert(k.clone(), v.clone());
    }
    let o = &job.options;
    let opts = RunOptions {
        environment: environment.clone(),
        environment_overrides: overrides,
        iterations: opt_u64(o, "iterations").unwrap_or(0).min(10_000) as u32,
        only: o.get("folder").and_then(Value::as_str).map(str::to_string),
        bail: o.get("bail").and_then(Value::as_bool).unwrap_or(false),
        delay: opt_u64(o, "delay_ms").map(Duration::from_millis),
        seed: opt_u64(o, "seed"),
        script_limits: Limits::default(),
        base_dir: root.clone(),
        allow_outside_files: false,
        interactive: false,
        guard: guard.clone().map(|g| g as Arc<dyn SendGuard>),
        run_id: Some(job.id.simple().to_string()[..8].to_string()),
        cancel: Some(cancel.clone()),
        trust: if job.trusted {
            Trust::Full
        } else {
            Trust::Restricted
        },
        ..RunOptions::default()
    };
    if !job.trusted {
        say("workspace is not trusted for runners: scripts are skipped".into());
    }

    // A fresh client (and so a fresh cookie jar and connection pool) per job.
    let http = HttpClient::new(limits.max_timeout_ms.map(Duration::from_millis));
    if let Some(b) = limits.max_response_bytes {
        http.set_max_response_bytes(b);
    }
    let runner = Runner::new(http, Engines::default());
    say(format!(
        "running {coll_name}{}",
        env_name
            .as_deref()
            .map(|e| format!(" in {e}"))
            .unwrap_or_default()
    ));
    let (summary, runtime) = runner
        .run_full(&collection, &opts, |r| {
            let status = r.status.map_or("-".to_string(), |s| s.to_string());
            say(format!(
                "{} {} {} -> {status} ({} ms){}",
                if r.failed() { "FAIL" } else { "ok  " },
                r.method,
                r.url,
                r.time_ms,
                r.error
                    .as_deref()
                    .map(|e| format!(": {e}"))
                    .unwrap_or_default()
            ));
            for t in &r.tests {
                let tag = match t.status {
                    TestStatus::Passed => "pass",
                    TestStatus::Failed => "FAIL",
                    TestStatus::Skipped => "skip",
                };
                say(format!(
                    "  {tag} {}{}",
                    t.name,
                    t.error
                        .as_deref()
                        .map(|e| format!(": {e}"))
                        .unwrap_or_default()
                ));
            }
        })
        .await;
    for w in &runtime.warnings {
        say(format!("warning: {w}"));
    }
    let denied = guard.as_ref().map(|g| g.denials().len()).unwrap_or(0);
    if denied > 0 {
        say(format!("policy: {denied} send(s) refused"));
    }

    // Redact every secret value (the job's, plus any the engine saw) from what we upload.
    let mut all: Vec<String> = secret_values;
    all.extend(runtime.secrets.iter().cloned());
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let forms = forms_of(&refs);
    let mut report_json = serde_json::to_value(&summary).unwrap_or(Value::Null);
    redact_json(&mut report_json, &forms);
    let mk = |name: &str, kind: &str, text: String| ArtifactOut {
        name: name.into(),
        kind: kind.into(),
        data_b64: b64(redact_forms(&text, &forms).as_bytes()),
    };
    let artifacts = vec![
        mk("report.json", "json", report_json.to_string()),
        mk("junit.xml", "junit", report::junit(&summary)),
        mk("report.html", "html", report::html(&summary)),
    ];
    let ok = summary.success() && denied == 0;
    let mut s = json!({
        "collection": summary.collection,
        "environment": summary.environment,
        "requests": summary.stats.requests,
        "requests_failed": summary.stats.requests_failed,
        "tests_passed": summary.stats.tests_passed,
        "tests_failed": summary.stats.tests_failed,
        "duration_ms": summary.duration_ms,
        "seed": summary.seed,
        "policy_denials": denied,
        "success": ok,
    });
    redact_json(&mut s, &forms);
    Outcome {
        outcome: if summary.cancelled {
            "cancelled"
        } else if ok {
            "succeeded"
        } else {
            "failed"
        },
        error: (!ok && !summary.cancelled).then(|| {
            if denied > 0 {
                format!("policy refused {denied} send(s)")
            } else {
                format!(
                    "{} request(s) and {} test(s) failed",
                    summary.stats.requests_failed, summary.stats.tests_failed
                )
            }
        }),
        error_kind: (denied > 0).then(|| "policy".to_string()),
        summary: Some(s),
        artifacts,
    }
}

fn b64(b: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// Redact `forms` (from [`forms_of`]) in every key and string of `v`.
fn redact_json(v: &mut Value, forms: &[String]) {
    match v {
        Value::String(s) => *s = redact_forms(s, forms),
        Value::Array(a) => a.iter_mut().for_each(|x| redact_json(x, forms)),
        Value::Object(m) => {
            let old = std::mem::take(m);
            for (k, mut x) in old {
                redact_json(&mut x, forms);
                m.insert(redact_forms(&k, forms), x);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_longest_first() {
        assert_eq!(redact("tok=abcdef abc", &["abc", "abcdef"]), "tok=*** ***");
        assert_eq!(redact("nothing", &[""]), "nothing");
    }

    #[test]
    fn bundle_rejects_escapes() {
        let d = tempfile::tempdir().unwrap();
        for bad in ["../x", "/abs", "a/../b", "a\\b", "C:x", ""] {
            let b = json!({"files": {bad: "x"}}).to_string();
            assert!(write_bundle(d.path(), b.as_bytes()).is_err(), "{bad}");
        }
        let ok = json!({"files": {"rigel.toml": "a", "r/q.toml": "b"}}).to_string();
        write_bundle(d.path(), ok.as_bytes()).unwrap();
        assert!(d.path().join("r/q.toml").is_file());
    }
}
