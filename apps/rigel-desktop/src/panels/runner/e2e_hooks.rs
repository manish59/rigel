//! Test-only accessors for the end-to-end suite (`crate::e2e_tests`): set the
//! options a user sets in the runner panel, start a run, read the state.

use std::path::PathBuf;

use gpui::Context;

use super::RunnerView;
use super::model::RunState;

impl RunnerView {
    /// Set every option the panel offers.
    pub(crate) fn e2e_configure(
        &mut self,
        only: Option<&str>,
        environment: Option<&str>,
        iterations: u32,
        delay_ms: u64,
        bail: bool,
        data_file: Option<PathBuf>,
    ) {
        self.config.only = only.map(str::to_owned);
        self.config.environment = environment.map(str::to_owned);
        self.config.iterations = iterations;
        self.config.delay_ms = delay_ms;
        self.config.bail = bail;
        self.data_file = data_file;
    }
    /// Press Run.
    pub(crate) fn e2e_start(&mut self, cx: &mut Context<Self>) {
        self.start(cx);
    }
    /// The run state the panel renders.
    pub(crate) fn e2e_state(&self) -> &RunState {
        &self.state
    }
    /// The missing-values question shown before the run, if any.
    pub(crate) fn e2e_missing(&self) -> Option<String> {
        self.missing.as_ref().map(|m| m.to_string())
    }
    /// The "nothing gives it a value" lines shown before the run, with the request path
    /// "Pick a step to pass it" opens.
    pub(crate) fn e2e_unset(&self) -> Vec<(String, Option<String>)> {
        self.unset
            .iter()
            .map(|(u, p)| (u.message(), p.clone()))
            .collect()
    }
    /// "Run anyway".
    pub(crate) fn e2e_run_anyway(&mut self, cx: &mut Context<Self>) {
        self.run_anyway = true;
        self.start(cx);
    }
    /// "What this tests" of the last run, if shown.
    pub(crate) fn e2e_plain(&self) -> Option<&rigel_assure::summary::Summary> {
        self.plain.as_ref()
    }
    /// Expand or collapse "What this tests".
    pub(crate) fn e2e_toggle_plain(&mut self, cx: &mut Context<Self>) {
        self.plain_open = !self.plain_open;
        cx.notify();
    }
}
