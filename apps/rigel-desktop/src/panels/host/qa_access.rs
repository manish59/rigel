//! Read access to the tool windows for the QA driver (`--qa`, `src/qa/`).

use gpui::Entity;

use super::Tools;
use crate::panels::codegen::CodegenView;
use crate::panels::coll_settings::CollSettingsView;
use crate::panels::export::ExportView;
use crate::panels::import::ImportView;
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
    /// The import dialog, while open.
    pub(crate) fn qa_import(&self) -> Option<Entity<ImportView>> {
        self.import.clone()
    }
    /// The export dialog, while open.
    pub(crate) fn qa_export(&self) -> Option<Entity<ExportView>> {
        self.export.clone()
    }
    /// The code snippet sheet, while open.
    pub(crate) fn qa_codegen(&self) -> Option<Entity<CodegenView>> {
        self.codegen.clone()
    }
}
