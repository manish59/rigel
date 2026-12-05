//! What the `--qa` driver reads from the export dialog, and the one step it cannot click:
//! the OS save (or folder) dialog. It feeds the path the dialog would answer through the
//! same call the dialog's answer makes. Only `crate::qa` calls these.

use std::path::PathBuf;

use gpui::Context;

use super::ExportView;
use super::logic::Format;

impl ExportView {
    /// What the save dialog does with the picked path (a file, or the parent folder for
    /// folder formats).
    pub fn qa_save_to(&mut self, picked: PathBuf, cx: &mut Context<Self>) {
        self.write(picked, cx);
    }

    /// The selected format.
    pub fn qa_format(&self) -> Format {
        self.format
    }

    /// The selected environment for `{{variables}}` (cURL).
    pub fn qa_env(&self) -> Option<usize> {
        self.env
    }

    /// The environments offered by "Resolve with …", in chip order.
    pub fn qa_env_names(&self) -> Vec<String> {
        self.collection
            .environments
            .iter()
            .map(|e| e.name.clone())
            .collect()
    }

    /// The note under the cards ("Saved to …" / "Export failed: …").
    pub fn qa_note(&self) -> Option<String> {
        self.note.clone()
    }
}
