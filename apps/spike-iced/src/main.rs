//! Rigel GUI spike: an API client prototype built with iced.

mod bench;
mod collection;
mod doc;
mod server;
mod ui;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::keyboard::{self, Key, key::Named};
use iced::widget::operation;
use iced::{Subscription, Task, Theme, mouse, window};
use rigel_engine::{HttpClient, http};
use rigel_model::{Collection, Request, RequestSettings};
use rigel_script::VariableScopes;

use doc::Doc;

pub const LINE_H: f32 = 19.0;
pub const TAB_STRIP: &str = "tab-strip";

fn main() -> iced::Result {
    let start = Instant::now();
    let bench = std::env::args().any(|a| a == "--bench");
    let autosend = std::env::args().any(|a| a == "--autosend");
    let port = server::start();

    iced::application(
        move || {
            let app = App::new(port, bench, start);
            let task = if autosend {
                Task::perform(tokio::time::sleep(Duration::from_millis(2500)), |_| {
                    Msg::Send
                })
            } else {
                Task::none()
            };
            (app, task)
        },
        App::update,
        App::view,
    )
    .title("Rigel")
    .subscription(App::subscription)
    .theme(App::theme)
    .window(window::Settings {
        size: iced::Size::new(1280.0, 820.0),
        position: if autosend {
            window::Position::Specific(iced::Point::new(100.0, 80.0))
        } else {
            window::Position::Default
        },
        level: if autosend {
            window::Level::AlwaysOnTop
        } else {
            window::Level::Normal
        },
        ..Default::default()
    })
    .antialiasing(true)
    .run()
}

/// A completed response, ready to display.
pub struct Response {
    pub status: u16,
    pub status_text: String,
    pub size: usize,
    pub time_ms: u64,
    pub headers: Vec<(String, String)>,
    pub doc: Doc,
}

pub enum Resp {
    Empty,
    Sending,
    Error(String),
    Done(Arc<Response>),
}

pub struct Tab {
    pub id: u64,
    pub path: String,
    pub name: String,
    pub request: Request,
    pub method: String,
    pub url: String,
    pub resp: Resp,
    pub scroll: usize,
    pub show_headers: bool,
}

#[derive(Clone)]
pub enum Msg {
    ToggleFolder(String),
    OpenRequest(String),
    SelectTab(u64),
    CloseTab(u64),
    Method(String),
    Url(String),
    Send,
    Sent(u64, Result<Arc<Response>, String>),
    Scroll(mouse::ScrollDelta),
    Key(ScrollKey),
    ShowHeaders(bool),
    Frame(Instant),
    IdleTick,
    BenchGenerated(Arc<Vec<u8>>),
    BenchLoaded(Arc<Response>),
    BenchRequestDone,
}

#[derive(Clone, Copy)]
pub enum ScrollKey {
    PageUp,
    PageDown,
    Top,
    Bottom,
    CloseTab,
    Send,
}

pub struct App {
    pub collection: Collection,
    pub requests: HashMap<String, Request>,
    pub collapsed: HashSet<String>,
    pub tabs: Vec<Tab>,
    pub active: Option<u64>,
    pub next_id: u64,
    pub http: HttpClient,
    pub port: u16,
    pub bench: Option<bench::Bench>,
}

impl App {
    fn new(port: u16, bench: bool, start: Instant) -> Self {
        let collection = collection::load(port);
        let mut requests = HashMap::new();
        for (_, item) in collection.flatten() {
            requests.insert(item.path.clone(), item.request.clone());
        }
        let mut app = Self {
            collection,
            requests,
            collapsed: HashSet::new(),
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            http: HttpClient::default(),
            port,
            bench: bench.then(|| bench::Bench::new(start)),
        };
        if !bench {
            let first = app
                .collection
                .flatten()
                .first()
                .map(|(_, i)| i.path.clone());
            if let Some(path) = first {
                app.open(&path);
            }
        }
        app
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| Some(t.id) == self.active)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active;
        self.tabs.iter_mut().find(|t| Some(t.id) == id)
    }

    /// Open (or focus) the tab for a request path.
    fn open(&mut self, path: &str) {
        if let Some(t) = self.tabs.iter().find(|t| t.path == path) {
            self.active = Some(t.id);
            return;
        }
        if let Some(req) = self.requests.get(path).cloned() {
            self.push_tab(path.to_owned(), req);
        }
    }

    pub fn push_tab(&mut self, path: String, request: Request) {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.push(Tab {
            id,
            path,
            name: request.name.clone(),
            method: request.method.to_uppercase(),
            url: request.url.clone(),
            request,
            resp: Resp::Empty,
            scroll: 0,
            show_headers: false,
        });
        self.active = Some(id);
    }

    pub fn send(&mut self) -> Task<Msg> {
        let http_client = self.http.clone();
        let vars = collection_vars(&self.collection);
        let Some(tab) = self.active_tab_mut() else {
            return Task::none();
        };
        let id = tab.id;
        let mut req = tab.request.clone();
        req.method = tab.method.clone();
        req.url = tab.url.clone();
        req.params.clear();
        tab.resp = Resp::Sending;
        tab.scroll = 0;
        Task::perform(do_send(http_client, req, vars), move |r| Msg::Sent(id, r))
    }

    fn scroll_by(&mut self, delta: isize) {
        if let Some(t) = self.active_tab_mut()
            && let Resp::Done(r) = &t.resp
        {
            let max = r.doc.line_count().saturating_sub(3);
            t.scroll = t.scroll.saturating_add_signed(delta).min(max);
        }
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::ToggleFolder(p) => {
                if !self.collapsed.remove(&p) {
                    self.collapsed.insert(p);
                }
            }
            Msg::OpenRequest(p) => {
                self.open(&p);
                return self.reveal_active();
            }
            Msg::SelectTab(id) => self.active = Some(id),
            Msg::CloseTab(id) => {
                if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                    self.tabs.remove(i);
                    if self.active == Some(id) {
                        self.active = self
                            .tabs
                            .get(i.min(self.tabs.len().saturating_sub(1)))
                            .map(|t| t.id);
                    }
                }
            }
            Msg::Method(m) => {
                if let Some(t) = self.active_tab_mut() {
                    t.method = m;
                }
            }
            Msg::Url(u) => {
                if let Some(t) = self.active_tab_mut() {
                    t.url = u;
                }
            }
            Msg::Send => return self.send(),
            Msg::Sent(id, r) => {
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                    t.scroll = 0;
                    t.resp = match r {
                        Ok(r) => Resp::Done(r),
                        Err(e) => Resp::Error(e),
                    };
                }
            }
            Msg::Scroll(d) => {
                let lines = match d {
                    mouse::ScrollDelta::Lines { y, .. } => -y * 3.0,
                    mouse::ScrollDelta::Pixels { y, .. } => -y / LINE_H,
                };
                self.scroll_by(lines.round() as isize);
            }
            Msg::Key(k) => match k {
                ScrollKey::PageUp => self.scroll_by(-30),
                ScrollKey::PageDown => self.scroll_by(30),
                ScrollKey::Top => self.scroll_by(isize::MIN / 2),
                ScrollKey::Bottom => self.scroll_by(isize::MAX / 2),
                ScrollKey::CloseTab => {
                    if let Some(id) = self.active {
                        return self.update(Msg::CloseTab(id));
                    }
                }
                ScrollKey::Send => return self.send(),
            },
            Msg::ShowHeaders(b) => {
                if let Some(t) = self.active_tab_mut() {
                    t.show_headers = b;
                }
            }
            Msg::Frame(at) => return bench::on_frame(self, at),
            Msg::IdleTick => return bench::on_idle_tick(self),
            Msg::BenchGenerated(bytes) => return bench::on_generated(self, bytes),
            Msg::BenchLoaded(resp) => bench::on_loaded(self, resp),
            Msg::BenchRequestDone => bench::on_request_done(self),
        }
        Task::none()
    }

    /// Scroll the tab strip so the active tab is visible.
    fn reveal_active(&self) -> Task<Msg> {
        let n = self.tabs.len();
        let idx = self.tabs.iter().position(|t| Some(t.id) == self.active);
        match idx {
            Some(i) if n > 1 => operation::snap_to(
                TAB_STRIP,
                operation::RelativeOffset {
                    x: Some(i as f32 / (n - 1) as f32),
                    y: None,
                },
            ),
            _ => Task::none(),
        }
    }

    fn theme(&self) -> Theme {
        ui::theme()
    }

    fn view(&self) -> iced::Element<'_, Msg> {
        ui::view(self)
    }

    fn subscription(&self) -> Subscription<Msg> {
        let keys = keyboard::listen().filter_map(|e| {
            let keyboard::Event::KeyPressed { key, modifiers, .. } = e else {
                return None;
            };
            match key.as_ref() {
                Key::Named(Named::PageUp) => Some(Msg::Key(ScrollKey::PageUp)),
                Key::Named(Named::PageDown) => Some(Msg::Key(ScrollKey::PageDown)),
                Key::Named(Named::Home) if modifiers.command() => Some(Msg::Key(ScrollKey::Top)),
                Key::Named(Named::End) if modifiers.command() => Some(Msg::Key(ScrollKey::Bottom)),
                Key::Named(Named::Enter) if modifiers.command() => Some(Msg::Key(ScrollKey::Send)),
                Key::Character("w") if modifiers.command() => Some(Msg::Key(ScrollKey::CloseTab)),
                _ => None,
            }
        });
        let mut subs = vec![keys];
        if let Some(b) = &self.bench {
            subs.push(if b.is_idle() {
                iced::time::every(Duration::from_millis(500)).map(|_| Msg::IdleTick)
            } else {
                window::frames().map(Msg::Frame)
            });
        }
        Subscription::batch(subs)
    }
}

fn collection_vars(c: &Collection) -> VariableScopes {
    // Variables live in environments (ADR 0030): the first one's.
    let mut vars = VariableScopes::default();
    for v in c
        .environments
        .first()
        .iter()
        .flat_map(|e| &e.variables)
        .filter(|v| v.enabled)
    {
        vars.environment.insert(v.key.clone(), v.value.clone());
    }
    vars
}

async fn do_send(
    client: HttpClient,
    req: Request,
    vars: VariableScopes,
) -> Result<Arc<Response>, String> {
    let view = http::script_view(&req);
    let prepared = http::prepare(&req, &view, &rigel_model::Auth::None, &vars, ".".as_ref())
        .map_err(|e| e.to_string())?;
    let resp = client
        .send(&prepared, &RequestSettings::default())
        .await
        .map_err(|e| e.to_string())?;
    let headers = resp
        .headers
        .iter()
        .map(|h| (h.key.clone(), h.value.clone()))
        .collect();
    let (status, status_text, time_ms, body) = (
        resp.status,
        resp.status_text.clone(),
        resp.timing.total_ms,
        resp.body,
    );
    tokio::task::spawn_blocking(move || {
        let size = body.len();
        Arc::new(Response {
            status,
            status_text,
            size,
            time_ms,
            headers,
            doc: doc::prepare_body(&body),
        })
    })
    .await
    .map_err(|e| e.to_string())
}
