//! "Set as variable": turn a value in the response (a JSON node or a header)
//! into a variable now, and optionally keep an `[[extract]]` rule on the
//! request so every send does it again.

use gpui::prelude::*;
use gpui::{Context, Entity, Window, div};
use gpui_component::input::InputState;
use rigel_model::{Extract, ExtractFrom, ExtractScope};

use super::ResponseView;
use crate::theme::{Palette, font, radius, s};
use crate::ui::{BtnKind, BtnSize, button, label};

/// Sent to the app when the user applies the form.
pub struct SetVarEvent {
    /// Variable name.
    pub name: String,
    /// Scope to write.
    pub scope: ExtractScope,
    /// The value now.
    pub value: String,
    /// Rule to add to the request, when "Keep for every send" is on.
    pub rule: Option<Extract>,
}

/// The open form.
pub struct SetVarForm {
    from: ExtractFrom,
    path: String,
    value: String,
    name: Entity<InputState>,
    scope: ExtractScope,
    keep: bool,
    error: Option<String>,
}

/// A suggested variable name for a path or header (`$.data.token` -> `token`).
pub fn suggest_name(path: &str) -> String {
    let last = path
        .rsplit(['.', '[', ']', '\'', '"'])
        .find(|p| !p.is_empty() && p.parse::<usize>().is_err())
        .unwrap_or("value");
    let mut out: String = last
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    let out = out.trim_matches('_').to_lowercase();
    if out.is_empty() { "value".into() } else { out }
}

/// Whether `name` can be used as `{{name}}`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

impl gpui::EventEmitter<SetVarEvent> for ResponseView {}

impl ResponseView {
    /// Open the form for a value read with `from` / `path`.
    pub fn open_set_var(
        &mut self,
        from: ExtractFrom,
        path: String,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let suggested = suggest_name(&path);
        let name = cx.new(|cx| {
            let mut i = InputState::new(window, cx).placeholder("variable name");
            i.set_value(suggested, window, cx);
            i
        });
        self.setvar = Some(SetVarForm {
            from,
            path,
            value,
            name,
            scope: ExtractScope::Environment,
            keep: false,
            error: None,
        });
        cx.notify();
    }

    fn apply_set_var(&mut self, cx: &mut Context<Self>) {
        let Some(f) = &mut self.setvar else { return };
        let name = f.name.read(cx).value().trim().to_owned();
        if !valid_name(&name) {
            f.error = Some("Use letters, digits, _ - . in the name".into());
            cx.notify();
            return;
        }
        let rule = f.keep.then(|| Extract {
            name: name.clone(),
            from: f.from,
            path: f.path.clone(),
            scope: f.scope,
        });
        let ev = SetVarEvent {
            name,
            scope: f.scope,
            value: f.value.clone(),
            rule,
        };
        self.setvar = None;
        cx.emit(ev);
        cx.notify();
    }

    /// The form, when open.
    pub(super) fn set_var_form(&mut self, p: Palette, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let f = self.setvar.as_ref()?;
        let (scope, keep) = (f.scope, f.keep);
        let what = match f.from {
            ExtractFrom::Header => format!("header {}", f.path),
            _ => f.path.clone(),
        };
        let shown: String = f.value.chars().take(80).collect();
        let err = f.error.clone();
        let name_input = f.name.clone();
        let scopes = [
            (ExtractScope::Environment, "Environment"),
            (ExtractScope::Collection, "Collection"),
            (ExtractScope::Global, "Global"),
        ];
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(8.))
                .p(s(12.))
                .border_t_1()
                .border_color(p.c(p.border))
                .bg(p.c(p.chrome))
                .child(label("Set as variable", p))
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .truncate()
                        .child(format!("{what} = {shown}")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h(s(32.))
                                .flex()
                                .items_center()
                                .px(s(8.))
                                .rounded(s(radius::M))
                                .bg(p.c(p.panel))
                                .border_1()
                                .border_color(p.c(p.border))
                                .text_size(s(font::S + 0.5))
                                .child(
                                    gpui_component::input::Input::new(&name_input)
                                        .appearance(false)
                                        .bordered(false)
                                        .focus_bordered(false),
                                ),
                        )
                        .children(scopes.iter().map(|(sc, t)| {
                            let sc = *sc;
                            crate::panels::request::scripts::side::opt(
                                ("setvar-scope", sc as usize),
                                t,
                                scope == sc,
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(f) = &mut this.setvar {
                                        f.scope = sc;
                                    }
                                    cx.notify();
                                },
                            ))
                        })),
                )
                .child(
                    div()
                        .id("setvar-keep")
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .cursor_pointer()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(f) = &mut this.setvar {
                                f.keep = !f.keep;
                            }
                            cx.notify();
                        }))
                        .child(crate::panels::request::scripts::side::opt(
                            "setvar-keep-pill",
                            if keep { "On" } else { "Off" },
                            keep,
                            p,
                        ))
                        .child("Keep as a rule on this request (runs on every send)"),
                )
                .children(err.map(|e| div().text_size(s(font::S)).text_color(p.c(p.err)).child(e)))
                .child(
                    div()
                        .flex()
                        .gap(s(8.))
                        .child(
                            button(
                                "setvar-apply",
                                "Set variable",
                                None,
                                BtnKind::Primary,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.apply_set_var(cx))),
                        )
                        .child(
                            button(
                                "setvar-cancel",
                                "Cancel",
                                None,
                                BtnKind::Secondary,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.setvar = None;
                                cx.notify();
                            })),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_last_meaningful_segment() {
        assert_eq!(suggest_name("$.data.token"), "token");
        assert_eq!(suggest_name("$.items[0].id"), "id");
        assert_eq!(suggest_name("$.items[0]"), "items");
        assert_eq!(suggest_name("X-Request-Id"), "x_request_id");
        assert_eq!(suggest_name("$['a b']"), "a_b");
        assert_eq!(suggest_name("$"), "value");
    }

    #[test]
    fn names_are_checked() {
        assert!(valid_name("token"));
        assert!(valid_name("user.id-2"));
        assert!(!valid_name(""));
        assert!(!valid_name("a b"));
        assert!(!valid_name("{{x}}"));
    }
}
