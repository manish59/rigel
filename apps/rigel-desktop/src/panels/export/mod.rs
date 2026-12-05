//! Export dialog: a grid of format cards (Postman, Insomnia, Bruno, cURL, OpenAPI,
//! HAR, Postman environments), saved through the native file or folder dialog.

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, EventEmitter, FontWeight, IntoElement, PathPromptOptions, Window, div,
};
use rigel_model::Collection;

use crate::exec::runtime;
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, label};

pub mod logic;
mod qa_hooks;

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
    /// Environment that resolves `{{variables}}` (cURL); `None` keeps them.
    env: Option<usize>,
    note: Option<String>,
    warnings: Vec<String>,
}

impl EventEmitter<ExportEvent> for ExportView {}

impl ExportView {
    /// Create the dialog for `collection`.
    pub fn new(collection: Collection) -> Self {
        Self {
            collection,
            format: Format::Postman,
            env: None,
            note: None,
            warnings: Vec::new(),
        }
    }

    /// Choose a format.
    pub fn set_format(&mut self, f: Format, cx: &mut Context<Self>) {
        self.format = f;
        self.note = None;
        self.warnings.clear();
        cx.notify();
    }

    fn start_dir() -> PathBuf {
        directories::UserDirs::new()
            .and_then(|d| d.document_dir().map(|p| p.to_owned()))
            .unwrap_or_else(std::env::temp_dir)
    }

    /// Serialize and save via a file dialog (a folder dialog for folder formats).
    pub fn save(&mut self, cx: &mut Context<Self>) {
        let format = self.format;
        if format.is_dir() {
            // The dialog yields the parent; the export gets its own folder in it.
            let rx = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Export here".into()),
            });
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(paths))) = rx.await else {
                    return;
                };
                let Some(picked) = paths.into_iter().next() else {
                    return;
                };
                this.update(cx, |this, cx| this.write(picked, cx)).ok();
            })
            .detach();
        } else {
            let name = logic::file_name(&self.collection.meta.name, format);
            let rx = cx.prompt_for_new_path(&Self::start_dir(), Some(&name));
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(picked))) = rx.await else {
                    return;
                };
                this.update(cx, |this, cx| this.write(picked, cx)).ok();
            })
            .detach();
        }
    }

    /// Export to the chosen path (a file, or the parent folder for folder formats).
    fn write(&mut self, picked: PathBuf, cx: &mut Context<Self>) {
        let format = self.format;
        let c = self.collection.clone();
        let env = self
            .env
            .and_then(|i| c.environments.get(i))
            .map(|e| e.name.clone());
        let job = runtime().spawn_blocking(move || {
            let out = logic::export_with(&c, format, env.as_deref());
            if format.is_dir() && out.files.is_empty() {
                return Err(out.warnings.join("; "));
            }
            let target = if format.is_dir() {
                picked.join(&out.file_name)
            } else {
                picked
            };
            logic::write_output(&out, &target)
                .map(|_| (target, out.warnings))
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                match res {
                    Ok((p, w)) => {
                        this.note = Some(format!("Saved to {}", p.display()));
                        this.warnings = w;
                    }
                    Err(e) => {
                        this.note = Some(format!("Export failed: {e}"));
                        this.warnings.clear();
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn card(&self, f: Format, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let on = f == self.format;
        let accent = p.c(p.accent);
        crate::qa::idiv(f.label())
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(s(6.))
            .p(s(12.))
            .rounded(s(radius::L))
            .cursor_pointer()
            .border_1()
            .border_color(if on { accent } else { p.c(p.border) })
            .bg(if on {
                accent.opacity(0.10)
            } else {
                p.c(p.panel)
            })
            .hover(move |st| st.border_color(accent))
            .focus(move |st| st.border_color(accent))
            .tab_index(0)
            .on_click(cx.listener(move |this, _, _, cx| this.set_format(f, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(f.label()),
                    )
                    .children(on.then(|| icon("check", 14.0, accent))),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(f.blurb()),
            )
            .child(
                div().flex().child(
                    div()
                        .px(s(6.))
                        .py(s(1.))
                        .rounded(s(radius::S))
                        .bg(p.c(p.raised))
                        .text_size(s(font::XS))
                        .font_family(font::MONO)
                        .text_color(p.c(p.muted))
                        .child(f.extension()),
                ),
            )
            .into_any_element()
    }
}

impl Render for ExportView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let accent = p.c(p.accent);
        // Two cards per row.
        let rows: Vec<AnyElement> = Format::ALL
            .chunks(2)
            .map(|pair| {
                let mut row = div().flex().gap(s(8.));
                for &f in pair {
                    row = row.child(self.card(f, cx));
                }
                if pair.len() == 1 {
                    row = row.child(div().flex_1());
                }
                row.into_any_element()
            })
            .collect();

        let env_row = self.format.takes_env().then(|| {
            let chip =
                |id: String, text: String, on: bool, ix: Option<usize>, cx: &mut Context<Self>| {
                    crate::qa::idiv(gpui::SharedString::from(id))
                        .h(s(24.))
                        .px(s(10.))
                        .flex()
                        .items_center()
                        .rounded(s(radius::M))
                        .cursor_pointer()
                        .text_size(s(font::S))
                        .border_1()
                        .border_color(if on { accent } else { p.c(p.border) })
                        .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
                        .focus(move |st| st.border_color(accent))
                        .tab_index(0)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.env = ix;
                            cx.notify();
                        }))
                        .child(text)
                };
            let mut chips = vec![
                chip(
                    "exp-env-none".into(),
                    "Keep {{variables}}".into(),
                    self.env.is_none(),
                    None,
                    cx,
                )
                .into_any_element(),
            ];
            for (i, e) in self.collection.environments.iter().enumerate() {
                chips.push(
                    chip(
                        format!("exp-env-{i}"),
                        format!("Resolve with {}", e.name),
                        self.env == Some(i),
                        Some(i),
                        cx,
                    )
                    .into_any_element(),
                );
            }
            div()
                .flex()
                .flex_col()
                .gap(s(6.))
                .child(label("Variables", p))
                .child(div().flex().flex_wrap().gap(s(6.)).children(chips))
        });

        let save_label = if self.format.is_dir() {
            "Choose folder..."
        } else {
            "Save..."
        };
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
            // Cards, options and the result scroll; the buttons below always stay in view
            // (a long warning list used to push Close and Save out of the window).
            .child(
                crate::qa::idiv("exp-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(s(12.))
                    .child(label("Format", p))
                    .child(div().flex().flex_col().gap(s(8.)).children(rows))
                    .children(env_row)
                    .children(self.note.clone().map(|n| {
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.accent))
                            .child(n)
                    }))
                    .children((!self.warnings.is_empty()).then(|| {
                        let mut col = div().flex().flex_col().gap(s(2.));
                        for w in self.warnings.iter().take(4) {
                            col = col.child(
                                div()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.warn))
                                    .child(format!("Warning: {w}")),
                            );
                        }
                        if self.warnings.len() > 4 {
                            col = col.child(
                                div()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.muted))
                                    .child(format!("and {} more", self.warnings.len() - 4)),
                            );
                        }
                        col
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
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
                            save_label,
                            Some(if self.format.is_dir() {
                                "folder"
                            } else {
                                "download"
                            }),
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
