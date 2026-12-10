//! The mail detail of the Inbox: Plain / HTML / Raw tabs, attachments with Save,
//! links (copied, never opened) and the sanitized browser preview; plus the
//! per-run inbox chips.

use gpui::prelude::*;
use gpui::{ClipboardItem, Context, FontWeight, div};
use rigel_capture::{Item, Mail};

use super::InboxView;
use super::model::{self, MailTab};
use crate::exec::runtime;
use crate::theme::{Palette, font, radius, s};
use crate::ui::{BtnKind, BtnSize, button, label};

impl InboxView {
    /// Chips to show one run's inbox (none when nothing carries a run id).
    pub(super) fn run_chips(&self, p: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let ids = model::run_ids(&self.items);
        if ids.is_empty() {
            return None;
        }
        let mut row = div().flex().items_center().gap(s(4.)).child(
            div()
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child("Run"),
        );
        let all = std::iter::once((None, "All".to_owned()))
            .chain(ids.into_iter().map(|r| (Some(r.clone()), r)));
        for (ix, (run, name)) in all.enumerate() {
            let on = self.run == run;
            row = row.child(
                crate::ui::id_div(("inbox-run", ix))
                    .px(s(8.))
                    .h(s(22.))
                    .flex()
                    .items_center()
                    .rounded(s(11.))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .font_family(font::MONO)
                    .text_color(if on { p.c(p.accent) } else { p.c(p.muted) })
                    .when(on, |d| d.bg(p.c(p.accent).opacity(0.15)))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.run = run.clone();
                        cx.notify();
                    }))
                    .child(name),
            );
        }
        Some(row.into_any_element())
    }

    fn save_attachment(&mut self, item_id: u64, ix: usize, cx: &mut Context<Self>) {
        let Some(a) = self
            .items
            .iter()
            .find(|i| i.id == item_id)
            .and_then(|i| match &i.payload {
                rigel_capture::Payload::Mail(m) => m.attachments.get(ix).cloned(),
                _ => None,
            })
        else {
            return;
        };
        let name = rigel_capture::html::safe_file_name(a.filename.as_deref(), ix);
        let dir = directories::UserDirs::new()
            .and_then(|d| d.download_dir().or(d.document_dir()).map(|p| p.to_owned()))
            .unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let job =
                runtime().spawn_blocking(move || std::fs::write(&path, &a.data).map(|()| path));
            let msg = match job.await {
                Ok(Ok(p)) => format!("Saved {}", p.display()),
                Ok(Err(e)) => format!("Cannot save the attachment: {e}"),
                Err(e) => format!("Cannot save the attachment: {e}"),
            };
            this.update(cx, |this, cx| {
                this.status = Some(msg);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open_preview(&mut self, item_id: u64, cx: &mut Context<Self>) {
        let Some(html) =
            self.items
                .iter()
                .find(|i| i.id == item_id)
                .and_then(|i| match &i.payload {
                    rigel_capture::Payload::Mail(m) => m.html.clone(),
                    _ => None,
                })
        else {
            return;
        };
        let dir = crate::paths::cache_dir().join("mail-preview");
        match model::write_preview(&dir, item_id, &html, self.allow_remote) {
            Ok((path, blocked)) => {
                if let Ok(u) = url::Url::from_file_path(&path) {
                    cx.open_url(u.as_str());
                }
                self.status = Some(if blocked > 0 {
                    format!("Preview opened; {blocked} remote item(s) blocked")
                } else {
                    "Preview opened (sanitized)".into()
                });
            }
            Err(e) => self.status = Some(format!("Cannot write the preview: {e}")),
        }
        cx.notify();
    }

    /// Detail pane of a mail.
    pub(super) fn mail_detail(
        &self,
        item: &Item,
        m: &Mail,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let id = item.id;
        let mut col = div()
            .id("inbox-detail")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(s(8.))
            .p(s(14.))
            .overflow_y_scroll();
        for (k, v) in model::detail_fields(item) {
            if k == "Attachment" {
                continue;
            }
            col = col.child(
                div()
                    .flex()
                    .gap(s(8.))
                    .text_size(s(font::S))
                    .child(
                        div()
                            .w(s(72.))
                            .flex_none()
                            .text_color(p.c(p.faint))
                            .child(k),
                    )
                    .child(div().flex_1().min_w_0().text_color(p.c(p.text)).child(v)),
            );
        }
        if !m.attachments.is_empty() {
            col = col.child(label("Attachments", p));
            for (ix, a) in m.attachments.iter().enumerate() {
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .text_size(s(font::S))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_color(p.c(p.text))
                                .child(format!(
                                    "{}  ({}, {} bytes)",
                                    a.filename.as_deref().unwrap_or("unnamed"),
                                    a.content_type,
                                    a.size
                                )),
                        )
                        .child(
                            button(
                                ("inbox-att-save", ix),
                                "Save…",
                                Some("download"),
                                BtnKind::Secondary,
                                BtnSize::Sm,
                                false,
                                p,
                            )
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.save_attachment(id, ix, cx)),
                            ),
                        ),
                );
            }
        }
        if !m.links.is_empty() {
            col = col.child(label("Links (click to copy, never opened)", p));
            for (ix, l) in m.links.iter().enumerate() {
                let l2 = l.clone();
                col = col.child(
                    crate::ui::id_div(("inbox-link", ix))
                        .cursor_pointer()
                        .text_size(s(font::S))
                        .text_color(p.c(p.accent))
                        .hover(move |st| st.text_color(p.c(p.accent_hi)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(l2.clone()));
                            this.status = Some("Link copied".into());
                            cx.notify();
                        }))
                        .child(l.clone()),
                );
            }
        }
        // Tabs.
        let mut tabs = div().flex().items_center().gap(s(4.)).mt(s(4.));
        for (ix, (t, name)) in MailTab::ALL.into_iter().enumerate() {
            let on = self.tab == t;
            tabs = tabs.child(
                crate::ui::id_div(("inbox-tab", ix))
                    .px(s(10.))
                    .h(s(24.))
                    .flex()
                    .items_center()
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .font_weight(if on {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
                    .when(on, |d| d.bg(p.c(p.raised)))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = t;
                        cx.notify();
                    }))
                    .child(name),
            );
        }
        if self.tab == MailTab::Html && m.html.is_some() {
            let remote = self.allow_remote;
            tabs =
                tabs.child(div().flex_1())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(6.))
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child("Load remote images")
                            .child(crate::ui::switch("inbox-remote", remote, p).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.allow_remote = !this.allow_remote;
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        button(
                            "inbox-preview",
                            "Open preview",
                            Some("external-link"),
                            BtnKind::Secondary,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .tooltip(crate::ui::tip(
                            "Opens a sanitized copy in your browser: scripts removed, remote \
                         content blocked unless allowed",
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| this.open_preview(id, cx))),
                    );
        }
        col = col.child(tabs).child(
            div()
                .id("inbox-mail-body")
                .debug_selector(|| "inbox-mail-body".into())
                .p(s(10.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.border))
                .bg(p.c(p.panel))
                .text_size(s(font::S))
                .font_family(font::MONO)
                .text_color(p.c(p.text))
                .child(model::mail_tab_text(m, self.tab)),
        );
        if self.tab != MailTab::Raw && !m.headers.is_empty() {
            col = col.child(label("Headers", p));
            for (k, v) in &m.headers {
                col = col.child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(format!("{k}: {v}")),
                );
            }
        }
        col.into_any_element()
    }
}
