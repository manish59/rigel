//! Read access to the tool windows for the QA driver (`--qa`, `src/qa/`).

use gpui::Entity;

use super::Tools;
use crate::panels::coll_settings::CollSettingsView;
use crate::panels::runner::RunnerView;

impl Tools {
    /// The runner sheet, once opened.
    pub(crate) fn qa_runner(&self) -> Option<Entity<RunnerView>> {
        self.runner.clone()
    }
    /// The collection / folder settings sheet, once opened.
    pub(crate) fn qa_coll_settings(&self) -> Option<Entity<CollSettingsView>> {
        self.coll_settings.clone()
    }
}
