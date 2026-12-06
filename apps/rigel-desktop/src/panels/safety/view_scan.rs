//! Secret scan tab: findings (redacted) and fixes.

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, FontWeight, SharedString, Window, div};
use gpui_component::input::InputState;
use rigel_secretscan::{Finding, Severity};

use super::scan::{self, Fix};
use super::{
    Note, SafetyView, caption, field_box, input, needs_collection, note_line, set_text, small_btn,
    td, text, th,
};
use crate::theme::{Palette, font, radius, s};
use crate::ui::{BtnKind, badge, empty_state_i, icon, vscroll};

/// State of the Secret scan tab.
pub(super) struct State {
    pub(super) findings: Vec<Finding>,
    pub(super) scanned: bool,
    pub(super) scanning: bool,
    pub(super) sel: Option<usize>,
    pub(super) var: Entity<InputState>,
    pub(super) note: Note,
}

impl State {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SafetyView>) -> Self {
        Self {
            findings: Vec::new(),
            scanned: false,
            scanning: false,
            sel: None,
            var: input(window, cx, "VARIABLE_NAME", ""),
            note: None,
        }
    }
}

fn sev(s: Severity) -> (&'static str, u8) {
    match s {
        Severity::High => ("HIGH", 0),
        Severity::Medium => ("MEDIUM", 1),
        Severity::Low => ("LOW", 2),
    }
}

impl SafetyView {
    /// Scan the open collection.
    pub fn run_scan(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.ctx.root.clone() else {
            return;
        };
        self.scan.scanning = true;
        self.scan.note = None;
        self.blocking(
            cx,
            move || scan::run(&root),
            |this, res, cx| {
                this.scan.scanning = false;
                this.scan.scanned = true;
                this.scan.sel = None;
                match res {
                    Ok(f) => this.scan.findings = f,
                    Err(e) => {
                        this.scan.findings.clear();
                        this.scan.note = Some((format!("Scan failed: {e}"), true));
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn select_finding(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scan.sel = Some(ix);
        if let Some(f) = self.scan.findings.get(ix) {
            let name = scan::default_var_name(f);
            set_text(&self.scan.var, &name, window, cx);
        }
        cx.notify();
    }

    /// Apply `kind` (`"keychain"`, `"env"` or `"ignore"`) to the selected finding, then rescan.
    pub fn fix_selected(&mut self, kind: &str, cx: &mut Context<Self>) {
        let (Some(root), Some(f)) = (
            self.ctx.root.clone(),
            self.scan
                .sel
                .and_then(|i| self.scan.findings.get(i).cloned()),
        ) else {
            return;
        };
        let var = text(&self.scan.var, cx);
        let fix = match kind {
            "keychain" => Fix::Keychain(var),
            "env" => Fix::EnvRef(var),
            _ => Fix::Ignore,
        };
        let store = crate::panels::env::secrets::default_store();
        match scan::apply(&*store, &root, self.ctx.env.as_deref(), &f, &fix) {
            Ok(msg) => {
                self.scan.note = Some((msg, false));
                self.run_scan_keep_note(cx);
            }
            Err(e) => {
                self.scan.note = Some((e, true));
                cx.notify();
            }
        }
    }

    fn run_scan_keep_note(&mut self, cx: &mut Context<Self>) {
        let note = self.scan.note.clone();
        self.run_scan(cx);
        self.scan.note = note;
    }

    pub(super) fn render_scan(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.ctx.root.is_none() {
            return needs_collection("scan it for committed secrets", p);
        }
        let n = self.scan.findings.len();
        let high = self
            .scan
            .findings
            .iter()
            .filter(|f| f.severity == Severity::High)
            .count();
        let header = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .flex_none()
            .child(caption(
                &if self.scan.scanned {
                    format!("{n} finding(s)")
                } else {
                    "Not scanned yet".into()
                },
                p,
            ))
            .when(high > 0, |d| {
                d.child(badge(format!("{high} high"), p.c(p.err)))
            })
            .child(div().flex_1())
            .children(note_line(&self.scan.note, p))
            .child(
                small_btn(
                    "scan-run",
                    if self.scan.scanned {
                        "Rescan"
                    } else {
                        "Scan collection"
                    },
                    Some("search"),
                    BtnKind::Primary,
                    p,
                )
                .when(self.scan.scanning, |d| d.opacity(0.6))
                .on_click(cx.listener(|this, _, _, cx| this.run_scan(cx))),
            );

        let body: AnyElement = if !self.scan.scanned {
            empty_state_i(
                "search",
                "Look for committed secrets",
                "Scans the collection files, environments and scripts for API keys, tokens and private keys. Findings are redacted: the secret itself is never shown.",
                None,
                p,
            )
            .into_any_element()
        } else if self.scan.findings.is_empty() {
            empty_state_i(
                "circle-check",
                "No secrets found",
                "Nothing that looks like a live credential. Placeholders such as {{token}} are ignored.",
                None,
                p,
            )
            .into_any_element()
        } else {
            let mut rows = div().flex().flex_col();
            for (i, f) in self.scan.findings.iter().enumerate() {
                let on = self.scan.sel == Some(i);
                let (label, rank) = sev(f.severity);
                let col = [p.err, p.warn, p.muted][rank as usize];
                rows = rows.child(
                    crate::qa::idiv(("scan-row", i))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(s(10.))
                        .h(s(34.))
                        .px(s(8.))
                        .rounded(s(radius::M))
                        .cursor_pointer()
                        .bg(p.c(if on { p.raised } else { p.bg }))
                        .hover(move |st| st.bg(p.c(p.raised)))
                        .on_click(cx.listener(move |this, _, w, cx| this.select_finding(i, w, cx)))
                        .child(td(Some(70.)).child(badge(label, p.c(col))))
                        .child(td(Some(190.)).child(SharedString::from(f.rule.clone())))
                        .child(td(None).child(SharedString::from(format!(
                            "{}:{}:{}",
                            f.file, f.line, f.column
                        ))))
                        .child(
                            td(Some(190.))
                                .font_family(font::MONO)
                                .text_color(p.c(p.muted))
                                .child(SharedString::from(f.redacted.clone())),
                        ),
                );
            }
            let list = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .gap(s(4.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(s(10.))
                        .px(s(8.))
                        .child(th("Severity", Some(70.), p))
                        .child(th("Kind", Some(190.), p))
                        .child(th("File:line:column", None, p))
                        .child(th("Value (redacted)", Some(190.), p)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(vscroll("scan-scroll", window, cx, rows)),
                );
            let detail = self.scan_detail(p, cx);
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .gap(s(12.))
                .child(list)
                .children(detail)
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .p(s(14.))
            .gap(s(10.))
            .child(header)
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn scan_detail(&mut self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let f = self.scan.sel.and_then(|i| self.scan.findings.get(i))?;
        let unfixable = f.rule == "private_key";
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w(s(300.))
                .gap(s(10.))
                .p(s(12.))
                .rounded(s(radius::L))
                .border_1()
                .border_color(p.c(p.border))
                .bg(p.c(p.panel))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .child(icon("key", 15.0, p.c(p.muted)))
                        .child(
                            div()
                                .text_size(s(font::M))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Fix this finding"),
                        ),
                )
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(SharedString::from(format!(
                            "{} in {} line {}",
                            f.rule, f.file, f.line
                        ))),
                )
                .child(caption("Variable name", p))
                .child(field_box(p, &self.scan.var, None))
                .child(
                    small_btn(
                        "scan-fix-keychain",
                        "Move to keychain secret",
                        Some("lock"),
                        BtnKind::Primary,
                        p,
                    )
                    .when(unfixable, |d| d.opacity(0.4))
                    .on_click(cx.listener(|this, _, _, cx| this.fix_selected("keychain", cx))),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child("Stores the value in the OS keychain, declares a secret variable and writes {{NAME}} in the file."),
                )
                .child(
                    small_btn(
                        "scan-fix-env",
                        "Read from env://NAME",
                        Some("terminal"),
                        BtnKind::Secondary,
                        p,
                    )
                    .when(unfixable, |d| d.opacity(0.4))
                    .on_click(cx.listener(|this, _, _, cx| this.fix_selected("env", cx))),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child("Declares a secret variable that reads the process environment; set NAME there."),
                )
                .child(
                    small_btn("scan-ignore", "Ignore this finding", Some("eye-off"), BtnKind::Ghost, p)
                        .on_click(cx.listener(|this, _, _, cx| this.fix_selected("ignore", cx))),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(if unfixable {
                            "Private keys span several lines: remove the key by hand, or ignore the finding."
                        } else {
                            "Ignored findings are listed in .rigel/scan-ignore; the secret stays in the file."
                        }),
                )
                .into_any_element(),
        )
    }
}
