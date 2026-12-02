//! Response Tests view: pass/fail/skip counts, a status filter and the
//! failure message of each test.
//!
//! [`TestsView::set_results`] takes `&[TestResult]`; the owner of the response
//! calls it whenever a new response arrives. [`TestsModel`] is the pure state.

use gpui::prelude::*;
use gpui::{AnyView, App, Context, Entity, FontWeight, IntoElement, Window, div};
use rigel_script::{TestResult, TestStatus};

use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::empty_state;

/// Which tests are listed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Filter {
    /// Every test.
    #[default]
    All,
    /// Passed only.
    Passed,
    /// Failed only.
    Failed,
    /// Skipped only.
    Skipped,
}

impl Filter {
    fn matches(self, st: TestStatus) -> bool {
        match self {
            Filter::All => true,
            Filter::Passed => st == TestStatus::Passed,
            Filter::Failed => st == TestStatus::Failed,
            Filter::Skipped => st == TestStatus::Skipped,
        }
    }
}

/// Counts per status.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Counts {
    /// Passed tests.
    pub passed: usize,
    /// Failed tests.
    pub failed: usize,
    /// Skipped tests.
    pub skipped: usize,
}

impl Counts {
    /// All tests.
    pub fn total(&self) -> usize {
        self.passed + self.failed + self.skipped
    }

    /// The count a filter chip shows.
    pub fn for_filter(&self, f: Filter) -> usize {
        match f {
            Filter::All => self.total(),
            Filter::Passed => self.passed,
            Filter::Failed => self.failed,
            Filter::Skipped => self.skipped,
        }
    }
}

/// Pure state of the view.
#[derive(Default, Debug)]
pub struct TestsModel {
    results: Vec<TestResult>,
    filter: Filter,
}

impl TestsModel {
    /// Replace the results (the filter is kept).
    #[allow(dead_code)] // reached through `TestsView::set_results`, wired by the lead
    pub fn set(&mut self, results: &[TestResult]) {
        self.results = results.to_vec();
    }

    /// Change the filter.
    pub fn set_filter(&mut self, f: Filter) {
        self.filter = f;
    }

    /// Current filter.
    pub fn filter(&self) -> Filter {
        self.filter
    }

    /// Whether there are no results at all.
    pub fn is_empty(&self) -> bool {
        self.results.is_empty()
    }

    /// Counts over all results (ignores the filter).
    pub fn counts(&self) -> Counts {
        let mut c = Counts::default();
        for r in &self.results {
            match r.status {
                TestStatus::Passed => c.passed += 1,
                TestStatus::Failed => c.failed += 1,
                TestStatus::Skipped => c.skipped += 1,
            }
        }
        c
    }

    /// Results passing the filter, in original order.
    pub fn visible(&self) -> Vec<&TestResult> {
        self.results
            .iter()
            .filter(|r| self.filter.matches(r.status))
            .collect()
    }
}

/// Build the entity (kept for the registration point in `response/mod.rs`).
pub fn build(cx: &mut App) -> AnyView {
    build_entity(cx).into()
}

/// Build the view entity so the owner can call `set_results` on it.
pub fn build_entity(cx: &mut App) -> Entity<TestsView> {
    cx.new(|_| TestsView::default())
}

/// The Tests view entity.
#[derive(Default)]
pub struct TestsView {
    model: TestsModel,
}

impl TestsView {
    /// Show these results (the chosen filter is kept).
    #[allow(dead_code)] // the lead wires `Resp.tests` into this after merge
    pub fn set_results(&mut self, results: &[TestResult], cx: &mut Context<Self>) {
        self.model.set(results);
        cx.notify();
    }

    fn set_filter(&mut self, f: Filter, cx: &mut Context<Self>) {
        self.model.set_filter(f);
        cx.notify();
    }
}

fn status_color(p: Palette, st: TestStatus) -> gpui::Hsla {
    p.c(match st {
        TestStatus::Passed => p.ok,
        TestStatus::Failed => p.err,
        TestStatus::Skipped => p.warn,
    })
}

fn status_label(st: TestStatus) -> &'static str {
    match st {
        TestStatus::Passed => "PASS",
        TestStatus::Failed => "FAIL",
        TestStatus::Skipped => "SKIP",
    }
}

impl Render for TestsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        if self.model.is_empty() {
            return empty_state(
                "No tests ran",
                "Add pm.test(...) calls in the request's Post-response script.",
                p,
            )
            .into_any_element();
        }
        let counts = self.model.counts();
        let cur = self.model.filter();
        let chips = [
            (Filter::All, "All"),
            (Filter::Passed, "Passed"),
            (Filter::Failed, "Failed"),
            (Filter::Skipped, "Skipped"),
        ]
        .map(|(f, name)| {
            let on = cur == f;
            div()
                .id(name)
                .h(s(24.))
                .px(s(10.))
                .flex()
                .items_center()
                .gap(s(5.))
                .rounded(s(6.))
                .cursor_pointer()
                .text_size(s(font::S))
                .border_1()
                .border_color(gpui::Hsla::transparent_black())
                .when(on, |d| d.bg(p.c(p.raised)).text_color(p.c(p.text)))
                .when(!on, |d| {
                    d.text_color(p.c(p.muted))
                        .hover(move |h| h.text_color(p.c(p.text)))
                })
                .focus(move |st| st.border_color(p.c(p.accent)))
                .tab_index(0)
                .on_click(cx.listener(move |this, _, _, cx| this.set_filter(f, cx)))
                .child(name)
                .child(
                    div()
                        .text_color(p.c(p.faint))
                        .child(counts.for_filter(f).to_string()),
                )
        });

        let summary = if counts.failed == 0 {
            (
                format!("{} of {} passed", counts.passed, counts.total()),
                p.ok,
            )
        } else {
            (
                format!("{} of {} failed", counts.failed, counts.total()),
                p.err,
            )
        };
        let header = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(12.))
            .h(s(38.))
            .px(s(12.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .text_size(s(font::S))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(summary.1))
                    .child(summary.0),
            )
            .child(div().flex_1())
            .children(chips);

        let rows = self.model.visible().into_iter().enumerate().map(|(i, r)| {
            let col = status_color(p, r.status);
            div()
                .id(("test-row", i))
                .flex()
                .flex_col()
                .gap(s(3.))
                .px(s(12.))
                .py(s(7.))
                .border_b_1()
                .border_color(p.c(p.border))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(10.))
                        .child(
                            div()
                                .w(s(38.))
                                .flex_none()
                                .text_size(s(font::XS))
                                .font_weight(FontWeight::BOLD)
                                .text_color(col)
                                .child(status_label(r.status)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(s(font::M))
                                .text_color(p.c(p.text))
                                .child(r.name.clone()),
                        ),
                )
                .children(r.error.as_ref().map(|e| {
                    div()
                        .ml(s(48.))
                        .px(s(8.))
                        .py(s(4.))
                        .rounded(s(radius::M))
                        .bg(col.opacity(0.1))
                        .font_family(font::MONO)
                        .text_size(s(font::S))
                        .text_color(col)
                        .child(e.clone())
                }))
        });
        let list = if self.model.visible().is_empty() {
            empty_state("Nothing here", "No tests match this filter.", p).into_any_element()
        } else {
            div()
                .id("test-rows")
                .flex()
                .flex_col()
                .size_full()
                .overflow_y_scroll()
                .children(rows)
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().child(list))
            .into_any_element()
    }
}

#[cfg(test)]
mod model_tests {
    use super::*;

    fn r(name: &str, st: TestStatus, err: Option<&str>) -> TestResult {
        TestResult {
            name: name.into(),
            status: st,
            error: err.map(Into::into),
        }
    }

    fn sample() -> Vec<TestResult> {
        vec![
            r("a", TestStatus::Passed, None),
            r("b", TestStatus::Failed, Some("expected 1 to equal 2")),
            r("c", TestStatus::Skipped, None),
            r("d", TestStatus::Passed, None),
            r("e", TestStatus::Failed, Some("boom")),
        ]
    }

    #[test]
    fn counts() {
        let mut m = TestsModel::default();
        assert!(m.is_empty());
        assert_eq!(m.counts(), Counts::default());
        m.set(&sample());
        let c = m.counts();
        assert_eq!((c.passed, c.failed, c.skipped, c.total()), (2, 2, 1, 5));
        assert_eq!(c.for_filter(Filter::Failed), 2);
        assert_eq!(c.for_filter(Filter::All), 5);
    }

    #[test]
    fn filtering_keeps_order_and_errors() {
        let mut m = TestsModel::default();
        m.set(&sample());
        assert_eq!(m.visible().len(), 5);
        m.set_filter(Filter::Failed);
        let v = m.visible();
        assert_eq!(
            v.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            ["b", "e"]
        );
        assert_eq!(v[0].error.as_deref(), Some("expected 1 to equal 2"));
        m.set_filter(Filter::Skipped);
        assert_eq!(m.visible().len(), 1);
        m.set_filter(Filter::Passed);
        assert_eq!(m.visible().len(), 2);
    }

    #[test]
    fn set_keeps_filter_and_replaces_results() {
        let mut m = TestsModel::default();
        m.set(&sample());
        m.set_filter(Filter::Failed);
        m.set(&[r("only", TestStatus::Passed, None)]);
        assert_eq!(m.filter(), Filter::Failed);
        assert!(m.visible().is_empty());
        assert_eq!(m.counts().total(), 1);
        m.set(&[]);
        assert!(m.is_empty());
    }
}
