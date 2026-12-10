//! Prove a test can fail: run it once as written (it must pass), then again with one
//! deliberate fault at a time, and report every fault the tests did not notice.
//!
//! Faults (at most [`ProveOptions::max_faults`], in this order):
//!
//! 1. **Altered response**: the response a step's test scripts see is replaced (HTTP status
//!    599, every JSON value changed, arrays emptied; for database and message steps: no rows,
//!    no messages). The request itself is sent as usual; only what the checks see changes,
//!    through the engine's [`ResponseFault`] hook. A step whose checks still pass "cannot
//!    fail": it would pass whatever the system returned.
//! 2. **Changed expected value**: each recognised expected value (`== 201`, `.to.equal("paid")`)
//!    is changed (`202`, `"paid~rigel-prove"`). Still passing means the check never runs.
//! 3. **Skipped step**: a step that saves a value later steps use is left out. Later steps
//!    that still pass do not depend on what that step did.
//!
//! The runs go through a caller-supplied function, so the CLI, the desktop and the MCP
//! server keep their own guards (policy, trust, production refusal). Each fault re-runs the
//! selected steps, so a test that writes data writes it again: never prove against
//! production ([`refuse_production`]).

use std::future::Future;
use std::sync::Arc;

use rigel_engine::{ResponseFault, RunSummary};
use rigel_model::{Collection, Environment, Folder, Item, Request, RequestKind};
use rigel_script::ScriptResponse;
use serde::Serialize;
use serde_json::Value;

use crate::script::{self, Finding};

/// Status the altered response carries: not a real status, so no check expects it.
pub const FAULT_STATUS: u16 = 599;

/// Limits for [`prove`].
#[derive(Debug, Clone, Copy)]
pub struct ProveOptions {
    /// Faults tried at most (each is one run).
    pub max_faults: usize,
}

impl Default for ProveOptions {
    fn default() -> Self {
        Self { max_faults: 40 }
    }
}

/// Which fault was injected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FaultKind {
    /// The response the checks saw was replaced.
    AlteredResponse,
    /// An expected value in a check was changed.
    ExpectedValue,
    /// A step that saves a value was skipped.
    SkippedStep,
    /// Not a fault: the step has no checks at all, so nothing can fail (not run).
    NothingChecked,
}

/// The outcome of one fault.
#[derive(Debug, Clone, Serialize)]
pub struct FaultResult {
    /// The fault.
    pub kind: FaultKind,
    /// Item path the fault was applied to.
    pub step: String,
    /// Its name.
    pub step_name: String,
    /// What was changed.
    pub fault: String,
    /// `true`: a test failed (good). `false`: everything still passed. `None`: inconclusive
    /// (the steps did not run).
    pub caught: Option<bool>,
    /// Why, in one sentence.
    pub detail: String,
}

/// What [`prove`] found.
#[derive(Debug, Clone, Serialize)]
pub struct ProveReport {
    /// The unmodified run passed (faults are only tried after a passing run).
    pub baseline_ok: bool,
    /// Steps that failed in the unmodified run.
    pub baseline_failures: Vec<String>,
    /// Every fault tried.
    pub faults: Vec<FaultResult>,
    /// One line per fault nobody noticed: "this test cannot fail: ...".
    pub cannot_fail: Vec<String>,
    /// Faults not tried because of [`ProveOptions::max_faults`].
    pub not_tried: usize,
}

impl ProveReport {
    /// True when the baseline passed and every fault was caught.
    pub fn ok(&self) -> bool {
        self.baseline_ok && self.cannot_fail.is_empty()
    }

    /// The report as text.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        if !self.baseline_ok {
            out.push_str("The tests do not pass as written; fix them before proving them:\n");
            for f in &self.baseline_failures {
                out.push_str(&format!("  ✗ {f}\n"));
            }
            return out;
        }
        for f in &self.faults {
            let mark = match f.caught {
                Some(true) => "✓",
                Some(false) => "✗",
                None => "?",
            };
            out.push_str(&format!(
                "{mark} {}: {} ({})\n",
                f.step_name, f.fault, f.detail
            ));
        }
        if self.not_tried > 0 {
            out.push_str(&format!(
                "{} more fault(s) not tried (limit reached)\n",
                self.not_tried
            ));
        }
        if self.cannot_fail.is_empty() {
            out.push_str(&format!(
                "ok: every one of {} fault(s) made a test fail\n",
                self.faults.len()
            ));
        } else {
            out.push('\n');
            for c in &self.cannot_fail {
                out.push_str(&format!("⚠ {c}\n"));
            }
        }
        out
    }
}

/// Refuse to prove in a production environment: faults re-run the steps (and their writes).
pub fn refuse_production(env: Option<&Environment>) -> Result<(), String> {
    match env {
        Some(e) if rigel_model::env::is_production_env(e) => Err(format!(
            "refusing to prove in `{}`: it is a production environment and proving re-runs \
             every step several times (writes included); use a test environment",
            e.name
        )),
        _ => Ok(()),
    }
}

/// What a planned fault changes and where to look for the failure it should cause.
#[derive(Debug, Clone)]
pub struct FaultInfo {
    /// The fault.
    pub kind: FaultKind,
    /// Item it applies to.
    pub step: String,
    /// Its name.
    pub step_name: String,
    /// What is changed.
    pub fault: String,
    /// Items (path, name) whose failure means the fault was caught.
    pub watch: Vec<(String, String)>,
}

/// One planned fault: the collection to run and the response hook to run it with.
pub struct Mutant {
    /// What it changes.
    pub info: FaultInfo,
    /// The collection to run.
    pub collection: Collection,
    /// The response hook, for [`FaultKind::AlteredResponse`].
    pub response_fault: Option<Arc<dyn ResponseFault>>,
}

/// Replaces the response of one item with an altered one.
#[derive(Debug)]
pub struct AlterOne {
    /// Item path.
    pub path: String,
}

impl ResponseFault for AlterOne {
    fn alter(&self, path: &str, response: &mut ScriptResponse) {
        if path == self.path {
            alter_response(response);
        }
    }
}

/// The altered response: status 599, every JSON value changed, arrays emptied.
pub fn alter_response(r: &mut ScriptResponse) {
    r.code = FAULT_STATUS;
    r.status = "Rigel prove: altered response".into();
    r.body = match serde_json::from_str::<Value>(&r.body) {
        Ok(v) => alter_value(v).to_string(),
        Err(_) => "rigel prove: altered response".into(),
    };
    r.size = r.body.len() as u64;
}

fn alter_value(v: Value) -> Value {
    match v {
        Value::Null => Value::String("rigel-prove".into()),
        Value::Bool(b) => Value::Bool(!b),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => Value::from(i.wrapping_add(1)),
            (None, Some(f)) => Value::from(f + 1.0),
            _ => Value::Number(n),
        },
        Value::String(s) => Value::String(format!("{s}~rigel-prove")),
        Value::Array(_) => Value::Array(Vec::new()),
        Value::Object(m) => {
            Value::Object(m.into_iter().map(|(k, v)| (k, alter_value(v))).collect())
        }
    }
}

fn selected<'a>(
    c: &'a Collection,
    scope: &str,
) -> Vec<(Vec<&'a Folder>, &'a rigel_model::RequestItem)> {
    let scope = scope.trim_matches('/');
    c.flatten()
        .into_iter()
        .filter(|(anc, item)| {
            scope.is_empty()
                || item.path == scope
                || anc.iter().any(|f| !f.path.is_empty() && f.path == scope)
        })
        .collect()
}

fn find_mut<'a>(f: &'a mut Folder, path: &str) -> Option<&'a mut Request> {
    for it in &mut f.items {
        match it {
            Item::Request(r) if r.path == path => return Some(&mut r.request),
            Item::Folder(sub) => {
                if let Some(r) = find_mut(sub, path) {
                    return Some(r);
                }
            }
            _ => {}
        }
    }
    None
}

fn remove(f: &mut Folder, path: &str) -> bool {
    let before = f.items.len();
    f.items
        .retain(|it| !matches!(it, Item::Request(r) if r.path == path));
    if f.items.len() != before {
        return true;
    }
    f.items.iter_mut().any(|it| match it {
        Item::Folder(sub) => remove(sub, path),
        _ => false,
    })
}

/// Every text of an item a value could be used in (`{{var}}` or a script lookup).
fn uses_var(r: &Request, var: &str) -> bool {
    let placeholder = format!("{{{{{var}}}}}");
    let quoted = [format!("\"{var}\""), format!("'{var}'")];
    let mut texts: Vec<&str> = vec![&r.url];
    texts.extend(r.headers.iter().map(|h| h.value.as_str()));
    texts.extend(r.params.iter().map(|h| h.value.as_str()));
    let body = serde_json::to_string(&r.body).unwrap_or_default();
    texts.push(&body);
    let db =
        r.db.as_ref()
            .map(|d| format!("{} {}", d.sql, d.params.join(" ")))
            .unwrap_or_default();
    texts.push(&db);
    let msg = r
        .message
        .as_ref()
        .map(|m| serde_json::to_string(m).unwrap_or_default())
        .unwrap_or_default();
    texts.push(&msg);
    let kafka = r
        .kafka
        .as_ref()
        .map(|k| serde_json::to_string(k).unwrap_or_default())
        .unwrap_or_default();
    texts.push(&kafka);
    if texts.iter().any(|t| t.contains(&placeholder)) {
        return true;
    }
    [&r.scripts.pre_request, &r.scripts.tests]
        .into_iter()
        .flatten()
        .any(|s| {
            s.code.contains(&placeholder)
                || (s.code.contains(".get(") && quoted.iter().any(|q| s.code.contains(q.as_str())))
        })
}

/// Variables an item saves (scripts and `[[extract]]`).
fn saves(r: &Request) -> Vec<String> {
    let mut out: Vec<String> = r.extract.iter().map(|e| e.name.clone()).collect();
    for s in [&r.scripts.pre_request, &r.scripts.tests]
        .into_iter()
        .flatten()
    {
        for t in script::analyze(&s.code, s.lang) {
            for f in t.findings {
                if let Finding::Save { var, .. } = f
                    && !out.contains(&var)
                {
                    out.push(var);
                }
            }
        }
    }
    out
}

fn has_tests(anc: &[&Folder], r: &Request) -> bool {
    r.scripts.tests.is_some() || anc.iter().any(|f| f.scripts.tests.is_some())
}

/// The faults [`prove`] tries for `scope`, in order.
pub fn plan(c: &Collection, scope: &str) -> Vec<Mutant> {
    let sel = selected(c, scope);
    let mut out = Vec::new();
    // 1. Altered responses.
    for (anc, item) in &sel {
        if !has_tests(anc, &item.request) {
            continue;
        }
        let what = match item.request.kind {
            RequestKind::Db => "query result replaced (no rows)",
            RequestKind::Message => "message result replaced (no messages)",
            RequestKind::Mail => "send result replaced (no recipients accepted)",
            _ => "response replaced (status 599, every value changed)",
        };
        out.push(Mutant {
            info: FaultInfo {
                kind: FaultKind::AlteredResponse,
                step: item.path.clone(),
                step_name: item.request.name.clone(),
                fault: what.into(),
                watch: vec![(item.path.clone(), item.request.name.clone())],
            },
            collection: c.clone(),
            response_fault: Some(Arc::new(AlterOne {
                path: item.path.clone(),
            })),
        });
    }
    // 2. Changed expected values.
    for (_, item) in &sel {
        let Some(tests) = &item.request.scripts.tests else {
            continue;
        };
        for t in script::analyze(&tests.code, tests.lang) {
            for f in &t.findings {
                let Finding::Check {
                    text,
                    flip: Some(flip),
                    always_passes: false,
                } = f
                else {
                    continue;
                };
                let Some(code) = flip.apply(&tests.code) else {
                    continue;
                };
                let mut mc = c.clone();
                let Some(r) = find_mut(&mut mc.root, &item.path) else {
                    continue;
                };
                if let Some(s) = &mut r.scripts.tests {
                    s.code = code;
                }
                out.push(Mutant {
                    info: FaultInfo {
                        kind: FaultKind::ExpectedValue,
                        step: item.path.clone(),
                        step_name: item.request.name.clone(),
                        fault: format!("“{text}” with {} changed to {}", flip.was, flip.with),
                        watch: vec![(item.path.clone(), item.request.name.clone())],
                    },
                    collection: mc,
                    response_fault: None,
                });
            }
        }
    }
    // 3. Skipped steps that save values later steps use.
    for (i, (_, item)) in sel.iter().enumerate() {
        let vars = saves(&item.request);
        if vars.is_empty() {
            continue;
        }
        let dependents: Vec<(String, String)> = sel[i + 1..]
            .iter()
            .filter(|(_, later)| vars.iter().any(|v| uses_var(&later.request, v)))
            .map(|(_, later)| (later.path.clone(), later.request.name.clone()))
            .collect();
        if dependents.is_empty() {
            continue;
        }
        let mut mc = c.clone();
        if !remove(&mut mc.root, &item.path) {
            continue;
        }
        out.push(Mutant {
            info: FaultInfo {
                kind: FaultKind::SkippedStep,
                step: item.path.clone(),
                step_name: item.request.name.clone(),
                fault: format!("step skipped (it saves {})", vars.join(", ")),
                watch: dependents,
            },
            collection: mc,
            response_fault: None,
        });
    }
    out
}

/// Judge the unmodified run: `Err` holds the report to return when it did not pass.
pub fn check_baseline(base: &RunSummary) -> Result<(), ProveReport> {
    let failures: Vec<String> = base
        .results
        .iter()
        .filter(|r| r.failed())
        .map(|r| {
            let why = r
                .error
                .clone()
                .or_else(|| {
                    r.tests
                        .iter()
                        .find(|t| t.status == rigel_script::TestStatus::Failed)
                        .map(|t| t.name.clone())
                })
                .unwrap_or_default();
            format!("{}: {why}", r.name)
        })
        .collect();
    if failures.is_empty() && !base.results.is_empty() {
        return Ok(());
    }
    Err(ProveReport {
        baseline_ok: false,
        baseline_failures: if base.results.is_empty() {
            vec!["nothing ran".into()]
        } else {
            failures
        },
        faults: Vec::new(),
        cannot_fail: Vec::new(),
        not_tried: 0,
    })
}

/// Collects fault outcomes into a [`ProveReport`].
#[derive(Debug, Default)]
pub struct Judge {
    faults: Vec<FaultResult>,
    cannot_fail: Vec<String>,
}

impl Judge {
    /// Steps of `scope` without any test script: they cannot fail whatever happens.
    pub fn unchecked(&mut self, c: &Collection, scope: &str) {
        for (anc, item) in selected(c, scope) {
            if has_tests(&anc, &item.request) {
                continue;
            }
            self.cannot_fail.push(format!(
                "this test cannot fail: “{}” has no checks at all",
                item.request.name
            ));
            self.faults.push(FaultResult {
                kind: FaultKind::NothingChecked,
                step: item.path.clone(),
                step_name: item.request.name.clone(),
                fault: "no fault needed".into(),
                caught: Some(false),
                detail: "it has no tests script".into(),
            });
        }
    }

    /// Record the run of one fault.
    pub fn record(&mut self, m: FaultInfo, summary: &RunSummary) {
        let watched: Vec<_> = summary
            .results
            .iter()
            .filter(|r| m.watch.iter().any(|(p, _)| *p == r.path))
            .collect();
        let caught = if watched.is_empty() || watched.iter().all(|r| r.skipped) {
            None
        } else {
            Some(watched.iter().any(|r| r.failed()))
        };
        let names = m
            .watch
            .iter()
            .map(|(_, n)| format!("“{n}”"))
            .collect::<Vec<_>>()
            .join(", ");
        let detail = match (caught, m.kind) {
            (None, _) => "inconclusive: the step did not run".to_owned(),
            (Some(true), FaultKind::SkippedStep) => format!("{names} failed"),
            (Some(true), _) => "a test failed".to_owned(),
            (Some(false), FaultKind::AlteredResponse) => {
                self.cannot_fail.push(format!(
                    "this test cannot fail: “{}” still passes when the {}",
                    m.step_name,
                    match m.fault.as_str() {
                        f if f.starts_with("query") => "query returns no rows",
                        f if f.starts_with("message") => "message never arrives",
                        _ => "response is replaced (status 599, every value changed)",
                    }
                ));
                "still passed".to_owned()
            }
            (Some(false), FaultKind::ExpectedValue) => {
                self.cannot_fail.push(format!(
                    "this test cannot fail: “{}” still passes with {}, so that check never runs",
                    m.step_name, m.fault
                ));
                "still passed".to_owned()
            }
            (Some(false), FaultKind::NothingChecked) => "it checks nothing".to_owned(),
            (Some(false), FaultKind::SkippedStep) => {
                self.cannot_fail.push(format!(
                    "this test cannot fail: {names} still pass(es) when “{}” is skipped; \
                     nothing checks the value(s) it saves ({})",
                    m.step_name,
                    m.fault
                        .trim_start_matches("step skipped (it saves ")
                        .trim_end_matches(')')
                ));
                "still passed".to_owned()
            }
        };
        self.faults.push(FaultResult {
            kind: m.kind,
            step: m.step,
            step_name: m.step_name,
            fault: m.fault,
            caught,
            detail,
        });
    }

    /// The report (`not_tried`: faults left out by the limit).
    pub fn finish(self, not_tried: usize) -> ProveReport {
        ProveReport {
            baseline_ok: true,
            baseline_failures: Vec::new(),
            faults: self.faults,
            cannot_fail: self.cannot_fail,
            not_tried,
        }
    }
}

/// Run the test as written, then once per fault; `run` runs `scope` of the collection it is
/// given with the response hook it is given (and the caller's guards).
pub async fn prove<F, Fut>(
    c: &Collection,
    scope: &str,
    opts: ProveOptions,
    mut run: F,
) -> Result<ProveReport, String>
where
    F: FnMut(Collection, Option<Arc<dyn ResponseFault>>) -> Fut,
    Fut: Future<Output = Result<RunSummary, String>>,
{
    if selected(c, scope).is_empty() {
        return Err(format!("nothing at `{scope}` in this collection"));
    }
    let base = run(c.clone(), None).await?;
    if let Err(report) = check_baseline(&base) {
        return Ok(report);
    }
    let mutants = plan(c, scope);
    let not_tried = mutants.len().saturating_sub(opts.max_faults);
    let mut judge = Judge::default();
    judge.unchecked(c, scope);
    for m in mutants.into_iter().take(opts.max_faults) {
        let summary = run(m.collection, m.response_fault).await?;
        judge.record(m.info, &summary);
    }
    Ok(judge.finish(not_tried))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn altered_values_differ() {
        let mut r = ScriptResponse {
            code: 201,
            status: "Created".into(),
            headers: vec![],
            body: r#"{"id": 7, "ok": true, "items": [1], "name": "a", "x": null}"#.into(),
            response_time_ms: 1,
            size: 0,
            timings: Value::Null,
        };
        alter_response(&mut r);
        assert_eq!(r.code, 599);
        let v: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(v["id"], 8);
        assert_eq!(v["ok"], false);
        assert_eq!(v["items"], serde_json::json!([]));
        assert_eq!(v["name"], "a~rigel-prove");
    }
}
