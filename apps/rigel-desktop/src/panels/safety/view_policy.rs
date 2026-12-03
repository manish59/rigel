//! Policy tab: the collection's policy file, explain a run, enforcement
//! prompt and approvals.

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, FontWeight, SharedString, Window, div};
use gpui_component::input::{Input, InputState};
use rigel_policy::Loaded;

use super::policy::{self as logic, BlockRow, Explain, RuleRow};
use super::{
    Note, SafetyEvent, SafetyView, caption, needs_collection, note_line, set_text, small_btn, text,
};
use crate::theme::{Palette, font, radius, s};
use crate::ui::{BtnKind, badge, empty_state_i, icon, vscroll};

/// State of the Policy tab.
pub(super) struct State {
    pub(super) loaded: Option<Result<Loaded, String>>,
    pub(super) editor: Entity<InputState>,
    pub(super) validation: Option<Result<Vec<RuleRow>, String>>,
    pub(super) explain: Option<Result<Explain, String>>,
    pub(super) explain_env: Option<String>,
    pub(super) explaining: bool,
    /// Sends the policy refused (the enforcement prompt).
    pub(super) block: Vec<BlockRow>,
    /// Confirmations approved this session, newest last.
    pub(super) approvals: Vec<String>,
    pub(super) note: Note,
}

impl State {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SafetyView>) -> Self {
        let editor = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .rows(14)
                .placeholder("No policy file yet. Insert the template to start.")
        });
        Self {
            loaded: None,
            editor,
            validation: None,
            explain: None,
            explain_env: None,
            explaining: false,
            block: Vec::new(),
            approvals: Vec::new(),
            note: None,
        }
    }
}

impl SafetyView {
    pub(super) fn load_policy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.ctx.root.clone() else {
            return;
        };
        let file = std::fs::read_to_string(logic::policy_path(&root)).unwrap_or_default();
        set_text(&self.policy.editor, &file, window, cx);
        self.policy.validation = None;
        self.policy.explain = None;
        self.policy.explain_env = self.ctx.env.clone();
        self.policy.note = None;
        self.reload_loaded(cx);
    }

    fn reload_loaded(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.ctx.root.clone() else {
            return;
        };
        self.policy.loaded = Some(logic::effective(&root, self.ctx.trusted));
        cx.notify();
    }

    /// Check the editor text.
    pub fn validate_policy(&mut self, cx: &mut Context<Self>) {
        let t = text(&self.policy.editor, cx);
        self.policy.validation = Some(if t.trim().is_empty() {
            Err("The policy file is empty".into())
        } else {
            logic::validate(&t)
        });
        cx.notify();
    }

    /// Validate and write the editor text to `.rigel/policy.toml`.
    pub fn save_policy(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.ctx.root.clone() else {
            return;
        };
        self.validate_policy(cx);
        if let Some(Err(e)) = &self.policy.validation {
            self.policy.note = Some((format!("Not saved: {e}"), true));
            return;
        }
        let path = logic::policy_path(&root);
        let t = text(&self.policy.editor, cx);
        let res = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| std::fs::write(&path, t));
        self.policy.note = Some(match res {
            Ok(()) => ("Saved .rigel/policy.toml".into(), false),
            Err(e) => (format!("Cannot save: {e}"), true),
        });
        self.reload_loaded(cx);
    }

    /// Explain a local run of the collection under the effective policy.
    pub fn explain_run(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(Ok(l))) = (self.ctx.root.clone(), self.policy.loaded.as_ref()) else {
            return;
        };
        let policy = l.policy.clone();
        let env = self.policy.explain_env.clone();
        self.policy.explaining = true;
        self.blocking(
            cx,
            move || logic::explain(&root, env.as_deref(), &policy),
            |this, res, cx| {
                this.policy.explaining = false;
                this.policy.explain = Some(res);
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Approve the blocked send(s) (only possible when nothing is denied) and send again.
    pub fn approve_blocked(&mut self, cx: &mut Context<Self>) {
        if self.policy.block.is_empty() || self.policy.block.iter().any(|b| b.deny) {
            return;
        }
        for b in std::mem::take(&mut self.policy.block) {
            self.policy
                .approvals
                .push(format!("{}: {}", b.target, b.reason));
        }
        self.approve_next = true;
        cx.emit(SafetyEvent::ApproveAndResend);
        cx.notify();
    }

    pub(super) fn render_policy(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.ctx.root.is_none() && self.policy.block.is_empty() {
            return needs_collection("see and edit its policy", p);
        }
        let banner = self.render_block(p, cx);
        let left = self.policy_left(p, cx);
        let right = self.policy_right(p, window, cx);
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .children(banner)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(left)
                    .child(div().w(s(1.)).flex_none().bg(p.c(p.hairline)))
                    .child(right),
            )
            .into_any_element()
    }

    /// The enforcement prompt: a send the policy refused.
    fn render_block(&mut self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.policy.block.is_empty() {
            return None;
        }
        let any_deny = self.policy.block.iter().any(|b| b.deny);
        let col = if any_deny { p.err } else { p.warn };
        let rows = self.policy.block.iter().map(|b| {
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(badge(if b.deny { "BLOCKED" } else { "CONFIRM" }, p.c(col)))
                .child(
                    div()
                        .font_family(crate::theme::font::MONO)
                        .text_size(s(font::S))
                        .child(SharedString::from(b.target.clone())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(SharedString::from(b.reason.clone())),
                )
        });
        Some(
            div()
                .id("policy-block")
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(8.))
                .p(s(12.))
                .border_b_1()
                .border_color(p.c(col))
                .bg(p.c(col).opacity(0.08))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(icon("shield-check", 16.0, p.c(col)))
                        .child(
                            div()
                                .flex_1()
                                .text_size(s(font::M))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(if any_deny {
                                    "This send was blocked by policy"
                                } else {
                                    "This send needs your confirmation"
                                }),
                        )
                        .when(!any_deny, |d| {
                            d.child(
                                small_btn(
                                    "policy-approve",
                                    "Approve and send",
                                    Some("check"),
                                    BtnKind::Primary,
                                    p,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.approve_blocked(cx))),
                            )
                        })
                        .child(
                            small_btn("policy-dismiss", "Dismiss", None, BtnKind::Secondary, p)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.policy.block.clear();
                                    cx.notify();
                                })),
                        ),
                )
                .children(rows)
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(if any_deny {
                            "A denial cannot be approved. Change the request, the environment or the policy."
                        } else {
                            "Approving applies to this send only."
                        }),
                )
                .into_any_element(),
        )
    }

    fn policy_left(&mut self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let st = &self.policy;
        let (status, status_col) = match &st.loaded {
            Some(Err(e)) => (format!("Cannot load: {e}"), p.err),
            Some(Ok(l)) if l.policy.is_empty() => ("No rules apply".to_owned(), p.muted),
            Some(Ok(l)) => (
                format!("{} rule(s) in effect", l.policy.rules().len()),
                p.ok,
            ),
            None => (String::new(), p.muted),
        };
        let sources: Vec<AnyElement> = match &st.loaded {
            Some(Ok(l)) => l
                .sources
                .iter()
                .map(|src| {
                    let name = src
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .min_h(s(26.))
                        .child(badge(
                            src.level.as_str().to_uppercase(),
                            p.c(if src.applied { p.accent } else { p.faint }),
                        ))
                        .child(div().text_size(s(font::M)).child(SharedString::from(name)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(s(font::S))
                                .text_color(p.c(if src.applied { p.muted } else { p.warn }))
                                .child(SharedString::from(src.note.clone())),
                        )
                        .into_any_element()
                })
                .collect(),
            _ => vec![],
        };
        let validation: Option<AnyElement> = st.validation.as_ref().map(|v| match v {
            Ok(rules) => note_line(&Some((format!("Valid: {} rule(s)", rules.len()), false)), p)
                .unwrap_or_else(|| div().into_any_element()),
            Err(e) => {
                note_line(&Some((e.clone(), true)), p).unwrap_or_else(|| div().into_any_element())
            }
        });
        let empty = text(&self.policy.editor, cx).trim().is_empty();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(s(460.))
            .min_h_0()
            .p(s(14.))
            .gap(s(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(caption("Collection policy", p))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(status_col))
                            .child(SharedString::from(status)),
                    ),
            )
            .children(sources)
            .child(
                div()
                    .h(s(260.))
                    .flex_none()
                    .px(s(8.))
                    .py(s(4.))
                    .rounded(s(radius::M))
                    .bg(p.c(p.panel))
                    .border_1()
                    .border_color(p.c(p.border))
                    .font_family(font::MONO)
                    .text_size(s(font::S))
                    .child(
                        Input::new(&self.policy.editor)
                            .appearance(false)
                            .bordered(false)
                            .focus_bordered(false)
                            .h_full(),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        small_btn("policy-validate", "Validate", Some("check"), BtnKind::Secondary, p)
                            .on_click(cx.listener(|this, _, _, cx| this.validate_policy(cx))),
                    )
                    .child(
                        small_btn("policy-save", "Save", Some("save"), BtnKind::Primary, p)
                            .on_click(cx.listener(|this, _, _, cx| this.save_policy(cx))),
                    )
                    .when(empty, |d| {
                        d.child(
                            small_btn(
                                "policy-template",
                                "Insert template",
                                Some("file-plus"),
                                BtnKind::Secondary,
                                p,
                            )
                            .on_click(cx.listener(|this, _, w, cx| {
                                set_text(&this.policy.editor, logic::TEMPLATE, w, cx);
                                cx.notify();
                            })),
                        )
                    }),
            )
            .children(validation)
            .children(note_line(&self.policy.note, p))
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("A collection policy only applies once you trust the collection, and it can only add restrictions to an org policy (RIGEL_POLICY)."),
            )
            .into_any_element()
    }

    fn policy_right(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let envs = self.ctx.envs.clone();
        let chosen = self.policy.explain_env.clone();
        let env_chip = |id: String, label: String, on: bool| {
            div()
                .id(SharedString::from(id))
                .flex()
                .items_center()
                .h(s(24.))
                .px(s(10.))
                .rounded(s(radius::M))
                .cursor_pointer()
                .text_size(s(font::S))
                .border_1()
                .border_color(p.c(if on { p.accent } else { p.border }))
                .text_color(p.c(if on { p.text } else { p.muted }))
                .bg(p.c(if on { p.raised } else { p.panel }))
                .child(label)
        };
        let mut chips = vec![
            env_chip("pe-none".into(), "No environment".into(), chosen.is_none())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.policy.explain_env = None;
                    cx.notify();
                }))
                .into_any_element(),
        ];
        for e in envs {
            let on = chosen.as_deref() == Some(e.as_str());
            let name = e.clone();
            chips.push(
                env_chip(format!("pe-{e}"), e, on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.policy.explain_env = Some(name.clone());
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        let can_explain = self.ctx.root.is_some()
            && matches!(self.policy.loaded, Some(Ok(_)))
            && !self.policy.explaining;

        let mut list = div().flex().flex_col().gap(s(2.));
        match &self.policy.explain {
            None => {
                list = list.child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child("Pick an environment and explain the run: every request is checked against the rules before anything is sent."),
                );
            }
            Some(Err(e)) => {
                list = list.child(
                    note_line(&Some((e.clone(), true)), p)
                        .unwrap_or_else(|| div().into_any_element()),
                );
            }
            Some(Ok(ex)) => {
                let (blocked, confirm) = (ex.blocked(), ex.confirm());
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .pb(s(6.))
                        .child(
                            div()
                                .text_size(s(font::M))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(SharedString::from(format!(
                                    "{} / {}: {} request(s), {} rule(s)",
                                    ex.collection,
                                    ex.environment.as_deref().unwrap_or("no environment"),
                                    ex.requests,
                                    ex.rules
                                ))),
                        )
                        .child(badge(
                            format!("{blocked} blocked"),
                            p.c(if blocked > 0 { p.err } else { p.ok }),
                        ))
                        .child(badge(
                            format!("{confirm} to confirm"),
                            p.c(if confirm > 0 { p.warn } else { p.ok }),
                        )),
                );
                if ex.findings.is_empty() {
                    list = list.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(6.))
                            .text_size(s(font::M))
                            .text_color(p.c(p.ok))
                            .child(icon("circle-check", 15.0, p.c(p.ok)))
                            .child("Nothing would be blocked"),
                    );
                }
                for f in &ex.findings {
                    let col = if f.deny { p.err } else { p.warn };
                    list =
                        list.child(
                            div()
                                .flex()
                                .flex_none()
                                .items_start()
                                .gap(s(8.))
                                .min_h(s(26.))
                                .py(s(3.))
                                .border_b_1()
                                .border_color(p.c(p.hairline))
                                .child(div().w(s(70.)).flex_none().child(badge(
                                    if f.deny { "BLOCKED" } else { "CONFIRM" },
                                    p.c(col),
                                )))
                                .child(
                                    div()
                                        .w(s(200.))
                                        .flex_none()
                                        .overflow_hidden()
                                        .text_size(s(font::M))
                                        .child(SharedString::from(
                                            f.request.clone().unwrap_or_else(|| "(run)".into()),
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(s(font::S))
                                        .text_color(p.c(p.muted))
                                        .child(SharedString::from(format!(
                                            "{} [{}]",
                                            f.message, f.rule
                                        ))),
                                ),
                        );
                }
                for n in &ex.notes {
                    list = list.child(
                        div()
                            .pt(s(4.))
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(SharedString::from(n.clone())),
                    );
                }
                list = list.child(
                    div()
                        .pt(s(6.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child(
                            "Hosts that depend on unresolved {{variables}} are checked when sent.",
                        ),
                );
            }
        }

        let mut rules = div().flex().flex_col().gap(s(2.));
        if let Some(Ok(l)) = &self.policy.loaded {
            for r in logic::rule_rows(&l.policy) {
                rules = rules.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(s(8.))
                        .min_h(s(24.))
                        .child(badge(r.level.to_uppercase(), p.c(p.faint)))
                        .child(div().text_size(s(font::M)).child(SharedString::from(r.id)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child(SharedString::from(r.description.unwrap_or_default())),
                        ),
                );
            }
        }
        let approvals = div()
            .flex()
            .flex_col()
            .gap(s(2.))
            .children(self.policy.approvals.iter().rev().take(8).map(|a| {
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(SharedString::from(a.clone()))
            }))
            .when(self.policy.approvals.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child("None this session. A send that needs confirmation asks first, and approving covers that send only."),
                )
            });
        let n_approvals = self.policy.approvals.len();

        let content = div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .p(s(14.))
            .child(caption("Explain a run", p))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(s(6.))
                    .children(chips)
                    .child(
                        small_btn(
                            "policy-explain",
                            "Explain run",
                            Some("play"),
                            BtnKind::Primary,
                            p,
                        )
                        .when(!can_explain, |d| d.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| this.explain_run(cx))),
                    ),
            )
            .child(list)
            .child(div().h(s(1.)).bg(p.c(p.hairline)))
            .child(caption("Rules in effect", p))
            .child(rules)
            .child(div().h(s(1.)).bg(p.c(p.hairline)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(caption("Approvals", p))
                    .child(div().flex_1())
                    .when(n_approvals > 0, |d| {
                        d.child(
                            small_btn("policy-clear-approvals", "Clear", None, BtnKind::Ghost, p)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.policy.approvals.clear();
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(approvals);
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(vscroll("policy-right", window, cx, content))
            .into_any_element()
    }
}

/// An empty-state used when the collection has no policy and nothing was explained.
#[allow(dead_code)]
pub(super) fn no_policy(p: Palette) -> AnyElement {
    empty_state_i(
        "shield-check",
        "No policy",
        "Without a policy, nothing is restricted.",
        None,
        p,
    )
    .into_any_element()
}
