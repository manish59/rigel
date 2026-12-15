//! Executing a saved run configuration off the UI thread and recording it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use rigel_engine::run_store::{self, RunInfo, RunMeta, RunWriter};
use rigel_engine::runner::{RequestResult, RunOptions, Runner};
use rigel_engine::{HttpClient, Trust};
use rigel_model::Collection;
use rigel_model::run_config::RunConfig;
use rigel_script::Engines;

/// Everything needed to start a run.
#[derive(Debug, Clone)]
pub struct RunJob {
    /// Collection root.
    pub root: PathBuf,
    /// Configuration to run (for "re-run" this is the stored snapshot).
    pub config: RunConfig,
    /// Config file relative to the collection, when it is a saved one.
    pub config_file: Option<String>,
    /// Extra variable overrides (`Run with...`).
    pub overrides: BTreeMap<String, String>,
    /// Reproduce the random stream of an earlier run.
    pub seed: Option<u64>,
    /// Record this run repeated.
    pub rerun_of: Option<String>,
    /// Trust level of the collection.
    pub trust: Trust,
}

/// Messages from the run task to the view.
pub enum Msg {
    /// Total results expected.
    Started(usize),
    /// One request finished.
    Result(Box<RequestResult>),
    /// The run finished and was recorded.
    Done(Box<RunMeta>),
    /// The run could not start or could not be recorded.
    Error(String),
    /// The run was stopped by the user.
    Cancelled,
}

/// Requests a run with `selection` executes per pass (empty: all).
pub fn planned(collection: &Collection, selection: &[String]) -> usize {
    collection
        .flatten()
        .into_iter()
        .filter(|(anc, item)| {
            selection.is_empty()
                || selection.iter().any(|sel| {
                    item.path == *sel
                        || item.request.name == *sel
                        || anc.iter().skip(1).any(|f| f.path == *sel || f.name == *sel)
                })
        })
        .count()
}

/// Run `job` to completion. Blocking: call from `spawn_blocking`. Streams
/// results to `tx` and to the record on disk; stops when `cancel` fires.
pub fn execute(
    job: RunJob,
    tx: tokio::sync::mpsc::UnboundedSender<Msg>,
    mut cancel: tokio::sync::oneshot::Receiver<()>,
) {
    let collection = match rigel_model::fs::load_collection(&job.root) {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send(Msg::Error(format!("Cannot load the project: {e}")));
            return;
        }
    };
    let mut opts = RunOptions {
        base_dir: job.root.clone(),
        allowed_outside_files: crate::outside_files::allowed(&job.root),
        trust: job.trust,
        seed: job.seed,
        contract: crate::panels::spec::logic::contract::current(&job.root),
        ..RunOptions::default()
    };
    if let Err(e) = run_store::apply_config(&job.config, &collection, &job.root, &mut opts) {
        let _ = tx.send(Msg::Error(e));
        return;
    }
    // No environment in the config: the project's selected one, as the CLI does.
    if opts.environment.is_none() {
        let chosen = rigel_model::project::context_for(&job.root)
            .ok()
            .and_then(|ctx| ctx.selected_environment().map(str::to_owned));
        let ix =
            crate::panels::env::grid::pick_selected(&collection.environments, chosen.as_deref());
        opts.environment = ix.and_then(|i| collection.environments.get(i)).cloned();
    }
    // Secret values from the keychain and the personal overlay, as Send fills them.
    let filled = crate::panels::env::host::fill_run_secrets(&job.root, &mut opts);
    // A re-run reproduces the seed of the run it repeats.
    if job.seed.is_some() {
        opts.seed = job.seed;
    }
    // Held until the run ends; dropping it stops the capture servers.
    let _capture = if job.config.capture {
        match tokio::runtime::Handle::current()
            .block_on(crate::panels::runner::options::start_capture(&mut opts))
        {
            Ok(c) => Some(c),
            Err(e) => {
                let _ = tx.send(Msg::Error(e));
                return;
            }
        }
    } else {
        None
    };
    opts.environment_overrides.extend(job.overrides.clone());
    // `pm.storage`, `pm.logs`, `pm.traces`, `pm.browser`: only when the collection has
    // connections or enables the browser. Closed (browser stopped) when the run ends.
    let run_id = opts
        .run_id
        .get_or_insert_with(rigel_capture::new_run_id)
        .clone();
    let integrations = crate::panels::coll_settings::integrations::service(
        &job.root,
        opts.environment.as_ref(),
        &opts.environment_overrides,
        &run_id,
    );
    opts.integrations = integrations
        .clone()
        .map(|h| h as std::sync::Arc<dyn rigel_script::IntegrationService>);
    // The policy guard and secret references, as Send has them (RIGEL-AUDIT-001).
    if let Err(e) =
        crate::panels::safety::apply_run_safety(&job.root, &collection.meta.name, &mut opts)
    {
        let _ = tx.send(Msg::Error(format!("The safety policy could not load: {e}")));
        return;
    }
    // `pm.db` and `pm.messages`: the same backends as `rigel run`, opened on first use.
    let hubs = crate::exec::Hubs::attach_run(&job.root, &mut opts);
    let combos = job.config.matrix_combinations();
    let rows = if opts.data.is_empty() {
        opts.iterations.max(1) as usize
    } else {
        opts.data.len()
    };
    let _ = tx.send(Msg::Started(
        planned(&collection, &job.config.selection) * rows * combos.len(),
    ));

    let secrets: Vec<String> = opts
        .environment
        .iter()
        .flat_map(|e| e.variables.iter())
        .filter(|v| v.secret && !v.value.is_empty())
        .map(|v| v.value.clone())
        .chain(filled)
        .collect();
    let writer = match RunWriter::begin(&job.root, Some(&job.config.name), secrets.clone()) {
        Ok(mut w) => {
            // Keep each response too, so runs can be diffed and pinned as a baseline.
            opts.responses = w.response_sink(run_store::responses::load_settings(&job.root));
            std::cell::RefCell::new(Some(w))
        }
        Err(e) => {
            let _ = tx.send(Msg::Error(format!("Cannot create the run record: {e}")));
            return;
        }
    };
    let http = HttpClient::new(Some(request_timeout(job.config.timeout_ms)));
    let runner = Runner::new(http, Engines::default());
    let tx2 = tx.clone();
    let outcome = tokio::runtime::Handle::current().block_on(async {
        tokio::select! {
            out = run_store::run_matrix(&runner, &collection, &opts, &combos, |r| {
                if let Some(w) = writer.borrow_mut().as_mut() {
                    w.push(r);
                }
                let _ = tx2.send(Msg::Result(Box::new(r.clone())));
            }) => Some(out),
            _ = &mut cancel => None,
        }
    });
    if let Some(h) = &integrations {
        tokio::runtime::Handle::current().block_on(h.close_all());
    }
    // A cancelled run drops its database connections; a finished one hands them back.
    tokio::runtime::Handle::current().block_on(async {
        if outcome.is_some() {
            hubs.close().await;
        } else {
            hubs.discard().await;
        }
    });
    let Some((summary, runtime)) = outcome else {
        if let Some(w) = writer.borrow_mut().take() {
            w.discard();
        }
        let _ = tx.send(Msg::Cancelled);
        return;
    };
    let Some(w) = writer.borrow_mut().take() else {
        return;
    };
    let info = RunInfo {
        config: Some(job.config.clone()),
        config_file: job.config_file.clone(),
        environment: opts.environment.clone(),
        source: "desktop".into(),
        rerun_of: job.rerun_of.clone(),
        overrides: job.overrides.clone(),
        secrets: runtime.secrets.into_iter().chain(secrets).collect(),
    };
    match w.finish_full(&summary, &info) {
        Ok((meta, _)) => {
            crate::panels::runner::options::finish_outputs(
                &summary,
                &job.config.reporters,
                job.config.export_environment,
                &job.root,
                &meta.id,
                opts.environment.as_ref(),
            );
            let _ = tx.send(Msg::Done(Box::new(meta)));
        }
        Err(e) => {
            let _ = tx.send(Msg::Error(format!("Cannot write the run record: {e}")));
        }
    }
}

/// Per-request deadline of an unattended run: the saved one, else the CLI's default
/// (`rigel run`, 300 s), so a server that never answers cannot hang a run (RIGEL-AUDIT-065).
pub(crate) const DEFAULT_RUN_REQUEST_TIMEOUT_MS: u64 = 300_000;

/// The request timeout a run uses: the saved one, or [`DEFAULT_RUN_REQUEST_TIMEOUT_MS`].
pub(crate) fn request_timeout(saved_ms: Option<u64>) -> Duration {
    Duration::from_millis(saved_ms.unwrap_or(DEFAULT_RUN_REQUEST_TIMEOUT_MS))
}

#[cfg(test)]
mod safety_tests {

    #[test]
    fn runs_never_wait_forever_for_a_response() {
        assert_eq!(
            super::request_timeout(None),
            std::time::Duration::from_millis(300_000)
        );
        assert_eq!(
            super::request_timeout(Some(1_500)),
            std::time::Duration::from_millis(1_500)
        );
    }

    use super::*;
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// RIGEL-AUDIT-001: a desktop Run applies the project's policy as Send does.
    #[test]
    fn a_run_applies_the_project_policy() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(MockServer::start());
        rt.block_on(
            Mock::given(any())
                .respond_with(ResponseTemplate::new(200))
                .mount(&server),
        );
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("rigel-project.toml"), "name = \"shop\"\n").unwrap();
        std::fs::create_dir_all(root.join("environments")).unwrap();
        std::fs::write(root.join("environments/local.toml"), "name = \"local\"\n").unwrap();
        std::fs::write(root.join("rigel.toml"), "name = \"shop\"\nformat = 1\n").unwrap();
        let req = rigel_model::Request::new("Ping", "GET", format!("{}/ping", server.uri()));
        rigel_model::fs::save_request(&root.join("ping.req.toml"), &req).unwrap();
        std::fs::create_dir_all(root.join(".rigel")).unwrap();
        std::fs::write(
            root.join(".rigel/policy.toml"),
            "version = 1\n[[rule]]\nid = \"no-local\"\ndeny_hosts = [\"127.0.0.1\"]\n",
        )
        .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel, crx) = tokio::sync::oneshot::channel();
        let job = RunJob {
            root,
            config: RunConfig::default(),
            config_file: None,
            overrides: BTreeMap::new(),
            seed: None,
            rerun_of: None,
            trust: Trust::Full,
        };
        rt.block_on(async { tokio::task::spawn_blocking(move || execute(job, tx, crx)).await })
            .unwrap();
        let (mut saw_result, mut errors) = (false, Vec::new());
        while let Ok(m) = rx.try_recv() {
            match m {
                Msg::Result(_) => saw_result = true,
                Msg::Error(e) => errors.push(e),
                _ => {}
            }
        }
        assert!(saw_result, "the run did not reach the request: {errors:?}");
        let hits = rt.block_on(server.received_requests()).unwrap().len();
        assert_eq!(
            hits, 0,
            "the policy denies 127.0.0.1, yet the run sent there"
        );
    }
}
