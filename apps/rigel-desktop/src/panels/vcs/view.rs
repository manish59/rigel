//! Rendering of the version control window.

use gpui::Entity;
use gpui::prelude::*;
use gpui::{AnyElement, Context, Div, FontWeight, IntoElement, SharedString, Window, div};
use gpui_component::input::{Input, InputState};
use rigel_vcs::provider::{CheckState, PrState, ReviewEvent};
use rigel_vcs::{Conflict, FileDiff, Resolution};
use serde_json::Value as Json;

use super::diff::{self, status_badge};
use super::{Src, Tab, VcsView, model};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{
    BtnKind, BtnSize, badge, button, empty_state_i, icon, icon_btn, label, pill, tab, vscroll,
};

/// A 32px bordered text field filling its row.
fn fld(input: &Entity<InputState>, p: Palette) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .h(s(32.))
        .px(s(8.))
        .flex()
        .items_center()
        .rounded(s(radius::M))
        .border_1()
        .border_color(p.c(p.border))
        .bg(p.c(p.panel))
        .child(Input::new(input).appearance(false).bordered(false))
}

/// A taller bordered multi-line field.
fn area(input: &Entity<InputState>, h: f32, p: Palette) -> Div {
    div()
        .w_full()
        .h(s(h))
        .flex_none()
        .px(s(8.))
        .py(s(4.))
        .rounded(s(radius::M))
        .border_1()
        .border_color(p.c(p.border))
        .bg(p.c(p.panel))
        .child(Input::new(input).appearance(false).bordered(false).h_full())
}

fn card(p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(s(8.))
        .p(s(12.))
        .rounded(s(radius::L))
        .border_1()
        .border_color(p.c(p.border))
        .bg(p.c(p.panel))
}

fn muted(text: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .child(text.into())
}

fn json_text(v: &Option<Json>) -> Option<String> {
    v.as_ref().map(|j| match j {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    })
}

fn state_color(state: CheckState, p: Palette) -> u32 {
    match state {
        CheckState::Success => p.ok,
        CheckState::Failure => p.err,
        CheckState::Pending => p.warn,
        CheckState::Neutral => p.faint,
    }
}

impl VcsView {
    fn header(&self, cx: &mut Context<Self>, p: Palette) -> Div {
        let conflict_files = {
            let mut f: Vec<&str> = self.ov.conflicts.iter().map(|c| c.file.as_str()).collect();
            f.dedup();
            f.len()
        };
        let tabs = div()
            .flex()
            .items_center()
            .child(
                tab(
                    "vcs-tab-changes",
                    "Changes",
                    self.tab == Tab::Changes,
                    Some(self.ov.work.len()),
                    p,
                )
                .on_click(cx.listener(|t, _, _, cx| t.set_tab(Tab::Changes, cx))),
            )
            .child(
                tab(
                    "vcs-tab-merge",
                    "Merge",
                    self.tab == Tab::Merge,
                    Some(conflict_files),
                    p,
                )
                .on_click(cx.listener(|t, _, _, cx| t.set_tab(Tab::Merge, cx))),
            )
            // Pull requests live on GitHub: link there instead of an in-app list.
            .children(self.ov.pulls_url.clone().map(|url| {
                icon_btn(
                    "vcs-open-pulls",
                    "@external-link Pull requests",
                    "Open this repository's pull requests on GitHub",
                    p,
                )
                .ml(s(6.))
                .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url)))
            }));
        div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(10.))
            .h(s(40.))
            .px(s(12.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(tabs)
            .child(div().flex_1())
            .children(self.busy.map(|b| muted(format!("{b}..."), p)))
            .children(self.ov.branch.clone().map(|b| {
                div()
                    .flex()
                    .items_center()
                    .gap(s(5.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(icon("git-branch", 14.0, p.c(p.muted)))
                    .child(b)
            }))
            .child(
                icon_btn("vcs-refresh", "@refresh-cw", "Refresh", p).on_click(cx.listener(
                    |t, _, _, cx| {
                        t.reload(cx);
                        if t.tab == Tab::Pulls {
                            t.prs = None;
                            t.load_prs(cx);
                        }
                    },
                )),
            )
    }

    /// Inline prompt shown when git needs the commit author's name and email.
    fn identity_bar(&self, cx: &mut Context<Self>, p: Palette) -> Option<Div> {
        self.identity.as_ref()?;
        let col = p.c(p.warn);
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(8.))
                .px(s(14.))
                .py(s(10.))
                .bg(col.opacity(0.08))
                .border_b_1()
                .border_color(col.opacity(0.35))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(icon("user", 14.0, col))
                        .child(
                            div()
                                .text_size(s(font::M))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Set your name and email for commits"),
                        ),
                )
                .child(muted(
                    "git records them as the author of every commit. Saved in this repository's git config.",
                    p,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(fld(&self.id_name, p))
                        .child(fld(&self.id_email, p))
                        .child(
                            button(
                                "vcs-id-save",
                                "Save and retry",
                                Some("check"),
                                BtnKind::Primary,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|t, _, _, cx| t.save_identity(false, cx))),
                        )
                        .child(
                            button(
                                "vcs-id-global",
                                "Save for all repositories",
                                None,
                                BtnKind::Secondary,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .tooltip(crate::ui::tip(
                                "Writes git config --global user.name / user.email",
                            ))
                            .on_click(cx.listener(|t, _, _, cx| t.save_identity(true, cx))),
                        )
                        .child(
                            icon_btn("vcs-id-cancel", "@x", "Cancel", p)
                                .on_click(cx.listener(|t, _, _, cx| t.cancel_identity(cx))),
                        ),
                ),
        )
    }

    fn notice_bar(&self, p: Palette) -> Option<Div> {
        self.notice.as_ref().map(|(err, t)| {
            let col = p.c(if *err { p.err } else { p.ok });
            div()
                .flex()
                .items_center()
                .flex_none()
                .gap(s(8.))
                .min_h(s(30.))
                .px(s(12.))
                .py(s(4.))
                .bg(col.opacity(0.10))
                .border_b_1()
                .border_color(col.opacity(0.35))
                .text_size(s(font::S))
                .text_color(p.c(p.text))
                .child(icon(
                    if *err { "circle-x" } else { "circle-check" },
                    14.0,
                    col,
                ))
                .child(div().flex_1().min_w_0().child(t.clone()))
        })
    }

    // ---- changes -------------------------------------------------------------------

    pub(super) fn staged_state(&self, path: &str) -> (bool, bool) {
        self.ov
            .work
            .iter()
            .find(|w| w.path == path)
            .map_or((false, false), |w| {
                (w.staged.is_some(), w.unstaged.is_some())
            })
    }

    fn file_row(&self, i: usize, f: &FileDiff, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        let on = self.sel.as_deref() == Some(f.path.as_str());
        let (staged, unstaged) = self.staged_state(&f.path);
        let path = f.path.clone();
        let toggle = match self.src {
            Src::Compare => None,
            Src::Staged => Some(("minus", "Unstage", false)),
            Src::Unstaged => Some(("plus", "Stage", true)),
            Src::Working => Some(if staged && !unstaged {
                ("check", "Unstage", false)
            } else {
                ("plus", "Stage", true)
            }),
        };
        let p2 = path.clone();
        crate::qa::idiv(("vcs-file", i))
            .flex()
            .flex_none()
            .items_center()
            .gap(s(8.))
            .h(s(40.))
            .px(s(10.))
            .cursor_pointer()
            .border_b_1()
            .border_color(p.c(p.hairline))
            .when(on, |d| d.bg(p.c(p.selection).opacity(0.35)))
            .hover(move |h| h.bg(p.c(p.raised)))
            .children(toggle.map(|(ic, tip, stage)| {
                icon_btn(("vcs-stage", i), format!("@{ic}"), tip, p)
                    .flex_none()
                    .min_w(s(24.))
                    .w(s(24.))
                    .h(s(24.))
                    .px_0()
                    .border_color(p.c(p.border))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        cx.stop_propagation();
                        t.stage(vec![p2.clone()], stage, cx);
                    }))
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(6.))
                            .children(f.method.as_deref().map(|m| diff::item_badge(m, p, 40.)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(s(font::M))
                                    .text_color(p.c(p.text))
                                    .child(f.title.clone()),
                            ),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(f.path.clone()),
                    ),
            )
            .child(status_badge(f.status, p))
            .on_click(cx.listener(move |t, _, _, cx| t.select_file(path.clone(), cx)))
            .into_any_element()
    }

    fn changes_left(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> Div {
        let src_ix = match self.src {
            Src::Working => 0,
            Src::Staged => 1,
            Src::Unstaged => 2,
            Src::Compare => 3,
        };
        let seg = crate::ui::segmented(
            "vcs-src",
            &["Working", "Staged", "Unstaged", "Compare"],
            src_ix,
            p,
            {
                let this = cx.entity();
                move |i, _, cx| {
                    let src = [Src::Working, Src::Staged, Src::Unstaged, Src::Compare][i];
                    this.update(cx, |t, cx| t.set_src(src, cx));
                }
            },
        );
        let compare = (self.src == Src::Compare).then(|| {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(6.))
                .px(s(10.))
                .pb(s(8.))
                .child(fld(&self.old_rev, p))
                .child(
                    div().flex().gap(s(6.)).child(fld(&self.new_rev, p)).child(
                        button(
                            "vcs-compare",
                            "Compare",
                            None,
                            BtnKind::Primary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| t.run_compare(cx))),
                    ),
                )
        });
        let filter = self.filter.clone().map(|f| {
            div()
                .flex()
                .items_center()
                .gap(s(6.))
                .flex_none()
                .px(s(10.))
                .pb(s(8.))
                .child(badge(format!("only {f}"), p.c(p.accent)))
                .child(
                    icon_btn("vcs-unfilter", "@x", "Show all changes", p).on_click(cx.listener(
                        |t, _, _, cx| {
                            t.filter = None;
                            t.reload(cx);
                        },
                    )),
                )
        });
        let rows: Vec<AnyElement> = self
            .diffs
            .iter()
            .enumerate()
            .map(|(i, f)| self.file_row(i, f, cx, p))
            .collect();
        let list: AnyElement = if rows.is_empty() {
            let (t, sub) = match self.src {
                Src::Compare if self.compare.is_none() => (
                    "Pick two revisions",
                    "Type a branch, tag, commit or an expression such as HEAD~1 on each side and press Compare.",
                ),
                Src::Staged => (
                    "Nothing staged",
                    "Stage files or hunks to build the next commit.",
                ),
                _ => ("No changes", "The collection matches what was committed."),
            };
            empty_state_i("git-branch", t, sub, None, p).into_any_element()
        } else {
            vscroll(
                "vcs-files",
                window,
                cx,
                div().flex().flex_col().children(rows),
            )
            .into_any_element()
        };
        let can_commit = self.ov.work.iter().any(|w| w.staged.is_some());
        let stage_all = self.src != Src::Compare && self.src != Src::Staged;
        let footer = (self.src != Src::Compare).then(|| {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(6.))
                .p(s(10.))
                .border_t_1()
                .border_color(p.c(p.hairline))
                .child(fld(&self.commit_msg, p))
                .child(
                    div()
                        .flex()
                        .gap(s(6.))
                        .children(stage_all.then(|| {
                            button(
                                "vcs-stage-all",
                                "Stage all",
                                None,
                                BtnKind::Secondary,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|t, _, _, cx| {
                                let paths =
                                    t.ov.work
                                        .iter()
                                        .filter(|w| w.unstaged.is_some())
                                        .map(|w| w.path.clone())
                                        .collect();
                                t.stage(paths, true, cx);
                            }))
                        }))
                        .child(div().flex_1())
                        .child(
                            button(
                                "vcs-commit",
                                "Commit staged",
                                Some("check"),
                                if can_commit {
                                    BtnKind::Primary
                                } else {
                                    BtnKind::Secondary
                                },
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|t, _, window, cx| t.commit(window, cx))),
                        ),
                )
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(s(360.))
            .h_full()
            .min_h_0()
            .border_r_1()
            .border_color(p.c(p.hairline))
            .child(div().flex().flex_none().p(s(10.)).child(seg))
            .children(compare)
            .children(filter)
            .child(div().flex_1().min_h_0().child(list))
            .children(footer)
    }

    fn changes_right(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> Div {
        let Some(f) = self
            .sel
            .as_ref()
            .and_then(|s| self.diffs.iter().find(|d| &d.path == s))
        else {
            return div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .child(empty_state_i(
                    "file-code",
                    "Select a file",
                    "Changed requests and environments show their fields here, before and after.",
                    None,
                    p,
                ));
        };
        let head = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(10.))
            .h(s(48.))
            .px(s(14.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .children(f.method.as_deref().map(|m| diff::item_badge(m, p, 44.)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(f.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(match &f.old_path {
                                Some(o) => format!("{o} -> {}", f.path),
                                None => f.path.clone(),
                            }),
                    ),
            )
            .child(status_badge(f.status, p))
            .child(crate::ui::segmented(
                "vcs-mode",
                &["Fields", "Raw"],
                usize::from(self.raw),
                p,
                {
                    let this = cx.entity();
                    move |i, _, cx| this.update(cx, |t, cx| t.set_raw(i == 1, cx))
                },
            ));
        let body: AnyElement = if !self.raw {
            diff::fields(f, p).into_any_element()
        } else if self.hunks.is_empty() {
            let hint = (self.src == Src::Working).then(|| {
                muted(
                    "Choose Staged or Unstaged above to stage individual hunks.",
                    p,
                )
            });
            div()
                .flex()
                .flex_col()
                .gap(s(8.))
                .children(hint)
                .child(diff::raw(&f.raw, p))
                .into_any_element()
        } else {
            let staged = self.src == Src::Staged;
            div()
                .flex()
                .flex_col()
                .gap(s(10.))
                .children(self.hunks.iter().map(|h| {
                    let ix = h.index;
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .gap(s(4.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(s(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(font::MONO)
                                        .text_size(s(font::S))
                                        .text_color(p.c(p.info))
                                        .child(h.header.clone()),
                                )
                                .child(
                                    button(
                                        ("vcs-hunk", ix),
                                        if staged { "Unstage hunk" } else { "Stage hunk" },
                                        Some(if staged { "minus" } else { "plus" }),
                                        BtnKind::Secondary,
                                        BtnSize::Sm,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(move |t, _, _, cx| t.stage_hunk(ix, cx))),
                                ),
                        )
                        .child(diff::raw(&h.lines.join("\n"), p))
                }))
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(head)
            .child(div().flex_1().min_h_0().child(vscroll(
                "vcs-detail",
                window,
                cx,
                div().p(s(14.)).child(body),
            )))
    }

    // ---- merge ---------------------------------------------------------------------

    fn conflict_files(&self) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = Vec::new();
        for c in &self.ov.conflicts {
            match out.last_mut() {
                Some((f, n)) if *f == c.file => *n += 1,
                _ => out.push((c.file.clone(), 1)),
            }
        }
        out
    }

    fn pick_buttons(
        &self,
        file: &str,
        field: &str,
        cx: &mut Context<Self>,
        p: Palette,
        id: usize,
    ) -> Div {
        let mk = |n: usize, text: &'static str, kind: BtnKind, how: fn() -> Resolution| {
            let (f, fl) = (file.to_owned(), field.to_owned());
            button(
                ("vcs-pick", id * 4 + n),
                text,
                None,
                kind,
                BtnSize::Md,
                false,
                p,
            )
            .on_click(cx.listener(move |t, _, _, cx| t.resolve(f.clone(), fl.clone(), how(), cx)))
        };
        div()
            .flex()
            .gap(s(6.))
            .child(mk(0, "Use ours", BtnKind::Secondary, || Resolution::Ours))
            .child(mk(1, "Use theirs", BtnKind::Secondary, || {
                Resolution::Theirs
            }))
            .child(mk(2, "Use base", BtnKind::Ghost, || Resolution::Base))
    }

    fn conflict_card(
        &self,
        i: usize,
        c: &Conflict,
        cx: &mut Context<Self>,
        p: Palette,
    ) -> AnyElement {
        let col = |title: &'static str, v: &Option<Json>, tint: u32| {
            let text = json_text(v);
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(s(4.))
                .child(label(title, p))
                .child(match &text {
                    Some(t) => div()
                        .px(s(8.))
                        .py(s(5.))
                        .rounded(s(radius::S))
                        .bg(p.c(tint).opacity(0.12))
                        .border_1()
                        .border_color(p.c(tint).opacity(0.35))
                        .font_family(font::MONO)
                        .text_size(s(font::S))
                        .text_color(p.c(p.text))
                        .child(if t.is_empty() {
                            "(empty)".to_owned()
                        } else {
                            t.clone()
                        }),
                    None => div()
                        .px(s(8.))
                        .py(s(5.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child("(not set)"),
                })
        };
        let title = if c.field.is_empty() {
            "Whole file".to_owned()
        } else {
            c.field.clone()
        };
        card(p)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(badge("conflict", p.c(p.warn)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(font::MONO)
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(s(10.))
                    .child(col("Base", &c.base, p.faint))
                    .child(col("Ours (this branch)", &c.ours, p.info))
                    .child(col("Theirs (incoming)", &c.theirs, p.violet)),
            )
            .child(self.pick_buttons(&c.file, &c.field, cx, p, i))
            .into_any_element()
    }

    fn merge_body(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> Div {
        if !self.ov.merge_in_progress {
            let current = self.ov.branch.clone().unwrap_or_default();
            let chips = self
                .ov
                .branches
                .iter()
                .filter(|b| **b != current)
                .enumerate()
                .map(|(i, b)| {
                    let name = b.clone();
                    button(
                        ("vcs-merge-b", i),
                        &format!("Merge {b}"),
                        Some("git-branch"),
                        BtnKind::Secondary,
                        BtnSize::Lg,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |t, _, _, cx| t.start_merge(Some(name.clone()), cx)))
                });
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .gap(s(12.))
                .child(
                    empty_state_i(
                        "git-branch",
                        "No merge in progress",
                        &format!(
                            "Merge a branch into {current}. Independent edits to the same request combine on their own; only fields both sides changed ask for a decision."
                        ),
                        None,
                        p,
                    )
                    .flex_none(),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap(s(8.))
                        .max_w(s(620.))
                        .children(chips)
                        .children(self.ov.has_upstream.then(|| {
                            button(
                                "vcs-pull-merge",
                                "Pull and merge upstream",
                                Some("download"),
                                BtnKind::Primary,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|t, _, _, cx| t.start_merge(None, cx)))
                        })),
                );
        }
        let files = self.conflict_files();
        let left_rows: Vec<AnyElement> = files
            .iter()
            .enumerate()
            .map(|(i, (f, n))| {
                let on = self.merge_sel.as_deref() == Some(f.as_str());
                let name = f.clone();
                crate::qa::idiv(("vcs-cfile", i))
                    .w_full()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(8.))
                    .h(s(40.))
                    .px(s(10.))
                    .cursor_pointer()
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .when(on, |d| d.bg(p.c(p.selection).opacity(0.35)))
                    .hover(move |h| h.bg(p.c(p.raised)))
                    .child(icon("file-code", 14.0, p.c(p.muted)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(s(font::S))
                            .child(f.clone()),
                    )
                    .child(badge(format!("{n}"), p.c(p.warn)))
                    .on_click(
                        cx.listener(move |t, _, _, cx| t.select_conflict_file(name.clone(), cx)),
                    )
                    .into_any_element()
            })
            .collect();
        let settled: Vec<AnyElement> = self
            .settled
            .iter()
            .map(|t| {
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .px(s(10.))
                    .py(s(3.))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.muted))
                    .child(icon("check", 12.0, p.c(p.ok)))
                    .child(div().flex_1().min_w_0().truncate().child(t.clone()))
                    .into_any_element()
            })
            .collect();
        let left = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(s(320.))
            .h_full()
            .min_h_0()
            .border_r_1()
            .border_color(p.c(p.hairline))
            .child(
                div()
                    .flex_none()
                    .px(s(10.))
                    .py(s(8.))
                    .child(label(&format!("Conflicted files ({})", files.len()), p)),
            )
            .child(
                div().flex_1().min_h_0().child(vscroll(
                    "vcs-cfiles",
                    window,
                    cx,
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .children(left_rows)
                        .children((!settled.is_empty()).then(|| {
                            div()
                                .flex()
                                .flex_col()
                                .pt(s(10.))
                                .child(div().px(s(10.)).pb(s(4.)).child(label("Settled", p)))
                                .children(settled)
                        })),
                )),
            );
        let sel = self.merge_sel.clone();
        let cards: Vec<AnyElement> = self
            .ov
            .conflicts
            .iter()
            .filter(|c| Some(&c.file) == sel.as_ref())
            .enumerate()
            .map(|(i, c)| self.conflict_card(i, c, cx, p))
            .collect();
        let raw_card = sel.as_ref().map(|f| {
            card(p)
                .child(label(&format!("Raw editor: {f}"), p))
                .child(muted(
                    "Edit the file yourself. Saving marks the whole file resolved.",
                    p,
                ))
                .child(
                    area(&self.raw_edit, 220.0, p)
                        .font_family(font::MONO)
                        .text_size(s(font::S)),
                )
                .child(
                    div().flex().child(
                        button(
                            "vcs-save-raw",
                            "Save and mark resolved",
                            Some("save"),
                            BtnKind::Secondary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| t.save_raw(cx))),
                    ),
                )
        });
        let ready = self.ov.conflicts.is_empty();
        let footer = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .h(s(52.))
            .px(s(14.))
            .border_t_1()
            .border_color(p.c(p.hairline))
            .child(div().flex_1().child(muted(
                if ready {
                    "Every conflict is settled."
                } else {
                    "Resolve every conflicting field to continue."
                },
                p,
            )))
            .child(
                button(
                    "vcs-abort",
                    "Abort merge",
                    None,
                    BtnKind::Danger,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .on_click(cx.listener(|t, _, _, cx| t.merge_abort(cx))),
            )
            .child({
                let b = button(
                    "vcs-continue",
                    "Continue merge",
                    Some("check"),
                    if ready {
                        BtnKind::Primary
                    } else {
                        BtnKind::Secondary
                    },
                    BtnSize::Lg,
                    false,
                    p,
                );
                if ready {
                    b.on_click(cx.listener(|t, _, _, cx| t.merge_continue(cx)))
                } else {
                    // Not clickable until every conflict is settled.
                    b.opacity(0.5)
                        .cursor_default()
                        .tooltip(crate::ui::tip("Resolve every conflict first"))
                }
            });
        let right_body: AnyElement = if sel.is_none() {
            empty_state_i(
                "circle-check",
                "No conflicts left",
                "Continue the merge to commit it, or abort to go back.",
                None,
                p,
            )
            .into_any_element()
        } else {
            vscroll(
                "vcs-conflicts",
                window,
                cx,
                div()
                    .flex()
                    .flex_col()
                    .gap(s(12.))
                    .p(s(14.))
                    .children(cards)
                    .children(raw_card),
            )
            .into_any_element()
        };
        div().flex().size_full().child(left).child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(div().flex().flex_col().flex_1().min_h_0().child(right_body))
                .child(footer),
        )
    }

    // ---- pull requests -----------------------------------------------------------------

    fn pr_left(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> Div {
        let toolbar = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .p(s(10.))
            .child(crate::ui::segmented(
                "vcs-prf",
                &["Open", "Closed", "All"],
                self.pr_filter,
                p,
                {
                    let this = cx.entity();
                    move |i, _, cx| {
                        this.update(cx, |t, cx| {
                            t.pr_filter = i;
                            t.prs = None;
                            t.load_prs(cx);
                        })
                    }
                },
            ))
            .child(div().flex_1())
            .child(
                button(
                    "vcs-newpr",
                    "New",
                    Some("plus"),
                    BtnKind::Primary,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .on_click(cx.listener(|t, _, _, cx| {
                    t.creating = true;
                    t.pr_sel = None;
                    t.review = None;
                    cx.notify();
                })),
            );
        let list: AnyElement = match &self.prs {
            None => empty_state_i(
                "git-branch",
                "Loading",
                "Asking GitHub for pull requests.",
                None,
                p,
            )
            .into_any_element(),
            Some(v) if v.is_empty() => empty_state_i(
                "git-branch",
                "No pull requests",
                "Nothing here, or GitHub is not connected: see the message above.",
                None,
                p,
            )
            .into_any_element(),
            Some(v) => {
                let rows: Vec<AnyElement> = v
                    .iter()
                    .enumerate()
                    .map(|(i, pr)| {
                        let n = pr.number;
                        let on = self.pr_sel == Some(n);
                        div()
                            .id(("vcs-pr", i))
                            .flex()
                            .flex_col()
                            .flex_none()
                            .gap(s(2.))
                            .px(s(12.))
                            .py(s(8.))
                            .cursor_pointer()
                            .border_b_1()
                            .border_color(p.c(p.hairline))
                            .when(on, |d| d.bg(p.c(p.selection).opacity(0.35)))
                            .hover(move |h| h.bg(p.c(p.raised)))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(s(6.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(s(font::M))
                                            .text_color(p.c(p.text))
                                            .child(pr.title.clone()),
                                    )
                                    .children(pr.draft.then(|| badge("draft", p.c(p.faint)))),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(format!(
                                        "#{} by {}  {} -> {}",
                                        pr.number, pr.author, pr.source_branch, pr.target_branch
                                    )),
                            )
                            .on_click(cx.listener(move |t, _, _, cx| t.open_pr(n, cx)))
                            .into_any_element()
                    })
                    .collect();
                vscroll(
                    "vcs-prs",
                    window,
                    cx,
                    div().flex().flex_col().children(rows),
                )
                .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(s(340.))
            .h_full()
            .min_h_0()
            .border_r_1()
            .border_color(p.c(p.hairline))
            .child(toolbar)
            .child(div().flex_1().min_h_0().child(list))
    }

    fn new_pr_form(&self, cx: &mut Context<Self>, p: Palette) -> Div {
        let head = self
            .ov
            .branch
            .clone()
            .unwrap_or_else(|| "(detached)".into());
        div().flex().flex_col().gap(s(10.)).p(s(14.)).child(
            card(p)
                .child(
                    div()
                        .text_size(s(font::L))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("New pull request"),
                )
                .child(muted(
                    format!("From {head}. The branch is pushed first; the base is the repository default."),
                    p,
                ))
                .child(label("Title", p))
                .child(div().flex().child(fld(&self.pr_title, p)))
                .child(label("Description", p))
                .child(area(&self.pr_body, 140.0, p))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(10.))
                        .child(crate::ui::switch("vcs-draft", self.pr_draft, p).on_click(
                            cx.listener(|t, _, _, cx| {
                                t.pr_draft = !t.pr_draft;
                                cx.notify();
                            }),
                        ))
                        .child(muted("Open as draft", p))
                        .child(div().flex_1())
                        .child(
                            button(
                                "vcs-cancel-pr",
                                "Cancel",
                                None,
                                BtnKind::Ghost,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|t, _, _, cx| {
                                t.creating = false;
                                cx.notify();
                            })),
                        )
                        .child(
                            button(
                                "vcs-create-pr",
                                "Push and create pull request",
                                Some("git-branch"),
                                BtnKind::Primary,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|t, _, window, cx| t.create_pr(window, cx))),
                        ),
                ),
        )
    }

    fn pr_detail(&self, window: &mut Window, cx: &mut Context<Self>, p: Palette) -> AnyElement {
        let Some(data) = &self.review else {
            return empty_state_i(
                "git-branch",
                if self.pr_sel.is_some() {
                    "Loading"
                } else {
                    "Select a pull request"
                },
                "Its changes show field by field, with checks and review comments.",
                None,
                p,
            )
            .into_any_element();
        };
        let r = &data.review;
        let pr = &r.pr;
        let (state_text, state_col) = match pr.state {
            PrState::Open => ("open", p.ok),
            PrState::Merged => ("merged", p.violet),
            PrState::Closed => ("closed", p.err),
        };
        let url = pr.web_url.clone();
        let header = card(p)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{} #{}", pr.title, pr.number)),
                    )
                    .child(pill(state_text, p.c(state_col))),
            )
            .child(muted(
                format!(
                    "{} wants to merge {} into {}",
                    pr.author, pr.source_branch, pr.target_branch
                ),
                p,
            ))
            .children((!pr.body.trim().is_empty()).then(|| {
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.text))
                    .child(pr.body.clone())
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        button(
                            "vcs-checkout",
                            "Check out branch",
                            Some("git-branch"),
                            BtnKind::Secondary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| t.checkout_pr(cx))),
                    )
                    .child(
                        button(
                            "vcs-open-gh",
                            "Open on GitHub",
                            Some("external-link"),
                            BtnKind::Ghost,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url))),
                    ),
            );
        let checks = card(p)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(label("Checks", p))
                    .child(pill(
                        model::check_label(r.checks_state),
                        p.c(state_color(r.checks_state, p)),
                    )),
            )
            .children(r.checks.iter().map(|c| {
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .text_size(s(font::S))
                    .child(
                        div()
                            .size(s(8.))
                            .rounded_full()
                            .bg(p.c(state_color(c.state, p))),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(c.name.clone()))
            }))
            .children(r.checks.is_empty().then(|| muted("No checks reported.", p)));
        let review = card(p)
            .child(label("Your review", p))
            .child(area(&self.review_body, 72.0, p))
            .child(
                div()
                    .flex()
                    .gap(s(8.))
                    .child(
                        button(
                            "vcs-approve",
                            "Approve",
                            Some("check"),
                            BtnKind::Primary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(
                            cx.listener(|t, _, w, cx| t.submit_review(ReviewEvent::Approve, w, cx)),
                        ),
                    )
                    .child(
                        button(
                            "vcs-changes",
                            "Request changes",
                            None,
                            BtnKind::Danger,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, w, cx| {
                            t.submit_review(ReviewEvent::RequestChanges, w, cx)
                        })),
                    )
                    .child(
                        button(
                            "vcs-review-comment",
                            "Comment",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(
                            cx.listener(|t, _, w, cx| t.submit_review(ReviewEvent::Comment, w, cx)),
                        ),
                    ),
            );
        let files: Vec<AnyElement> = data
            .diffs
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let comments = r.comments_by_file.get(&f.path);
                let path = f.path.clone();
                card(p)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .children(f.method.as_deref().map(|m| diff::item_badge(m, p, 44.)))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(s(font::M))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(f.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(s(font::XS))
                                            .text_color(p.c(p.faint))
                                            .child(f.path.clone()),
                                    ),
                            )
                            .child(status_badge(f.status, p))
                            .child(
                                button(
                                    ("vcs-cfile-btn", i),
                                    "Comment",
                                    None,
                                    BtnKind::Ghost,
                                    BtnSize::Sm,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |t, _, _, cx| {
                                        t.comment_file = Some(path.clone());
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .child(if f.fields.is_empty() && f.kind == "other" {
                        diff::raw(&f.raw, p)
                    } else {
                        diff::fields(f, p)
                    })
                    .children(comments.map(|cs| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(s(6.))
                            .children(cs.iter().map(|c| {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(s(2.))
                                    .p(s(8.))
                                    .rounded(s(radius::M))
                                    .bg(p.c(p.raised))
                                    .child(muted(
                                        format!(
                                            "{}{}",
                                            c.author,
                                            c.line
                                                .map(|l| format!(" on line {l}"))
                                                .unwrap_or_default()
                                        ),
                                        p,
                                    ))
                                    .child(div().text_size(s(font::S)).child(c.body.clone()))
                            }))
                    }))
                    .into_any_element()
            })
            .collect();
        let general = (!r.general_comments.is_empty()).then(|| {
            card(p)
                .child(label("Discussion", p))
                .children(r.general_comments.iter().map(|c| {
                    div()
                        .flex()
                        .flex_col()
                        .gap(s(2.))
                        .child(muted(c.author.clone(), p))
                        .child(div().text_size(s(font::S)).child(c.body.clone()))
                }))
        });
        let target = self.comment_file.clone();
        let composer = card(p)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(label(
                        &format!(
                            "Comment on: {}",
                            target.as_deref().unwrap_or("the pull request")
                        ),
                        p,
                    ))
                    .children(target.is_some().then(|| {
                        icon_btn(
                            "vcs-clear-target",
                            "@x",
                            "Comment on the whole pull request",
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| {
                            t.comment_file = None;
                            cx.notify();
                        }))
                    })),
            )
            .child(area(&self.comment_body, 72.0, p))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .children(
                        target
                            .is_some()
                            .then(|| div().w(s(160.)).flex().child(fld(&self.comment_line, p))),
                    )
                    .child(div().flex_1())
                    .child(
                        button(
                            "vcs-post-comment",
                            "Post comment",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, w, cx| t.post_comment(w, cx))),
                    ),
            );
        let warnings =
            (!r.warnings.is_empty()).then(|| muted(format!("Note: {}", r.warnings.join("; ")), p));
        vscroll(
            "vcs-review",
            window,
            cx,
            div()
                .flex()
                .flex_col()
                .gap(s(12.))
                .p(s(14.))
                .child(header)
                .child(checks)
                .children(warnings)
                .child(review)
                .child(label(&format!("Changed files ({})", data.diffs.len()), p))
                .children(files)
                .children(general)
                .child(composer),
        )
        .into_any_element()
    }
}

impl Render for VcsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        self.sync_raw_editor(window, cx);
        let body: AnyElement = if self.root.is_none() {
            empty_state_i(
                "git-branch",
                "Open a collection",
                "Version control works on the open collection.",
                None,
                p,
            )
            .into_any_element()
        } else if self.ov.not_a_repo {
            empty_state_i(
                "git-branch",
                "Not a git repository",
                "Put the collection under git (git init) to review changes and merge branches.",
                None,
                p,
            )
            .into_any_element()
        } else {
            match self.tab {
                Tab::Changes => div()
                    .flex()
                    .size_full()
                    .child(self.changes_left(window, cx, p))
                    .child(self.changes_right(window, cx, p))
                    .into_any_element(),
                Tab::Merge => self.merge_body(window, cx, p).into_any_element(),
                Tab::Pulls => div()
                    .flex()
                    .size_full()
                    .child(self.pr_left(window, cx, p))
                    .child(div().flex().flex_col().flex_1().min_w_0().h_full().child(
                        if self.creating {
                            let form = self.new_pr_form(cx, p);
                            vscroll("vcs-newpr-scroll", window, cx, form).into_any_element()
                        } else {
                            self.pr_detail(window, cx, p)
                        },
                    ))
                    .into_any_element(),
            }
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(self.header(cx, p))
            .children(self.notice_bar(p))
            .children(self.identity_bar(cx, p))
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
    }
}
