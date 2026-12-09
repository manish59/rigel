//! What the window shows while a collection opens, and when a chosen folder
//! is not a collection: a delayed "Opening…" card with Cancel, a chooser of
//! the collections found inside the folder, a "no collection here" card and
//! in-place errors. Also the subtle "Refreshing" status-bar item.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, IntoElement, Window, div};
use gpui_component::layer::deferred;
use rigel_workspace::FoundCollection;

use crate::app::AppView;
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, kbd};

/// Opening takes longer than this before the "Opening…" card shows (no
/// flicker on the usual instant open).
pub const SHOW_AFTER: Duration = Duration::from_millis(150);

/// A background re-scan shows "Refreshing" only when it takes this long.
pub const REVAL_SHOW_AFTER: Duration = Duration::from_millis(400);

/// The state of the open flow (`None` on `AppView::opening` when idle).
pub enum OpenState {
    /// Opening `root`; `shown` once [`SHOW_AFTER`] has passed.
    Loading {
        root: PathBuf,
        gen_: u64,
        shown: bool,
        cancel: Arc<AtomicBool>,
    },
    /// `root` is not a collection; these were found inside it.
    Choose {
        root: PathBuf,
        found: Vec<FoundCollection>,
        truncated: bool,
    },
    /// `root` is not a collection and none was found inside it.
    NoCollection { root: PathBuf, truncated: bool },
    /// `root` is a collection in no project (no `rigel-project.toml` in it or above it).
    NoProject { root: PathBuf },
    /// Opening `root` failed.
    Failed { root: PathBuf, message: String },
}

impl OpenState {
    /// The folder this is about.
    pub fn root(&self) -> &Path {
        match self {
            OpenState::Loading { root, .. }
            | OpenState::Choose { root, .. }
            | OpenState::NoCollection { root, .. }
            | OpenState::NoProject { root }
            | OpenState::Failed { root, .. } => root,
        }
    }
}

/// Display name of a folder: its last segment, else the whole path.
pub fn folder_name(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.display().to_string())
}

/// A turning "loading" icon.
pub fn spinner(id: &'static str, size: f32, color: gpui::Hsla) -> impl IntoElement {
    use gpui::AnimationExt as _;
    icon("loader-circle", size, color).with_animation(
        id,
        gpui::Animation::new(Duration::from_millis(900)).repeat(),
        |svg, delta| svg.with_transformation(gpui::Transformation::rotate(gpui::percentage(delta))),
    )
}

impl AppView {
    /// Start the loading state for open number `gen_`; the card appears only
    /// if the open is still running after [`SHOW_AFTER`].
    pub(crate) fn begin_opening(
        &mut self,
        root: &Path,
        gen_: u64,
        cancel: Arc<AtomicBool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.opening = Some(OpenState::Loading {
            root: root.to_owned(),
            gen_,
            shown: false,
            cancel,
        });
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let _ = runtime()
                .spawn(async { tokio::time::sleep(SHOW_AFTER).await })
                .await;
            this.update_in(cx, |this, window, cx| {
                if let Some(OpenState::Loading {
                    gen_: g,
                    shown,
                    root,
                    ..
                }) = &mut this.opening
                    && *g == gen_
                {
                    *shown = true;
                    window.set_window_title(&format!("Opening {}… — Rigel", folder_name(root)));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Show the loading card for work that ends in an open (import, clone)
    /// of `what`. Returns the open number; the work's result is used only
    /// while [`AppView::open_gen`] still equals it (Cancel bumps it).
    pub(crate) fn begin_busy(
        &mut self,
        what: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let g = self.bump_open_gen();
        self.begin_opening(what, g, Arc::new(AtomicBool::new(false)), window, cx);
        g
    }

    /// Show `message` as an in-place error about `root`.
    pub(crate) fn open_failed(
        &mut self,
        root: PathBuf,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        rigel_diag::log::error(&format!("cannot open {}: {message}", root.display()));
        self.opening = Some(OpenState::Failed { root, message });
        self.restore_window_title(window);
        cx.notify();
    }

    /// Cancel a running open (the current collection, if any, stays) or
    /// close the chooser / message. Returns whether there was anything.
    pub(crate) fn dismiss_opening(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(st) = self.opening.take() else {
            return false;
        };
        if let OpenState::Loading { cancel, .. } = &st {
            cancel.store(true, Ordering::Relaxed);
            // A late result of this open is ignored.
            let _ = self.bump_open_gen();
        }
        self.restore_window_title(window);
        cx.notify();
        true
    }

    /// Window title for the open collection (or the bare app name).
    pub(crate) fn restore_window_title(&self, window: &mut Window) {
        match &self.ws {
            Some(ws) => window.set_window_title(&format!("{} — Rigel", ws.index.collection_name)),
            None => window.set_window_title("Rigel"),
        }
    }

    /// The open-flow card (loading, chooser, no collection, error), if any.
    pub fn render_opening(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let st = self.opening.as_ref()?;
        let name = folder_name(st.root());
        let full = st.root().display().to_string();
        let body: AnyElement = match st {
            OpenState::Loading { shown: false, .. } => return None,
            OpenState::Loading { .. } => card(p, "open-loading")
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(10.))
                        .child(spinner("open-spin", 18.0, p.c(p.accent)))
                        .child(title(p, format!("Opening {name}…"))),
                )
                .child(path_line(p, full))
                .child(
                    buttons().child(
                        button(
                            "open-cancel",
                            "Cancel",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dismiss_opening(window, cx);
                        })),
                    ),
                )
                .child(esc_hint(p, "cancels"))
                .into_any_element(),
            OpenState::Choose {
                found, truncated, ..
            } => {
                let rows = found.iter().enumerate().map(|(i, f)| {
                    let target = f.root.clone();
                    crate::qa::idiv(("open-choice", i))
                        .flex()
                        .items_center()
                        .gap(s(10.))
                        .min_h(s(40.))
                        .px(s(10.))
                        .py(s(4.))
                        .rounded(s(radius::M))
                        .cursor_pointer()
                        .hover(move |h| h.bg(p.c(p.raised)))
                        .focus(move |h| h.bg(p.c(p.raised)))
                        .tab_index(0)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            // Opens in the folder's workspace view (ADR 0029).
                            this.pick_from_chooser(target.clone(), window, cx);
                        }))
                        .child(icon("folder", 16.0, p.c(p.accent)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .text_size(s(font::M))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.c(p.text))
                                        .truncate()
                                        .child(f.name.clone()),
                                )
                                // The path only when it says more than the name.
                                .when(f.rel != f.name, |d| {
                                    d.child(
                                        div()
                                            .text_size(s(font::S))
                                            .text_color(p.c(p.faint))
                                            .truncate()
                                            .child(f.rel.clone()),
                                    )
                                }),
                        )
                });
                card(p, "open-choose")
                    .child(title(
                        p,
                        format!(
                            "{} collection{} in {name}",
                            found.len(),
                            if found.len() == 1 { "" } else { "s" }
                        ),
                    ))
                    .child(muted(
                        p,
                        format!(
                            "{name} is not a Rigel project yet. Create one here so these collections share environments, or open one collection{}",
                            if *truncated {
                                " (only the first levels were searched)."
                            } else {
                                "."
                            }
                        ),
                    ))
                    .child(
                        crate::qa::idiv("open-choices")
                            .flex()
                            .flex_col()
                            .max_h(s(300.))
                            .overflow_y_scroll()
                            .children(rows),
                    )
                    .child(
                        buttons()
                            .child(cancel(p, cx))
                            .child(choose_another(p, cx))
                            .child(open_all(p, found.len(), cx)),
                    )
                    .child(esc_hint(p, "closes"))
                    .into_any_element()
            }
            OpenState::NoCollection { root, truncated } => card(p, "open-none")
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(icon("info", 18.0, p.c(p.info)))
                        .child(title(p, format!("No Rigel collection in {name}"))),
                )
                .child(muted(
                    p,
                    format!(
                        "There is no rigel.toml in this folder{}. Create a collection here, or choose another folder.",
                        if *truncated {
                            " or in the first levels below it"
                        } else {
                            " or below it"
                        }
                    ),
                ))
                .child(path_line(p, full))
                .child(
                    buttons()
                        .child(cancel(p, cx))
                        .child(choose_another(p, cx))
                        .child(create_here(p, root.clone(), cx)),
                )
                .child(esc_hint(p, "closes"))
                .into_any_element(),
            OpenState::NoProject { root } => card(p, "open-no-project")
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(icon("info", 18.0, p.c(p.info)))
                        .child(title(p, format!("{name} is not in a Rigel project"))),
                )
                .child(muted(
                    p,
                    "A collection lives in a project: the project holds its environments and \
                     connections. Create a project here (rigel-project.toml, an empty `local` \
                     environment), or choose another folder."
                        .into(),
                ))
                .child(path_line(p, full))
                .child(
                    buttons()
                        .child(cancel(p, cx))
                        .child(choose_another(p, cx))
                        .child(create_project_here(p, root.clone(), cx)),
                )
                .child(esc_hint(p, "closes"))
                .into_any_element(),
            OpenState::Failed { message, .. } => card(p, "open-failed")
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(icon("triangle-alert", 18.0, p.c(p.err)))
                        .child(title(p, format!("Cannot open {name}"))),
                )
                .child(muted(p, message.clone()))
                .child(path_line(p, full))
                .child(
                    buttons()
                        .child(cancel(p, cx))
                        .child(choose_another(p, cx))
                        // A collection tab that cannot open can be closed from here.
                        .when(
                            crate::coll_tabs::position(
                                &self.settings.open_collections,
                                st.root(),
                            )
                            .is_some(),
                            |d| d.child(close_tab(p, st.root().to_owned(), cx)),
                        ),
                )
                .child(esc_hint(p, "closes"))
                .into_any_element(),
        };
        Some(
            deferred(
                crate::qa::idiv("open-overlay")
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .occlude()
                    .bg(gpui::black().opacity(0.35))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(s(16.))
                    .child(body),
            )
            .with_priority(55)
            .into_any_element(),
        )
    }

    /// "Refreshing" in the status bar while a slow background re-scan runs.
    pub fn reval_indicator(&self, p: Palette) -> Option<AnyElement> {
        self.reval_shown.then(|| {
            crate::qa::idiv("reval-indicator")
                .flex()
                .items_center()
                .gap(s(5.))
                .tooltip(crate::ui::tip(
                    "Checking the collection for changes on disk",
                ))
                .child(spinner("reval-spin", 11.0, p.c(p.faint)))
                .child("Refreshing")
                .into_any_element()
        })
    }
}

fn card(p: Palette, id: &'static str) -> gpui::Stateful<gpui::Div> {
    crate::qa::idiv(id)
        .flex()
        .flex_col()
        .gap(s(10.))
        .w(s(480.))
        .max_w_full()
        .p(s(18.))
        .rounded(s(radius::L))
        .bg(p.c(p.panel))
        .border_1()
        .border_color(p.c(p.border))
        .shadow_lg()
}

fn title(p: Palette, t: String) -> impl IntoElement {
    div()
        .min_w_0()
        .text_size(s(font::L))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.text))
        .child(t)
}

fn muted(p: Palette, t: String) -> impl IntoElement {
    div()
        .text_size(s(font::M))
        .text_color(p.c(p.muted))
        .child(t)
}

fn path_line(p: Palette, t: String) -> impl IntoElement {
    div()
        .text_size(s(font::S))
        .text_color(p.c(p.faint))
        .truncate()
        .child(t)
}

fn buttons() -> gpui::Div {
    div().flex().flex_wrap().justify_end().gap(s(8.)).pt(s(4.))
}

fn esc_hint(p: Palette, what: &'static str) -> impl IntoElement {
    div()
        .flex()
        .gap(s(6.))
        .text_size(s(font::XS))
        .text_color(p.c(p.faint))
        .child(kbd("Esc", p))
        .child(what)
}

fn cancel(p: Palette, cx: &mut Context<AppView>) -> impl IntoElement {
    button(
        "open-dismiss",
        "Cancel",
        None,
        BtnKind::Secondary,
        BtnSize::Md,
        false,
        p,
    )
    .on_click(cx.listener(|this, _, window, cx| {
        this.dismiss_opening(window, cx);
    }))
}

fn choose_another(p: Palette, cx: &mut Context<AppView>) -> gpui::Stateful<gpui::Div> {
    button(
        "open-choose-another",
        "Choose another folder…",
        Some("folder-open"),
        BtnKind::Secondary,
        BtnSize::Md,
        false,
        p,
    )
    .on_click(cx.listener(|this, _, window, cx| {
        this.dismiss_opening(window, cx);
        this.pick_folder(window, cx);
    }))
}

/// "Create project here" (ADR 0030): the folder becomes a project (`rigel-project.toml`,
/// nothing moved) and opens in Project view with every collection found.
fn open_all(p: Palette, n: usize, cx: &mut Context<AppView>) -> impl IntoElement {
    let _ = n;
    button(
        "open-as-workspace",
        "Create project here",
        Some("layers"),
        BtnKind::Primary,
        BtnSize::Md,
        false,
        p,
    )
    .tooltip(crate::ui::tip(
        "Writes rigel-project.toml here: the collections share one set of environments. \
         Nothing is moved.",
    ))
    .on_click(cx.listener(|this, _, window, cx| {
        if let Some(OpenState::Choose { root, .. }) = this.opening.take() {
            this.make_project(root, window, cx);
        }
    }))
}

/// "Create project here" for a collection in no project: the folder becomes a project and
/// the collection opens.
fn create_project_here(p: Palette, root: PathBuf, cx: &mut Context<AppView>) -> impl IntoElement {
    button(
        "open-create-project",
        "Create project here",
        Some("layers"),
        BtnKind::Primary,
        BtnSize::Md,
        false,
        p,
    )
    .tooltip(crate::ui::tip(
        "Writes rigel-project.toml in this folder. Nothing is moved.",
    ))
    .on_click(cx.listener(move |this, _, window, cx| {
        this.opening = None;
        this.make_collection_project(root.clone(), window, cx);
    }))
}

fn close_tab(p: Palette, root: PathBuf, cx: &mut Context<AppView>) -> impl IntoElement {
    button(
        "open-close-tab",
        "Close tab",
        Some("x"),
        BtnKind::Primary,
        BtnSize::Md,
        false,
        p,
    )
    .on_click(cx.listener(move |this, _, window, cx| {
        this.close_collection_now(&root, window, cx);
    }))
}

fn create_here(p: Palette, parent: PathBuf, cx: &mut Context<AppView>) -> impl IntoElement {
    button(
        "open-create-here",
        "Create one here…",
        Some("folder-plus"),
        BtnKind::Primary,
        BtnSize::Md,
        false,
        p,
    )
    .on_click(cx.listener(move |this, _, window, cx| {
        this.dismiss_opening(window, cx);
        this.open_new_collection(window, cx);
        if let Some(d) = this.welcome.new_collection.as_mut() {
            d.parent = parent.clone();
        }
        cx.notify();
    }))
}
