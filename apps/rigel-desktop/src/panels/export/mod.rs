//! Export dialog: Postman v2.1 or HAR, saved through the native file dialog.

use gpui::prelude::*;
use gpui::{Context, EventEmitter, FontWeight, IntoElement, Window, div};
use rigel_model::Collection;

use crate::exec::runtime;
use crate::theme::{font, pal, radius, s};
use crate::ui::label;

pub mod logic;

use logic::Format;

/// What the dialog tells its host.
pub enum ExportEvent {
    /// The user dismissed the dialog.
    Close,
}

/// The export dialog entity.
pub struct ExportView {
    collection: Collection,
    format: Format,
    note: Option<String>,
}

impl EventEmitter<ExportEvent> for ExportView {}

impl ExportView {
    /// Create the dialog for `collection`.
    pub fn new(collection: Collection) -> Self {
        Self {
            collection,
            format: Format::Postman,
            note: None,
        }
    }

    /// Serialize and save via a file dialog.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        let c = self.collection.clone();
        let format = self.format;
        let dir = directories::UserDirs::new()
            .and_then(|d| d.document_dir().map(|p| p.to_owned()))
            .unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&dir, None);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let job = runtime().spawn_blocking(move || {
                let out = logic::export(&c, format);
                std::fs::write(&path, out.text.as_bytes())
                    .map(|_| (path, out.warnings.len()))
                    .map_err(|e| e.to_string())
            });
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.note = Some(match res {
                    Ok((p, 0)) => format!("Saved to {}", p.display()),
                    Ok((p, n)) => format!("Saved to {} ({n} warnings)", p.display()),
                    Err(e) => format!("Export failed: {e}"),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for ExportView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let formats = Format::ALL.iter().map(|&f| {
            let on = f == self.format;
            div()
                .id(f.label())
                .h(s(28.))
                .px(s(12.))
                .flex()
                .items_center()
                .rounded(s(radius::M))
                .cursor_pointer()
                .text_size(s(font::S))
                .border_1()
                .border_color(if on { p.c(p.accent) } else { p.c(p.border) })
                .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
                .focus(move |st| st.border_color(p.c(p.accent)))
                .tab_index(0)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.format = f;
                    cx.notify();
                }))
                .child(f.label())
        });
        use crate::ui::{BtnKind, BtnSize, button, icon};
        let accent = p.c(p.accent);
        div()
            .id("export-dialog")
            .flex()
            .flex_col()
            .gap(s(12.))
            .size_full()
            .p(s(20.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(12.))
                    .child(
                        div()
                            .size(s(36.))
                            .flex_none()
                            .rounded(s(radius::L))
                            .bg(accent.opacity(0.12))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon("download", 18.0, accent)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(s(2.))
                            .child(
                                div()
                                    .text_size(s(font::L))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.c(p.text))
                                    .child("Export"),
                            )
                            .child(
                                div()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.muted))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(self.collection.meta.name.clone()),
                            ),
                    ),
            )
            .child(label("Format", p))
            .child(div().flex().gap(s(8.)).children(formats))
            .children(self.note.clone().map(|n| {
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.accent))
                    .child(n)
            }))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(s(8.))
                    .child(
                        button(
                            "exp-close",
                            "Close",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ExportEvent::Close))),
                    )
                    .child(
                        button(
                            "exp-save",
                            "Save...",
                            Some("download"),
                            BtnKind::Primary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            )
    }
}
