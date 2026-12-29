//! Window chrome: title bar, status bar, environment switcher, context menus
//! and the confirmation dialog.

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, CursorStyle, Decorations, FontWeight, IntoElement, MouseButton,
    ResizeEdge, Window, WindowControlArea, div, px,
};
use gpui_component::layer::deferred;

use crate::app::{AfterUnsaved, AppView, Confirm, CtxMenu, MenuTarget};
use crate::theme::{font, pal, radius, s};
use crate::ui::{
    BtnKind, BtnSize, button, icon, icon_btn, kbd, label, menu_item, menu_sep, mod_key, status_item,
};

/// An action in a context menu.
#[derive(Clone)]
pub(crate) enum Act {
    NewRequest(String),
    NewFolder(String),
    Rename(String),
    Duplicate(String),
    Delete(String, bool),
    Reveal(String),
    ExportFolder(String),
    Open(String),
    TogglePin(u64),
    RenameTab(u64),
    CloseTab(u64),
    CloseOthers(u64),
    Settings(Option<String>),
    Tool(crate::panels::host::Tool),
    LoadTest(String),
    ShowChanges(String),
    /// Open the runner on a folder (`None`: the whole collection).
    Run(Option<String>),
    /// A workspace-view collection action (`ws_view.rs`).
    Ws(crate::ws_view::WsAct),
    /// What tests check, whether they can fail, coverage, new cross test (`assure_ui.rs`).
    Assure(crate::assure_ui::AssureAct),
}

/// Icon for a context-menu action.
fn act_icon(act: &Act) -> &'static str {
    match act {
        Act::NewRequest(_) => "file-plus",
        Act::NewFolder(_) => "folder-plus",
        Act::Rename(_) | Act::RenameTab(_) => "pencil",
        Act::Duplicate(_) => "copy",
        Act::Delete(..) => "trash-2",
        Act::Reveal(_) => "external-link",
        Act::ExportFolder(_) => "upload",
        Act::Open(_) => "file",
        Act::TogglePin(_) => "pin",
        Act::CloseTab(_) | Act::CloseOthers(_) => "x",
        Act::Settings(_) => "settings",
        Act::Tool(crate::panels::host::Tool::Requirements) => "list-checks",
        Act::Tool(_) => "import",
        Act::LoadTest(_) => "zap",
        Act::Run(_) => "play",
        Act::ShowChanges(_) => "git-branch",
        Act::Ws(a) => a.icon(),
        Act::Assure(a) => a.icon(),
    }
}

pub(crate) fn menu_items(target: &MenuTarget, view: &AppView) -> Vec<(String, Act, bool)> {
    let parent = |p: &str| {
        p.rsplit_once('/')
            .map(|(a, _)| a.to_owned())
            .unwrap_or_default()
    };
    match target {
        MenuTarget::Root if view.ws_mode() => crate::ws_view::project_menu_items(),
        MenuTarget::Root => vec![
            ("New request".into(), Act::NewRequest(String::new()), false),
            (
                crate::ui::plat("Import…  (Shift+Cmd+I)"),
                Act::Tool(crate::panels::host::Tool::Import),
                false,
            ),
        ],
        MenuTarget::Row {
            path,
            is_folder: true,
        } => [
            ("New request".into(), Act::NewRequest(path.clone()), false),
            ("New folder".into(), Act::NewFolder(path.clone()), false),
            ("Rename".into(), Act::Rename(path.clone()), false),
            ("Run folder…".into(), Act::Run(Some(path.clone())), false),
        ]
        .into_iter()
        .chain(
            crate::assure_ui::menu_entries(path)
                .into_iter()
                .map(|(l, a)| (l, Act::Assure(a), false)),
        )
        .chain([
            ("Settings…".into(), Act::Settings(Some(path.clone())), false),
            (
                "Export folder…".into(),
                Act::ExportFolder(path.clone()),
                false,
            ),
            ("Load test…".into(), Act::LoadTest(path.clone()), false),
            (
                "Reveal in file manager".into(),
                Act::Reveal(path.clone()),
                false,
            ),
            ("Delete…".into(), Act::Delete(path.clone(), true), true),
        ])
        .collect(),
        MenuTarget::Row {
            path,
            is_folder: false,
        } => vec![
            ("Open".into(), Act::Open(path.clone()), false),
            ("Run…".into(), Act::Run(Some(path.clone())), false),
            ("Duplicate".into(), Act::Duplicate(path.clone()), false),
            ("Rename".into(), Act::Rename(path.clone()), false),
            (
                "New request here".into(),
                Act::NewRequest(parent(path)),
                false,
            ),
            ("Load test…".into(), Act::LoadTest(path.clone()), false),
            ("Show changes".into(), Act::ShowChanges(path.clone()), false),
            (
                "Export request…".into(),
                Act::Ws(crate::ws_view::WsAct::ExportRequest(path.clone())),
                false,
            ),
            (
                "Reveal in file manager".into(),
                Act::Reveal(path.clone()),
                false,
            ),
            ("Delete…".into(), Act::Delete(path.clone(), false), true),
        ],
        MenuTarget::Coll(i) => crate::ws_view::coll_menu_items(*i, view),
        MenuTarget::Tab(id) => {
            let pinned = view
                .tabs
                .iter()
                .find(|t| t.id == *id)
                .is_some_and(|t| t.pinned);
            vec![
                (
                    if pinned { "Unpin tab" } else { "Pin tab" }.into(),
                    Act::TogglePin(*id),
                    false,
                ),
                ("Rename…  (double-click)".into(), Act::RenameTab(*id), false),
                ("Close tab".into(), Act::CloseTab(*id), false),
                ("Close other tabs".into(), Act::CloseOthers(*id), false),
            ]
        }
    }
}

impl AppView {
    /// Render the custom title bar (macOS: traffic lights inset).
    pub fn render_titlebar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = pal(cx);
        let inset = if cfg!(target_os = "macos") {
            84.0
        } else {
            14.0
        };
        let project = self.render_project_switch(cx);
        let env_name = self.ws.as_ref().and_then(|w| {
            w.active_env
                .and_then(|i| w.envs.get(i))
                .map(|e| e.name.clone())
        });
        let has_ws = self.ws.is_some();
        div()
            .flex()
            .items_center()
            .flex_none()
            .h(s(40.))
            .pl(s(inset))
            .pr(s(12.))
            .gap(s(10.))
            .bg(p.c(p.chrome))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .window_control_area(WindowControlArea::Drag)
            // Double-clicking the title bar zooms (or minimizes) per the macOS setting.
            .id("titlebar")
            .on_click(|e: &gpui::ClickEvent, window, _| {
                if e.click_count() >= 2 {
                    window.titlebar_double_click();
                }
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(7.))
                    .child(
                        div()
                            .size(s(22.))
                            .rounded(s(6.))
                            .bg(p.c(p.accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon("star", 13.0, p.c(p.on_accent))),
                    )
                    // The app name only on the welcome screen; with a project open, its
                    // name (and switcher) takes the place (ADR 0032).
                    .when(project.is_none(), |d| {
                        d.child(
                            div()
                                .text_size(s(font::M + 0.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.c(p.text))
                                .child("Rigel"),
                        )
                    }),
            )
            // The project switcher (`coll_tabs.rs`): it shrinks and truncates; it
            // never pushes the controls out.
            .children(project)
            .child(
                div()
                    .flex_1()
                    .min_w(s(8.))
                    .h_full()
                    // Linux (client-side decorations): drag by the empty bar, double-click
                    // to maximize. Windows does both natively for the title bar's `Drag`
                    // area; zooming here too undid its own maximize on every double-click.
                    .when(!cfg!(any(target_os = "macos", windows)), |d| {
                        d.on_mouse_down(MouseButton::Left, |e, window, _| {
                            if e.click_count == 2 {
                                window.zoom_window();
                            } else {
                                window.start_window_move();
                            }
                        })
                    }),
            )
            .when(has_ws, |d| {
                d.child(
                    div()
                        .relative()
                        .flex_none()
                        .child(
                            crate::qa::idiv("env-switch")
                                .flex()
                                .items_center()
                                .max_w(s(220.))
                                .gap(s(6.))
                                .h(s(26.))
                                .pl(s(8.))
                                .pr(s(6.))
                                .rounded(s(radius::M))
                                .border_1()
                                .border_color(p.c(p.border))
                                .bg(p.c(p.panel))
                                .cursor_pointer()
                                .text_size(s(font::S))
                                .text_color(p.c(p.text))
                                .hover(move |h| h.bg(p.c(p.raised)))
                                .focus(move |h| h.border_color(p.c(p.accent)))
                                .tab_index(0)
                                .tooltip(crate::ui::tip("Switch environment"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.env_open = !this.env_open;
                                    cx.notify();
                                }))
                                .child(div().flex_none().size(s(7.)).rounded_full().bg(
                                    if env_name.is_some() {
                                        p.c(p.ok)
                                    } else {
                                        p.c(p.faint)
                                    },
                                ))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .child(env_name.unwrap_or_else(|| "No environment".into())),
                                )
                                .child(icon("chevrons-up-down", 12.0, p.c(p.faint))),
                        )
                        .children(self.env_open.then(|| self.env_popover(cx))),
                )
            })
            .child(
                icon_btn(
                    "theme-toggle",
                    match self.settings.theme {
                        crate::model::ThemeMode::System => "◐",
                        crate::model::ThemeMode::Light => "☀",
                        crate::model::ThemeMode::Dark => "☾",
                    },
                    match self.settings.theme {
                        crate::model::ThemeMode::System => "Theme: System (click for Light)",
                        crate::model::ThemeMode::Light => "Theme: Light (click for Dark)",
                        crate::model::ThemeMode::Dark => "Theme: Dark (click for System)",
                    },
                    p,
                )
                .on_click(cx.listener(|this, _, window, cx| this.cycle_theme(window, cx))),
            )
            .child(
                icon_btn(
                    "layout-toggle",
                    if self.settings.split_vertical {
                        "⬒"
                    } else {
                        "◫"
                    },
                    "Toggle request/response layout (⌘\\)",
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_split(cx))),
            )
            .child({
                // Save all: always in the same place, says how many changes are waiting.
                let n = self.unsaved_count();
                let label = match n {
                    0 => "Saved".to_owned(),
                    n => format!("Save all ({n})"),
                };
                // Outlined, not filled: Send stays the one main action on screen.
                let kind = if n == 0 {
                    BtnKind::Ghost
                } else {
                    BtnKind::Secondary
                };
                button(
                    "save-all",
                    &label,
                    Some("save"),
                    kind,
                    BtnSize::Sm,
                    false,
                    p,
                )
                .tooltip(crate::ui::tip(format!(
                    "Save every request with unsaved changes ({}⌥S)",
                    mod_key()
                )))
                .on_click(cx.listener(|this, _, window, cx| this.save_everything(window, cx)))
            })
            .child(
                icon_btn(
                    "open-palette",
                    "@search",
                    format!("Command palette ({}K)", mod_key()),
                    p,
                )
                .debug_selector(|| "open-palette".into())
                .on_click(cx.listener(|this, _, window, cx| this.open_palette(window, cx))),
            )
            .child(
                icon_btn(
                    "open-app-settings",
                    "@settings",
                    format!("Rigel settings ({},)", mod_key()),
                    p,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_tool(crate::panels::host::Tool::AppSettings, window, cx)
                })),
            )
            .children(self.window_buttons(window, p))
    }

    /// Invisible grips along the window's edges and corners that resize it, drawn only
    /// when the app draws its own frame (Linux client-side decorations: GNOME on Wayland
    /// draws none). Not on edges the window manager has tiled, nor when maximized.
    pub fn render_resize_edges(&self, window: &Window) -> Option<AnyElement> {
        let Decorations::Client { tiling } = window.window_decorations() else {
            return None;
        };
        if cfg!(any(target_os = "macos", windows))
            || window.is_maximized()
            || window.is_fullscreen()
        {
            return None;
        }
        const EDGE: f32 = 5.0;
        const CORNER: f32 = 10.0;
        let grip = |edge: ResizeEdge, cursor: CursorStyle| {
            div().absolute().occlude().cursor(cursor).on_mouse_down(
                MouseButton::Left,
                move |_, window, cx| {
                    cx.stop_propagation();
                    window.start_window_resize(edge);
                },
            )
        };
        let (t, b, l, r) = (!tiling.top, !tiling.bottom, !tiling.left, !tiling.right);
        let mut grips: Vec<AnyElement> = Vec::new();
        if t {
            grips.push(
                grip(ResizeEdge::Top, CursorStyle::ResizeUpDown)
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(EDGE))
                    .into_any_element(),
            );
        }
        if b {
            grips.push(
                grip(ResizeEdge::Bottom, CursorStyle::ResizeUpDown)
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(EDGE))
                    .into_any_element(),
            );
        }
        if l {
            grips.push(
                grip(ResizeEdge::Left, CursorStyle::ResizeLeftRight)
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(EDGE))
                    .into_any_element(),
            );
        }
        if r {
            grips.push(
                grip(ResizeEdge::Right, CursorStyle::ResizeLeftRight)
                    .right_0()
                    .top_0()
                    .bottom_0()
                    .w(px(EDGE))
                    .into_any_element(),
            );
        }
        if t && l {
            grips.push(
                grip(ResizeEdge::TopLeft, CursorStyle::ResizeUpLeftDownRight)
                    .top_0()
                    .left_0()
                    .size(px(CORNER))
                    .into_any_element(),
            );
        }
        if t && r {
            grips.push(
                grip(ResizeEdge::TopRight, CursorStyle::ResizeUpRightDownLeft)
                    .top_0()
                    .right_0()
                    .size(px(CORNER))
                    .into_any_element(),
            );
        }
        if b && l {
            grips.push(
                grip(ResizeEdge::BottomLeft, CursorStyle::ResizeUpRightDownLeft)
                    .bottom_0()
                    .left_0()
                    .size(px(CORNER))
                    .into_any_element(),
            );
        }
        if b && r {
            grips.push(
                grip(ResizeEdge::BottomRight, CursorStyle::ResizeUpLeftDownRight)
                    .bottom_0()
                    .right_0()
                    .size(px(CORNER))
                    .into_any_element(),
            );
        }
        Some(
            deferred(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .children(grips),
            )
            .with_priority(100)
            .into_any_element(),
        )
    }

    /// Minimize / maximize-restore / close, drawn only where the app owns the
    /// title bar: Windows, and Linux when the compositor wants client-side
    /// decorations (otherwise the window manager draws its own).
    fn window_buttons(&self, window: &Window, p: crate::theme::Palette) -> Option<AnyElement> {
        if cfg!(target_os = "macos") {
            return None;
        }
        let own =
            cfg!(windows) || matches!(window.window_decorations(), Decorations::Client { .. });
        if !own {
            return None;
        }
        let max = window.is_maximized();
        let btn = |id: &'static str, glyph: &'static str, area: WindowControlArea| {
            caption_button(id, glyph, area, p)
        };
        Some(
            div()
                .flex()
                .h_full()
                .flex_none()
                .ml(s(6.))
                .mr(s(-12.))
                .child(btn("win-min", "\u{2013}", WindowControlArea::Min))
                .child(btn(
                    "win-max",
                    if max { "\u{2750}" } else { "\u{25a1}" },
                    WindowControlArea::Max,
                ))
                .child(btn("win-close", "\u{2715}", WindowControlArea::Close))
                .into_any_element(),
        )
    }

    fn env_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let Some(ws) = &self.ws else {
            return div().into_any_element();
        };
        let preview_ix = self.env_preview.or(ws.active_env);
        let preview = preview_ix.and_then(|i| ws.envs.get(i));
        // A project always has an environment selected (ADR 0030): no "No environment".
        let rows = ws
            .envs
            .iter()
            .enumerate()
            .map(|(i, e)| (Some(i), e.name.clone()))
            .map(|(ix, name)| {
                let on = ws.active_env == ix;
                crate::qa::idiv(("env", ix.map(|i| i + 1).unwrap_or(0)))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .h(s(28.))
                    .px(s(10.))
                    .rounded(s(6.))
                    .cursor_pointer()
                    .text_size(s(font::M))
                    .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
                    .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                    .on_hover(cx.listener(move |this, hov: &bool, _, cx| {
                        if *hov {
                            this.env_preview = ix;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_env(ix, cx)))
                    .child(
                        div()
                            .w(s(14.))
                            .children(on.then(|| icon("check", 14.0, p.c(p.accent)))),
                    )
                    .child(name)
            });
        let vars = preview.map(|e| {
            e.variables
                .iter()
                .filter(|v| v.enabled)
                .map(|v| {
                    div()
                        .flex()
                        .gap(s(10.))
                        .font_family(font::MONO)
                        .text_size(s(font::S))
                        .child(
                            div()
                                .w(s(110.))
                                .truncate()
                                .text_color(p.c(p.tok_key))
                                .child(v.key.clone()),
                        )
                        .child(div().flex_1().truncate().text_color(p.c(p.text)).child(
                            if v.secret {
                                "••••••••".to_owned()
                            } else {
                                v.value.clone()
                            },
                        ))
                })
                .collect::<Vec<_>>()
        });
        // Values the test passes along by itself (run values), with where each came from.
        let run_rows: Vec<_> = ws
            .run
            .iter()
            .filter(|v| v.enabled)
            .map(|v| {
                let from = self
                    .env_panel
                    .run_from
                    .get(&v.key)
                    .map(|f| f.short())
                    .unwrap_or_default();
                div()
                    .flex()
                    .gap(s(10.))
                    .text_size(s(font::S))
                    .child(
                        div()
                            .w(s(110.))
                            .truncate()
                            .font_family(font::MONO)
                            .text_color(p.c(p.tok_key))
                            .child(v.key.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(font::MONO)
                            .text_color(p.c(p.text))
                            .child(if v.secret {
                                "••••••••".to_owned()
                            } else {
                                v.value.clone()
                            }),
                    )
                    .child(
                        div()
                            .max_w(s(120.))
                            .truncate()
                            .text_color(p.c(p.faint))
                            .child(from),
                    )
            })
            .collect();
        let section = |text: String, lock: bool| {
            div()
                .flex()
                .items_center()
                .gap(s(4.))
                .child(label(&text, p))
                .children(lock.then(|| icon("lock", 11.0, p.c(p.faint))))
        };
        let env_title = match preview {
            Some(e) => format!("Environment \u{b7} {}", e.name),
            None => "Environment".to_owned(),
        };
        deferred(
            div()
                .absolute()
                .top(s(32.))
                .right(px(0.))
                .flex()
                .w(s(520.))
                .rounded(s(radius::L))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.border))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.env_open = false;
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w(s(190.))
                        .p(s(6.))
                        .border_r_1()
                        .border_color(p.c(p.border))
                        .children(rows)
                        .child(div().h(px(1.)).my(s(4.)).bg(p.c(p.border)))
                        .child(
                            crate::qa::idiv("env-edit")
                                .flex()
                                .items_center()
                                .h(s(28.))
                                .px(s(10.))
                                .rounded(s(6.))
                                .cursor_pointer()
                                .text_size(s(font::M))
                                .text_color(p.c(p.accent))
                                .hover(move |h| h.bg(p.c(p.raised)))
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.env_open = false;
                                    this.open_env_editor(w, cx);
                                }))
                                .child("Edit environments…"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .gap(s(4.))
                        .p(s(12.))
                        .child(section(env_title, true))
                        .children(vars.unwrap_or_default())
                        .when(vars_empty(preview), |d| {
                            d.child(
                                div()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.muted))
                                    .child("No values yet."),
                            )
                        })
                        .child(
                            crate::qa::idiv("env-values-edit")
                                .text_size(s(font::S))
                                .text_color(p.c(p.accent))
                                .cursor_pointer()
                                .hover(|h| h.underline())
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.env_open = false;
                                    this.open_env_editor(w, cx);
                                }))
                                .child("Edit in Environments…"),
                        )
                        .child(div().h(px(1.)).my(s(6.)).bg(p.c(p.border)))
                        .child(section("From earlier steps".to_owned(), false))
                        .when(run_rows.is_empty(), |d| {
                            d.child(
                                crate::qa::idiv("env-run-empty")
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.muted))
                                    .child("Nothing yet. Values your test passes along show here."),
                            )
                        })
                        .children(run_rows),
                ),
        )
        .with_priority(20)
        .into_any_element()
    }

    /// Running Kubernetes port forwards, visible while their window is closed.
    fn forward_indicator(
        &self,
        p: crate::theme::Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let n = self.tools.kube.read(cx).forwards.len();
        (n > 0).then(|| {
            crate::qa::idiv("status-forwards")
                .cursor_pointer()
                .text_color(p.c(p.ok))
                .tooltip(crate::ui::tip(
                    "Kubernetes port forwards: open to stop them",
                ))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.tools.kube.update(cx, |v, cx| {
                        v.show_tab(crate::panels::kube::Tab::Forwards, cx)
                    });
                    if this.tools.open != Some(crate::panels::host::Tool::Kubernetes) {
                        this.toggle_tool(crate::panels::host::Tool::Kubernetes, window, cx);
                    }
                }))
                .child(format!(
                    "{n} port forward{} running",
                    if n == 1 { "" } else { "s" }
                ))
                .into_any_element()
        })
    }

    /// Render the status bar.
    pub fn render_statusbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let (env, branch, count, project) = match &self.ws {
            Some(w) => (
                w.active_env
                    .and_then(|i| w.envs.get(i))
                    .map(|e| e.name.clone()),
                w.branch.clone(),
                w.tree.request_count(),
                Some(w.project.name()),
            ),
            None => (None, None, 0, None),
        };
        // `<project> / <env>` (ADR 0030): which app and which values a send uses.
        let scope = match &project {
            Some(pr) => rigel_engine::scope::label(pr, env.as_deref()),
            None => "No environment".into(),
        };
        let zoom = |id: &'static str, glyph: &'static str, tip: &'static str| {
            icon_btn(id, glyph, tip, p).h(s(24.)).min_w(s(24.))
        };
        div()
            .flex()
            .items_center()
            .flex_none()
            .h(s(26.))
            .px(s(12.))
            .gap(s(14.))
            .bg(p.c(p.chrome))
            .border_t_1()
            .border_color(p.c(p.hairline))
            .text_size(s(font::XS + 0.5))
            .text_color(p.c(p.muted))
            .child(
                crate::qa::idiv("status-scope")
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .child(div().size(s(6.)).rounded_full().bg(if env.is_some() {
                        p.c(p.ok)
                    } else {
                        p.c(p.faint)
                    }))
                    .child(scope),
            )
            .children(branch.map(|b| status_item(Some("git-branch"), b, p)))
            .child(status_item(
                Some("file"),
                format!("{count} request{}", if count == 1 { "" } else { "s" }),
                p,
            ))
            .child(status_item(
                Some("panel-top"),
                format!(
                    "{} tab{}",
                    self.tabs.len(),
                    if self.tabs.len() == 1 { "" } else { "s" }
                ),
                p,
            ))
            .child(div().flex_1())
            .children(self.forward_indicator(p, cx))
            .children(self.reval_indicator(p))
            .children(self.update_indicator(p, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(2.))
                    .child("Editor")
                    .child(
                        zoom("z-out", "−", "Zoom out (⌘−)")
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_editor(-1, cx))),
                    )
                    .child(
                        crate::qa::idiv("z-reset")
                            .min_w(s(38.))
                            .text_center()
                            .cursor_pointer()
                            .tooltip(crate::ui::tip("Reset zoom (⌘0)"))
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_editor(0, cx)))
                            .child(format!("{}%", self.settings.editor_percent())),
                    )
                    .child(
                        zoom("z-in", "+", "Zoom in (⌘+)")
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_editor(1, cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(2.))
                    .child("UI")
                    .child(
                        zoom("ui-out", "−", "UI smaller (⇧⌘−)")
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_ui(-1, cx))),
                    )
                    .child(
                        crate::qa::idiv("ui-reset")
                            .min_w(s(38.))
                            .text_center()
                            .cursor_pointer()
                            .tooltip(crate::ui::tip("Reset UI scale"))
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_ui(0, cx)))
                            .child(format!("{}%", (self.settings.ui_scale * 100.0).round())),
                    )
                    .child(
                        zoom("ui-in", "+", "UI larger (⇧⌘+)")
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_ui(1, cx))),
                    ),
            )
            .child(self.render_version_label(p, cx))
    }

    /// The non-modal "update available / ready" status-bar item; opens Settings > Updates.
    fn update_indicator(
        &self,
        p: crate::theme::Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (kind, text) = self.updater.read(cx).indicator()?;
        let color = if kind == "ready" {
            p.c(p.ok)
        } else {
            p.c(p.accent)
        };
        Some(
            crate::qa::idiv("update-indicator")
                .flex()
                .items_center()
                .gap(s(5.))
                .h(s(20.))
                .px(s(8.))
                .rounded(s(10.))
                .bg(color.opacity(0.14))
                .text_color(color)
                .font_weight(gpui::FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(move |h| h.bg(color.opacity(0.22)))
                .tooltip(crate::ui::tip("Open Settings > Updates"))
                .on_click(
                    cx.listener(|this, _, window, cx| this.open_app_settings_updates(window, cx)),
                )
                .child(crate::ui::icon(
                    if kind == "ready" {
                        "refresh-cw"
                    } else {
                        "download"
                    },
                    12.0,
                    color,
                ))
                .child(text)
                .into_any_element(),
        )
    }

    /// Editor/viewer font zoom (`0` resets).
    pub fn zoom_editor(&mut self, steps: i32, cx: &mut Context<Self>) {
        self.settings.zoom_editor(steps);
        crate::theme::set_editor_px(self.settings.editor_px);
        self.save_settings();
        cx.notify();
    }

    /// UI scale (`0` resets).
    pub fn zoom_ui(&mut self, steps: i32, cx: &mut Context<Self>) {
        self.settings.zoom_ui(steps);
        crate::theme::set_ui_scale(self.settings.ui_scale);
        self.save_settings();
        cx.notify();
    }

    /// Flip between stacked and side-by-side request/response.
    pub fn toggle_split(&mut self, cx: &mut Context<Self>) {
        self.settings.split_vertical = !self.settings.split_vertical;
        self.save_settings();
        cx.notify();
    }

    // ---- context menu & dialogs ---------------------------------------------

    /// Render the open context menu, if any.
    pub fn render_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let CtxMenu { pos, target } = self.menu.as_ref().map(|m| CtxMenu {
            pos: m.pos,
            target: m.target.clone(),
        })?;
        let items = menu_items(&target, self);
        let rows = items
            .into_iter()
            .enumerate()
            .map(|(i, (name, act, danger))| {
                let (label, shortcut) = match name.split_once("  (") {
                    Some((l, k)) => (l.to_owned(), Some(k.trim_end_matches(')').to_owned())),
                    None => (name.clone(), None),
                };
                let ic = act_icon(&act);
                let item = menu_item(("ctx", i), Some(ic), &label, shortcut.as_deref(), danger, p)
                    // The overlay closes the menu on mouse-down; a click needs
                    // its mouse-down on this row, so keep it from bubbling.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.menu = None;
                        this.run_act(act.clone(), window, cx);
                    }));
                div()
                    .children((danger && i > 0).then(|| menu_sep(p)))
                    .child(item)
            });
        Some(
            deferred(
                div()
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.menu = None;
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| {
                            this.menu = None;
                            cx.notify();
                        }),
                    )
                    // Kept inside the window: a menu opened near the bottom or right edge
                    // moves up / left instead of running off-screen.
                    .child(
                        gpui::anchored()
                            .position(pos)
                            .snap_to_window_with_margin(s(4.))
                            .child(
                                div()
                                    .debug_selector(|| "ctx-menu".into())
                                    .w(s(230.))
                                    .p(s(4.))
                                    .rounded(s(radius::L))
                                    .bg(p.c(p.panel))
                                    .border_1()
                                    .border_color(p.c(p.border))
                                    .shadow_lg()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .children(rows),
                            ),
                    ),
            )
            .with_priority(50)
            .into_any_element(),
        )
    }

    pub(crate) fn run_act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        match act {
            Act::NewRequest(f) => self.new_request_in(&f, window, cx),
            Act::NewFolder(f) => self.new_folder_in(&f, cx),
            Act::Rename(path) => self.start_rename(&path, window, cx),
            Act::Duplicate(path) => self.duplicate(&path, window, cx),
            Act::Delete(path, is_folder) => self.ask_delete(&path, is_folder, cx),
            Act::Reveal(path) => self.reveal(&path, cx),
            Act::ExportFolder(path) => self.export_folder(&path, cx),
            Act::Open(path) => self.open_request(&path, window, cx),
            Act::Tool(t) => self.toggle_tool(t, window, cx),
            Act::LoadTest(path) => self.open_load(Some(path), window, cx),
            Act::Run(folder) => self.open_runner(folder, window, cx),
            Act::ShowChanges(path) => {
                self.open_vcs(crate::panels::vcs::Tab::Changes, Some(path), cx)
            }
            Act::Settings(folder) => {
                use crate::panels::coll_settings::model::Target;
                let t = folder.map_or(Target::Collection, Target::Folder);
                self.open_coll_settings(t, window, cx)
            }
            Act::Ws(a) => self.run_ws_act(a, window, cx),
            Act::Assure(a) => self.run_assure_act(a, window, cx),
            Act::TogglePin(id) => {
                if let Some(ix) = self.tabs.iter().position(|t| t.id == id) {
                    self.toggle_pin(ix, cx);
                }
            }
            Act::RenameTab(id) => self.start_tab_rename(id, window, cx),
            Act::CloseTab(id) => {
                if let Some(ix) = self.tabs.iter().position(|t| t.id == id) {
                    self.close_tab(ix, false, window, cx);
                }
            }
            Act::CloseOthers(id) => {
                let ids: Vec<u64> = self
                    .tabs
                    .iter()
                    .filter(|t| t.id != id && !t.pinned && !t.dirty)
                    .map(|t| t.id)
                    .collect();
                for i in ids {
                    if let Some(ix) = self.tabs.iter().position(|t| t.id == i) {
                        self.close_tab(ix, true, window, cx);
                    }
                }
            }
        }
    }

    /// Render the confirmation dialog, if any.
    pub fn render_confirm(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let (title, body, ok) = match self.confirm.as_ref()? {
            Confirm::Delete {
                path,
                is_folder,
                label,
            } => (
                format!("Delete {}?", if *is_folder { "folder" } else { "request" }),
                {
                    let unsaved = unsaved_under(
                        self.tabs.iter().map(|t| (t.src.as_deref(), t.dirty)),
                        path,
                        *is_folder,
                    );
                    format!(
                        "“{label}” will be removed from disk{}. This cannot be undone.{}",
                        if *is_folder {
                            " with everything inside"
                        } else {
                            ""
                        },
                        match unsaved {
                            0 => String::new(),
                            n =>
                                format!(" {n} open tab(s) have unsaved changes that will be lost."),
                        }
                    )
                },
                "Delete",
            ),
            Confirm::CloseDirty { label, .. } => (
                "Discard changes?".to_owned(),
                format!("“{label}” has unsaved changes."),
                "Discard",
            ),
            Confirm::SaveAs { .. } => (
                "Save as".to_owned(),
                "Folder and name inside the current folder, e.g. users/Get user.".to_owned(),
                "Save",
            ),
            Confirm::Unsaved { then, count } => (
                "Unsaved changes".to_owned(),
                format!(
                    "{count} tab(s) have unsaved changes. Save them before {}?",
                    match then {
                        AfterUnsaved::Quit => "quitting",
                        AfterUnsaved::Open(_) => "opening another project",
                        AfterUnsaved::Close => "closing this project",
                    }
                ),
                "Discard",
            ),
        };
        let save_input = match self.confirm.as_ref() {
            Some(Confirm::SaveAs { input, .. }) => Some(input.clone()),
            _ => None,
        };
        let save_all = matches!(self.confirm.as_ref(), Some(Confirm::Unsaved { .. }));
        let safe = ok == "Save";
        let btn = move |id: &'static str, text: &'static str, primary: bool| {
            let kind = match (primary, safe) {
                (false, _) => BtnKind::Secondary,
                (true, true) => BtnKind::Primary,
                (true, false) => BtnKind::Danger,
            };
            button(id, text, None, kind, BtnSize::Md, false, p)
        };
        Some(
            deferred(
                div()
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .occlude()
                    .bg(gpui::black().opacity(0.45))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(s(8.))
                            .w(s(400.))
                            .p(s(18.))
                            .rounded(s(radius::L))
                            .bg(p.c(p.panel))
                            .border_1()
                            .border_color(p.c(p.border))
                            .shadow_lg()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(s(8.))
                                    .child(icon(
                                        if safe { "info" } else { "triangle-alert" },
                                        18.0,
                                        p.c(if safe { p.info } else { p.warn }),
                                    ))
                                    .child(
                                        div()
                                            .text_size(s(font::L))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.c(p.text))
                                            .child(title),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(s(font::M))
                                    .text_color(p.c(p.muted))
                                    .child(body),
                            )
                            .children(
                                save_input.map(|i| {
                                    gpui_component::input::Input::new(&i).into_any_element()
                                }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(s(8.))
                                    .pt(s(8.))
                                    .when(save_all, |d| {
                                        d.child(
                                            btn("confirm-save-all", "Save all", false).on_click(
                                                cx.listener(|this, _, window, cx| {
                                                    if let Some(Confirm::Unsaved { then, .. }) =
                                                        this.confirm.take()
                                                    {
                                                        this.resolve_unsaved(
                                                            true, then, window, cx,
                                                        );
                                                    }
                                                    cx.notify();
                                                }),
                                            ),
                                        )
                                    })
                                    .child(btn("confirm-cancel", "Cancel", false).on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.confirm = None;
                                            this.autosave_resume(cx);
                                            window.focus(&this.focus);
                                            cx.notify();
                                        }),
                                    ))
                                    .child(btn("confirm-ok", ok, true).on_click(cx.listener(
                                        |this, _, window, cx| this.confirm_accept(window, cx),
                                    ))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(s(6.))
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(kbd("Esc", p))
                                    .child("cancels"),
                            ),
                    ),
            )
            .with_priority(60)
            .into_any_element(),
        )
    }

    pub(crate) fn confirm_accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The dialog (and the Save as field that had focus) goes away: give the keyboard back
        // to the window, or shortcuts stop working until something is clicked.
        window.focus(&self.focus);
        match self.confirm.take() {
            Some(Confirm::SaveAs { input, .. }) => {
                let text = input.read(cx).value().to_string();
                self.save_as(&text, cx);
            }
            Some(Confirm::Unsaved { then, .. }) => self.resolve_unsaved(false, then, window, cx),
            Some(Confirm::Delete {
                path, is_folder, ..
            }) => self.do_delete(&path, is_folder, window, cx),
            Some(Confirm::CloseDirty { id, .. }) => {
                if let Some(ix) = self.tabs.iter().position(|t| t.id == id) {
                    self.close_tab(ix, true, window, cx);
                }
            }
            None => {}
        }
        cx.notify();
    }
}

fn vars_empty(e: Option<&rigel_model::Environment>) -> bool {
    e.is_none_or(|e| e.variables.iter().all(|v| !v.enabled))
}

/// Open tabs with unsaved edits that deleting `path` (a request, or a folder with
/// everything inside) would discard. Tabs are `(source path, dirty)`.
pub fn unsaved_under<'a>(
    tabs: impl Iterator<Item = (Option<&'a str>, bool)>,
    path: &str,
    is_folder: bool,
) -> usize {
    let prefix = format!("{path}/");
    tabs.filter(|(src, dirty)| {
        *dirty && src.is_some_and(|s| s == path || (is_folder && s.starts_with(&prefix)))
    })
    .count()
}

#[cfg(test)]
mod delete_warning_tests {
    use super::unsaved_under;

    #[test]
    fn delete_counts_only_dirty_tabs_inside_the_target() {
        let tabs = || {
            vec![
                (Some("f/a.req.toml"), true),
                (Some("f/b.req.toml"), false),
                (Some("fx/c.req.toml"), true),
                (None, true),
            ]
            .into_iter()
        };
        // Folder: only the dirty tab inside `f/` (not the `fx/` sibling, not scratch tabs).
        assert_eq!(unsaved_under(tabs(), "f", true), 1);
        // A single request.
        assert_eq!(unsaved_under(tabs(), "f/a.req.toml", false), 1);
        assert_eq!(unsaved_under(tabs(), "f/b.req.toml", false), 0);
        // A request path is not treated as a folder prefix.
        assert_eq!(unsaved_under(tabs(), "f", false), 0);
    }
}

/// One minimize / maximize / close button of the title bar Rigel draws itself.
///
/// It occludes the title bar behind it: gpui reports the first window-control area under the
/// mouse in paint order, and the title bar's `Drag` area is painted first, so without the
/// occlusion Windows was told "caption" over every button and the clicks did nothing.
pub(crate) fn caption_button(
    id: &'static str,
    glyph: &'static str,
    area: WindowControlArea,
    p: crate::theme::Palette,
) -> gpui::Stateful<gpui::Div> {
    crate::qa::idiv(id)
        .flex()
        .items_center()
        .justify_center()
        .w(s(40.))
        .h_full()
        .cursor_pointer()
        .text_size(s(font::M))
        .text_color(p.c(p.muted))
        .hover(move |h| {
            if area == WindowControlArea::Close {
                h.bg(gpui::rgb(0xe81123)).text_color(gpui::white())
            } else {
                h.bg(p.c(p.raised)).text_color(p.c(p.text))
            }
        })
        .occlude()
        .window_control_area(area)
        // Windows hit-tests the control area natively; elsewhere we act on click.
        .when(!cfg!(windows), |d| {
            d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, _| match area {
                    WindowControlArea::Min => window.minimize_window(),
                    WindowControlArea::Max => window.zoom_window(),
                    _ => window.remove_window(),
                })
        })
        .child(glyph)
}

#[cfg(test)]
mod caption_tests {
    use super::caption_button;
    use gpui::{
        Context, InteractiveElement, IntoElement, ParentElement, Render,
        StatefulInteractiveElement, Styled, TestAppContext, Window, WindowControlArea, div, point,
        px,
    };
    use std::{cell::Cell, rc::Rc};

    /// A title bar (a `Drag` area, like `render_titlebar`) holding a close button.
    struct Bar {
        bar_hovered: Rc<Cell<bool>>,
    }

    impl Render for Bar {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let seen = self.bar_hovered.clone();
            let p = crate::theme::pal(cx);
            div().size_full().child(
                div()
                    .id("bar")
                    .flex()
                    .h(px(40.))
                    .w(px(400.))
                    .window_control_area(WindowControlArea::Drag)
                    .on_hover(move |h, _, _| seen.set(*h))
                    .child(div().flex_1())
                    .child(caption_button(
                        "win-close",
                        "x",
                        WindowControlArea::Close,
                        p,
                    )),
            )
        }
    }

    /// gpui answers Windows' hit test with the first control area whose hitbox is under the
    /// mouse, in paint order, and the bar's `Drag` comes first. The bar must therefore not
    /// count as under the mouse over a button, or every button click becomes a caption drag.
    #[gpui::test]
    fn caption_buttons_hide_the_drag_area_behind_them(cx: &mut TestAppContext) {
        let bar_hovered = Rc::new(Cell::new(false));
        let seen = bar_hovered.clone();
        let (_v, vcx) = cx.add_window_view(move |_, _| Bar { bar_hovered: seen });
        vcx.run_until_parked();
        let close = vcx.debug_bounds("win-close").expect("close button drawn");
        // Over the empty bar first: the drag area is under the mouse.
        vcx.simulate_mouse_move(point(px(20.), px(20.)), None, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(bar_hovered.get(), "the bar itself is a drag area");
        vcx.simulate_mouse_move(close.center(), None, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(
            !bar_hovered.get(),
            "over the close button the drag area must not be hit, or Windows sees a caption"
        );
    }
}
