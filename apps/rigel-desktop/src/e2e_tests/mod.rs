//! Desktop end-to-end tests: real gpui windows driven the way a user drives them
//! (open a collection, pick a request or protocol, send / connect, read what the
//! window shows) against the local servers of `rigel-testkit`. No network.
//!
//! Every behaviour comes as a pair: `<type>_<option>_passes` and
//! `<type>_<option>_fails_correctly`, the latter proving a wrong server answer is
//! shown as a red test with the failure text and the right counts.

mod autocomplete;
mod autosave;
mod compose_import;
mod connections;
mod database;
mod disk_conflict;
mod http;
mod import_curl;
mod import_export;
mod integrations_layout;
mod kube;
mod oauth;
mod open_folder;
mod projects;
mod protocol_run;
mod protocols;
mod qa_conn_window;
mod qa_database;
mod qa_db_connections;
mod qa_inbox;
mod qa_kafka;
mod qa_live;
mod qa_messaging;
mod qa_protocols;
mod qa_services;
mod qa_traffic;
mod qa_ui;
mod rail;
mod runner;
mod safety;
mod saving;
mod sidebar;
mod tabs;
mod traffic;
mod validation;
mod vcs;
mod workspace_view;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_component::Root;

use crate::app::AppView;
use crate::exec::{Resp, RespState};

/// Initialise the global state every window needs.
pub fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::actions::bind(cx);
        crate::widgets::editor::bind(cx);
        crate::theme::set_dark(cx, true);
    });
}

/// [`wait_until`] for an open flow: on timeout the panic says what the view is showing
/// (open state, welcome message, tabs), so a CI failure names the cause.
pub fn wait_until_opened(
    cx: &mut VisualTestContext,
    view: &gpui::Entity<crate::app::AppView>,
    what: &str,
    mut ok: impl FnMut(&crate::app::AppView) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        if view.read_with(cx, |v, _| ok(v)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let status = view.read_with(cx, |v, _| {
        use crate::open_ui::OpenState;
        let opening = match &v.opening {
            None => "idle".to_owned(),
            Some(OpenState::Loading { root, shown, .. }) => {
                format!("loading {} (shown {shown})", root.display())
            }
            Some(OpenState::Choose { root, found, .. }) => {
                format!("chooser for {} ({} found)", root.display(), found.len())
            }
            Some(OpenState::NoCollection { root, .. }) => {
                format!("no folder in {}", root.display())
            }
            Some(OpenState::NoProject { root, .. }) => {
                format!("no project around {}", root.display())
            }
            Some(OpenState::Failed { root, message }) => {
                format!("FAILED {}: {message}", root.display())
            }
        };
        format!(
            "open: {opening}; ws: {:?}; tabs: {}; welcome message: {:?}",
            v.ws.as_ref().map(|w| w.root.clone()),
            v.tabs.len(),
            v.welcome.message
        )
    });
    panic!("timed out waiting for {what}: {status}");
}

/// Poll with real sleeps (the engines run on the shared tokio runtime).
pub fn wait_until(
    cx: &mut VisualTestContext,
    what: &str,
    mut ok: impl FnMut(&mut VisualTestContext) -> bool,
) {
    // A 30 s deadline: shared CI runners (Windows especially) can take several seconds to
    // open a collection on a background thread while other tests run.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        if ok(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

/// Open any view as the root of a test window.
pub fn open_view<V: gpui::Render + 'static>(
    cx: &mut TestAppContext,
    make: impl FnOnce(&mut gpui::Window, &mut gpui::Context<V>) -> V + 'static,
) -> (Entity<V>, &mut VisualTestContext) {
    init(cx);
    let slot: Rc<RefCell<Option<Entity<V>>>> = Rc::default();
    let s2 = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| make(window, cx));
        *s2.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = slot.borrow().clone().unwrap();
    let vcx = VisualTestContext::from_window(window.into(), cx).into_mut();
    vcx.executor().allow_parking();
    vcx.run_until_parked();
    (view, vcx)
}

/// A collection on disk, built from `(relative path, content)` pairs.
pub struct Collection {
    pub dir: PathBuf,
    seq: u32,
}

impl Collection {
    /// Create the collection directory with a `rigel.toml`.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap().keep();
        std::fs::write(dir.join("rigel.toml"), "name = \"e2e\"\nformat = 1\n").unwrap();
        std::fs::write(dir.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
        Self { dir, seq: 0 }
    }
    /// Write a file.
    pub fn file(&self, rel: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let p = self.dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, content).unwrap();
        p
    }
    /// Write a request (`method`, `url` with `{{base}}`, extra TOML tables and a test script).
    /// Returns its collection-relative path.
    pub fn request(
        &mut self,
        name: &str,
        method: &str,
        path: &str,
        extra: &str,
        tests: &str,
    ) -> String {
        self.seq += 1;
        let rel = format!("{:03}-{}.req.toml", self.seq, name.replace(' ', "-"));
        let tests_block = if tests.is_empty() {
            String::new()
        } else {
            format!("[scripts.tests]\ncode = '''\n{tests}\n'''\n")
        };
        self.file(
            &rel,
            format!(
                "name = \"{name}\"\nseq = {}\nmethod = \"{method}\"\nurl = \"{{{{base}}}}{path}\"\n{extra}\n{tests_block}",
                self.seq
            ),
        );
        rel
    }
    /// Write `environments/<name>.toml`.
    pub fn env(&self, name: &str, vars: &[(&str, &str)]) {
        let mut s = format!("name = \"{name}\"\n");
        for (k, v) in vars {
            s.push_str(&format!(
                "\n[[variables]]\nkey = \"{k}\"\nvalue = '''{v}'''\n"
            ));
        }
        self.file(&format!("environments/{name}.toml"), s);
    }
}

/// Open the app window on a collection directory and wait until it is loaded.
pub fn open_app<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
) -> (Entity<AppView>, &'a mut VisualTestContext) {
    init(cx);
    let slot: Rc<RefCell<Option<Entity<AppView>>>> = Rc::default();
    let s2 = slot.clone();
    let d = dir.to_path_buf();
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx, Some(d.clone()), true));
        *s2.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = slot.borrow().clone().unwrap();
    let vcx = VisualTestContext::from_window(window.into(), cx).into_mut();
    vcx.executor().allow_parking();
    wait_until(vcx, "the project to load", |c| {
        view.read_with(c, |v, _| v.ws.is_some())
    });
    (view, vcx)
}

/// Open the request at `path` (collection-relative), press Send, and return what
/// the response section shows once the send finished.
pub fn send(view: &Entity<AppView>, cx: &mut VisualTestContext, path: &str) -> Shown {
    let p = path.to_owned();
    cx.update(|window, app| view.update(app, |v, cx| v.open_request(&p, window, cx)));
    wait_until(cx, "the request tab", |c| {
        view.read_with(c, |v, _| {
            v.tabs.iter().any(|t| t.src.as_deref() == Some(path))
        })
    });
    cx.update(|window, app| view.update(app, |v, cx| v.send(window, cx)));
    let mut shown = None;
    wait_until(cx, "the response", |c| {
        let resp = view.read_with(c, |v, _| v.active_live().map(|l| l.resp.clone()));
        let Some(resp) = resp else { return false };
        resp.read_with(c, |r, _| match r.state() {
            RespState::Done(x) => {
                shown = Some(Shown::Response(x.clone()));
                true
            }
            RespState::Error(e) => {
                shown = Some(Shown::Error(e.clone()));
                true
            }
            _ => false,
        })
    });
    shown.unwrap()
}

/// What a finished send shows.
pub enum Shown {
    /// A response arrived.
    Response(Arc<Resp>),
    /// The request failed before a response (timeout, refused, TLS...).
    Error(String),
}

impl Shown {
    /// The response; panics with the error text otherwise.
    pub fn response(&self) -> &Arc<Resp> {
        match self {
            Shown::Response(r) => r,
            Shown::Error(e) => panic!("expected a response, the window shows an error: {e}"),
        }
    }
    /// The error text; panics when a response arrived.
    pub fn error(&self) -> &str {
        match self {
            Shown::Error(e) => e,
            Shown::Response(r) => panic!("expected an error, got status {}", r.status),
        }
    }
}

/// `(passed, failed)` as the response panel's Tests tab counts them.
pub fn test_counts(r: &Resp) -> (usize, usize) {
    let mut m = crate::panels::response::tests::TestsModel::default();
    m.set(&r.tests);
    let c = m.counts();
    (c.passed, c.failed)
}
