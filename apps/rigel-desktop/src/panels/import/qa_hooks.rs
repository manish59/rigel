//! What the `--qa` driver reads from the import dialog, and the two steps it cannot click
//! (the OS file picker / a drag from Finder, and the "Change…" folder picker): it feeds the
//! path the picker would answer through the same call. Only `crate::qa` calls these.

use std::path::PathBuf;

use gpui::{Context, Entity};
use gpui_component::input::InputState;

use super::ImportView;

/// The preview as the dialog shows it: format, request, folder and environment counts,
/// collection name, warnings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QaPlan {
    /// Detected or chosen format id.
    pub format: String,
    /// Collection name.
    pub name: String,
    /// Requests to create.
    pub requests: usize,
    /// Folders to create.
    pub folders: usize,
    /// Environments to create.
    pub environments: usize,
    /// Importer warnings.
    pub warnings: Vec<String>,
}

impl ImportView {
    /// The paste box.
    pub fn qa_input(&self) -> Entity<InputState> {
        self.input.clone()
    }

    /// What "Choose file…", "Choose folder…" or a drop does with the picked path.
    pub fn qa_pick(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.drop_paths(&[path], cx);
    }

    /// The "Save to" folder a new collection is written under.
    pub fn qa_target(&self) -> PathBuf {
        self.target.clone()
    }

    /// What "Change…" does with the picked folder.
    pub fn qa_set_target(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        self.target = dir;
        cx.notify();
    }

    /// Reading or writing is in progress.
    pub fn qa_busy(&self) -> bool {
        self.busy
    }

    /// The status line and whether it is an error.
    pub fn qa_status(&self) -> Option<(String, bool)> {
        self.status.clone().map(|s| (s, self.status_err))
    }

    /// The preview, once read.
    pub fn qa_plan(&self) -> Option<QaPlan> {
        self.plan.as_ref().map(|(_, p)| QaPlan {
            format: p.format.clone(),
            name: p.name.clone(),
            requests: p.requests,
            folders: p.folders,
            environments: p.environments,
            warnings: p.warnings.clone(),
        })
    }

    /// The commit adds to the open collection ("Add to … (open collection)").
    pub fn qa_adds_to_open(&self) -> bool {
        self.adds_to().is_some()
    }

    /// The source is already a Rigel collection (it will be opened).
    pub fn qa_existing(&self) -> Option<PathBuf> {
        self.existing.clone()
    }
}
