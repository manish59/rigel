//! Drawing of the API design window.

use gpui::prelude::*;
use gpui::{
    AnyElement, ClipboardItem, Context, FontWeight, IntoElement, SharedString, Window, div,
};
use gpui_component::input::Input;
use rigel_spec::diag::{Diagnostic, Severity};
use rigel_spec::diff::Impact;
use rigel_spec::lint::RULES;
use rigel_spec::testgen::CaseKind;

use super::logic::{self, contract};
use super::{Picker, SpecView, Tab};
use crate::panels::protocols::form::toggle;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{
    BtnKind, BtnSize, badge, button, empty_state_i, icon, kv_row, label, menu_item, segmented, tab,
    toolbar, vscroll,
};

/// Rows drawn per list (the rest is summarised) so huge specs stay smooth.
const MAX_ROWS: usize = 400;

fn mono(d: gpui::Div) -> gpui::Div {
    d.font_family(font::MONO).text_size(s(font::S))
}

fn sev_color(sev: Severity, p: Palette) -> gpui::Hsla {
    match sev {
        Severity::Error => p.c(p.err),
        Severity::Warning => p.c(p.warn),
        Severity::Info => p.c(p.info),
        Severity::Hint => p.c(p.faint),
    }
}

fn sev_icon(sev: Severity) -> &'static str {
    match sev {
        Severity::Error => "circle-x",
        Severity::Warning => "triangle-alert",
        Severity::Info | Severity::Hint => "info",
    }
}

fn impact_color(i: Impact, p: Palette) -> gpui::Hsla {
    match i {
        Impact::Breaking => p.c(p.err),
        Impact::NonBreaking => p.c(p.ok),
        Impact::Info => p.c(p.info),
    }
}

impl SpecView {
    fn no_spec(&self, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(empty_state_i(
                "file-code",
                "No OpenAPI spec open",
                "Open an OpenAPI 3 or Swagger 2 file (YAML or JSON) to edit it, lint it, compare versions, generate tests and publish docs.",
                Some(
                    button("spec-empty-open", "Open spec file…", Some("folder-open"), BtnKind::Primary, BtnSize::Md, false, p)
                        .on_click(cx.listener(|this, _, _, cx| this.browse(false, cx)))
                        .into_any_element(),
                ),
                p,
            ))
            .into_any_element()
    }

    fn top_bar(&self, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        let name = self
            .path
            .as_ref()
            .map(|x| self.rel(x))
            .unwrap_or_else(|| "Choose a spec".to_owned());
        let (e, w, _) = self.analysis.counts();
        toolbar(p)
            .child(
                button(
                    "spec-pick",
                    &name,
                    Some("file-code"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .max_w(s(360.))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.picker = (this.picker != Some(Picker::Spec)).then_some(Picker::Spec);
                    cx.notify();
                })),
            )
            .children(self.dirty.then(|| badge("unsaved", p.c(p.warn))))
            .children((self.path.is_some() && e + w > 0).then(|| {
                badge(
                    format!("{e} errors · {w} warnings"),
                    if e > 0 { p.c(p.err) } else { p.c(p.warn) },
                )
            }))
            .child(div().flex_1())
            .children(self.note.as_ref().map(|n| {
                div()
                    .max_w(s(460.))
                    .truncate()
                    .text_size(s(font::S))
                    .text_color(if n.error { p.c(p.err) } else { p.c(p.ok) })
                    .child(n.text.clone())
            }))
            .child(
                button(
                    "spec-save",
                    "Save",
                    Some("save"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .when(!self.dirty, |d| d.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
            .child(
                button(
                    "spec-format",
                    "Format",
                    Some("wand-sparkles"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.format(cx))),
            )
            .into_any_element()
    }

    fn tab_strip(&self, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .px(s(8.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .children(Tab::ALL.into_iter().map(|t| {
                let count = match t {
                    Tab::Problems => Some(self.analysis.diags.len()),
                    Tab::Diff => self
                        .diff
                        .as_ref()
                        .and_then(|d| d.as_ref().ok())
                        .map(|d| d.count(Impact::Breaking)),
                    _ => None,
                };
                tab(("spec-tab", t as usize), t.label(), self.tab == t, count, p).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.set_tab(t, cx);
                        if t == Tab::Contract {
                            this.start_polling(cx);
                        }
                    }),
                )
            }))
            .into_any_element()
    }

    fn picker_overlay(&self, cx: &mut Context<Self>, p: Palette) -> Option<AnyElement> {
        let which = self.picker?;
        let for_base = which == Picker::Base;
        let rows = self.files.iter().enumerate().map(|(i, f)| {
            let path = f.clone();
            menu_item(
                ("spec-file", i),
                Some("file-code"),
                &self.rel(f),
                None,
                false,
                p,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if for_base {
                    this.set_base(path.clone(), cx);
                } else {
                    this.open_file(path.clone(), cx);
                }
            }))
        });
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(
                    crate::qa::idiv("spec-picker-scrim")
                        .absolute()
                        .size_full()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.picker = None;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .absolute()
                        .top(s(46.))
                        .left(s(12.))
                        .w(s(420.))
                        .max_h(s(320.))
                        .overflow_hidden()
                        .p(s(4.))
                        .rounded(s(radius::L))
                        .bg(p.c(p.panel))
                        .border_1()
                        .border_color(p.c(p.border))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .children(self.files.is_empty().then(|| {
                            div()
                                .px(s(8.))
                                .py(s(6.))
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child("No OpenAPI files in this project")
                        }))
                        .children(rows)
                        .child(
                            menu_item(
                                "spec-browse",
                                Some("folder-open"),
                                "Browse…",
                                None,
                                false,
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.picker = None;
                                    this.browse(for_base, cx);
                                },
                            )),
                        ),
                )
                .into_any_element(),
        )
    }

    // ---- editor tab ---------------------------------------------------------------

    fn editor_tab(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        let items = logic::flatten(&self.analysis.outline);
        let rows: Vec<AnyElement> = items
            .iter()
            .take(MAX_ROWS)
            .enumerate()
            .map(|(i, (depth, it))| {
                let (line, col) = (it.line, it.column);
                let ic = match it.kind {
                    "path" => "link",
                    "operation" => "zap",
                    "component" => "package",
                    "server" => "server",
                    "tag" => "tag",
                    "info" => "info",
                    _ => "braces",
                };
                crate::qa::idiv(("spec-outline", i))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(6.))
                    .h(s(26.))
                    .pl(s(8. + *depth as f32 * 12.))
                    .pr(s(8.))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .text_color(p.c(p.text))
                    .hover(move |h| h.bg(p.c(p.raised)))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.jump(line, col, window, cx)),
                    )
                    .child(icon(ic, 13.0, p.c(p.faint)))
                    .child(div().truncate().child(it.label.clone()))
                    .children(
                        it.detail
                            .clone()
                            .map(|d| div().flex_1().truncate().text_color(p.c(p.faint)).child(d)),
                    )
                    .into_any_element()
            })
            .collect();
        let outline = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(s(280.))
            .h_full()
            .border_r_1()
            .border_color(p.c(p.hairline))
            .child(
                div()
                    .flex_none()
                    .px(s(10.))
                    .py(s(8.))
                    .child(label("Outline", p)),
            )
            .child(div().flex_1().min_h_0().child(vscroll(
                "spec-outline-scroll",
                window,
                cx,
                div().flex().flex_col().children(rows),
            )));
        let a = &self.analysis;
        let (e, w, o) = a.counts();
        let status = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(s(12.))
            .h(s(26.))
            .px(s(12.))
            .border_t_1()
            .border_color(p.c(p.hairline))
            .text_size(s(font::S))
            .text_color(p.c(p.muted))
            .child(format!(
                "{}{}",
                if a.title.is_empty() {
                    "Untitled".to_owned()
                } else {
                    a.title.clone()
                },
                if a.version.is_empty() {
                    String::new()
                } else {
                    format!(" v{}", a.version)
                }
            ))
            .child(format!("{} operations", a.operations))
            .child(div().flex_1())
            .child(
                crate::qa::idiv("spec-status-problems")
                    .cursor_pointer()
                    .text_color(if e > 0 { p.c(p.err) } else { p.c(p.muted) })
                    .on_click(cx.listener(|this, _, _, cx| this.set_tab(Tab::Problems, cx)))
                    .child(format!("{e} errors · {w} warnings · {o} other")),
            );
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(outline)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().flex_1().min_h_0().child(self.editor.clone()))
                    .child(status),
            )
            .into_any_element()
    }

    // ---- problems tab ----------------------------------------------------------------

    fn problems_tab(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        let keep = |d: &&Diagnostic| match self.sev {
            1 => d.severity == Severity::Error,
            2 => d.severity == Severity::Warning,
            3 => matches!(d.severity, Severity::Info | Severity::Hint),
            _ => true,
        };
        let shown: Vec<&Diagnostic> = self.analysis.diags.iter().filter(keep).collect();
        let more = shown.len().saturating_sub(MAX_ROWS);
        let rows: Vec<AnyElement> = shown
            .iter()
            .take(MAX_ROWS)
            .enumerate()
            .map(|(i, d)| {
                let (line, col) = (d.line, d.column);
                crate::qa::idiv(("spec-problem", i))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .min_h(s(crate::theme::row_h()))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .flex_none()
                    .gap(s(10.))
                    .px(s(12.))
                    .py(s(4.))
                    .cursor_pointer()
                    .hover(move |h| h.bg(p.c(p.raised)))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.jump(line, col, window, cx)),
                    )
                    .child(icon(sev_icon(d.severity), 14.0, sev_color(d.severity, p)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(s(font::M))
                            .text_color(p.c(p.text))
                            .child(d.message.clone()),
                    )
                    .child(
                        mono(div())
                            .flex_none()
                            .w(s(200.))
                            .truncate()
                            .text_color(p.c(p.faint))
                            .child(d.rule.clone()),
                    )
                    .child(
                        mono(div())
                            .flex_none()
                            .w(s(64.))
                            .text_color(p.c(p.muted))
                            .child(format!("{}:{}", d.line, d.column)),
                    )
                    .into_any_element()
            })
            .collect();
        let list = if self.analysis.diags.is_empty() {
            div()
                .flex()
                .flex_1()
                .child(empty_state_i(
                    "circle-check",
                    "No problems",
                    "The spec parses and passes every enabled lint rule.",
                    None,
                    p,
                ))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .child(vscroll(
                    "spec-problems-scroll",
                    window,
                    cx,
                    div()
                        .flex()
                        .flex_col()
                        .children(rows)
                        .children((more > 0).then(|| {
                            div()
                                .flex_none()
                                .p(s(10.))
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child(format!("{more} more problems hidden; narrow the filter"))
                        })),
                ))
                .into_any_element()
        };
        let bar = toolbar(p)
            .child(segmented(
                "spec-sev",
                &["All", "Errors", "Warnings", "Other"],
                self.sev,
                p,
                {
                    let this = cx.entity();
                    move |i, _, cx| {
                        this.update(cx, |t, cx| {
                            t.sev = i;
                            cx.notify();
                        })
                    }
                },
            ))
            .child(div().flex_1())
            .child(
                button(
                    "spec-rules",
                    "Rules",
                    Some("sliders-horizontal"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .when(self.show_rules, |d| d.border_color(p.c(p.accent)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_rules = !this.show_rules;
                    cx.notify();
                })),
            )
            .child(
                button(
                    "spec-sarif",
                    "Export SARIF",
                    Some("download"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.export_sarif(cx))),
            );
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(bar)
                    .child(list),
            )
            .children(self.show_rules.then(|| self.rules_pane(window, cx, p)))
            .into_any_element()
    }

    fn rules_pane(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        let rows: Vec<AnyElement> = RULES
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let eff = self.cfg.effective(r.id);
                let id = r.id;
                kv_row(p)
                    .flex_none()
                    .gap(s(8.))
                    .px(s(12.))
                    .py(s(4.))
                    .child(
                        crate::qa::idiv(("spec-rule-on", i))
                            .flex_none()
                            .size(s(14.))
                            .rounded(s(3.))
                            .border_1()
                            .border_color(p.c(if eff.is_some() { p.accent } else { p.border }))
                            .when(eff.is_some(), |d| d.bg(p.c(p.accent)))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let on = this.cfg.effective(id).is_some();
                                this.set_rule_enabled(id, !on, cx);
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                mono(div())
                                    .truncate()
                                    .text_color(p.c(if eff.is_some() { p.text } else { p.faint }))
                                    .child(r.id),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(r.summary),
                            ),
                    )
                    .child(
                        crate::qa::idiv(("spec-rule-sev", i))
                            .flex_none()
                            .w(s(64.))
                            .cursor_pointer()
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.cycle_rule_severity(id, cx)),
                            )
                            .child(match eff {
                                Some(sv) => badge(sv.as_str(), sev_color(sv, p)),
                                None => badge("off", p.c(p.faint)),
                            }),
                    )
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(s(420.))
            .border_l_1()
            .border_color(p.c(p.hairline))
            .child(
                div()
                    .flex_none()
                    .px(s(12.))
                    .py(s(8.))
                    .child(label("Rule configuration", p))
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(format!("Saved to {}", self.cfg_path.display())),
                    ),
            )
            .child(div().flex_1().min_h_0().child(vscroll(
                "spec-rules-scroll",
                window,
                cx,
                div().flex().flex_col().children(rows),
            )))
            .into_any_element()
    }

    // ---- diff tab ------------------------------------------------------------------------

    fn diff_tab(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        let base = self
            .base
            .as_ref()
            .map(|b| self.rel(b))
            .unwrap_or_else(|| "Choose the previous version".to_owned());
        let report = self.diff.as_ref().and_then(|d| d.as_ref().ok());
        let bar = toolbar(p)
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Compare"),
            )
            .child(
                button(
                    "spec-base",
                    &base,
                    Some("git-branch"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .max_w(s(360.))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.picker = (this.picker != Some(Picker::Base)).then_some(Picker::Base);
                    cx.notify();
                })),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("with the open spec"),
            )
            .child(div().flex_1())
            .children(report.map(|r| {
                segmented(
                    "spec-diff-filter",
                    &["All changes", "Breaking only"],
                    usize::from(self.only_breaking),
                    p,
                    {
                        let _ = r;
                        let this = cx.entity();
                        move |i, _, cx| {
                            this.update(cx, |t, cx| {
                                t.only_breaking = i == 1;
                                cx.notify();
                            })
                        }
                    },
                )
            }))
            .children(report.map(|r| {
                let md = r.render_markdown();
                button(
                    "spec-diff-copy",
                    "Copy Markdown",
                    Some("copy"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(md.clone()));
                    this.say("Copied the report as Markdown", false, cx);
                }))
            }));
        let body: AnyElement = match &self.diff {
            None => div()
                .flex()
                .flex_1()
                .child(empty_state_i(
                    "git-branch",
                    "Compare two versions of an API",
                    "Pick the previous spec. Changes that can break existing clients are highlighted, and `rigel spec diff` gives CI the same verdict.",
                    Some(
                        button("spec-diff-pick", "Choose previous spec…", Some("folder-open"), BtnKind::Primary, BtnSize::Md, false, p)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.picker = Some(Picker::Base);
                                cx.notify();
                            }))
                            .into_any_element(),
                    ),
                    p,
                ))
                .into_any_element(),
            Some(Err(e)) => div()
                .p(s(16.))
                .text_size(s(font::M))
                .text_color(p.c(p.err))
                .child(e.clone())
                .into_any_element(),
            Some(Ok(r)) if r.changes.is_empty() => div()
                .flex()
                .flex_1()
                .child(empty_state_i(
                    "circle-check",
                    "No differences",
                    "Both specs describe the same API.",
                    None,
                    p,
                ))
                .into_any_element(),
            Some(Ok(r)) => {
                let summary = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(8.))
                    .px(s(12.))
                    .py(s(8.))
                    .child(badge(format!("{} breaking", r.count(Impact::Breaking)), p.c(p.err)))
                    .child(badge(format!("{} non-breaking", r.count(Impact::NonBreaking)), p.c(p.ok)))
                    .child(badge(format!("{} notice{}", r.count(Impact::Info), if r.count(Impact::Info) == 1 { "" } else { "s" }), p.c(p.info)));
                let rows: Vec<AnyElement> = r
                    .changes
                    .iter()
                    .filter(|c| !self.only_breaking || c.impact == Impact::Breaking)
                    .take(MAX_ROWS)
                    .enumerate()
                    .map(|(i, c)| {
                        let col = impact_color(c.impact, p);
                        crate::qa::idiv(("spec-change", i))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .min_h(s(crate::theme::row_h()))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                            .flex_none()
                            .gap(s(10.))
                            .px(s(12.))
                            .py(s(5.))
                            .border_l_2()
                            .border_color(col)
                            .when(c.impact == Impact::Breaking, |d| d.bg(p.c(p.err).opacity(0.07)))
                            .child(div().flex_none().w(s(96.)).child(badge(c.impact.as_str(), col)))
                            .child(
                                mono(div())
                                    .flex_none()
                                    .w(s(230.))
                                    .truncate()
                                    .text_color(p.c(p.muted))
                                    .child(c.operation.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(s(font::M))
                                    .text_color(p.c(p.text))
                                    .child(c.message.clone()),
                            )
                            .child(
                                mono(div())
                                    .flex_none()
                                    .w(s(230.))
                                    .truncate()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(c.id),
                            )
                            .into_any_element()
                    })
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(summary)
                    .child(div().flex_1().min_h_0().child(vscroll(
                        "spec-diff-scroll",
                        window,
                        cx,
                        div().flex().flex_col().children(rows),
                    )))
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(bar)
            .child(body)
            .into_any_element()
    }

    // ---- test generation tab --------------------------------------------------------------

    fn tests_tab(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        let kinds = CaseKind::ALL.into_iter().enumerate().map(|(i, k)| {
            let on = self.kinds.contains(&k);
            crate::qa::idiv(("spec-kind", i))
                .flex_none()
                .flex()
                .items_center()
                .gap(s(8.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_kind(k, cx)))
                .child(
                    div()
                        .flex_none()
                        .size(s(14.))
                        .rounded(s(3.))
                        .border_1()
                        .border_color(p.c(if on { p.accent } else { p.border }))
                        .when(on, |d| d.bg(p.c(p.accent)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(div().when(on, |d| d.child(icon("check", 10.0, p.c(p.on_accent))))),
                )
                .child(
                    div()
                        .text_size(s(font::M))
                        .text_color(p.c(if on { p.text } else { p.muted }))
                        .child(k.label()),
                )
        });
        let ops = self
            .preview
            .iter()
            .map(|t| t.folder.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        let config =
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(10.))
                .w(s(340.))
                .p(s(14.))
                .border_r_1()
                .border_color(p.c(p.hairline))
                .child(label("Kinds of tests", p))
                .children(kinds)
                .child(div().h(s(4.)))
                .child(label("Target folder", p))
                .child(
                    div()
                        .flex_none()
                        .rounded(s(radius::M))
                        .border_1()
                        .border_color(p.c(p.border))
                        .bg(p.c(p.panel))
                        .child(Input::new(&self.target).appearance(false).bordered(false)),
                )
                .child(div().text_size(s(font::XS)).text_color(p.c(p.faint)).child(
                    "Relative to the project. Existing files with the same names are replaced.",
                ))
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(format!(
                            "{} requests from {} operations",
                            self.preview.len(),
                            ops
                        )),
                )
                .child(
                    button(
                        "spec-generate",
                        "Generate tests",
                        Some("flask-conical"),
                        BtnKind::Primary,
                        BtnSize::Lg,
                        false,
                        p,
                    )
                    .when(self.preview.is_empty(), |d| d.opacity(0.5))
                    .on_click(cx.listener(|this, _, _, cx| this.generate(cx))),
                );
        // Preview: operation headers and their cases.
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut last = "";
        for (i, t) in self.preview.iter().enumerate().take(MAX_ROWS) {
            if t.folder != last {
                last = &t.folder;
                rows.push(
                    div()
                        .flex_none()
                        .px(s(12.))
                        .pt(s(10.))
                        .pb(s(4.))
                        .text_size(s(font::S))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.text))
                        .child(t.folder_name.clone())
                        .into_any_element(),
                );
            }
            let on = i == self.preview_sel;
            rows.push(
                crate::qa::idiv(("spec-case", i))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(8.))
                    .h(s(26.))
                    .px(s(12.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.c(p.raised)))
                    .hover(move |h| h.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.preview_sel = i;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_none()
                            .w(s(110.))
                            .child(badge(t.kind.id(), p.c(p.muted))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_size(s(font::S))
                            .text_color(p.c(p.text))
                            .child(t.request.name.clone()),
                    )
                    .into_any_element(),
            );
        }
        let list = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(s(430.))
            .border_r_1()
            .border_color(p.c(p.hairline))
            .child(div().flex_1().min_h_0().child(vscroll(
                "spec-cases-scroll",
                window,
                cx,
                div().flex().flex_col().children(rows),
            )));
        let detail: AnyElement =
            match self.preview.get(self.preview_sel) {
                Some(t) => {
                    let text = toml::to_string_pretty(&t.request).unwrap_or_default();
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex_none()
                                .px(s(12.))
                                .py(s(8.))
                                .child(label(&t.rel_path(), p)),
                        )
                        .child(
                            div().flex_1().min_h_0().child(vscroll(
                                "spec-case-detail",
                                window,
                                cx,
                                mono(div())
                                    .flex()
                                    .flex_col()
                                    .px(s(12.))
                                    .pb(s(12.))
                                    .text_color(p.c(p.text))
                                    .children(text.lines().map(|l| {
                                        div().flex_none().min_h(s(16.)).child(l.to_owned())
                                    })),
                            )),
                        )
                        .into_any_element()
                }
                None => div()
                    .flex()
                    .flex_1()
                    .child(empty_state_i(
                        "flask-conical",
                        "Nothing to generate",
                        "Open a valid spec and keep at least one kind of test selected.",
                        None,
                        p,
                    ))
                    .into_any_element(),
            };
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(config)
            .child(list)
            .child(detail)
            .into_any_element()
    }

    // ---- docs tab ------------------------------------------------------------------------------

    fn docs_tab(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        let field = |name: &str, input: &gpui::Entity<gpui_component::input::InputState>| {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(4.))
                .child(label(name, p))
                .child(
                    div()
                        .flex_none()
                        .w_full()
                        .h(s(36.))
                        .rounded(s(radius::M))
                        .border_1()
                        .border_color(p.c(p.border))
                        .bg(p.c(p.panel))
                        .child(Input::new(input).appearance(false).bordered(false)),
                )
        };
        let config = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(12.))
            .w(s(340.))
            .p(s(14.))
            .border_r_1()
            .border_color(p.c(p.hairline))
            .child(field("Title", &self.docs_title))
            .child(field("Output folder", &self.docs_out))
            .child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child("A static site: open index.html or host the folder anywhere."),
            )
            .child(div().flex_1())
            .child(
                button(
                    "spec-docs-refresh",
                    "Refresh preview",
                    Some("refresh-cw"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.refresh_docs(cx))),
            )
            .child(
                button(
                    "spec-docs-write",
                    "Generate site",
                    Some("book-open"),
                    BtnKind::Primary,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.write_docs(cx))),
            )
            .children(self.docs_written.is_some().then(|| {
                button(
                    "spec-docs-open",
                    "Open in browser",
                    Some("external-link"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.open_docs(cx)))
            }));
        let ops: Vec<AnyElement> = logic::flatten(&self.analysis.outline)
            .into_iter()
            .filter(|(_, i)| matches!(i.kind, "operation" | "path"))
            .take(MAX_ROWS)
            .map(|(_, i)| {
                let is_op = i.kind == "operation";
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(8.))
                    .h(s(24.))
                    .pl(s(if is_op { 28. } else { 12. }))
                    .text_size(s(font::S))
                    .text_color(p.c(if is_op { p.muted } else { p.text }))
                    .child(i.label.clone())
                    .children(
                        i.detail
                            .clone()
                            .filter(|_| is_op)
                            .map(|d| div().truncate().text_color(p.c(p.faint)).child(d)),
                    )
                    .into_any_element()
            })
            .collect();
        let files = self.docs_files.iter().map(|(name, bytes)| {
            kv_row(p)
                .flex_none()
                .px(s(12.))
                .py(s(4.))
                .child(icon("file-code", 13.0, p.c(p.faint)))
                .child(
                    mono(div())
                        .flex_1()
                        .truncate()
                        .text_color(p.c(p.text))
                        .child(name.clone()),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(format!("{:.1} KB", *bytes as f32 / 1024.0)),
                )
        });
        let preview = div()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .border_r_1()
                    .border_color(p.c(p.hairline))
                    .child(
                        div()
                            .flex_none()
                            .px(s(12.))
                            .py(s(8.))
                            .child(label("Pages in the reference", p)),
                    )
                    .child(div().flex_1().min_h_0().child(vscroll(
                        "spec-docs-ops",
                        window,
                        cx,
                        div().flex().flex_col().children(ops),
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(s(300.))
                    .child(
                        div()
                            .flex_none()
                            .px(s(12.))
                            .py(s(8.))
                            .child(label("Files", p)),
                    )
                    .child(div().flex_1().min_h_0().child(vscroll(
                        "spec-docs-files",
                        window,
                        cx,
                        div().flex().flex_col().children(files),
                    ))),
            );
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(config)
            .child(preview)
            .into_any_element()
    }

    // ---- contract tab ------------------------------------------------------------------------------

    fn contract_tab(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        let status = contract::status(&self.root);
        let entries = contract::recent(&self.root);
        let failed = entries.iter().filter(|e| !e.violations.is_empty()).count();
        let on = status.as_ref().is_some_and(|(_, on)| *on);
        let bar = toolbar(p)
            .child(
                button(
                    "spec-contract-use",
                    "Use the open spec",
                    Some("shield-check"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .when(self.path.is_none(), |d| d.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| this.use_as_contract(cx))),
            )
            .children(status.as_ref().map(|(path, _)| {
                div()
                    .max_w(s(360.))
                    .truncate()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(self.rel(path))
            }))
            .children(status.as_ref().map(|_| {
                toggle(
                    "spec-contract-on",
                    "Check every send and run",
                    on,
                    p,
                    cx,
                    |this: &mut SpecView, cx| {
                        let on = contract::status(&this.root).is_some_and(|(_, on)| on);
                        this.set_contract_enabled(!on, cx);
                    },
                )
            }))
            .child(div().flex_1())
            .child(badge(format!("{} checked", entries.len()), p.c(p.muted)))
            .child(badge(
                format!("{failed} violating"),
                if failed > 0 { p.c(p.err) } else { p.c(p.ok) },
            ))
            .child(
                button(
                    "spec-contract-clear",
                    "Clear",
                    Some("x"),
                    BtnKind::Ghost,
                    BtnSize::Md,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    contract::clear_log(&this.root);
                    cx.notify();
                })),
            );
        let body: AnyElement = if status.is_none() {
            div()
                .flex()
                .flex_1()
                .child(empty_state_i(
                    "shield-check",
                    "Contract testing",
                    "Use the open spec as the contract. Every request you send and every run then also checks the status, headers and body against it; violations show the JSON path.",
                    None,
                    p,
                ))
                .into_any_element()
        } else if entries.is_empty() {
            div()
                .flex()
                .flex_1()
                .child(empty_state_i(
                    "shield-check",
                    if on { "Waiting for traffic" } else { "Checking is off" },
                    "Send a request or run the project; each exchange with a documented operation is listed here.",
                    None,
                    p,
                ))
                .into_any_element()
        } else {
            let rows: Vec<AnyElement> = entries
                .iter()
                .take(MAX_ROWS)
                .map(|e| {
                    let ok = e.violations.is_empty();
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .gap(s(2.))
                        .px(s(12.))
                        .py(s(6.))
                        .border_b_1()
                        .border_color(p.c(p.hairline))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(s(8.))
                                .child(icon(
                                    if ok { "circle-check" } else { "circle-x" },
                                    14.0,
                                    if ok { p.c(p.ok) } else { p.c(p.err) },
                                ))
                                .child(
                                    mono(div())
                                        .flex_none()
                                        .text_color(p.c(p.text))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(e.operation.clone()),
                                )
                                .child(badge(e.status.to_string(), p.c(p.muted)))
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .text_size(s(font::S))
                                        .text_color(p.c(p.faint))
                                        .child(SharedString::from(e.url.clone())),
                                ),
                        )
                        .children(e.violations.iter().map(|v| {
                            mono(div())
                                .pl(s(22.))
                                .text_color(p.c(p.err))
                                .child(v.line())
                        }))
                        .into_any_element()
                })
                .collect();
            div()
                .flex_1()
                .min_h_0()
                .child(vscroll(
                    "spec-contract-scroll",
                    window,
                    cx,
                    div().flex().flex_col().children(rows),
                ))
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(bar)
            .child(body)
            .into_any_element()
    }
}

impl Render for SpecView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let needs_spec = self.path.is_none() && !matches!(self.tab, Tab::Contract);
        let content: AnyElement = if needs_spec {
            self.no_spec(cx, p)
        } else {
            match self.tab {
                Tab::Editor => self.editor_tab(window, cx, p),
                Tab::Problems => self.problems_tab(window, cx, p),
                Tab::Diff => self.diff_tab(window, cx, p),
                Tab::Tests => self.tests_tab(window, cx, p),
                Tab::Docs => self.docs_tab(window, cx, p),
                Tab::Contract => self.contract_tab(window, cx, p),
            }
        };
        crate::qa::idiv("spec-window")
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .child(self.top_bar(cx, p))
            .child(self.tab_strip(cx, p))
            .child(content)
            .children(self.picker_overlay(cx, p))
    }
}
