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
    /// pause. Each edit restarts the wait, so rapid typing produces one write. Any mode
    /// remembers that the tab was edited this session (a restored draft never saved by
    /// itself).
    pub(crate) fn autosave_after_edit(&mut self, id: u64, cx: &mut Context<Self>) {
        self.autosave_edited.insert(id);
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
                if this.autosave_gen.get(&id) != Some(&current)
                    || this.autosave_mode() != AutosaveMode::Pause
                {
                    return;
                }
                if this.confirm.is_some() {
                    // A prompt is open: wait another pause (it may be answered Don't save).
                    if this.tabs.iter().any(|t| t.id == id) {
                        this.autosave_after_edit(id, cx);
                    }
                } else {
                    this.autosave_tab(id, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The prompt was cancelled: edited tabs wait for their pause again.
    pub(crate) fn autosave_resume(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self
            .tabs
            .iter()
            .filter(|t| t.dirty && self.autosave_edited.contains(&t.id))
            .map(|t| t.id)
            .collect();
        for id in ids {
            self.autosave_after_edit(id, cx);
        }
    }

    /// Forget the autosave state of a closed tab.
    pub(crate) fn autosave_forget(&mut self, id: u64) {
        self.autosave_gen.remove(&id);
        self.autosave_failed.remove(&id);
        self.autosave_edited.remove(&id);
    }

    /// Forget all autosave state (the tabs went away: project switch or close).
    pub(crate) fn autosave_forget_all(&mut self) {
        self.autosave_gen.clear();
        self.autosave_failed.clear();
        self.autosave_edited.clear();
    }

    /// The tab with `id` stops being the active one.
    pub(crate) fn autosave_on_leave(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.autosave_mode() == AutosaveMode::Switch {
            self.autosave_tab(id, cx);
        }
    }

    /// The window lost focus.
    pub(crate) fn autosave_on_deactivate(&mut self, cx: &mut Context<Self>) {
        if self.autosave_mode() == AutosaveMode::Switch {
            self.autosave_flush(cx);
        }
    }

    /// Write every edited file-backed tab now (quit, project switch), unless autosave is
    /// off. Tabs never edited this session (restored drafts) are left alone.
    pub(crate) fn autosave_flush(&mut self, cx: &mut Context<Self>) {
        if self.autosave_mode() == AutosaveMode::Off {
            return;
        }
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        for id in ids {
            self.autosave_tab(id, cx);
        }
    }

    /// Keep the sidebar index right after an autosave without a full re-scan: when the
    /// name or method shown in the sidebar changed, re-scan; otherwise just mark the
    /// entry stale so the next re-scan reads it again.
    fn index_after_autosave(&mut self, ix: usize) -> bool {
        let t = &self.tabs[ix];
        let (Some(src), Some(root)) = (t.src.clone(), t.folder.clone()) else {
            return false;
        };
        let (title, method) = (t.title.clone(), t.method.clone());
        // A member folder's index is refreshed by a re-scan.
        let Some(ws) = self.ws.as_mut().filter(|w| w.root == root) else {
            return true;
        };
        let shown_same =
            ws.index.requests().iter().any(|r| {
                r.path == src && r.name == title && r.method.eq_ignore_ascii_case(&method)
            });
        std::sync::Arc::make_mut(&mut ws.index).invalidate(&[src.as_str()]);
        !shown_same
    }

    /// Write the tab to its file when it is a saved request edited this session.
    fn autosave_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let t = &self.tabs[ix];
        // Scratch tabs (no file) keep the draft behaviour; Save As asks for a place.
        if !t.dirty || t.src.is_none() || t.folder.is_none() {
            return;
        }
        // A restored draft stays a draft until the user edits it.
        if !self.autosave_edited.contains(&id) || self.confirm.is_some() {
            return;
        }
        // A file changed on disk: the conflict banner is the answer, not an error.
        if self.disk_blocks_save(ix).is_some() {
            return;
        }
        match self.save_tab(ix, cx) {
            Ok(()) => {
                self.autosave_failed.remove(&id);
                self.autosave_edited.remove(&id);
                if self.index_after_autosave(ix) {
                    self.revalidate(cx);
                }
                self.save_session(cx);
            }
            Err(e) => {
                // A file changed on disk is shown by the banner, not as an error.
                if !self.disk.conflict(id) && self.autosave_failed.insert(id) {
                    // Shown once per tab; later pauses retry silently until a save works.
                    self.toast(format!("Save failed: {e}"), cx);
                }
            }
        }
        cx.notify();
    }
}
