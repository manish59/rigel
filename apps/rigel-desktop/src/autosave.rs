//! Autosave: edited requests are written to their files without pressing Save.
//!
//! Three modes (Settings > Requests, [`AutosaveMode`]): after a pause (default), when the
//! tab loses focus or the window deactivates or the app quits, or off. It uses the same
//! path as Cmd-S (`save_tab`: same validation, same disk-conflict check), and only for
//! requests that already have a file. Scratch tabs are never written. A file changed on
//! disk by someone else is never overwritten: the tab stays unsaved and the conflict
//! banner asks Reload or Keep mine.

use std::time::Duration;

use gpui::Context;

use crate::app::AppView;
use crate::model::AutosaveMode;

/// How long a request stays unchanged before "After a pause" saves it.
pub const PAUSE: Duration = Duration::from_secs(2);

impl AppView {
    fn autosave_mode(&self) -> AutosaveMode {
        self.settings.autosave
    }

    /// A tab was edited: in "After a pause" mode, save it once it has been quiet for the
    /// pause. Each edit restarts the wait, so rapid typing produces one write.
    pub(crate) fn autosave_after_edit(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.autosave_mode() != AutosaveMode::Pause {
            return;
        }
        let counter = self.autosave_gen.entry(id).or_insert(0);
        *counter += 1;
        let current = *counter;
        let delay = self.autosave_delay;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                if this.autosave_gen.get(&id) == Some(&current) {
                    this.autosave_tab(id, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The tab with `id` stops being the active one.
    pub(crate) fn autosave_on_leave(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.autosave_mode() == AutosaveMode::Switch {
            self.autosave_tab(id, cx);
        }
    }

    /// The window lost focus or the app is quitting.
    pub(crate) fn autosave_on_deactivate(&mut self, cx: &mut Context<Self>) {
        if self.autosave_mode() != AutosaveMode::Switch {
            return;
        }
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        for id in ids {
            self.autosave_tab(id, cx);
        }
    }

    /// Write the tab to its file when it is a saved request with unsaved edits.
    fn autosave_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let t = &self.tabs[ix];
        // Scratch tabs (no file) keep the draft behaviour; Save As asks for a place.
        if !t.dirty || t.src.is_none() || t.folder.is_none() {
            return;
        }
        // A file changed on disk: the conflict banner is the answer, not an error.
        if self.disk_blocks_save(ix).is_some() {
            return;
        }
        match self.save_tab(ix, cx) {
            Ok(()) => {
                self.autosave_failed.remove(&id);
                self.revalidate(cx);
                self.save_session(cx);
            }
            Err(e) => {
                // Shown once per tab; later pauses retry silently until a save works.
                if self.autosave_failed.insert(id) {
                    self.toast(format!("Save failed: {e}"), cx);
                }
            }
        }
        cx.notify();
    }
}
