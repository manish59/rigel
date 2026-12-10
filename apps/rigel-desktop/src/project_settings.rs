//! Project settings (ADR 0035): the ⚙ in the sidebar header of the project tree. The
//! project's name (`rigel-project.toml`), where it is on disk, and the ways to its
//! environments and connections. Settings of one top-level folder (shared auth, base URL,
//! scripts, variables) stay in that folder's own Settings… (its ⚙ and context menu).

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, FontWeight, Subscription, Window, div, px};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::layer::deferred;

use crate::app::AppView;
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, label};

/// The open project settings dialog.
pub struct ProjectSettings {
    /// The project's name.
    pub name: Entity<InputState>,
    _sub: Subscription,
}

impl AppView {
    /// Open the project settings dialog.
    pub fn open_project_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.ws.as_ref().map(|w| w.project.name()) else {
            self.toast("Open a project first", cx);
            return;
        };
        self.menu = None;
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        input.update(cx, |s, cx| s.focus(window, cx));
        let sub = cx.subscribe_in(
            &input,
            window,
            |this: &mut Self, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.save_project_settings(cx);
                }
            },
        );
        self.wsh.project_settings = Some(ProjectSettings {
            name: input,
            _sub: sub,
        });
        cx.notify();
    }

    /// Close the dialog without saving.
    pub fn close_project_settings(&mut self, cx: &mut Context<Self>) {
        if self.wsh.project_settings.take().is_some() {
            cx.notify();
        }
    }

    /// Write the name into `rigel-project.toml` and close the dialog.
    pub fn save_project_settings(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.wsh.project_settings.take() else {
            return;
        };
        let name = d.name.read(cx).value().trim().to_owned();
        let Some(ws) = self.ws.as_mut() else { return };
        if name.is_empty() || name == ws.project.meta.name {
            cx.notify();
            return;
        }
        let root = ws.project.project_root.clone();
        let mut meta = ws.project.meta.clone();
        meta.name = name.clone();
        match rigel_model::project::save_project(&root, &meta) {
            Ok(()) => {
                ws.project.meta = meta;
                self.toast(format!("Project renamed to {name}"), cx);
            }
            Err(e) => self.toast_error(format!("Cannot rename the project: {e}"), cx),
        }
        cx.notify();
    }

    /// The dialog, as an overlay (`None` when closed).
    pub fn render_project_settings(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.wsh.project_settings.as_ref()?;
        let ws = self.ws.as_ref()?;
        let p = pal(cx);
        let input = d.name.clone();
        let path = ws.project.project_root.display().to_string();
        let envs = ws.envs.len();
        let folders = self.wsh.view.as_ref().map_or(0, |v| v.members.len());
        let row = |title: &'static str, text: String| {
            div()
                .flex()
                .flex_col()
                .gap(s(3.))
                .child(label(title, p))
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.text))
                        .child(text),
                )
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
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.close_project_settings(cx)),
                    )
                    .child(
                        crate::qa::idiv("project-settings")
                            .flex()
                            .flex_col()
                            .gap(s(12.))
                            .w(s(460.))
                            .p(s(18.))
                            .rounded(s(radius::L))
                            .bg(p.c(p.panel))
                            .border_1()
                            .border_color(p.c(p.border))
                            .shadow_lg()
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation()
                            })
                            .on_action(cx.listener(
                                |this, _: &gpui_component::input::Escape, _, cx| {
                                    this.close_project_settings(cx)
                                },
                            ))
                            .child(
                                div()
                                    .text_size(s(font::L))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Project settings"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(s(4.))
                                    .child(label("Name", p))
                                    .child(
                                        div()
                                            .h(s(30.))
                                            .px(s(8.))
                                            .flex()
                                            .items_center()
                                            .rounded(s(radius::M))
                                            .bg(p.c(p.bg))
                                            .border_1()
                                            .border_color(p.c(p.border))
                                            .child(
                                                Input::new(&input)
                                                    .appearance(false)
                                                    .bordered(false)
                                                    .focus_bordered(false),
                                            ),
                                    ),
                            )
                            .child(row("Location", path))
                            .child(row(
                                "Contents",
                                format!(
                                    "{folders} top-level folder{} · {envs} environment{}",
                                    if folders == 1 { "" } else { "s" },
                                    if envs == 1 { "" } else { "s" },
                                ),
                            ))
                            .child(div().text_size(s(font::XS)).text_color(p.c(p.muted)).child(
                                "Shared auth, base URL and scripts of a top-level \
                                         folder: Settings… in that folder's menu.",
                            ))
                            .child(div().h(px(1.)).bg(p.c(p.border)))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(s(8.))
                                    .child(
                                        button(
                                            "project-settings-envs",
                                            "Edit environments…",
                                            Some("layers"),
                                            BtnKind::Secondary,
                                            BtnSize::Sm,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, w, cx| {
                                                this.close_project_settings(cx);
                                                this.open_env_editor(w, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        button(
                                            "project-settings-reveal",
                                            "Reveal in file manager",
                                            Some("external-link"),
                                            BtnKind::Secondary,
                                            BtnSize::Sm,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                if let Some(root) = this
                                                    .ws
                                                    .as_ref()
                                                    .map(|w| w.project.project_root.clone())
                                                {
                                                    this.reveal_in_file_manager(root, cx);
                                                }
                                            }),
                                        ),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        button(
                                            "project-settings-cancel",
                                            "Cancel",
                                            None,
                                            BtnKind::Ghost,
                                            BtnSize::Sm,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.close_project_settings(cx)
                                            }),
                                        ),
                                    )
                                    .child(
                                        button(
                                            "project-settings-save",
                                            "Save",
                                            None,
                                            BtnKind::Primary,
                                            BtnSize::Sm,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.save_project_settings(cx)
                                            }),
                                        ),
                                    ),
                            ),
                    ),
            )
            .with_priority(20)
            .into_any_element(),
        )
    }
}
