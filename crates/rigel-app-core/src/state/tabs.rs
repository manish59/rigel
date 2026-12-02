//! The tab strip: open, focus, close, pin, reorder, duplicate, reopen, dirty
//! tracking, a budget of live editors, and session snapshots.
//!
//! Judgment call: this module defines its own serde [`TabSnapshot`] instead of
//! depending on `rigel-workspace`, whose `TabState` carries response-cache
//! handles and a TOML draft codec the view-model should not know about. The
//! shapes are close, so the host can map between them in a few lines.

use rigel_model::Request;
use serde::{Deserialize, Serialize};

use super::draft::{DraftExtras, RequestDraft};

const MAX_CLOSED: usize = 25;
const SESSION_VERSION: u32 = 1;

/// Stable identifier of an open tab (not preserved across restarts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TabId(pub u64);

/// What a tab edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TabKind {
    /// A request file: collection index and path relative to its root.
    Saved {
        /// Index into the workspace's collection list.
        collection: usize,
        /// Request file path inside the collection.
        path: String,
    },
    /// An unsaved scratch request.
    Scratch,
}

/// A serializable, compact tab: enough to restore it later.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabSnapshot {
    /// What the tab edits.
    pub kind: TabKind,
    /// Tab title.
    pub title: String,
    /// Pinned to the left.
    pub pinned: bool,
    /// Scroll offsets (request pane, response pane).
    pub scroll: (f32, f32),
    /// Unsaved content; `None` when the tab matches its saved request.
    pub request: Option<Request>,
    /// Editing state beyond the request.
    pub extras: DraftExtras,
}

/// The whole tab strip, for the session file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    /// Format version.
    pub version: u32,
    /// Tabs in strip order.
    pub tabs: Vec<TabSnapshot>,
    /// Index of the focused tab.
    pub active: Option<usize>,
}

/// What the tab strip needs to draw one tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabInfo {
    /// Tab id.
    pub id: TabId,
    /// Title to show.
    pub title: String,
    /// Pinned tab.
    pub pinned: bool,
    /// Unsaved changes.
    pub dirty: bool,
    /// What it edits.
    pub kind: TabKind,
    /// Whether an editor is currently held for it.
    pub live: bool,
}

// The snapshot is deliberately inline: it is the compact, cold representation.
#[allow(clippy::large_enum_variant)]
enum Content {
    Live(Box<RequestDraft>),
    Snap {
        saved: Request,
        request: Option<Request>,
        extras: DraftExtras,
    },
}

struct Tab {
    id: TabId,
    kind: TabKind,
    title: String,
    pinned: bool,
    scroll: (f32, f32),
    last_used: u64,
    content: Content,
}

struct Closed {
    snap: TabSnapshot,
    saved: Request,
    index: usize,
}

/// Blank request used as the baseline of scratch tabs.
pub fn blank_request() -> Request {
    Request::new("Untitled Request", "GET", "")
}

impl Tab {
    fn is_dirty(&self) -> bool {
        match &self.content {
            Content::Live(d) => d.is_dirty(),
            Content::Snap { request, .. } => request.is_some(),
        }
    }

    fn display_title(&self) -> String {
        match &self.content {
            Content::Live(d) => title_for(&self.kind, &d.request().name),
            Content::Snap { .. } => self.title.clone(),
        }
    }

    fn to_snapshot(&self) -> (TabSnapshot, Request) {
        let (saved, request, extras) = match &self.content {
            Content::Live(d) => (
                d.saved().clone(),
                d.is_dirty().then(|| d.request().clone()),
                d.extras().clone(),
            ),
            Content::Snap {
                saved,
                request,
                extras,
            } => (saved.clone(), request.clone(), extras.clone()),
        };
        (
            TabSnapshot {
                kind: self.kind.clone(),
                title: self.display_title(),
                pinned: self.pinned,
                scroll: self.scroll,
                request,
                extras,
            },
            saved,
        )
    }

    /// Drop the editor, keeping a compact snapshot.
    fn demote(&mut self) {
        if matches!(self.content, Content::Snap { .. }) {
            return;
        }
        let placeholder = Content::Snap {
            saved: Request::new("", "GET", ""),
            request: None,
            extras: DraftExtras::default(),
        };
        if let Content::Live(d) = std::mem::replace(&mut self.content, placeholder) {
            self.title = title_for(&self.kind, &d.request().name);
            let dirty = d.is_dirty();
            let (saved, request, extras) = (*d).into_parts();
            self.content = Content::Snap {
                saved,
                request: dirty.then_some(request),
                extras,
            };
        }
    }

    /// Rebuild the editor from the snapshot (no-op if already live).
    fn hydrate(&mut self) {
        if matches!(self.content, Content::Live(_)) {
            return;
        }
        let placeholder = Content::Snap {
            saved: Request::new("", "GET", ""),
            request: None,
            extras: DraftExtras::default(),
        };
        if let Content::Snap {
            saved,
            request,
            extras,
        } = std::mem::replace(&mut self.content, placeholder)
        {
            let current = request.unwrap_or_else(|| saved.clone());
            self.content =
                Content::Live(Box::new(RequestDraft::from_parts(saved, current, extras)));
        }
    }
}

fn title_for(kind: &TabKind, name: &str) -> String {
    if name.trim().is_empty() {
        match kind {
            TabKind::Scratch => "Untitled Request".to_owned(),
            TabKind::Saved { path, .. } => path.rsplit('/').next().unwrap_or(path).to_owned(),
        }
    } else {
        name.to_owned()
    }
}

/// The tab strip and its editors.
pub struct Workspace {
    tabs: Vec<Tab>,
    active: Option<TabId>,
    next_id: u64,
    clock: u64,
    max_live: usize,
    closed: Vec<Closed>,
    evicted: Vec<TabId>,
}

impl Workspace {
    /// An empty workspace holding at most `max_live` editors (minimum 1).
    pub fn new(max_live: usize) -> Self {
        Self {
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            clock: 0,
            max_live: max_live.max(1),
            closed: Vec::new(),
            evicted: Vec::new(),
        }
    }

    fn idx(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|t| t.pinned).count()
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn alloc(&mut self) -> TabId {
        let id = TabId(self.next_id);
        self.next_id += 1;
        id
    }

    /// Number of tabs.
    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    /// True when no tabs are open.
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// The focused tab.
    pub fn active(&self) -> Option<TabId> {
        self.active
    }

    /// Tabs in strip order.
    pub fn tabs(&self) -> Vec<TabInfo> {
        self.tabs
            .iter()
            .map(|t| TabInfo {
                id: t.id,
                title: t.display_title(),
                pinned: t.pinned,
                dirty: t.is_dirty(),
                kind: t.kind.clone(),
                live: matches!(t.content, Content::Live(_)),
            })
            .collect()
    }

    /// Position of a tab in the strip.
    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.idx(id)
    }

    /// Number of tabs currently holding an editor.
    pub fn live_count(&self) -> usize {
        self.tabs
            .iter()
            .filter(|t| matches!(t.content, Content::Live(_)))
            .count()
    }

    /// Ids whose editors were dropped since the last call; the GUI should free
    /// their buffers.
    pub fn take_evicted(&mut self) -> Vec<TabId> {
        std::mem::take(&mut self.evicted)
    }

    fn enforce_budget(&mut self) {
        loop {
            let live: Vec<usize> = (0..self.tabs.len())
                .filter(|i| matches!(self.tabs[*i].content, Content::Live(_)))
                .collect();
            if live.len() <= self.max_live {
                return;
            }
            let victim = live
                .into_iter()
                .filter(|i| Some(self.tabs[*i].id) != self.active)
                .min_by_key(|i| self.tabs[*i].last_used);
            let Some(v) = victim else { return };
            self.tabs[v].demote();
            self.evicted.push(self.tabs[v].id);
        }
    }

    /// Make a tab live and touch its recency. Returns false if unknown.
    fn touch(&mut self, id: TabId) -> bool {
        let Some(i) = self.idx(id) else {
            return false;
        };
        let t = self.tick();
        self.tabs[i].last_used = t;
        self.tabs[i].hydrate();
        self.evicted.retain(|e| *e != id);
        true
    }

    /// Focus a tab.
    pub fn focus(&mut self, id: TabId) -> bool {
        if !self.touch(id) {
            return false;
        }
        self.active = Some(id);
        self.enforce_budget();
        true
    }

    fn insert_tab(
        &mut self,
        kind: TabKind,
        saved: Request,
        current: Request,
        extras: DraftExtras,
        at: usize,
    ) -> TabId {
        let id = self.alloc();
        let title = title_for(&kind, &current.name);
        let draft = RequestDraft::from_parts(saved, current, extras);
        let at = at.clamp(self.pinned_count(), self.tabs.len());
        self.tabs.insert(
            at,
            Tab {
                id,
                kind,
                title,
                pinned: false,
                scroll: (0.0, 0.0),
                last_used: 0,
                content: Content::Live(Box::new(draft)),
            },
        );
        self.focus(id);
        id
    }

    /// Open a saved request; focuses the existing tab if it is already open.
    pub fn open_request(&mut self, collection: usize, path: &str, saved: Request) -> TabId {
        let found = self.tabs.iter().find(|t| {
            matches!(&t.kind, TabKind::Saved { collection: c, path: p } if *c == collection && p == path)
        });
        if let Some(t) = found {
            let id = t.id;
            self.focus(id);
            return id;
        }
        let kind = TabKind::Saved {
            collection,
            path: path.to_owned(),
        };
        let current = saved.clone();
        let at = self.tabs.len();
        self.insert_tab(kind, saved, current, DraftExtras::default(), at)
    }

    /// Open an unsaved scratch tab with `request` (use [`blank_request`] for a new one).
    pub fn open_scratch(&mut self, request: Request) -> TabId {
        let at = self.tabs.len();
        self.insert_tab(
            TabKind::Scratch,
            blank_request(),
            request,
            DraftExtras::default(),
            at,
        )
    }

    /// The editor of a live tab.
    pub fn draft(&self, id: TabId) -> Option<&RequestDraft> {
        match &self.tabs.get(self.idx(id)?)?.content {
            Content::Live(d) => Some(d),
            Content::Snap { .. } => None,
        }
    }

    /// The editor of a tab, restoring it from its snapshot if needed (which
    /// may drop the least recently used other editor; see [`Workspace::take_evicted`]).
    pub fn draft_mut(&mut self, id: TabId) -> Option<&mut RequestDraft> {
        if !self.touch(id) {
            return None;
        }
        self.enforce_budget();
        let i = self.idx(id)?;
        match &mut self.tabs[i].content {
            Content::Live(d) => Some(d),
            Content::Snap { .. } => None,
        }
    }

    /// Whether a tab has unsaved changes.
    pub fn is_dirty(&self, id: TabId) -> bool {
        self.idx(id).is_some_and(|i| self.tabs[i].is_dirty())
    }

    /// Record scroll offsets of a tab.
    pub fn set_scroll(&mut self, id: TabId, scroll: (f32, f32)) {
        if let Some(i) = self.idx(id) {
            self.tabs[i].scroll = scroll;
        }
    }

    /// Scroll offsets of a tab.
    pub fn scroll(&self, id: TabId) -> Option<(f32, f32)> {
        self.idx(id).map(|i| self.tabs[i].scroll)
    }

    /// After a successful save: make the content the baseline. `target` turns a
    /// scratch tab into a saved one (Save As).
    pub fn mark_saved(&mut self, id: TabId, target: Option<(usize, String)>) -> bool {
        if !self.touch(id) {
            return false;
        }
        let Some(i) = self.idx(id) else { return false };
        if let Some((collection, path)) = target {
            self.tabs[i].kind = TabKind::Saved { collection, path };
        }
        if let Content::Live(d) = &mut self.tabs[i].content {
            d.mark_saved();
        }
        self.enforce_budget();
        true
    }

    fn remember_closed(&mut self, i: usize) {
        let (snap, saved) = self.tabs[i].to_snapshot();
        self.closed.push(Closed {
            snap,
            saved,
            index: i,
        });
        if self.closed.len() > MAX_CLOSED {
            self.closed.remove(0);
        }
    }

    fn remove_at(&mut self, i: usize) -> TabId {
        self.remember_closed(i);
        let removed = self.tabs.remove(i);
        self.evicted.retain(|e| *e != removed.id);
        if self.active == Some(removed.id) {
            let next = self
                .tabs
                .get(i)
                .or_else(|| i.checked_sub(1).and_then(|p| self.tabs.get(p)))
                .map(|t| t.id);
            self.active = None;
            if let Some(n) = next {
                self.focus(n);
            }
        }
        removed.id
    }

    /// Close a tab (even if dirty; check [`Workspace::is_dirty`] first to
    /// prompt). Its content is kept for [`Workspace::reopen_closed`].
    pub fn close(&mut self, id: TabId) -> bool {
        match self.idx(id) {
            Some(i) => {
                self.remove_at(i);
                true
            }
            None => false,
        }
    }

    /// Close every unpinned tab except `keep`. Returns the closed ids.
    pub fn close_others(&mut self, keep: TabId) -> Vec<TabId> {
        let ids: Vec<TabId> = self
            .tabs
            .iter()
            .filter(|t| t.id != keep && !t.pinned)
            .map(|t| t.id)
            .collect();
        self.close_many(&ids, Some(keep))
    }

    /// Close unpinned tabs to the right of `id`. Returns the closed ids.
    pub fn close_right(&mut self, id: TabId) -> Vec<TabId> {
        let Some(i) = self.idx(id) else { return vec![] };
        let ids: Vec<TabId> = self.tabs[i + 1..]
            .iter()
            .filter(|t| !t.pinned)
            .map(|t| t.id)
            .collect();
        self.close_many(&ids, Some(id))
    }

    fn close_many(&mut self, ids: &[TabId], focus_after: Option<TabId>) -> Vec<TabId> {
        for id in ids {
            if let Some(i) = self.idx(*id) {
                self.remember_closed(i);
                self.tabs.remove(i);
            }
        }
        self.evicted.retain(|e| !ids.contains(e));
        if let Some(a) = self.active
            && self.idx(a).is_none()
        {
            self.active = None;
            if let Some(f) = focus_after {
                self.focus(f);
            }
        }
        ids.to_vec()
    }

    /// Reopen the most recently closed tab, with its unsaved edits. Focuses the
    /// existing tab if the same request was opened again meanwhile.
    pub fn reopen_closed(&mut self) -> Option<TabId> {
        let closed = self.closed.pop()?;
        if let TabKind::Saved { collection, path } = &closed.snap.kind {
            let existing = self.tabs.iter().find(|t| {
                matches!(&t.kind, TabKind::Saved { collection: c, path: p } if c == collection && p == path)
            });
            if let Some(t) = existing {
                let id = t.id;
                self.focus(id);
                return Some(id);
            }
        }
        let id = self.restore_tab(closed.snap, closed.saved, Some(closed.index));
        self.focus(id);
        Some(id)
    }

    /// Number of tabs that can be reopened.
    pub fn closed_count(&self) -> usize {
        self.closed.len()
    }

    fn restore_tab(&mut self, snap: TabSnapshot, saved: Request, index: Option<usize>) -> TabId {
        let id = self.alloc();
        let pinned = snap.pinned;
        let tab = Tab {
            id,
            kind: snap.kind,
            title: snap.title,
            pinned,
            scroll: snap.scroll,
            last_used: 0,
            content: Content::Snap {
                saved,
                request: snap.request,
                extras: snap.extras,
            },
        };
        let at = match index {
            Some(i) if pinned => i.min(self.pinned_count()),
            Some(i) => i.clamp(self.pinned_count(), self.tabs.len()),
            None => self.tabs.len(),
        };
        self.tabs.insert(at, tab);
        id
    }

    /// Pin or unpin a tab. Pinned tabs stay at the left.
    pub fn pin(&mut self, id: TabId, pinned: bool) -> bool {
        let Some(i) = self.idx(id) else { return false };
        if self.tabs[i].pinned == pinned {
            return true;
        }
        let mut tab = self.tabs.remove(i);
        tab.pinned = pinned;
        let at = self.pinned_count();
        self.tabs.insert(at, tab);
        true
    }

    /// Duplicate a tab into a new unsaved scratch tab placed after it.
    pub fn duplicate(&mut self, id: TabId) -> Option<TabId> {
        let i = self.idx(id)?;
        let (snap, _) = self.tabs[i].to_snapshot();
        let (current, mut extras) = match (&self.tabs[i].content, snap.request) {
            (Content::Live(d), _) => (d.request().clone(), d.extras().clone()),
            (Content::Snap { saved, .. }, req) => {
                (req.unwrap_or_else(|| saved.clone()), snap.extras)
            }
        };
        let mut copy = current;
        copy.name = format!("{} Copy", title_for(&TabKind::Scratch, &copy.name));
        extras.fragment = extras.fragment.take();
        Some(self.insert_tab(TabKind::Scratch, blank_request(), copy, extras, i + 1))
    }

    /// Move a tab to `to` within its zone (pinned tabs stay among pinned).
    pub fn move_tab(&mut self, id: TabId, to: usize) -> bool {
        let Some(i) = self.idx(id) else { return false };
        let tab = self.tabs.remove(i);
        let pc = self.pinned_count();
        let at = if tab.pinned {
            to.min(pc)
        } else {
            to.clamp(pc, self.tabs.len())
        };
        self.tabs.insert(at, tab);
        true
    }

    /// Focus the next tab (wraps).
    pub fn next_tab(&mut self) -> Option<TabId> {
        self.step(1)
    }

    /// Focus the previous tab (wraps).
    pub fn prev_tab(&mut self) -> Option<TabId> {
        self.step(-1)
    }

    fn step(&mut self, dir: i64) -> Option<TabId> {
        let n = self.tabs.len() as i64;
        if n == 0 {
            return None;
        }
        let cur = self.active.and_then(|a| self.idx(a)).unwrap_or(0) as i64;
        let id = self.tabs[(cur + dir).rem_euclid(n) as usize].id;
        self.focus(id);
        Some(id)
    }

    /// Focus the tab at strip position `i`.
    pub fn focus_index(&mut self, i: usize) -> Option<TabId> {
        let id = self.tabs.get(i)?.id;
        self.focus(id);
        Some(id)
    }

    /// Serializable view of the whole strip.
    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            version: SESSION_VERSION,
            tabs: self.tabs.iter().map(|t| t.to_snapshot().0).collect(),
            active: self.active.and_then(|a| self.idx(a)),
        }
    }

    /// Rebuild from a snapshot. `load` returns the saved request for a
    /// `(collection, path)`; tabs whose file is gone become scratch tabs if
    /// they had unsaved content and are dropped otherwise.
    pub fn restore(
        snap: SessionSnapshot,
        max_live: usize,
        mut load: impl FnMut(usize, &str) -> Option<Request>,
    ) -> Self {
        let mut ws = Workspace::new(max_live);
        let mut active_idx = None;
        for (n, mut t) in snap.tabs.into_iter().enumerate() {
            let saved = match &t.kind {
                TabKind::Scratch => blank_request(),
                TabKind::Saved { collection, path } => match load(*collection, path) {
                    Some(r) => r,
                    None => match t.request.clone() {
                        Some(_) => {
                            t.kind = TabKind::Scratch;
                            blank_request()
                        }
                        None => continue,
                    },
                },
            };
            let id = ws.restore_tab(t, saved, None);
            if snap.active == Some(n) {
                active_idx = Some(id);
            }
        }
        // Pinned tabs must form a prefix.
        let (mut ordered, rest): (Vec<Tab>, Vec<Tab>) = std::mem::take(&mut ws.tabs)
            .into_iter()
            .partition(|t| t.pinned);
        ordered.extend(rest);
        ws.tabs = ordered;
        let focus = active_idx.or_else(|| ws.tabs.first().map(|t| t.id));
        if let Some(f) = focus {
            ws.focus(f);
        }
        ws
    }
}
