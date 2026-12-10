//! Files that change on disk while their tab is open (an agent wrote them over MCP, an
//! editor or `git pull` changed them). The app re-scans when its window becomes active
//! again; for each open tab whose file is now different from what the tab was loaded
//! from or last saved as:
//!
//! - a tab without edits reloads from disk (nothing of the user's is lost);
//! - a tab with unsaved edits keeps them and shows "Changed on disk: Reload / Keep mine".
//!   Saving is refused until the user picks one, so neither side is overwritten silently.
//!
//! What the tab was loaded from is remembered as a hash of the file's bytes, so the app's
//! own saves are never mistaken for outside changes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, Window, div};

use crate::app::AppView;
use crate::theme::{font, pal, radius, s};

/// What the window knows about the files of its open tabs.
#[derive(Default)]
pub struct DiskWatch {
    /// Hash of each tab file as the app last read or wrote it (by its full path, so
    /// requests of different top-level folders never mix).
    seen: HashMap<PathBuf, u64>,
    /// Tabs (by id) with unsaved edits whose file changed on disk.
    conflicts: HashSet<u64>,
    /// Clean tabs to reload from disk when next drawn (they need a window).
    reload: HashSet<u64>,
}

impl DiskWatch {
    /// The tab with this id has unsaved edits and its file changed on disk.
    pub fn conflict(&self, tab: u64) -> bool {
        self.conflicts.contains(&tab)
    }

    /// The remembered version (hash) of the file at `path`.
    pub fn seen_hash(&self, path: &Path) -> Option<u64> {
        self.seen.get(path).copied()
    }

    /// Remember `hash` as the version of the file at `path` (restored from a session).
    pub fn set_seen(&mut self, path: PathBuf, hash: u64) {
        self.seen.insert(path, hash);
    }

    /// A file moved to another path with the same bytes: its remembered version follows.
    pub fn move_seen(&mut self, from: &Path, to: PathBuf) {
        if let Some(h) = self.seen.remove(from) {
            self.seen.insert(to, h);
        }
    }

    /// Forget every remembered version (the project was switched or closed).
    pub fn clear_seen(&mut self) {
        self.seen.clear();
    }

    /// The file at `path` has a remembered version.
    pub fn seen_has(&self, path: &Path) -> bool {
        self.seen.contains_key(path)
    }
}

/// Hash of a file's bytes (`None` when it cannot be read). FNV-1a, so a hash saved in
/// the session file means the same after a restart or an update.
fn file_hash(path: &Path) -> Option<u64> {
    let bytes = std::fs::read(path).ok()?;
    Some(bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    }))
}

impl AppView {
    /// Remember the file `rel` of the top-level folder `root` as it is on disk now
    /// (after loading or saving it).
    pub(crate) fn note_disk(&mut self, root: &Path, rel: &str) {
        let path = root.join(rel);
        match file_hash(&path) {
            Some(h) => {
                self.disk.seen.insert(path, h);
            }
            None => {
                self.disk.seen.remove(&path);
            }
        }
    }

    /// A re-scan of the top-level folder `root` found `changed` request files: reload
    /// clean tabs, flag edited ones.
    pub(crate) fn disk_changed(&mut self, root: &Path, changed: &[String], cx: &mut Context<Self>) {
        let mut any = false;
        for ix in 0..self.tabs.len() {
            if self.tabs[ix].folder.as_deref() != Some(root) {
                continue;
            }
            let Some(src) = self.tabs[ix].src.clone() else {
                continue;
            };
            if !changed.contains(&src) {
                continue;
            }
            let path = root.join(&src);
            let now = file_hash(&path);
            let seen = self.disk.seen.get(&path).copied();
            if now.is_some() && now == seen {
                continue; // our own save, or unchanged bytes
            }
            let t = &mut self.tabs[ix];
            let id = t.id;
            let materialized = t.live.is_some() || t.pending.is_some();
            if !materialized {
                // Loads from disk when it is first shown.
                continue;
            }
            if t.dirty {
                self.disk.conflicts.insert(id);
            } else if ix == self.active {
                self.disk.reload.insert(id);
            } else {
                // Re-read from disk when the tab is next activated.
                t.live = None;
                t.pending = None;
                if let Some(h) = now {
                    self.disk.seen.insert(path, h);
                }
            }
            any = true;
        }
        if any {
            cx.notify();
        }
    }

    /// Saving tab `ix` would overwrite a change made on disk the user has not seen.
    pub(crate) fn disk_blocks_save(&self, ix: usize) -> Option<String> {
        let t = self.tabs.get(ix)?;
        self.disk.conflict(t.id).then(|| {
            format!(
                "{} changed on disk since you opened it: choose Reload or Keep mine first",
                t.src.as_deref().unwrap_or("This file")
            )
        })
    }

    /// Rigel rewrote these files of the current folder itself (reorder, rename): the open
    /// tabs on them take the new bytes as their baseline, so it is not an outside change.
    pub(crate) fn note_disk_open_tabs(&mut self, paths: &[String]) {
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            return;
        };
        let open: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.folder.as_deref() == Some(root.as_path()))
            .filter_map(|t| t.src.clone())
            .filter(|s| paths.contains(s))
            .collect();
        for s in open {
            self.note_disk(&root, &s);
        }
    }

    /// Forget what was seen of a file no tab has open any more.
    pub(crate) fn disk_forget_file(&mut self, root: &Path, rel: &str) {
        let still_open = self
            .tabs
            .iter()
            .any(|t| t.src.as_deref() == Some(rel) && t.folder.as_deref() == Some(root));
        if !still_open {
            self.disk.seen.remove(&root.join(rel));
        }
    }

    /// Forget the conflict state of a closed tab.
    pub(crate) fn disk_forget(&mut self, id: u64) {
        self.disk.conflicts.remove(&id);
        self.disk.reload.remove(&id);
    }

    /// Last look before writing tab `ix` to its file: the file on disk must still be the
    /// version the app last read or wrote. A file that differs (an agent, an editor or
    /// git wrote it meanwhile, no re-scan has noticed yet) becomes a conflict: nothing is
    /// written and the banner asks Reload or Keep mine.
    pub(crate) fn disk_check_before_write(
        &mut self,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(why) = self.disk_blocks_save(ix) {
            return Err(why);
        }
        let Some(t) = self.tabs.get(ix) else {
            return Ok(());
        };
        let (Some(src), Some(root)) = (t.src.as_deref(), t.folder.as_deref()) else {
            return Ok(());
        };
        let path = root.join(src);
        // A file that is gone is simply written again.
        let Some(now) = file_hash(&path) else {
            return Ok(());
        };
        match self.disk.seen.get(&path) {
            Some(h) if *h == now => return Ok(()),
            // A restored draft that was never opened has no baseline; saving it is the
            // user's explicit act (autosave never takes this path for it).
            None if t.live.is_none() => return Ok(()),
            _ => {}
        }
        let why =
            format!("{src} changed on disk since you opened it: choose Reload or Keep mine first");
        self.disk.conflicts.insert(t.id);
        cx.notify();
        Err(why)
    }

    /// Replace the tab's edits with the file on disk.
    pub(crate) fn disk_reload(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        self.disk.conflicts.remove(&id);
        self.disk.reload.remove(&id);
        let t = &mut self.tabs[ix];
        t.live = None;
        t.pending = None;
        t.dirty = false;
        if let (Some(src), Some(root)) = (t.src.clone(), t.folder.clone()) {
            self.note_disk(&root, &src);
        }
        if ix == self.active {
            self.activate(ix, window, cx);
        }
        cx.notify();
    }

    /// Keep the tab's edits; the next save overwrites the file on disk deliberately.
    pub(crate) fn disk_keep_mine(&mut self, id: u64, cx: &mut Context<Self>) {
        self.disk.conflicts.remove(&id);
        if let Some((root, src)) = self
            .tabs
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| t.folder.clone().zip(t.src.clone()))
        {
            // Acknowledged: this version on disk is the one the user chose to replace.
            self.note_disk(&root, &src);
        }
        // The edits the user chose to keep are saved by autosave as usual.
        self.autosave_after_edit(id, cx);
        cx.notify();
    }

    /// The banner over the active tab ("Changed on disk: Reload / Keep mine"); also reloads
    /// a clean active tab whose file changed.
    pub(crate) fn render_disk_banner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let t = self.tabs.get(self.active)?;
        let id = t.id;
        if self.disk.reload.contains(&id) {
            if t.dirty {
                // Edited meanwhile: ask instead.
                self.disk.reload.remove(&id);
                self.disk.conflicts.insert(id);
            } else {
                self.disk_reload(id, window, cx);
                return None;
            }
        }
        if !self.disk.conflicts.contains(&id) {
            return None;
        }
        let p = pal(cx);
        let btn = |id_: &'static str, label: &'static str, primary: bool| {
            crate::qa::idiv(id_)
                .flex_none()
                .px(s(10.))
                .py(s(3.))
                .rounded(s(radius::S))
                .cursor_pointer()
                .font_weight(FontWeight::MEDIUM)
                .map(|d| {
                    if primary {
                        d.bg(p.c(p.accent))
                            .text_color(p.c(p.on_accent))
                            .hover(move |st| st.bg(p.c(p.accent_hi)))
                    } else {
                        d.border_1()
                            .border_color(p.c(p.border))
                            .text_color(p.c(p.text))
                            .hover(move |st| st.bg(p.c(p.raised)))
                    }
                })
                .child(label)
        };
        Some(
            crate::qa::idiv("disk-banner")
                .flex()
                .items_center()
                .flex_none()
                .gap(s(10.))
                .px(s(12.))
                .py(s(6.))
                .bg(p.c(p.warn).opacity(0.14))
                .border_b_1()
                .border_color(p.c(p.warn).opacity(0.5))
                .text_size(s(font::S))
                .child(crate::ui::icon("triangle-alert", 14.0, p.c(p.warn)))
                .child(div().flex_1().min_w_0().text_color(p.c(p.text)).child(
                    "Changed on disk: this file was changed outside this tab while \
                             you have unsaved edits.",
                ))
                .child(
                    btn("disk-reload", "Reload", false)
                        .on_click(cx.listener(move |this, _, w, cx| this.disk_reload(id, w, cx))),
                )
                .child(
                    btn("disk-keep", "Keep mine", true)
                        .on_click(cx.listener(move |this, _, _, cx| this.disk_keep_mine(id, cx))),
                )
                .into_any_element(),
        )
    }
}
