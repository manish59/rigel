//! The request section: method picker, URL bar with `{{var}}` highlighting,
//! Send/Cancel, the panel tab row and the active panel.

use gpui::Focusable as _;
use gpui::prelude::*;
use gpui::{
    AnyElement, Context, FontWeight, HighlightStyle, IntoElement, SharedString, StyledText,
    UnderlineStyle, Window, div, px,
};
use gpui_component::input::Input;
use gpui_component::layer::deferred;

use crate::app::AppView;
use crate::panels::request::PANELS;
use crate::theme::{font, pal, radius, s};
use crate::ui::kbd;
use rigel_app_core::state::variables::{SpanKind, VarContext};
use std::ops::Range;

/// Methods offered by the picker (custom ones are typed).
pub const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// What the `{{ }}` spans of a text field would do when sent.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SpanIssues {
    /// Plain names no scope defines (sent literally).
    pub unresolved: Vec<String>,
    /// Template expressions that fail, as `expr: reason`.
    pub errors: Vec<String>,
}

impl SpanIssues {
    /// The warning line under a request bar, if any.
    pub fn message(&self) -> Option<String> {
        let mut parts = Vec::new();
        if !self.unresolved.is_empty() {
            parts.push(format!(
                "Unresolved variable{}: {}",
                if self.unresolved.len() > 1 { "s" } else { "" },
                self.unresolved
                    .iter()
                    .map(|v| format!("{{{{{v}}}}}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for e in &self.errors {
            parts.push(format!("Template error: {e}"));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// Classify the `{{ }}` spans of `text` the way the engine sends them: a
/// variable or `$dynamic` that resolves and a template expression that runs
/// are fine; an undefined plain name is unresolved; a failing expression is an
/// error.
pub(crate) fn span_issues(ctx: &VarContext, text: &str) -> SpanIssues {
    let mut out = SpanIssues::default();
    if !text.contains("{{") {
        return out;
    }
    for c in ctx.classify_spans(text) {
        match c.kind {
            SpanKind::Variable | SpanKind::Expression => {}
            SpanKind::Unresolved => {
                if !out.unresolved.contains(&c.span.name) {
                    out.unresolved.push(c.span.name);
                }
            }
            SpanKind::Error => {
                let e = match c.message {
                    Some(m) => format!("{{{{ {} }}}}: {m}", c.span.name),
                    None => format!("{{{{ {} }}}}", c.span.name),
                };
                if !out.errors.contains(&e) {
                    out.errors.push(e);
                }
            }
        }
    }
    out
}

/// Byte ranges of the `{{ }}` spans in `text` and whether each one is fine
/// (resolves or evaluates), for highlighting.
pub(crate) fn span_highlights(ctx: &VarContext, text: &str) -> Vec<(Range<usize>, bool)> {
    if !text.contains("{{") {
        return Vec::new();
    }
    ctx.classify_spans(text)
        .into_iter()
        .map(|c| {
            let ok = matches!(c.kind, SpanKind::Variable | SpanKind::Expression);
            (c.span.start..c.span.end, ok)
        })
        .collect()
}

impl AppView {
    /// Render the request bar and the request panels.
    pub fn render_request_section(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = pal(cx);
        let Some(live) = self.active_live() else {
            return div().into_any_element();
        };
        let draft = live.draft.clone();
        let panel_ix = live.panel_ix;
        // Only small derived values leave the draft: the request (and its
        // body) is never cloned per render.
        let (method, url_text, badges) = {
            let d = draft.read(cx);
            let badges: Vec<Option<String>> =
                PANELS.iter().map(|def| (def.badge)(&d.request)).collect();
            (d.request.method.to_uppercase(), d.url_text(), badges)
        };
        let loading = self.is_sending();

        // Lazily build the active panel entity (only for the active tab).
        self.ensure_panel(window, cx);
        let panel = self
            .active_live()
            .and_then(|l| l.panels[panel_ix].clone())
            .map(IntoElement::into_any_element)
            .unwrap_or_else(|| div().into_any_element());

        let url_focus = self.url_input.read(cx).focus_handle(cx);
        let url_focused = url_focus.is_focused(window);
        let ctx = VarContext::new(self.scopes());
        let issues = span_issues(&ctx, &url_text);

        // ---- URL field: highlighted preview when not focused
        let url_el: AnyElement = if url_focused || url_text.is_empty() {
            Input::new(&self.url_input)
                .appearance(false)
                .bordered(false)
                .focus_bordered(false)
                .into_any_element()
        } else {
            let mut hl = Vec::new();
            // Variables look like links (underlined; unset ones wavy red) and a click
            // opens the variable popup.
            let mut ranges = Vec::new();
            let mut names = Vec::new();
            for (r, ok) in span_highlights(&ctx, &url_text) {
                if let Some(name) = url_text
                    .get(r.clone())
                    .map(|t| t.trim_start_matches('{').trim_end_matches('}').trim())
                    .filter(|n| {
                        rigel_model::env::valid_key(n)
                            && !n.starts_with('$')
                            && !rigel_engine::template::looks_like_expression(n)
                    })
                {
                    ranges.push(r.clone());
                    names.push(name.to_owned());
                }
                hl.push((
                    r,
                    HighlightStyle {
                        color: Some(p.c(if ok { p.accent } else { p.err })),
                        font_weight: Some(FontWeight::SEMIBOLD),
                        underline: Some(UnderlineStyle {
                            thickness: px(1.),
                            color: Some(p.c(if ok { p.accent } else { p.err })),
                            wavy: !ok,
                        }),
                        ..Default::default()
                    },
                ));
            }
            let styled = StyledText::new(SharedString::from(url_text.clone())).with_highlights(hl);
            let view = cx.entity().downgrade();
            let text = gpui::InteractiveText::new("url-preview-vars", styled).on_click(
                ranges,
                move |ix, window, cx| {
                    if let Some(name) = names.get(ix) {
                        cx.stop_propagation();
                        view.update(cx, |v, cx| v.toggle_var_pop(name, window, cx))
                            .ok();
                    }
                },
            );
            let handle = url_focus.clone();
            crate::qa::idiv("url-preview")
                .h_full()
                .flex()
                .items_center()
                .cursor_text()
                .on_click(cx.listener(move |_, _, window, cx| {
                    window.focus(&handle);
                    cx.notify();
                }))
                .when_some(self.var_hover(&url_text), |d, tip| {
                    d.tooltip(crate::ui::tip(tip))
                })
                .child(div().truncate().text_color(p.c(p.text)).child(text))
                .into_any_element()
        };

        let menu = self.method_open.then(|| {
            let items = METHODS.into_iter().map(|m| {
                crate::qa::idiv(m)
                    .flex()
                    .items_center()
                    .h(s(30.))
                    .px(s(12.))
                    .rounded(s(6.))
                    .cursor_pointer()
                    .font_family(font::MONO)
                    .text_size(s(font::S))
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.c(p.method(m)))
                    .hover(move |h| h.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(l) = this.active_live() {
                            l.draft.update(cx, |d, cx| d.set_method(m.to_owned(), cx));
                        }
                        this.method_open = false;
                        cx.notify();
                    }))
                    .child(m)
            });
            deferred(
                div()
                    .absolute()
                    .top(s(40.))
                    .left(px(0.))
                    .w(s(170.))
                    .p(s(4.))
                    .rounded(s(radius::L))
                    .bg(p.c(p.raised))
                    .border_1()
                    .border_color(p.c(p.border))
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.method_open = false;
                        cx.notify();
                    }))
                    .children(items)
                    .child(div().h(px(1.)).my(s(4.)).bg(p.c(p.border)))
                    .child(
                        div()
                            .h(s(28.))
                            .px(s(8.))
                            .rounded(s(6.))
                            .bg(p.c(p.panel))
                            .font_family(font::MONO)
                            .text_size(s(font::S))
                            .child(
                                Input::new(&self.method_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .focus_bordered(false),
                            ),
                    ),
            )
            .with_priority(10)
        });

        let bar = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(10.))
            .px(s(16.))
            .pt(s(12.))
            .pb(s(8.))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .h(s(38.))
                    .rounded(s(radius::L))
                    .bg(p.c(p.panel))
                    .border_1()
                    .border_color(if url_focused {
                        p.c(p.accent)
                    } else {
                        p.c(p.border)
                    })
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .child(
                                crate::qa::idiv("method")
                                    .flex()
                                    .items_center()
                                    .gap(s(7.))
                                    .h(s(36.))
                                    .min_w(s(104.))
                                    .px(s(14.))
                                    .rounded_l(s(radius::L))
                                    .cursor_pointer()
                                    .hover(move |h| h.bg(p.c(p.raised)))
                                    .focus(move |h| h.bg(p.c(p.raised)))
                                    .tab_index(0)
                                    .tooltip(crate::ui::tip("HTTP method"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.method_open = !this.method_open;
                                        if this.method_open {
                                            this.method_input
                                                .update(cx, |s, cx| s.focus(window, cx));
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .font_family(font::MONO)
                                            .text_size(s(font::S + 0.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(p.c(p.method(&method)))
                                            .child(method.clone()),
                                    )
                                    .child(crate::ui::icon("chevron-down", 13.0, p.c(p.faint))),
                            )
                            .children(menu),
                    )
                    .child(div().w(px(1.)).h(s(20.)).bg(p.c(p.border)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .px(s(10.))
                            .font_family(font::MONO)
                            .text_size(s(font::M))
                            .child(url_el),
                    ),
            )
            .child(crate::panels::preview::preview_button(cx))
            .child(
                crate::qa::idiv("send")
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(s(8.))
                    .h(s(38.))
                    .min_w(s(112.))
                    .px(s(14.))
                    .rounded(s(radius::L))
                    .cursor_pointer()
                    .bg(if loading {
                        p.c(p.err).opacity(0.18)
                    } else {
                        p.c(p.accent)
                    })
                    .text_color(if loading {
                        p.c(p.err)
                    } else {
                        p.c(p.on_accent)
                    })
                    .border_1()
                    .border_color(if loading { p.c(p.err) } else { p.c(p.accent) })
                    .text_size(s(font::M))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(!loading, |d| d.hover(move |h| h.bg(p.c(p.accent_hi))))
                    .focus(move |h| h.border_color(p.c(p.text)))
                    .tab_index(0)
                    .tooltip(crate::ui::tip(if loading {
                        "Cancel request (⌘.)"
                    } else {
                        "Send request (⌘↵)"
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.is_sending() {
                            this.cancel(cx)
                        } else {
                            this.send(window, cx)
                        }
                    }))
                    .child(crate::ui::icon(
                        if loading { "circle-stop" } else { "send" },
                        15.0,
                        if loading {
                            p.c(p.err)
                        } else {
                            p.c(p.on_accent)
                        },
                    ))
                    .child(if loading { "Cancel" } else { "Send" })
                    .when(!loading, |d| {
                        d.child(
                            kbd(&format!("{}↵", crate::ui::mod_key()), p)
                                .bg(p.c(p.on_accent).opacity(0.14))
                                .text_color(p.c(p.on_accent)),
                        )
                    }),
            );

        let warn = issues.message().map(|msg| {
            div()
                .px(s(16.))
                .pb(s(4.))
                .text_size(s(font::S))
                .text_color(p.c(p.err))
                .child(msg)
        });

        let var_names = {
            let d = draft.read(cx);
            crate::varpop::request_var_names(&d.request, &url_text)
        };
        let var_bar = self.render_var_bar(&var_names, cx);

        let tabs = PANELS.iter().enumerate().map(|(i, def)| {
            let on = i == panel_ix;
            let badge = badges[i].clone();
            crate::qa::idiv(def.id)
                .flex()
                .flex_none()
                .items_center()
                .gap(s(6.))
                .h(s(30.))
                .px(s(10.))
                .cursor_pointer()
                .text_size(s(font::M))
                .border_b_2()
                .border_color(if on {
                    p.c(p.accent)
                } else {
                    gpui::Hsla::transparent_black()
                })
                .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
                .font_weight(FontWeight::MEDIUM)
                .when(!on, |d| d.hover(move |h| h.text_color(p.c(p.text))))
                .focus(move |h| h.bg(p.c(p.raised)))
                .tab_index(0)
                .on_click(cx.listener(move |this, _, window, cx| this.set_panel(i, window, cx)))
                .child(def.title)
                .children(badge.map(|b| {
                    div()
                        .px(s(5.))
                        .rounded(s(8.))
                        .bg(p.c(p.raised))
                        .text_size(s(font::XS))
                        .text_color(p.c(p.muted))
                        .child(b)
                }))
        });

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(bar)
            .children(warn)
            .children(var_bar)
            .child(
                // Scrolls sideways in a narrow window instead of clipping the last tabs.
                crate::qa::idiv("request-panel-tabs")
                    .flex()
                    .flex_none()
                    .overflow_x_scroll()
                    .px(s(10.))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .children(tabs),
            )
            .child(
                crate::qa::idiv("request-panel")
                    .flex_1()
                    .min_h_0()
                    .child(panel),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> VarContext {
        let mut sc = rigel_script::VariableScopes::default();
        sc.environment.insert("base".into(), "http://h".into());
        sc.environment
            .insert("customer".into(), r#"{"id":1}"#.into());
        VarContext::new(sc)
    }

    #[test]
    fn valid_expressions_are_not_unresolved() {
        // FINDINGS #6: these all send correctly.
        let text =
            "{{base}}/c/{{customer|tojson}}?p={{ page|default(1) }}&n={{ 1 + 2 }}&g={{$guid}}";
        let issues = span_issues(&ctx(), text);
        assert_eq!(issues, SpanIssues::default());
        assert_eq!(issues.message(), None);
        assert!(span_highlights(&ctx(), text).iter().all(|(_, ok)| *ok));
    }

    #[test]
    fn undefined_names_and_broken_expressions_are_flagged() {
        let text = "{{base}}/{{missing}}/{{missing}}/{{ 1 + }}";
        let issues = span_issues(&ctx(), text);
        assert_eq!(issues.unresolved, ["missing"]);
        assert_eq!(issues.errors.len(), 1);
        let msg = issues.message().unwrap();
        assert!(msg.starts_with("Unresolved variable: {{missing}}"), "{msg}");
        assert!(msg.contains("Template error: {{ 1 + }}"), "{msg}");
        let oks: Vec<bool> = span_highlights(&ctx(), text).iter().map(|h| h.1).collect();
        assert_eq!(oks, [true, false, false, false]);
    }
}
