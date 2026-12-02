//! Export dialog: Postman v2.1 or HAR, saved through the native file dialog.
#![allow(dead_code)] // Hosted by the lead after merge (palette command).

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
        div()
            .id("export-dialog")
            .flex()
            .flex_col()
            .gap(s(10.))
            .w(s(460.))
            .p(s(16.))
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .text_size(s(font::L))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child(format!("Export {}", self.collection.meta.name)),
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
                        div()
                            .id("exp-close")
                            .h(s(28.))
                            .px(s(12.))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ExportEvent::Close)))
                            .child("Close"),
                    )
                    .child(
                        div()
                            .id("exp-save")
                            .h(s(28.))
                            .px(s(12.))
                            .flex()
                            .items_center()
                            .rounded(s(radius::M))
                            .cursor_pointer()
                            .text_size(s(font::S))
                            .bg(p.c(p.accent))
                            .text_color(p.c(p.bg))
                            .font_weight(FontWeight::SEMIBOLD)
                            .focus(move |st| st.border_color(p.c(p.text)))
                            .tab_index(0)
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                            .child("Save…"),
                    ),
            )
    }
}
