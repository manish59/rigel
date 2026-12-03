//! The Variables sub-tab: no-code extraction rules saved as `[[extract]]` on
//! the request (value from JSON path, header, regex or status into a
//! variable that later requests use as `{{name}}`).

use gpui::prelude::*;
use gpui::{Context, Entity, Window, div};
use gpui_component::input::{InputEvent, InputState};
use rigel_model::{Extract, ExtractFrom, ExtractScope};

use super::ScriptsPanel;
use super::side::{field, opt};
use crate::model::DraftEvent;
use crate::theme::{Palette, font, s};
use crate::ui::{BtnKind, BtnSize, button, label};

/// Editable inputs of one rule.
pub struct RuleRow {
    name: Entity<InputState>,
    path: Entity<InputState>,
    _subs: [gpui::Subscription; 2],
}

const FROMS: [(ExtractFrom, &str); 4] = [
    (ExtractFrom::Json, "JSON path"),
    (ExtractFrom::Header, "Header"),
    (ExtractFrom::Regex, "Regex"),
    (ExtractFrom::Status, "Status"),
];
const SCOPES: [(ExtractScope, &str); 3] = [
    (ExtractScope::Environment, "Environment"),
    (ExtractScope::Collection, "Collection"),
    (ExtractScope::Global, "Global"),
];

fn path_hint(from: ExtractFrom) -> &'static str {
    match from {
        ExtractFrom::Json => "data.token or items[0].id",
        ExtractFrom::Header => "Header-Name",
        ExtractFrom::Regex => "regex with one (capture group)",
        ExtractFrom::Status => "",
    }
}

impl ScriptsPanel {
    fn rules(&self, cx: &gpui::App) -> Vec<Extract> {
        self.draft.read(cx).request.extract.clone()
    }

    fn make_row(&mut self, rule: &Extract, window: &mut Window, cx: &mut Context<Self>) -> RuleRow {
        let name = cx.new(|cx| {
            let mut i = InputState::new(window, cx).placeholder("variable name, e.g. token");
            i.set_value(rule.name.clone(), window, cx);
            i
        });
        let hint = path_hint(rule.from);
        let path = cx.new(|cx| {
            let mut i = InputState::new(window, cx).placeholder(hint);
            i.set_value(rule.path.clone(), window, cx);
            i
        });
        let sub = |input: &Entity<InputState>, cx: &mut Context<Self>| {
            cx.subscribe_in(
                input,
                window,
                |this: &mut Self, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.commit_rules(cx);
                    }
                },
            )
        };
        let subs = [sub(&name, cx), sub(&path, cx)];
        RuleRow {
            name,
            path,
            _subs: subs,
        }
    }

    /// Keep the input rows in step with the draft's rules (they also change
    /// when a response adds a rule through "Set as variable").
    pub(super) fn sync_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rules = self.rules(cx);
        if rules.len() == self.rows.len() {
            return;
        }
        let mut rows = Vec::with_capacity(rules.len());
        for r in &rules {
            rows.push(self.make_row(r, window, cx));
        }
        self.rows = rows;
    }

    /// Read the inputs back into the draft.
    fn commit_rules(&mut self, cx: &mut Context<Self>) {
        let mut rules = self.rules(cx);
        for (rule, row) in rules.iter_mut().zip(&self.rows) {
            rule.name = row.name.read(cx).value().trim().to_owned();
            rule.path = row.path.read(cx).value().trim().to_owned();
        }
        self.store_rules(rules, cx);
    }

    fn store_rules(&mut self, rules: Vec<Extract>, cx: &mut Context<Self>) {
        self.draft.update(cx, |d, cx| {
            if d.request.extract == rules {
                return;
            }
            d.request.extract = rules;
            d.dirty = true;
            cx.emit(DraftEvent::Edited);
            cx.notify();
        });
        cx.notify();
    }

    fn edit_rule(&mut self, ix: usize, cx: &mut Context<Self>, f: impl FnOnce(&mut Extract)) {
        self.commit_rules(cx);
        let mut rules = self.rules(cx);
        if let Some(r) = rules.get_mut(ix) {
            f(r);
        }
        self.store_rules(rules, cx);
    }

    /// The Variables tab body.
    pub(super) fn vars_tab(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        self.sync_rows(window, cx);
        let rules = self.rules(cx);
        let cards = rules.iter().enumerate().map(|(i, r)| {
            let (from, scope) = (r.from, r.scope);
            let row = &self.rows[i];
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(6.))
                .p(s(10.))
                .rounded(s(8.))
                .border_1()
                .border_color(p.c(p.border))
                .bg(p.c(p.panel))
                .child(
                    div()
                        .flex()
                        .gap(s(8.))
                        .child(div().w(s(200.)).flex_none().child(field(p, &row.name)))
                        .children(
                            (from != ExtractFrom::Status)
                                .then(|| div().flex_1().min_w_0().child(field(p, &row.path))),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(s(4.))
                        .children(FROMS.iter().map(|(f, t)| {
                            let f = *f;
                            opt(("ex-from", i * 10 + f as usize), t, from == f, p).on_click(
                                cx.listener(move |this, _, window, cx| {
                                    this.edit_rule(i, cx, |r| r.from = f);
                                    let hint = path_hint(f);
                                    if let Some(row) = this.rows.get(i) {
                                        row.path.update(cx, |inp, cx| {
                                            inp.set_placeholder(hint, window, cx)
                                        });
                                    }
                                }),
                            )
                        }))
                        .child(div().w(s(12.)))
                        .children(SCOPES.iter().map(|(sc, t)| {
                            let sc = *sc;
                            opt(("ex-scope", i * 10 + sc as usize), t, scope == sc, p).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.edit_rule(i, cx, |r| r.scope = sc)
                                }),
                            )
                        }))
                        .child(div().flex_1())
                        .child(opt(("ex-del", i), "Remove", false, p).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.commit_rules(cx);
                                let mut rules = this.rules(cx);
                                if i < rules.len() {
                                    rules.remove(i);
                                    this.rows.remove(i);
                                }
                                this.store_rules(rules, cx);
                            },
                        ))),
                )
        });
        div()
            .id("vars-tab")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(s(8.))
            .overflow_y_scroll()
            .child(
                div()
                    .flex_none()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("After each response, these values are saved into variables, before the tests run. Use them in later requests as {{name}}."),
            )
            .child(label("Extract from the response", p))
            .children(cards)
            .child(
                div().flex().flex_none().child(
                    button("ex-add", "Add variable", Some("plus"), BtnKind::Secondary, BtnSize::Lg, false, p)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.commit_rules(cx);
                            let mut rules = this.rules(cx);
                            rules.push(Extract::default());
                            this.store_rules(rules, cx);
                            this.sync_rows(window, cx);
                        })),
                ),
            )
            .into_any_element()
    }
}
