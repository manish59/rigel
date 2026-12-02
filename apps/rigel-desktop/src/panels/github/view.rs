//! GitHub sheets: sign-in (device flow) and the repo browser with the
//! collection-location prompt. Network and git work run off the UI thread.

use std::path::PathBuf;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, EventEmitter, FontWeight, IntoElement,
    SharedString, Window, div,
};
use gpui_component::input::{Input, InputState};
use rigel_vcs::CloneOpts;
use rigel_vcs::github::{self, DEFAULT_API_URL, RepoFilter};
use rigel_vcs::github_auth::{
    DEFAULT_WEB_URL, DeviceCode, client_id, request_device_code, resolve_token_with_store,
    wait_for_token,
};

use super::browser::{RepoBrowser, clone_dest, resolve_collection};
use super::location::{CollectionLocation, DEFAULT_FOLDER};
use super::token_store::app_token_store;
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};

/// What a sheet asks the app to do.
#[derive(Debug)]
pub enum GhEvent {
    /// Close the sheet.
    Close,
    /// Open this collection folder as the workspace.
    Open(PathBuf),
}

fn data_dir() -> PathBuf {
    directories::ProjectDirs::from("dev", "rigel", "Rigel")
        .map(|d| d.data_dir().to_owned())
        .unwrap_or_else(|| std::env::temp_dir().join("rigel-data"))
}

fn btn(id: &'static str, label: &str, p: Palette, primary: bool) -> gpui::Stateful<gpui::Div> {
    let b = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(s(28.))
        .px(s(12.))
        .rounded(s(radius::M))
        .cursor_pointer()
        .text_size(s(font::S))
        .child(SharedString::from(label.to_owned()));
    if primary {
        b.bg(p.c(p.accent))
            .text_color(p.c(p.on_accent))
            .hover(move |h| h.bg(p.c(p.accent_hi)))
    } else {
        b.bg(p.c(p.raised))
            .text_color(p.c(p.text))
            .border_1()
            .border_color(p.c(p.border))
            .hover(move |h| h.border_color(p.c(p.accent)))
    }
}

fn sheet(p: Palette, w: f32, body: impl IntoElement) -> AnyElement {
    gpui::deferred(
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .child(
                div()
                    .w(s(w))
                    .max_h(s(560.))
                    .flex()
                    .flex_col()
                    .gap(s(10.))
                    .p(s(16.))
                    .rounded(s(radius::L))
                    .bg(p.c(p.panel))
                    .border_1()
                    .border_color(p.c(p.border))
                    .shadow_lg()
                    .text_color(p.c(p.text))
                    .child(body),
            ),
    )
    .into_any_element()
}

fn title(text: &str) -> gpui::Div {
    div()
        .text_size(s(font::L))
        .font_weight(FontWeight::SEMIBOLD)
        .child(SharedString::from(text.to_owned()))
}

// ---------------------------------------------------------------------------
// Sign-in sheet
// ---------------------------------------------------------------------------

enum Phase {
    Starting,
    Code(DeviceCode),
    Done,
    Failed(String),
}

/// The GitHub sign-in sheet (device flow).
pub struct SignInSheet {
    phase: Phase,
    abort: Option<tokio::task::AbortHandle>,
}

impl EventEmitter<GhEvent> for SignInSheet {}

impl Drop for SignInSheet {
    fn drop(&mut self) {
        if let Some(a) = self.abort.take() {
            a.abort();
        }
    }
}

impl SignInSheet {
    /// Start the flow immediately.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let store = app_token_store();
        cx.spawn(async move |this, cx| {
            let cid = client_id();
            let cid2 = cid.clone();
            let dev = runtime()
                .spawn(async move { request_device_code(DEFAULT_WEB_URL, &cid2).await })
                .await;
            let dev = match dev {
                Ok(Ok(d)) => d,
                Ok(Err(e)) => {
                    let _ = this.update(cx, |t, cx| {
                        t.phase = Phase::Failed(e.to_string());
                        cx.notify();
                    });
                    return;
                }
                Err(e) => {
                    let _ = this.update(cx, |t, cx| {
                        t.phase = Phase::Failed(e.to_string());
                        cx.notify();
                    });
                    return;
                }
            };
            let dev2 = dev.clone();
            let job = runtime().spawn(async move {
                wait_for_token(DEFAULT_WEB_URL, &cid, &dev2, &*store, |n| {
                    tokio::time::sleep(Duration::from_secs(n))
                })
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
            });
            let abort = job.abort_handle();
            let _ = this.update(cx, |t, cx| {
                t.phase = Phase::Code(dev);
                t.abort = Some(abort);
                cx.notify();
            });
            let res = job.await;
            let _ = this.update(cx, |t, cx| {
                t.abort = None;
                t.phase = match res {
                    Ok(Ok(())) => Phase::Done,
                    Ok(Err(e)) => Phase::Failed(e),
                    Err(e) => Phase::Failed(e.to_string()),
                };
                cx.notify();
            });
        })
        .detach();
        Self {
            phase: Phase::Starting,
            abort: None,
        }
    }
}

impl Render for SignInSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let mut body = div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .child(title("Sign in to GitHub"));
        match &self.phase {
            Phase::Starting => {
                body = body.child(
                    div()
                        .text_color(p.c(p.muted))
                        .child("Requesting a sign-in code…"),
                );
            }
            Phase::Code(d) => {
                let code = d.user_code.clone();
                let uri = d.verification_uri.clone();
                let uri2 = uri.clone();
                body = body
                    .child(
                        div().text_color(p.c(p.muted)).child(
                            "Open the page below and enter this code. Waiting for approval…",
                        ),
                    )
                    .child(
                        div()
                            .text_size(s(28.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.c(p.accent))
                            .child(SharedString::from(d.user_code.clone())),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(SharedString::from(d.verification_uri.clone())),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(s(8.))
                            .child(btn("gh-copy", "Copy code", p, false).on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(code.clone()))
                                },
                            )))
                            .child(
                                btn("gh-open", "Open in browser", p, true)
                                    .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&uri2))),
                            ),
                    );
                let _ = uri;
            }
            Phase::Done => {
                body = body.child(
                    div()
                        .text_color(p.c(p.ok))
                        .child("Signed in. Your token is stored in the system keychain."),
                );
            }
            Phase::Failed(e) => {
                body = body.child(
                    div()
                        .text_color(p.c(p.err))
                        .child(SharedString::from(format!("Sign-in failed: {e}"))),
                );
            }
        }
        let label = if matches!(self.phase, Phase::Done) {
            "Done"
        } else {
            "Close"
        };
        body = body.child(
            div().flex().justify_end().child(
                btn("gh-close", label, p, matches!(self.phase, Phase::Done))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(GhEvent::Close))),
            ),
        );
        sheet(p, 420., body)
    }
}

// ---------------------------------------------------------------------------
// Repo browser sheet
// ---------------------------------------------------------------------------

enum Load {
    Loading,
    NeedSignIn,
    Ready,
    Error(String),
}

/// The repo browser: search, select, choose where the collection lives, clone.
pub struct RepoSheet {
    browser: RepoBrowser,
    load: Load,
    query: Entity<InputState>,
    folder: Entity<InputState>,
    dedicated: bool,
    busy: Option<String>,
    error: Option<String>,
}

impl EventEmitter<GhEvent> for RepoSheet {}

impl RepoSheet {
    /// Create the sheet and start loading repositories.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search repositories"));
        let folder = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(DEFAULT_FOLDER);
            st.set_value(DEFAULT_FOLDER, window, cx);
            st
        });
        let job = runtime().spawn(async {
            let store = app_token_store();
            let token = tokio::task::spawn_blocking(move || resolve_token_with_store(&*store))
                .await
                .ok()
                .flatten();
            let Some(token) = token else {
                return Ok(None);
            };
            github::list_repos(&token, DEFAULT_API_URL, &RepoFilter::default())
                .await
                .map(Some)
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let res = job.await;
            let _ = this.update(cx, |t, cx| {
                match res {
                    Ok(Ok(Some(repos))) => {
                        t.browser.set_repos(repos);
                        t.load = Load::Ready;
                    }
                    Ok(Ok(None)) => t.load = Load::NeedSignIn,
                    Ok(Err(e)) => t.load = Load::Error(e),
                    Err(e) => t.load = Load::Error(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        Self {
            browser: RepoBrowser::default(),
            load: Load::Loading,
            query,
            folder,
            dedicated: false,
            busy: None,
            error: None,
        }
    }

    fn location(&self, cx: &Context<Self>) -> CollectionLocation {
        if self.dedicated {
            CollectionLocation::Dedicated
        } else {
            CollectionLocation::ApiRepo {
                folder: self.folder.read(cx).value().to_string(),
            }
        }
    }

    /// Select a repo and restore the location remembered from an earlier clone.
    fn select_repo(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.browser.select(name) {
            return;
        }
        if let Some(repo) = self.browser.selected()
            && let Some(loc) = CollectionLocation::load(&clone_dest(&data_dir(), repo))
        {
            match loc {
                CollectionLocation::Dedicated => self.dedicated = true,
                CollectionLocation::ApiRepo { folder } => {
                    self.dedicated = false;
                    self.folder
                        .update(cx, |f, cx| f.set_value(folder, window, cx));
                }
            }
        }
        cx.notify();
    }

    fn clone_selected(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.browser.selected().cloned() else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        let loc = match self.location(cx).validated() {
            Ok(l) => l,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        let dest = clone_dest(&data_dir(), &repo);
        self.busy = Some(format!("Cloning {}…", repo.full_name));
        self.error = None;
        cx.notify();
        let url = repo.clone_url.clone();
        let job = runtime().spawn_blocking(move || -> Result<PathBuf, String> {
            if !dest.join(".git").exists() {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                rigel_vcs::clone(
                    &url,
                    &dest,
                    &CloneOpts {
                        branch: None,
                        depth: None,
                    },
                )
                .map_err(|e| e.to_string())?;
            }
            let root = resolve_collection(&dest, &loc)?;
            loc.save(&dest)?;
            Ok(root)
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |t, cx| {
                t.busy = None;
                match res {
                    Ok(root) => cx.emit(GhEvent::Open(root)),
                    Err(e) => t.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for RepoSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        self.browser.query = self.query.read(cx).value().to_string();
        let input_box = |st: &Entity<InputState>| {
            div()
                .h(s(32.))
                .px(s(10.))
                .rounded(s(radius::M))
                .bg(p.c(p.bg))
                .border_1()
                .border_color(p.c(p.border))
                .child(
                    Input::new(st)
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false),
                )
        };
        let mut body = div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .child(title("Browse GitHub repositories"));
        match &self.load {
            Load::Loading => {
                body = body.child(
                    div()
                        .text_color(p.c(p.muted))
                        .child("Loading repositories…"),
                );
            }
            Load::NeedSignIn => {
                body = body.child(div().text_color(p.c(p.muted)).child(
                    "Not signed in. Run \"GitHub: sign in\" from the command palette first.",
                ));
            }
            Load::Error(e) => {
                body = body.child(
                    div()
                        .text_color(p.c(p.err))
                        .child(SharedString::from(e.clone())),
                );
            }
            Load::Ready => {
                let selected = self.browser.selected().map(|r| r.full_name.clone());
                let rows: Vec<AnyElement> = self
                    .browser
                    .visible()
                    .into_iter()
                    .take(100)
                    .enumerate()
                    .map(|(i, r)| {
                        let name = r.full_name.clone();
                        let is_sel = selected.as_deref() == Some(r.full_name.as_str());
                        div()
                            .id(("gh-repo", i))
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .h(s(28.))
                            .px(s(8.))
                            .rounded(s(radius::M))
                            .cursor_pointer()
                            .bg(if is_sel { p.c(p.raised) } else { p.c(p.panel) })
                            .hover(move |h| h.bg(p.c(p.raised)))
                            .text_size(s(font::M))
                            .on_click(cx.listener(move |t, _, window, cx| {
                                t.select_repo(&name, window, cx);
                            }))
                            .child(SharedString::from(r.full_name.clone()))
                            .when(r.private, |d| {
                                d.child(
                                    div()
                                        .text_size(s(font::XS))
                                        .text_color(p.c(p.faint))
                                        .child("private"),
                                )
                            })
                            .into_any_element()
                    })
                    .collect();
                let has_sel = selected.is_some();
                body =
                    body.child(input_box(&self.query))
                        .child(
                            div()
                                .id("gh-list")
                                .flex()
                                .flex_col()
                                .h(s(220.))
                                .overflow_y_scroll()
                                .children(rows),
                        )
                        .when(has_sel, |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(s(6.))
                                    .child(
                                        div()
                                            .text_size(s(font::S))
                                            .text_color(p.c(p.muted))
                                            .child("Where do the collections live?"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap(s(8.))
                                            .child(
                                                btn(
                                                    "gh-loc-api",
                                                    "In the API's own repo (folder)",
                                                    p,
                                                    !self.dedicated,
                                                )
                                                .on_click(cx.listener(|t, _, _, cx| {
                                                    t.dedicated = false;
                                                    cx.notify();
                                                })),
                                            )
                                            .child(
                                                btn(
                                                    "gh-loc-ded",
                                                    "A dedicated collections repo",
                                                    p,
                                                    self.dedicated,
                                                )
                                                .on_click(cx.listener(|t, _, _, cx| {
                                                    t.dedicated = true;
                                                    cx.notify();
                                                })),
                                            ),
                                    )
                                    .when(!self.dedicated, |d| d.child(input_box(&self.folder))),
                            )
                        });
            }
        }
        if let Some(b) = &self.busy {
            body = body.child(
                div()
                    .text_color(p.c(p.muted))
                    .child(SharedString::from(b.clone())),
            );
        }
        if let Some(e) = &self.error {
            body = body.child(
                div()
                    .text_color(p.c(p.err))
                    .child(SharedString::from(e.clone())),
            );
        }
        let can_clone = self.browser.selected().is_some() && self.busy.is_none();
        body = body.child(
            div()
                .flex()
                .justify_end()
                .gap(s(8.))
                .child(
                    btn("gh-repos-close", "Close", p, false)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(GhEvent::Close))),
                )
                .when(can_clone, |d| {
                    d.child(
                        btn("gh-clone", "Clone and open", p, true)
                            .on_click(cx.listener(|t, _, _, cx| t.clone_selected(cx))),
                    )
                }),
        );
        sheet(p, 520., body)
    }
}

// ---------------------------------------------------------------------------
// AppView hooks
// ---------------------------------------------------------------------------

impl crate::app::AppView {
    /// Open or close the GitHub sign-in sheet.
    pub fn toggle_github_signin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.gh_signin.take().is_some() {
            cx.notify();
            return;
        }
        let sheet = cx.new(SignInSheet::new);
        cx.subscribe_in(&sheet, window, |this, _, ev: &GhEvent, _, cx| {
            if matches!(ev, GhEvent::Close) {
                this.gh_signin = None;
                cx.notify();
            }
        })
        .detach();
        self.gh_signin = Some(sheet);
        cx.notify();
    }

    /// Open or close the GitHub repo browser.
    pub fn toggle_github_repos(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.gh_repos.take().is_some() {
            cx.notify();
            return;
        }
        let sheet = cx.new(|cx| RepoSheet::new(window, cx));
        cx.subscribe_in(&sheet, window, |this, _, ev: &GhEvent, window, cx| {
            match ev {
                GhEvent::Close => {
                    this.gh_repos = None;
                }
                GhEvent::Open(root) => {
                    this.gh_repos = None;
                    this.open_workspace(root.clone(), window, cx);
                }
            }
            cx.notify();
        })
        .detach();
        self.gh_repos = Some(sheet);
        cx.notify();
    }

    /// The GitHub sheets, if open.
    pub fn render_github_sheets(&mut self, _: &mut Context<Self>) -> Vec<AnyElement> {
        let mut v = Vec::new();
        if let Some(s) = self.gh_signin.clone() {
            v.push(s.into_any_element());
        }
        if let Some(s) = self.gh_repos.clone() {
            v.push(s.into_any_element());
        }
        v
    }
}
