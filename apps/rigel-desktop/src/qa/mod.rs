//! `--qa=<case-id>`: the functional QA driver (see `docs/qa/README.md`).
//!
//! Runs one test case from `docs/qa/cases/` against the real window: a sequence of steps
//! (the same methods the buttons call), checks of what the window then holds, and a
//! window-only screenshot after the named steps, saved as
//! `$RIGEL_QA_OUT/<case-id>/NN-<step>.png`. The verdict goes to
//! `$RIGEL_QA_OUT/<case-id>/result.txt` (`PASS` or `FAIL` and one line per failed check)
//! and the exit code (0 pass, 1 fail, 75 "relaunch me": a case that spans an app restart).
//!
//! Only active with the flag: [`active`] is false in normal runs and nothing here runs.
//! QA runs keep secrets in memory (never the OS keychain), never check for updates, and use
//! the throwaway directories the runner (`scripts/qa/run.sh`) sets in `RIGEL_CONFIG_DIR`,
//! `RIGEL_CACHE_DIR` and `RIGEL_DATA_DIR`.

mod a;
mod b;
mod browser;
mod c;
mod d;
mod e;
mod f;
mod g;
mod h;
mod i;
mod m;
mod mouse;
mod n;
pub mod probe;
mod v;
mod ws;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::{App, AsyncWindowContext, Context, WeakEntity, Window};

use crate::app::AppView;
use crate::exec::RespState;
pub use probe::idiv;

static CASE: OnceLock<String> = OnceLock::new();

/// Remember the case named by `--qa=<id>` (call once, before the window opens).
pub fn set_case(id: &str) {
    let _ = CASE.set(id.to_owned());
    let _ = gpui_component::input::PROBE.set(probe::probe_any);
    browser::install();
}

/// True only in a `--qa` run.
pub fn active() -> bool {
    CASE.get().is_some()
}

/// The window size QA screenshots are taken at (logical pixels).
pub const WINDOW: (f32, f32) = (1280., 800.);

/// A case: its id, a title, and the steps.
pub struct Case {
    /// Id as in `docs/qa/cases/` (e.g. `D2.1`).
    pub id: &'static str,
    /// One line.
    pub title: &'static str,
    /// The steps.
    pub run: for<'a> fn(
        &'a mut Qa,
        &'a mut AsyncWindowContext,
    ) -> futures_util::future::LocalBoxFuture<'a, ()>,
    /// Data for a shared step function (e.g. the request path of `send_saved`).
    pub arg: &'static str,
    /// Expected status for request cases (0: not a request case).
    pub status: u16,
}

/// Every case the driver knows.
pub fn cases() -> Vec<Case> {
    let mut v = Vec::new();
    for list in [
        a::cases(),
        b::cases(),
        c::cases(),
        d::cases(),
        e::cases(),
        f::cases(),
        g::cases(),
        h::cases(),
        i::cases(),
        m::cases(),
        n::cases(),
        v::cases(),
    ] {
        v.extend(list);
    }
    v
}

/// Declare a case list: `cases![("A1.1", "title", fn_name), ...]`.
#[macro_export]
macro_rules! qa_cases {
    ($(($id:literal, $title:literal, $f:path)),* $(,)?) => {
        vec![$($crate::qa::Case {
            id: $id,
            title: $title,
            run: |q, cx| Box::pin($f(q, cx)),
            arg: "",
            status: 0,
        }),*]
    };
}

/// Declare request cases: open the saved request `path` from the sidebar, click Send, expect
/// `status` and every script test green: `qa_requests![("C1.1", "title", "path", 200), ...]`.
#[macro_export]
macro_rules! qa_requests {
    ($(($id:literal, $title:literal, $path:literal, $status:literal)),* $(,)?) => {
        vec![$($crate::qa::Case {
            id: $id,
            title: $title,
            run: |q, cx| Box::pin($crate::qa::send_saved(q, cx)),
            arg: $path,
            status: $status,
        }),*]
    };
}

/// The shared step of [`qa_requests!`] cases.
pub async fn send_saved(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let (path, status) = (q.arg, q.status);
    q.open_collection(cx).await;
    if !q.open(cx, path).await {
        return;
    }
    q.shot(cx, "request").await;
    let o = q.send(cx).await;
    q.expect_status(&o, status);
    if let Outcome::Response { tests, .. } = &o {
        q.note(format!("{} script tests ran", tests.len()));
    }
    q.shot(cx, "response").await;
    // The Tests tab shows the results when there are any.
    if matches!(&o, Outcome::Response { tests, .. } if !tests.is_empty())
        && q.click(cx, "Tests").await
    {
        q.shot(cx, "tests").await;
    }
}

/// State of one case run.
pub struct Qa {
    /// The app.
    pub view: WeakEntity<AppView>,
    /// Case id.
    pub id: String,
    /// Screenshot folder of this case.
    pub dir: PathBuf,
    /// 1 on the first launch; a relaunched case sees 2, 3...
    pub phase: u32,
    shots: u32,
    failures: Vec<String>,
    notes: Vec<String>,
    relaunch: bool,
    /// The case's `arg` (see [`Case::arg`]).
    pub arg: &'static str,
    /// The case's expected status (see [`Case::status`]).
    pub status: u16,
}

impl Qa {
    /// The collection the runner prepared (a temp copy of `testenv/api-server/collection`).
    pub fn collection(&self) -> PathBuf {
        std::env::var_os("RIGEL_QA_COLLECTION")
            .map(PathBuf::from)
            .unwrap_or_default()
    }

    /// The test API base URL (`http://127.0.0.1:<port>`).
    pub fn base_url(&self) -> String {
        std::env::var("RIGEL_QA_BASE_URL").unwrap_or_default()
    }

    /// A file or folder of the QA test data (`docs/qa/data/<rel>`; `RIGEL_QA_DATA` overrides
    /// the folder).
    pub fn data(&self, rel: &str) -> PathBuf {
        std::env::var_os("RIGEL_QA_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/qa/data"))
            })
            .join(rel)
    }

    /// Open the command palette (⌘K), type `text` and press Enter, as a user runs a
    /// command that has no shortcut.
    pub async fn palette(&mut self, cx: &mut AsyncWindowContext, text: &str) -> bool {
        self.key(cx, "cmd-k");
        if !self
            .wait(cx, "the command palette", 5, |v, _| v.palette.is_some())
            .await
        {
            return false;
        }
        self.type_text(cx, text);
        sleep(cx, 250).await;
        self.key(cx, "enter");
        sleep(cx, 300).await;
        true
    }

    /// A scratch directory for this case (under the runner's temp root).
    pub fn scratch(&self) -> PathBuf {
        let root = std::env::var_os("RIGEL_QA_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let d = root.join(format!("case-{}", self.id));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    /// Run `f` on the app (as a button handler would).
    pub fn act<R>(
        &mut self,
        cx: &mut AsyncWindowContext,
        f: impl FnOnce(&mut AppView, &mut Window, &mut Context<AppView>) -> R,
    ) -> Option<R> {
        let r = self.view.update_in(cx, f).ok();
        if r.is_none() {
            self.fail("the window is gone");
        }
        r
    }

    /// Read the app.
    pub fn read<R>(
        &mut self,
        cx: &mut AsyncWindowContext,
        f: impl FnOnce(&AppView, &App) -> R,
    ) -> Option<R> {
        self.view.update(cx, |v, cx| f(v, cx)).ok()
    }

    /// Wait (up to `secs`) until `ok` holds; a timeout is a failed check named `what`.
    pub async fn wait(
        &mut self,
        cx: &mut AsyncWindowContext,
        what: &str,
        secs: u64,
        mut ok: impl FnMut(&AppView, &App) -> bool,
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if self.view.update(cx, |v, cx| ok(v, cx)).unwrap_or(false) {
                return true;
            }
            if Instant::now() > deadline {
                self.fail(format!("timed out waiting for {what}"));
                return false;
            }
            sleep(cx, 50).await;
        }
    }

    /// Record a check.
    pub fn check(&mut self, what: impl Into<String>, ok: bool) -> bool {
        let what = what.into();
        if ok {
            self.notes.push(format!("ok: {what}"));
        } else {
            self.fail(what);
        }
        ok
    }

    /// Record a check comparing two values.
    pub fn eq<T: PartialEq + std::fmt::Debug>(&mut self, what: &str, got: T, want: T) -> bool {
        let ok = got == want;
        self.check(format!("{what}: got {got:?}, want {want:?}"), ok)
    }

    /// Record a check that `text` contains `needle`.
    pub fn contains(&mut self, what: &str, text: &str, needle: &str) -> bool {
        let ok = text.contains(needle);
        let shown: String = text.chars().take(300).collect();
        self.check(format!("{what}: {needle:?} in {shown:?}"), ok)
    }

    /// Record a failure.
    pub fn fail(&mut self, what: impl Into<String>) {
        let what = what.into();
        eprintln!("qa {}: FAIL {what}", self.id);
        self.failures.push(what);
    }

    /// Add a note to the result file.
    pub fn note(&mut self, what: impl Into<String>) {
        self.notes.push(what.into());
    }

    /// Ask the runner to start the app again with the same directories (phase + 1).
    pub fn relaunch(&mut self) {
        self.relaunch = true;
    }

    /// Let the window settle, then save a window-only screenshot `NN-<step>.png`.
    pub async fn shot(&mut self, cx: &mut AsyncWindowContext, step: &str) {
        self.shots += 1;
        let _ = cx.update(|window, _| window.refresh());
        sleep(cx, 450).await;
        let name = format!("{:02}-{step}.png", self.shots + (self.phase - 1) * 50);
        let path = self.dir.join(name);
        let p2 = path.clone();
        let res = cx
            .background_executor()
            .spawn(async move { capture(&p2) })
            .await;
        if let Err(e) = res {
            self.note(format!("screenshot {} skipped: {e}", path.display()));
        }
    }

    // ---- the user's hands ----------------------------------------------------------

    /// Find the element `key` in the window as drawn now (waits up to 3 s for it).
    pub async fn find(&mut self, cx: &mut AsyncWindowContext, key: &str) -> Option<probe::Mark> {
        probe::clear();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let _ = cx.update(|w, _| w.refresh());
            sleep(cx, 40).await;
            if let Some(m) = probe::get(key) {
                return Some(m);
            }
            if Instant::now() > deadline {
                return None;
            }
        }
    }

    /// True when `key` is drawn now (no failure recorded either way).
    pub async fn shown(&mut self, cx: &mut AsyncWindowContext, key: &str) -> bool {
        probe::clear();
        for _ in 0..4 {
            let _ = cx.update(|w, _| w.refresh());
            sleep(cx, 40).await;
        }
        probe::get(key).is_some_and(|m| m.visible.size.width > gpui::px(1.))
    }

    /// Point the mouse at `key`; checks it is drawn, inside the window, not clipped and not
    /// covered. Returns where it pointed.
    pub async fn point_at(
        &mut self,
        cx: &mut AsyncWindowContext,
        key: &str,
    ) -> Option<gpui::Point<gpui::Pixels>> {
        // Sidebar rows below the fold are not drawn: scroll the list to them first.
        if key.starts_with("row-") {
            self.scroll_to_find(cx, "sidebar-body", key).await;
        }
        let Some(mut m) = self.find(cx, key).await else {
            let stem: String = key.chars().take_while(|c| *c != '-').collect();
            let mut near = probe::keys(&stem);
            near.sort();
            near.truncate(8);
            let total = probe::keys("").len();
            self.fail(format!(
                "UI: element {key:?} is not shown (drawn: {near:?}, {total} elements in all)"
            ));
            return None;
        };
        let viewport = cx
            .update(|w, _| w.viewport_size())
            .unwrap_or_else(|_| gpui::size(gpui::px(0.), gpui::px(0.)));
        let win = gpui::Bounds::new(gpui::point(gpui::px(0.), gpui::px(0.)), viewport);
        let area =
            |b: gpui::Bounds<gpui::Pixels>| f32::from(b.size.width) * f32::from(b.size.height);
        let mut vis = m.visible.intersect(&win);
        // Partly scrolled out of its scrolling parent: scroll it in with the wheel, as a
        // user would.
        for _ in 0..6 {
            if area(vis) >= 0.95 * area(m.bounds) {
                break;
            }
            let clip = m.clip.intersect(&win);
            if area(clip) < 4.0 {
                break;
            }
            let (top, bottom) = (f32::from(m.bounds.top()), f32::from(m.bounds.bottom()));
            let (ctop, cbottom) = (f32::from(clip.top()), f32::from(clip.bottom()));
            let dy = if bottom > cbottom {
                -(bottom - cbottom + 8.0)
            } else if top < ctop {
                ctop - top + 8.0
            } else {
                break;
            };
            let at = clip.center();
            self.mouse(mouse::Kind::Move, at, 0);
            if let Err(e) = mouse::scroll(f32::from(at.x), f32::from(at.y), dy.round() as i32) {
                self.fail(format!("scroll: {e}"));
                break;
            }
            sleep(cx, 120).await;
            match self.find(cx, key).await {
                Some(n) => {
                    m = n;
                    vis = m.visible.intersect(&win);
                }
                None => break,
            }
        }
        // A sidebar row cut by the list edge: the wheel does not reach the virtual list
        // (see `scroll_to_find`), so scroll the list as the wheel would.
        if area(vis) < 0.95 * area(m.bounds)
            && let Some(ix) = key
                .strip_prefix("row-")
                .and_then(|n| n.parse::<usize>().ok())
        {
            self.act(cx, move |v, _, cx| {
                v.sidebar_scroll
                    .scroll_to_item(v.sidebar_list_ix(ix), gpui::ScrollStrategy::Center);
                cx.notify();
            });
            sleep(cx, 120).await;
            if let Some(n) = self.find(cx, key).await {
                m = n;
                vis = m.visible.intersect(&win);
            }
        }
        if area(vis) < 0.4 * area(m.bounds) || area(vis) < 4.0 {
            self.fail(format!(
                "UI: element {key:?} is clipped or outside the window ({:?} visible of {:?})",
                vis, m.bounds
            ));
            return None;
        }
        let pos = vis.center();
        // Another app came to the front (a notification, the user): an inactive window gets
        // no hover, so bring this one back before checking what the mouse reaches.
        let inactive = cx.update(|w, _| !w.is_window_active()).unwrap_or(false);
        if inactive {
            let _ = cx.update(|w, _| w.activate_window());
            sleep(cx, 300).await;
        }
        self.mouse(mouse::Kind::Move, pos, 0);
        // Is it the element the mouse reaches (not under an overlay)?
        probe::clear();
        let mut hovered = false;
        // The first frame after the move can still be the one drawn before the move was
        // handled (not hovered yet): keep looking, and send the move again now and then
        // (a busy window or a user's own mouse can swallow one), until a frame says hovered.
        for n in 0..50 {
            if n == 15 || n == 30 {
                self.mouse(mouse::Kind::Move, pos, 0);
            }
            let _ = cx.update(|w, _| w.refresh());
            sleep(cx, 40).await;
            if probe::get(key).is_some_and(|m| m.hovered) {
                hovered = true;
                break;
            }
        }
        if !hovered {
            self.fail(format!("UI: element {key:?} is covered by something else"));
            return None;
        }
        Some(pos)
    }

    /// One mouse event through AppKit to this window (never inside an app update: gpui
    /// handles it synchronously).
    fn mouse(&mut self, kind: mouse::Kind, at: gpui::Point<gpui::Pixels>, clicks: i64) {
        if let Err(e) = mouse::send(kind, f32::from(at.x), f32::from(at.y), clicks) {
            self.fail(format!("mouse {kind:?}: {e}"));
        }
    }

    /// Click `key` with the left button, as the mouse would (hit-testing, focus, on_click).
    pub async fn click(&mut self, cx: &mut AsyncWindowContext, key: &str) -> bool {
        self.click_with(cx, key, gpui::MouseButton::Left, 1).await
    }

    /// Right-click `key` (context menus).
    pub async fn right_click(&mut self, cx: &mut AsyncWindowContext, key: &str) -> bool {
        self.click_with(cx, key, gpui::MouseButton::Right, 1).await
    }

    async fn click_with(
        &mut self,
        cx: &mut AsyncWindowContext,
        key: &str,
        button: gpui::MouseButton,
        count: usize,
    ) -> bool {
        let Some(pos) = self.point_at(cx, key).await else {
            return false;
        };
        let (down, up) = match button {
            gpui::MouseButton::Right => (mouse::Kind::RightDown, mouse::Kind::RightUp),
            _ => (mouse::Kind::LeftDown, mouse::Kind::LeftUp),
        };
        self.mouse(down, pos, count as i64);
        self.mouse(up, pos, count as i64);
        sleep(cx, 120).await;
        true
    }

    /// Click the text field `key`, select what it holds and type `text` key by key.
    pub async fn type_into(&mut self, cx: &mut AsyncWindowContext, key: &str, text: &str) -> bool {
        if !self.click(cx, key).await {
            return false;
        }
        self.key(cx, "cmd-a");
        self.key(cx, "backspace");
        self.type_text(cx, text);
        sleep(cx, 80).await;
        true
    }

    /// Type `text` into whatever has focus.
    pub fn type_text(&mut self, cx: &mut AsyncWindowContext, text: &str) {
        for ch in text.chars() {
            let s = ch.to_string();
            let ks = gpui::Keystroke {
                modifiers: gpui::Modifiers::default(),
                key: match ch {
                    ' ' => "space".into(),
                    '\n' => "enter".into(),
                    _ => s.clone(),
                },
                key_char: Some(s),
            };
            let mut ks = ks;
            no_text(&mut ks);
            let _ = cx.update(|w, cx| w.dispatch_keystroke(ks, cx));
        }
    }

    /// Drag `from` and drop it on `to` with the mouse.
    pub async fn drag(&mut self, cx: &mut AsyncWindowContext, from: &str, to: &str) -> bool {
        let Some(a) = self.point_at(cx, from).await else {
            return false;
        };
        let Some(b) = self.find(cx, to).await.map(|m| m.visible.center()) else {
            self.fail(format!("UI: drop target {to:?} is not shown"));
            return false;
        };
        self.mouse(mouse::Kind::LeftDown, a, 1);
        // Move in steps so the drag starts and the target sees it.
        for i in 1..=6 {
            let t = i as f32 / 6.0;
            let p = gpui::point(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
            self.mouse(mouse::Kind::LeftDrag, p, 1);
            let _ = cx.update(|w, _| w.refresh());
            sleep(cx, 40).await;
        }
        self.mouse(mouse::Kind::LeftUp, b, 1);
        sleep(cx, 150).await;
        true
    }

    /// The text fields drawn inside `container`, in reading order (top to bottom, left to
    /// right), as probe keys.
    pub async fn inputs_in(&mut self, cx: &mut AsyncWindowContext, container: &str) -> Vec<String> {
        self.keys_in(cx, container, "input-").await
    }

    /// The elements keyed `prefix…` drawn inside `container`, in reading order.
    pub async fn keys_in(
        &mut self,
        cx: &mut AsyncWindowContext,
        container: &str,
        prefix: &str,
    ) -> Vec<String> {
        let Some(c) = self.find(cx, container).await else {
            self.fail(format!("UI: {container:?} is not shown"));
            return vec![];
        };
        let mut v: Vec<(f32, f32, String)> = probe::keys(prefix)
            .into_iter()
            .filter_map(|k| {
                let m = probe::get(&k)?;
                let ctr = m.bounds.center();
                c.bounds
                    .contains(&ctr)
                    .then(|| (f32::from(ctr.y), f32::from(ctr.x), k))
            })
            .collect();
        v.sort_by(|a, b| {
            ((a.0 / 4.0).round(), a.1)
                .partial_cmp(&((b.0 / 4.0).round(), b.1))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        v.into_iter().map(|t| t.2).collect()
    }

    /// Click the `n`th text field inside `container` and type `text`.
    pub async fn fill_nth(
        &mut self,
        cx: &mut AsyncWindowContext,
        container: &str,
        n: usize,
        text: &str,
    ) -> bool {
        let keys = self.inputs_in(cx, container).await;
        match keys.get(n) {
            Some(k) => {
                let k = k.clone();
                self.type_into(cx, &k, text).await
            }
            None => {
                self.fail(format!(
                    "UI: no text field #{n} in {container:?} ({} found)",
                    keys.len()
                ));
                false
            }
        }
    }

    /// Click the code editor and replace its text by typing `text`.
    pub async fn type_in_editor(&mut self, cx: &mut AsyncWindowContext, text: &str) -> bool {
        self.type_in_editor_n(cx, 0, text).await
    }

    /// Click the `n`th code editor of the request panel (GraphQL: 0 query, 1 variables) and
    /// replace its text by typing `text`.
    pub async fn type_in_editor_n(
        &mut self,
        cx: &mut AsyncWindowContext,
        n: usize,
        text: &str,
    ) -> bool {
        let eds = self.keys_in(cx, "request-panel", "code-editor-").await;
        let Some(key) = eds.get(n).cloned() else {
            self.fail(format!("UI: no code editor #{n} ({} drawn)", eds.len()));
            return false;
        };
        if !self.click(cx, &key).await {
            return false;
        }
        self.key(cx, "cmd-a");
        self.key(cx, "backspace");
        self.type_text(cx, text);
        sleep(cx, 150).await;
        true
    }

    /// The probe key of a text field.
    pub fn input_key(input: &gpui::Entity<gpui_component::input::InputState>) -> String {
        format!("input-{}", input.entity_id())
    }

    /// Click the field `input` and type `text` into it (replacing what it holds).
    pub async fn fill(
        &mut self,
        cx: &mut AsyncWindowContext,
        input: Option<gpui::Entity<gpui_component::input::InputState>>,
        text: &str,
    ) -> bool {
        let Some(input) = input else {
            self.fail("UI: the text field does not exist");
            return false;
        };
        let key = Self::input_key(&input);
        if !self.type_into(cx, &key, text).await {
            return false;
        }
        let got = self
            .view
            .update(cx, |_, cx| input.read(cx).value().to_string())
            .unwrap_or_default();
        self.check(
            format!("typed {text:?} into the field (it holds {got:?})"),
            got == text,
        )
    }

    /// The sidebar row key of `path` (`row-<n>`).
    pub fn row_key(&mut self, cx: &mut AsyncWindowContext, path: &str) -> String {
        let ix = self
            .read(cx, |v, _| {
                v.rows.iter().position(|r| r.path.as_ref() == path)
            })
            .flatten();
        match ix {
            Some(i) => format!("row-{i}"),
            None => format!("row-of-{path}"),
        }
    }

    /// The request tab key of `src` (`tab-<n>`).
    pub fn tab_key(&mut self, cx: &mut AsyncWindowContext, src: &str) -> String {
        let ix = self
            .read(cx, |v, _| {
                v.tabs.iter().position(|t| t.src.as_deref() == Some(src))
            })
            .flatten();
        match ix {
            Some(i) => format!("tab-{i}"),
            None => format!("tab-of-{src}"),
        }
    }

    /// With a context menu open, click its item whose label starts with `label`.
    pub async fn ctx_click(&mut self, cx: &mut AsyncWindowContext, label: &str) -> bool {
        let l = label.to_owned();
        let ix = self
            .read(cx, |v, _| {
                let m = v.menu.as_ref()?;
                crate::chrome::menu_items(&m.target, v)
                    .iter()
                    .position(|(n, _, _)| n.starts_with(&l))
            })
            .flatten();
        match ix {
            Some(i) => self.click(cx, &format!("ctx-{i}")).await,
            None => {
                self.fail(format!("UI: no open context menu with {label:?}"));
                false
            }
        }
    }

    /// Right-click `key` and pick `label` from its context menu.
    pub async fn context(
        &mut self,
        cx: &mut AsyncWindowContext,
        key: &str,
        label: &str,
        shot: Option<&str>,
    ) -> bool {
        if !self.right_click(cx, key).await {
            return false;
        }
        let open = self
            .wait(cx, &format!("the context menu of {key}"), 3, |v, _| {
                v.menu.is_some()
            })
            .await;
        if !open {
            return false;
        }
        if let Some(s) = shot {
            self.shot(cx, s).await;
        }
        self.ctx_click(cx, label).await
    }

    /// Click a request-section tab by its panel id (`params`, `auth`, `headers`, `body`...).
    pub async fn panel(&mut self, cx: &mut AsyncWindowContext, id: &str) -> bool {
        self.click(cx, id).await
    }

    // ---- shared steps -------------------------------------------------------------

    /// Press a key chord (`cmd-enter`, `escape`...) as the keyboard would.
    pub fn key(&mut self, cx: &mut AsyncWindowContext, chord: &str) {
        match gpui::Keystroke::parse(chord) {
            Ok(mut ks) => {
                no_text(&mut ks);
                let _ = cx.update(|w, cx| w.dispatch_keystroke(ks, cx));
            }
            Err(e) => self.fail(format!("bad chord {chord}: {e:?}")),
        }
    }

    /// Dispatch an action (menu item / palette command).
    pub fn action(&mut self, cx: &mut AsyncWindowContext, a: Box<dyn gpui::Action>) {
        let _ = cx.update(|w, cx| w.dispatch_action(a, cx));
    }

    /// Resize the window (logical pixels).
    pub fn resize(&mut self, cx: &mut AsyncWindowContext, w: f32, h: f32) {
        let _ = cx.update(|win, _| win.resize(gpui::size(gpui::px(w), gpui::px(h))));
    }

    /// Click the URL bar of the active tab and type `text` into it.
    pub async fn set_url(&mut self, cx: &mut AsyncWindowContext, text: &str) -> bool {
        let input = self.read(cx, |v, _| v.url_input.clone());
        let Some(input) = input else { return false };
        let key = Self::input_key(&input);
        if !self.shown(cx, &key).await && !self.click(cx, "url-preview").await {
            return false;
        }
        let input = self.read(cx, |v, _| v.url_input.clone());
        self.fill(cx, input, text).await
    }

    /// The active tab's request as the draft holds it.
    pub fn request(&mut self, cx: &mut AsyncWindowContext) -> Option<rigel_model::Request> {
        self.read(cx, |v, cx| {
            v.active_live().map(|l| l.draft.read(cx).request.clone())
        })
        .flatten()
    }

    /// Open the prepared collection, wait for it, pick environment `local`.
    pub async fn open_collection(&mut self, cx: &mut AsyncWindowContext) -> bool {
        let root = self.collection();
        self.open_dir(cx, root).await
    }

    /// Open a collection folder and wait for it, then pick environment `local` in the
    /// title bar. (The folder itself comes from the OS folder picker, which has no in-app
    /// UI to click: this calls what the picker's answer calls.)
    pub async fn open_dir(&mut self, cx: &mut AsyncWindowContext, root: PathBuf) -> bool {
        let want = root.clone();
        self.act(cx, move |v, w, cx| v.open_workspace(root, w, cx));
        let ok = self
            .wait(cx, "the project to open", 30, |v, _| {
                v.opening.is_none() && v.ws.as_ref().is_some_and(|w| same(&w.root, &want))
            })
            .await;
        let has_local = self
            .read(cx, |v, _| {
                v.ws.as_ref()
                    .is_some_and(|w| w.envs.iter().any(|e| e.name == "local"))
            })
            .unwrap_or(false);
        if ok && has_local {
            self.pick_env(cx, "local").await;
        }
        ok
    }

    /// Pick an environment by name in the title-bar environment switcher.
    pub async fn pick_env(&mut self, cx: &mut AsyncWindowContext, name: &str) -> bool {
        let n = name.to_owned();
        let ix = self
            .read(cx, |v, _| {
                v.ws.as_ref()
                    .and_then(|w| w.envs.iter().position(|e| e.name == n))
            })
            .flatten();
        let Some(ix) = ix else {
            self.fail(format!("no environment {name}"));
            return false;
        };
        if !self.click(cx, "env-switch").await {
            return false;
        }
        if !self.click(cx, &format!("env-{}", ix + 1)).await {
            return false;
        }
        let n = name.to_owned();
        self.wait(cx, &format!("environment {name} active"), 3, move |v, _| {
            v.ws.as_ref().is_some_and(|w| {
                w.active_env
                    .and_then(|i| w.envs.get(i))
                    .is_some_and(|e| e.name == n)
            })
        })
        .await
    }

    /// Show the sidebar row of `rel` (clicking its collapsed parent folders open).
    pub async fn reveal_row(&mut self, cx: &mut AsyncWindowContext, rel: &str) -> String {
        let parts: Vec<&str> = rel.split('/').collect();
        for i in 1..parts.len() {
            let folder = parts[..i].join("/");
            let f2 = folder.clone();
            let open = self
                .read(cx, move |v, _| v.expanded.contains(&f2))
                .unwrap_or(false);
            if !open {
                let key = self.row_key(cx, &folder);
                self.scroll_to_find(cx, "sidebar-body", &key).await;
                self.click(cx, &key).await;
                let f3 = folder.clone();
                self.wait(cx, &format!("folder {folder} to expand"), 3, move |v, _| {
                    v.expanded.contains(&f3)
                })
                .await;
            }
        }
        let key = self.row_key(cx, rel);
        self.scroll_to_find(cx, "sidebar-body", &key).await;
        key
    }

    /// Scroll `container` with the mouse wheel (down, then back up) until `key` is drawn.
    pub async fn scroll_to_find(
        &mut self,
        cx: &mut AsyncWindowContext,
        container: &str,
        key: &str,
    ) -> bool {
        if self.shown(cx, key).await {
            return true;
        }
        let Some(c) = self.find(cx, container).await else {
            self.note(format!("scroll: {container:?} is not drawn"));
            return false;
        };
        let at = c.visible.center();
        self.mouse(mouse::Kind::Move, at, 0);
        for dir in [-1, 1] {
            for _ in 0..12 {
                if mouse::scroll(f32::from(at.x), f32::from(at.y), dir * 120).is_err() {
                    break;
                }
                if self.shown(cx, key).await {
                    return true;
                }
            }
        }
        // Synthetic wheel events reach overflow containers but not the sidebar's virtual
        // list in a live window (the wheel itself is covered by the gpui test
        // `wheel_scrolls_the_sidebar`): scroll the list as the wheel would, then click.
        if container == "sidebar-body"
            && let Some(ix) = key
                .strip_prefix("row-")
                .and_then(|n| n.parse::<usize>().ok())
        {
            self.act(cx, move |v, _, cx| {
                v.sidebar_scroll
                    .scroll_to_item(v.sidebar_list_ix(ix), gpui::ScrollStrategy::Center);
                cx.notify();
            });
            if self.shown(cx, key).await {
                return true;
            }
        }
        false
    }

    /// Open a request by clicking its sidebar row; waits for its tab.
    pub async fn open(&mut self, cx: &mut AsyncWindowContext, rel: &str) -> bool {
        let key = self.reveal_row(cx, rel).await;
        if !self.click(cx, &key).await {
            return false;
        }
        let r = rel.to_owned();
        self.wait(cx, &format!("tab {rel}"), 10, move |v, _| {
            v.tabs
                .get(v.active)
                .is_some_and(|t| t.src.as_deref() == Some(r.as_str()) && t.live.is_some())
        })
        .await
    }

    fn resp_marker(&mut self, cx: &mut AsyncWindowContext) -> usize {
        self.read(cx, |v, cx| {
            v.active_live()
                .map_or(0, |l| match l.resp.read(cx).state() {
                    RespState::Done(r) => std::sync::Arc::as_ptr(r) as usize,
                    RespState::Error(e) => e.as_ptr() as usize ^ e.len(),
                    _ => 0,
                })
        })
        .unwrap_or(0)
    }

    /// Click Send on the active tab and wait for the new result.
    pub async fn send(&mut self, cx: &mut AsyncWindowContext) -> Outcome {
        let before = self.resp_marker(cx);
        if !self.click(cx, "send").await {
            return Outcome::None;
        }
        self.wait_new_outcome(cx, before).await
    }

    /// Wait for a result other than the one marked `before`.
    pub async fn wait_new_outcome(
        &mut self,
        cx: &mut AsyncWindowContext,
        before: usize,
    ) -> Outcome {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let now = self.resp_marker(cx);
            if now != 0 && now != before {
                break;
            }
            sleep(cx, 50).await;
        }
        self.wait_outcome(cx).await
    }

    /// Wait for the active tab's response (or error) after a send.
    pub async fn wait_outcome(&mut self, cx: &mut AsyncWindowContext) -> Outcome {
        let mut out = Outcome::None;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let got = self
                .view
                .update(cx, |v, cx| {
                    let live = v.active_live()?;
                    match live.resp.read(cx).state() {
                        RespState::Done(r) => Some(Outcome::Response {
                            status: r.status,
                            body: String::from_utf8_lossy(&r.body).into_owned(),
                            tests: r
                                .tests
                                .iter()
                                .map(|t| {
                                    (t.name.clone(), t.status != rigel_script::TestStatus::Failed)
                                })
                                .collect(),
                        }),
                        RespState::Error(e) => Some(Outcome::Error(e.clone())),
                        _ => None,
                    }
                })
                .ok()
                .flatten();
            if let Some(o) = got {
                out = o;
                break;
            }
            sleep(cx, 50).await;
        }
        if matches!(out, Outcome::None) {
            self.fail("no response within 30 s");
        }
        out
    }

    /// Check a response with `status` and every script test passing.
    pub fn expect_status(&mut self, o: &Outcome, status: u16) -> bool {
        match o {
            Outcome::Response {
                status: s, tests, ..
            } => {
                let ok = self.eq("status", *s, status);
                for (name, passed) in tests {
                    if !passed {
                        self.fail(format!("test failed: {name}"));
                    }
                }
                ok
            }
            Outcome::Error(e) => {
                self.fail(format!(
                    "expected status {status}, the window shows an error: {e}"
                ));
                false
            }
            Outcome::None => false,
        }
    }

    fn finish(&mut self) -> i32 {
        let mut text = String::new();
        let verdict = if self.failures.is_empty() {
            "PASS"
        } else {
            "FAIL"
        };
        text.push_str(verdict);
        text.push('\n');
        for f in &self.failures {
            text.push_str(&format!("fail: {f}\n"));
        }
        for n in &self.notes {
            text.push_str(&format!("{n}\n"));
        }
        let file = self.dir.join(if self.phase > 1 {
            format!("result-{}.txt", self.phase)
        } else {
            "result.txt".into()
        });
        let _ = std::fs::write(file, text);
        eprintln!("qa {}: {verdict}", self.id);
        if !self.failures.is_empty() {
            1
        } else if self.relaunch {
            75
        } else {
            0
        }
    }
}

/// What a send produced.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// Nothing (timed out).
    None,
    /// A response.
    Response {
        /// Status code.
        status: u16,
        /// Body as text.
        body: String,
        /// Script tests (name, passed).
        tests: Vec<(String, bool)>,
    },
    /// An error shown instead of a response.
    Error(String),
}

impl Outcome {
    /// Response body (empty for errors).
    pub fn body(&self) -> &str {
        match self {
            Outcome::Response { body, .. } => body,
            _ => "",
        }
    }
    /// Error text (empty for responses).
    pub fn error(&self) -> &str {
        match self {
            Outcome::Error(e) => e,
            _ => "",
        }
    }
    /// Status (0 for errors).
    pub fn status(&self) -> u16 {
        match self {
            Outcome::Response { status, .. } => *status,
            _ => 0,
        }
    }
}

fn same(a: &Path, b: &Path) -> bool {
    a == b || a.canonicalize().ok() == b.canonicalize().ok()
}

/// Sleep on the app's executor.
/// `dispatch_keystroke` simulates an IME and would type "\n" / "\t" into the focused
/// field for Enter / Tab when no binding stops them. On macOS those keys reach a field as
/// commands (`insertNewline:`), never as text, so give them an empty text.
fn no_text(ks: &mut gpui::Keystroke) {
    if matches!(ks.key.as_str(), "enter" | "tab") {
        ks.key_char = Some(String::new());
    }
}

pub async fn sleep(cx: &mut AsyncWindowContext, ms: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(ms))
        .await;
}

/// Capture this process's window into `path` (macOS; elsewhere an error).
fn capture(path: &Path) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("screenshots are macOS only".into());
    }
    let helper = std::env::var_os("RIGEL_QA_WINID").ok_or("RIGEL_QA_WINID is not set")?;
    let out = std::process::Command::new(helper)
        .arg(std::process::id().to_string())
        .output()
        .map_err(|e| e.to_string())?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if id.is_empty() {
        return Err("no on-screen window of this process".into());
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let st = std::process::Command::new("screencapture")
        .args(["-x", "-o", "-l", &id])
        .arg(path)
        .status()
        .map_err(|e| e.to_string())?;
    if !st.success() || !path.is_file() {
        return Err(format!("screencapture failed ({st})"));
    }
    let _ = std::process::Command::new("sips")
        .args(["-Z", "1600"])
        .arg(path)
        .stdout(std::process::Stdio::null())
        .status();
    Ok(())
}

/// Print every case (`--qa=list`): `id<TAB>title`.
pub fn print_list() {
    for c in cases() {
        println!("{}\t{}", c.id, c.title);
    }
}

/// Run the case named by `--qa`, write its result, and exit the process.
pub async fn run(view: WeakEntity<AppView>, cx: &mut AsyncWindowContext) {
    let id = CASE.get().cloned().unwrap_or_default();
    let out = std::env::var_os("RIGEL_QA_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("docs/qa/screens"));
    let phase = std::env::var("RIGEL_QA_PHASE")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(1);
    let dir = out.join(&id);
    if phase == 1 {
        // A fresh run replaces the case's old screenshots.
        let _ = std::fs::remove_dir_all(&dir);
    }
    let _ = std::fs::create_dir_all(&dir);
    let mut q = Qa {
        view: view.clone(),
        id: id.clone(),
        dir,
        phase,
        shots: 0,
        failures: Vec::new(),
        notes: Vec::new(),
        relaunch: false,
        arg: "",
        status: 0,
    };
    // Let the first frame and any session restore settle.
    sleep(cx, 600).await;
    match cases().into_iter().find(|c| c.id == id) {
        Some(c) => {
            q.arg = c.arg;
            q.status = c.status;
            (c.run)(&mut q, cx).await
        }
        None => q.fail(format!("unknown case {id} (see --qa=list)")),
    }
    let code = q.finish();
    let _ = view.update(cx, |v, cx| v.flush_session(cx));
    sleep(cx, 300).await;
    std::process::exit(code);
}
