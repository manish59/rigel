//! The Connections section of the left sidebar (ADR 0038): a tree like the project tree.
//! One folder per kind (Databases, Messaging, Storage, Logs & traces, Browser) showing its
//! count; each connection is one compact row: a status dot (last test), its name, its kind
//! and small icon buttons (test, edit). All buttons are icons with a tooltip.

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, SharedString, Stateful, div};

use super::ConnWindow;
use super::groups::Group;
use super::list::{self, Row};
use super::probe::{self, Outcome};
use crate::theme::{Palette, font, pal, radius, s};

/// What the status dot of a connection shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    /// Not tested yet (grey).
    Untested,
    /// A test is running (spinning).
    Running,
    /// The last test passed (green).
    Passed,
    /// The last test failed (red cross).
    Failed,
    /// Could not test: a secret is missing or the project is restricted (amber).
    Blocked,
}

/// The dot for `outcome`.
pub fn dot_of(outcome: Option<&Outcome>) -> Dot {
    match outcome {
        None | Some(Outcome::NotAvailable) => Dot::Untested,
        Some(Outcome::Running) => Dot::Running,
        Some(Outcome::Ok(_)) => Dot::Passed,
        Some(Outcome::Failed(_)) => Dot::Failed,
        Some(Outcome::SignIn(_) | Outcome::Restricted) => Dot::Blocked,
    }
}

/// The tooltip of a dot: the result of the last test, or why there is none.
pub fn dot_tip(outcome: Option<&Outcome>) -> String {
    match outcome {
        None => "Not tested yet".into(),
        Some(Outcome::Running) => "Testing…".into(),
        Some(Outcome::Ok(m)) => m.clone(),
        Some(Outcome::Failed(e)) => e.clone(),
        Some(Outcome::SignIn(v)) => format!("{} ({})", probe::SIGN_IN, v.join(", ")),
        Some(Outcome::Restricted) => probe::RESTRICTED.into(),
        Some(Outcome::NotAvailable) => probe::NOT_AVAILABLE.into(),
    }
}

/// Tooltip of a connection that the active environment does not offer.
pub const NOT_USED: &str = "Not used in this environment";

/// The sidebar heading of a group: `Databases (2)`.
pub fn group_title(group: Group, n: usize) -> String {
    format!("{} ({n})", group.title())
}

/// The tooltip of a group's test button: `Test all database connections`.
pub fn group_test_tip(group: Group) -> &'static str {
    match group {
        Group::Databases => "Test all database connections",
        Group::Messaging => "Test all messaging connections",
        Group::Storage => "Test all storage connections",
        Group::Logs => "Test all logs & traces connections",
        Group::Browser => "",
    }
}

/// A small icon button; its icon spins while `spinning`.
fn tool_btn(
    id: impl Into<gpui::ElementId>,
    name: &'static str,
    tip: impl Into<SharedString>,
    spinning: bool,
    p: Palette,
) -> Stateful<gpui::Div> {
    use gpui::AnimationExt as _;
    let id: gpui::ElementId = id.into();
    let glyph = if spinning {
        crate::ui::icon("loader-circle", 13.0, p.c(p.accent))
            .with_animation(
                SharedString::from(format!("spin-{id}")),
                gpui::Animation::new(std::time::Duration::from_millis(900)).repeat(),
                |svg, delta| {
                    svg.with_transformation(gpui::Transformation::rotate(gpui::percentage(delta)))
                },
            )
            .into_any_element()
    } else {
        crate::ui::icon(name, 13.0, p.c(p.muted)).into_any_element()
    };
    crate::qa::idiv(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(s(22.))
        .rounded(s(radius::M))
        .cursor_pointer()
        .hover(move |h| h.bg(p.c(p.raised)))
        .tooltip(crate::ui::tip(tip))
        .child(glyph)
}

impl ConnWindow {
    /// The whole Connections section: heading with Test all and New, then the groups.
    pub fn sidebar(&mut self, project: String, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let any = !self.grid.rows.is_empty() || self.browser;
        let mut head_buttons = vec![
            tool_btn(
                "conn-test-all",
                "refresh-cw",
                "Test all connections",
                self.busy(),
                p,
            )
            .on_click(cx.listener(|this, _, _, cx| this.test_all(cx)))
            .into_any_element(),
            tool_btn("conn-new", "plus", "New connection", false, p)
                .on_click(cx.listener(|this, _, _, cx| this.show_picker(cx)))
                .into_any_element(),
        ];
        if super::compose::COMPOSE_IMPORT_ENABLED {
            head_buttons.insert(
                1,
                tool_btn(
                    "conn-import",
                    "import",
                    "Import from Docker Compose…",
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, window, cx| this.start_compose(window, cx)))
                .into_any_element(),
            );
        }
        let head = crate::rail::section_head("Connections", project, head_buttons, cx);
        let env_note = self
            .here
            .as_ref()
            .and_then(|h| h.env.clone())
            .filter(|_| !self.results.is_empty())
            .map(|e| format!("Tested in {e}. Switching the environment tests again."));
        let mut tree = div().flex().flex_col().gap(s(2.));
        if self.here.is_none() {
            tree = tree.child(hint("Open a project to see its connections.", p));
        } else if self.loading && !any {
            tree = tree.child(hint("Reading the project…", p));
        } else if !any {
            tree = tree.child(hint(
                "No connections yet. Add a database, messaging, storage, logs & traces or \
                 browser connection with +.",
                p,
            ));
        }
        for g in Group::ALL {
            if let Some(el) = self.group_el(g, p, cx) {
                tree = tree.child(el);
            }
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(head)
            .children(env_note.map(|n| {
                div()
                    .px(s(14.))
                    .pb(s(6.))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(n)
            }))
            .child(
                div()
                    .id("conn-tree")
                    .flex_1()
                    .min_h_0()
                    .px(s(6.))
                    .pb(s(8.))
                    .overflow_y_scroll()
                    .child(tree),
            )
            .into_any_element()
    }

    /// One group's folder and rows; `None` when it has nothing to show.
    fn group_el(&mut self, g: Group, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let rows: Vec<(usize, Row)> = self
            .grid
            .rows
            .iter()
            .cloned()
            .enumerate()
            .filter(|(_, r)| Group::of(r.folder) == g)
            .collect();
        let count = if g == Group::Browser {
            usize::from(self.browser)
        } else {
            rows.len()
        };
        if count == 0 {
            return None;
        }
        let open = !self.collapsed.contains(&g);
        let mut head = crate::qa::idiv(SharedString::from(format!("conn-group-{}", g.key())))
            .flex()
            .items_center()
            .gap(s(6.))
            .h(s(crate::theme::row_h()))
            .px(s(6.))
            .rounded(s(radius::M))
            .cursor_pointer()
            .hover(move |h| h.bg(p.c(p.raised)))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.collapsed.remove(&g) {
                    this.collapsed.insert(g);
                }
                cx.notify();
            }))
            .child(crate::ui::icon(
                if open {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                13.0,
                p.c(p.faint),
            ))
            .child(crate::ui::icon(g.icon(), 14.0, p.c(p.muted)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(s(font::S))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child(group_title(g, count)),
            );
        if g != Group::Browser {
            let busy = self.group_busy(g);
            head = head.child(
                tool_btn(
                    SharedString::from(format!("conn-test-group-{}", g.key())),
                    "refresh-cw",
                    group_test_tip(g),
                    busy,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.test_group(g, cx);
                })),
            );
        }
        let mut col = div().flex().flex_col().child(head);
        if open {
            if g == Group::Browser {
                col = col.child(self.browser_row(p, cx));
            } else {
                for (ri, row) in &rows {
                    col = col.child(self.row_el(*ri, row, p, cx));
                }
            }
        }
        Some(col.into_any_element())
    }

    /// The row of `browser.toml`: edit only (it is not a server to test).
    fn browser_row(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(s(6.))
            .h(s(crate::theme::row_h()))
            .pl(s(26.))
            .pr(s(4.))
            .rounded(s(radius::M))
            .hover(move |h| h.bg(p.c(p.raised)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(s(font::S))
                    .text_color(p.c(p.text))
                    .child("Browser settings"),
            )
            .child(
                tool_btn("conn-edit-browser", "pencil", "Edit connection", false, p)
                    .on_click(cx.listener(|this, _, window, cx| this.add_browser(window, cx))),
            )
            .into_any_element()
    }

    /// One connection: status dot, name, kind, test and edit.
    fn row_el(&self, ri: usize, row: &Row, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let outcome = self.outcome(ri);
        let dot = dot_of(outcome);
        let tip = match &row.problem {
            Some(e) => format!("Cannot read the file: {e}"),
            None if !row.offered => NOT_USED.to_owned(),
            None => dot_tip(outcome),
        };
        let dot_el: AnyElement = match (&row.problem, dot) {
            (Some(_), _) | (None, Dot::Failed) => {
                crate::ui::icon("x", 11.0, p.c(p.err)).into_any_element()
            }
            (None, Dot::Running) => {
                crate::ui::icon("loader-circle", 11.0, p.c(p.accent)).into_any_element()
            }
            (None, d) => div()
                .size(s(8.))
                .rounded_full()
                .bg(match d {
                    Dot::Passed => p.c(p.ok),
                    Dot::Blocked => p.c(p.warn),
                    _ => p.c(p.faint),
                })
                .into_any_element(),
        };
        let testable =
            row.problem.is_none() && row.offered && list::testable(row.folder, &row.kind);
        let running = matches!(outcome, Some(Outcome::Running));
        let endpoint = if row.endpoint.is_empty() {
            row.name.clone()
        } else {
            format!("{} · {}", row.name, row.endpoint)
        };
        crate::qa::idiv(SharedString::from(format!("conn-row-{ri}")))
            .flex()
            .items_center()
            .gap(s(6.))
            .h(s(crate::theme::row_h()))
            .pl(s(26.))
            .pr(s(4.))
            .rounded(s(radius::M))
            .cursor_pointer()
            .hover(move |h| h.bg(p.c(p.raised)))
            // Clicking the row opens the connection, like its Edit button.
            .on_click(cx.listener(move |this, _, window, cx| this.edit_row(ri, window, cx)))
            .child(
                crate::qa::idiv(SharedString::from(format!("conn-dot-{ri}")))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(s(14.))
                    .tooltip(crate::ui::tip(tip))
                    .child(dot_el),
            )
            .child(
                crate::qa::idiv(SharedString::from(format!("conn-name-{ri}")))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(s(font::S))
                    .text_color(p.c(p.text))
                    .tooltip(crate::ui::tip(endpoint))
                    .child(row.name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(list::kind_label(&row.kind)),
            )
            .when(testable, |d| {
                d.child(
                    tool_btn(
                        SharedString::from(format!("conn-test-{ri}")),
                        "refresh-cw",
                        "Test connection",
                        running,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.test(ri, cx)
                    })),
                )
            })
            .child(
                tool_btn(
                    SharedString::from(format!("conn-edit-{ri}")),
                    "pencil",
                    "Edit connection",
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.edit_row(ri, window, cx)
                })),
            )
            .into_any_element()
    }
}

fn hint(text: &'static str, p: Palette) -> gpui::Div {
    div()
        .p(s(10.))
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .child(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dots_follow_the_last_test() {
        assert_eq!(dot_of(None), Dot::Untested);
        assert_eq!(dot_of(Some(&Outcome::Running)), Dot::Running);
        assert_eq!(
            dot_of(Some(&Outcome::Ok("Connected in 42 ms".into()))),
            Dot::Passed
        );
        assert_eq!(
            dot_of(Some(&Outcome::Failed("refused".into()))),
            Dot::Failed
        );
        assert_eq!(dot_of(Some(&Outcome::Restricted)), Dot::Blocked);
        assert_eq!(
            dot_of(Some(&Outcome::SignIn(vec!["PW".into()]))),
            Dot::Blocked
        );
        assert_eq!(dot_of(Some(&Outcome::NotAvailable)), Dot::Untested);
    }

    #[test]
    fn the_dot_tooltip_is_the_plain_result() {
        assert_eq!(dot_tip(None), "Not tested yet");
        assert_eq!(
            dot_tip(Some(&Outcome::Ok("Connected in 42 ms".into()))),
            "Connected in 42 ms"
        );
        assert_eq!(dot_tip(Some(&Outcome::Failed("refused".into()))), "refused");
    }

    #[test]
    fn groups_show_their_count() {
        assert_eq!(group_title(Group::Databases, 2), "Databases (2)");
        assert_eq!(group_title(Group::Logs, 1), "Logs & traces (1)");
        assert_eq!(
            group_test_tip(Group::Databases),
            "Test all database connections"
        );
    }
}
