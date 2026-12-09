//! "Report a problem…" and "Request a feature…": a sheet that previews exactly
//! what will be shared, then opens a prefilled GitHub issue form in the browser
//! or copies the report as markdown. Also the crash banner shown after an
//! unexpected exit. Nothing is sent from the app: the user submits on GitHub.

use std::path::PathBuf;
use std::sync::OnceLock;

use gpui::Focusable as _;
use gpui::prelude::*;
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, EventEmitter, FontWeight, IntoElement,
    SharedString, Subscription, Window, div,
};
use gpui_component::input::{Input, InputState};
use rigel_diag::issue::{self, Draft, Kind};
use rigel_diag::{CrashReport, Diagnostics};

use crate::app::AppView;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, switch};

#[cfg(test)]
mod tests;

static DIAG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Use `dir` for the log and crash reports (called once from `main`).
pub fn set_diag_dir(dir: PathBuf) {
    let _ = DIAG_DIR.set(dir);
}

/// Where the log and crash reports live (`<data>/diagnostics` unless `main` chose).
pub fn diag_dir() -> PathBuf {
    DIAG_DIR
        .get()
        .cloned()
        .unwrap_or_else(|| crate::paths::data_dir().join("diagnostics"))
}

/// Report state owned by the app: the open sheet and an unreported crash.
#[derive(Default)]
pub struct ReportHost {
    /// The open sheet.
    pub sheet: Option<Entity<ReportSheet>>,
    /// The newest crash report the user has not reported or dismissed.
    pub crash: Option<(PathBuf, CrashReport)>,
    /// The banner was closed for this session (Report clicked).
    pub banner_hidden: bool,
    /// A masked network-log exchange to attach to the next report.
    pub pending_exchange: Option<String>,
    sub: Option<Subscription>,
}

impl ReportHost {
    /// Look for an unreported crash from an earlier run of this same build.
    pub fn load() -> Self {
        Self {
            crash: rigel_diag::crash::pending_from_this_build(
                &rigel_diag::crash_dir(&diag_dir()),
                "rigel-desktop",
            ),
            ..Default::default()
        }
    }
}

/// What the sheet asks the app to do.
#[derive(Debug, Clone)]
pub enum ReportEvent {
    /// Close the sheet.
    Close,
    /// Close the sheet and show this message.
    Done(String),
}

/// The report sheet.
pub struct ReportSheet {
    kind: Kind,
    title: Entity<InputState>,
    what: Entity<InputState>,
    steps: Entity<InputState>,
    include: bool,
    preview_open: bool,
    /// Scrubbed diagnostics snapshot taken when the sheet opened.
    diag: Diagnostics,
    crash_path: Option<PathBuf>,
    note: Option<String>,
    /// The last link handed to the browser (tests and dry runs).
    pub last_url: Option<String>,
}

impl EventEmitter<ReportEvent> for ReportSheet {}

/// Whether "Open on GitHub" really opens the browser (never in tests or dry runs).
fn opens_browser() -> bool {
    !cfg!(test) && std::env::var_os("RIGEL_REPORT_DRY_RUN").is_none()
}

impl ReportSheet {
    /// A new sheet of `kind` with a diagnostics snapshot (already scrubbed).
    pub fn new(
        kind: Kind,
        diag: Diagnostics,
        crash_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (what_ph, steps_ph) = match kind {
            Kind::Bug => (
                "What did you expect, and what happened instead?",
                // One line: a newline in a placeholder crashes gpui's text layout.
                "1. Open …  2. Click …  3. See …",
            ),
            Kind::Feature => (
                "What are you trying to do, and what gets in the way today?",
                "How would you like it to work?",
            ),
        };
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("A short summary"));
        let what = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .rows(4)
                .placeholder(what_ph)
        });
        let steps = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .rows(3)
                .placeholder(steps_ph)
        });
        if let Some(c) = &diag.crash {
            let t = c.title();
            title.update(cx, |i, cx| i.set_value(t, window, cx));
            what.update(cx, |i, cx| {
                i.set_value("Rigel closed unexpectedly. I was …", window, cx)
            });
        }
        let focus = title.read(cx).focus_handle(cx);
        window.focus(&focus);
        Self {
            kind,
            title,
            what,
            steps,
            include: kind == Kind::Bug,
            preview_open: false,
            diag,
            crash_path,
            note: None,
            last_url: None,
        }
    }

    /// Fill the text fields (demo screenshots and tests).
    pub fn fill(
        &mut self,
        title: &str,
        what: &str,
        steps: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.title
            .update(cx, |i, cx| i.set_value(title.to_owned(), window, cx));
        self.what
            .update(cx, |i, cx| i.set_value(what.to_owned(), window, cx));
        self.steps
            .update(cx, |i, cx| i.set_value(steps.to_owned(), window, cx));
        cx.notify();
    }

    /// Show or hide the diagnostics preview.
    pub fn set_preview_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.preview_open = open;
        cx.notify();
    }

    /// Include diagnostics or not.
    pub fn set_include(&mut self, on: bool, cx: &mut Context<Self>) {
        self.include = on;
        cx.notify();
    }

    /// Exactly the diagnostics text that will be shared (empty when excluded).
    pub fn preview_text(&self) -> String {
        if self.include {
            self.diag.to_text()
        } else {
            String::new()
        }
    }

    /// The draft as it will be shared: typed text scrubbed, diagnostics if included.
    pub fn draft(&self, cx: &gpui::App) -> Draft {
        let mut d = Draft {
            kind: self.kind,
            title: self.title.read(cx).value().to_string(),
            what: self.what.read(cx).value().to_string(),
            steps: self.steps.read(cx).value().to_string(),
            component: Some("Desktop app".into()),
            diagnostics: self.include.then(|| self.diag.clone()),
        };
        d.scrub_with(rigel_diag::scrub::process());
        d
    }

    fn handled(&mut self) {
        if let Some(p) = self.crash_path.take() {
            let _ = rigel_diag::crash::mark_handled(&p);
        }
    }

    /// "Open on GitHub": copy what did not fit, then open the prefilled form.
    pub fn open_on_github(&mut self, cx: &mut Context<Self>) {
        let link = issue::link(&self.draft(cx));
        let mut msg =
            String::from("Opened the issue form in your browser. Review it, then submit.");
        if let Some(text) = &link.clipboard {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            msg = if link.truncated {
                "The report was long: it is on your clipboard. Paste it into the issue form.".into()
            } else {
                issue::CLIPBOARD_NOTE.into()
            };
        }
        if opens_browser() {
            cx.open_url(&link.url);
        }
        self.last_url = Some(link.url);
        self.handled();
        cx.emit(ReportEvent::Done(msg));
    }

    /// "Copy report": the whole report as markdown.
    pub fn copy_report(&mut self, cx: &mut Context<Self>) {
        let md = self.draft(cx).markdown();
        cx.write_to_clipboard(ClipboardItem::new_string(md));
        self.handled();
        self.note = Some("Report copied as Markdown.".into());
        cx.notify();
    }

    fn heading(&self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self.kind {
            Kind::Bug => (
                "Report a problem",
                "bug",
                "What happened?",
                "Steps to reproduce (optional)",
            ),
            Kind::Feature => (
                "Request a feature",
                "wand-sparkles",
                "What are you trying to do?",
                "How would you like it to work? (optional)",
            ),
        }
    }
}

fn label(text: &str, p: Palette) -> gpui::Div {
    div()
        .text_size(s(font::S))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.c(p.muted))
        .child(SharedString::from(text.to_owned()))
}

fn well(p: Palette) -> gpui::Div {
    div()
        .w_full()
        .px(s(8.))
        .py(s(4.))
        .rounded(s(radius::M))
        .border_1()
        .border_color(p.c(p.border))
        .bg(p.c(p.bg))
}

impl Render for ReportSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let (heading, glyph, what_label, steps_label) = self.heading();
        let crash_strip =
            self.diag.crash.as_ref().map(|c| {
                div()
                    .flex()
                    .items_start()
                    .gap(s(8.))
                    .p(s(10.))
                    .rounded(s(radius::M))
                    .bg(p.c(p.warn).opacity(0.12))
                    .border_1()
                    .border_color(p.c(p.warn).opacity(0.5))
                    .child(icon("triangle-alert", 15.0, p.c(p.warn)))
                    .child(div().flex_1().min_w_0().text_size(s(font::S)).child(
                        SharedString::from(format!(
                            "Rigel closed unexpectedly on {}: {}",
                            c.time.replace('T', " ").trim_end_matches('Z'),
                            c.message
                        )),
                    ))
            });

        let preview_lines: Vec<String> = self.preview_text().lines().map(str::to_owned).collect();
        let include = self.include;
        let open = self.preview_open && include;
        let toggle = crate::qa::idiv("report-preview-toggle")
            .flex()
            .flex_none()
            .items_center()
            .gap(s(4.))
            .cursor_pointer()
            .text_size(s(font::S))
            .text_color(if include { p.c(p.accent) } else { p.c(p.faint) })
            .when(include, |d| {
                d.on_click(cx.listener(|t, _, _, cx| {
                    t.preview_open = !t.preview_open;
                    cx.notify();
                }))
            })
            .child(icon(
                if open {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                13.0,
                if include { p.c(p.accent) } else { p.c(p.faint) },
            ))
            .child(if open {
                "Hide preview"
            } else {
                "Preview what's sent"
            });
        let preview = open.then(|| {
            div()
                .flex()
                .flex_col()
                .gap(s(6.))
                .child(
                    crate::qa::idiv("report-preview")
                        .max_h(s(190.))
                        .overflow_y_scroll()
                        .p(s(10.))
                        .rounded(s(radius::M))
                        .border_1()
                        .border_color(p.c(p.border))
                        .bg(p.c(p.bg))
                        .font_family(font::MONO)
                        .text_size(s(font::XS + 0.5))
                        .text_color(p.c(p.muted))
                        .children(
                            preview_lines
                                .into_iter()
                                .map(|l| div().min_h(s(14.)).child(SharedString::from(l))),
                        ),
                )
                .child(
                    div()
                        .text_size(s(font::XS + 0.5))
                        .text_color(p.c(p.faint))
                        .child(
                            "Read-only. Tokens, keys, URL query strings, credential headers, \
                             environment values and your home folder are masked. Collections, \
                             request bodies and environment values are never included.",
                        ),
                )
        });

        let body = div()
            .flex()
            .flex_col()
            .gap(s(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .child(icon(glyph, 18.0, p.c(p.accent)))
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(heading),
                    ),
            )
            .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                "This opens a prefilled issue on GitHub in your browser. Nothing is sent \
                         until you review it and click Submit there.",
            ))
            .children(crash_strip)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(4.))
                    .child(label("Title", p))
                    .child(
                        well(p).child(Input::new(&self.title).appearance(false).bordered(false)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(4.))
                    .child(label(what_label, p))
                    .child(
                        well(p).h(s(96.)).child(
                            Input::new(&self.what)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false)
                                .h_full(),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(s(4.))
                    .child(label(steps_label, p))
                    .child(
                        well(p).h(s(76.)).child(
                            Input::new(&self.steps)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false)
                                .h_full(),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .child(
                        switch("report-include", include, p)
                            .on_click(cx.listener(|t, _, _, cx| t.set_include(!t.include, cx))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().text_size(s(font::M)).child("Include diagnostics"))
                            .child(
                                div()
                                    .text_size(s(font::XS + 0.5))
                                    .text_color(p.c(p.faint))
                                    .child(
                                        "Version, OS, install type, UI state, last error and \
                                         recent log lines — scrubbed.",
                                    ),
                            ),
                    )
                    .child(toggle),
            )
            .children(preview)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .pt(s(4.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(s(font::S))
                            .text_color(p.c(p.ok))
                            .children(self.note.clone()),
                    )
                    .child(
                        button(
                            "report-cancel",
                            "Cancel",
                            None,
                            BtnKind::Ghost,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ReportEvent::Close))),
                    )
                    .child(
                        button(
                            "report-copy",
                            "Copy report",
                            Some("copy"),
                            BtnKind::Secondary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| t.copy_report(cx))),
                    )
                    .child(
                        button(
                            "report-open",
                            "Open on GitHub",
                            Some("external-link"),
                            BtnKind::Primary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|t, _, _, cx| t.open_on_github(cx))),
                    ),
            );

        gpui_component::layer::deferred(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::black().opacity(0.35))
                .occlude()
                .child(
                    crate::qa::idiv("report-sheet")
                        .w(s(620.))
                        .max_h(s(720.))
                        .overflow_y_scroll()
                        .p(s(20.))
                        .rounded(s(radius::L))
                        .bg(p.c(p.panel))
                        .border_1()
                        .border_color(p.c(p.border))
                        .shadow_lg()
                        .text_color(p.c(p.text))
                        .child(body),
                ),
        )
        .with_priority(80)
    }
}

// ---------------------------------------------------------------------------
// AppView hooks
// ---------------------------------------------------------------------------

impl AppView {
    /// A scrubbed snapshot of what a report may include (never collection
    /// contents, request bodies or environment values).
    pub fn report_diagnostics(&self, crash: Option<CrashReport>) -> Diagnostics {
        let theme = match self.settings.theme {
            crate::model::ThemeMode::System => "system",
            crate::model::ThemeMode::Light => "light",
            crate::model::ThemeMode::Dark => "dark",
        };
        let density = match crate::theme::density() {
            crate::theme::Density::Compact => "compact",
            crate::theme::Density::Comfortable => "comfortable",
        };
        let screen = if self.ws.is_none() {
            "Welcome".to_owned()
        } else if let Some(t) = self.tools.open {
            format!("{t:?} window")
        } else if self.tabs.is_empty() {
            "Collection (no tabs)".to_owned()
        } else {
            format!("Request tab ({} open)", self.tabs.len())
        };
        let mut d = Diagnostics::system("rigel-desktop").with_log(&diag_dir());
        d.ui = Some(format!(
            "scale {:.2}, theme {theme}, density {density}, editor {}px",
            crate::theme::ui_scale(),
            self.settings.editor_px
        ));
        d.screen = Some(screen);
        d.last_error = rigel_diag::log::last_error();
        d.crash = crash;
        d.scrubbed(rigel_diag::scrub::process())
    }

    /// Open the report sheet (`crash`: prefill from the pending crash report).
    pub fn open_report(
        &mut self,
        kind: Kind,
        crash: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.palette = None;
        let (crash_path, crash_report) = match (crash, self.report.crash.clone()) {
            (true, Some((p, r))) => (Some(p), Some(r)),
            _ => (None, None),
        };
        if crash {
            self.report.banner_hidden = true;
        }
        let mut diag = self.report_diagnostics(crash_report);
        diag.exchange = self.report.pending_exchange.take();
        let sheet = cx.new(|cx| ReportSheet::new(kind, diag, crash_path.clone(), window, cx));
        self.report.sub = Some(cx.subscribe_in(
            &sheet,
            window,
            move |this: &mut Self, _, ev: &ReportEvent, window, cx| {
                if let ReportEvent::Done(msg) = ev {
                    if crash_path.is_some() {
                        this.report.crash = None;
                    }
                    this.toast(msg.clone(), cx);
                }
                this.close_report(cx);
                window.focus(&this.focus);
            },
        ));
        self.report.sheet = Some(sheet);
        cx.notify();
    }

    /// Close the report sheet; false when none was open.
    pub fn close_report(&mut self, cx: &mut Context<Self>) -> bool {
        self.report.sub = None;
        let was = self.report.sheet.take().is_some();
        if was {
            cx.notify();
        }
        was
    }

    /// "Dismiss" on the crash banner: never offer this crash again.
    pub fn dismiss_crash(&mut self, cx: &mut Context<Self>) {
        if let Some((p, _)) = self.report.crash.take() {
            let _ = rigel_diag::crash::mark_handled(&p);
        }
        cx.notify();
    }

    /// The report sheet and the crash banner, as overlays.
    pub fn render_report(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut v = Vec::new();
        if let Some(sheet) = self.report.sheet.clone() {
            v.push(sheet.into_any_element());
        } else if self.report.crash.is_some() && !self.report.banner_hidden {
            v.push(self.render_crash_banner(cx));
        }
        v
    }

    fn render_crash_banner(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        gpui_component::layer::deferred(
            div()
                .absolute()
                .top(s(46.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    crate::qa::idiv("crash-banner")
                        .flex()
                        .items_center()
                        .gap(s(10.))
                        .pl(s(12.))
                        .pr(s(6.))
                        .py(s(6.))
                        .rounded(s(radius::L))
                        .bg(p.c(p.panel))
                        .border_1()
                        .border_color(p.c(p.warn).opacity(0.6))
                        .shadow_lg()
                        .text_size(s(font::M))
                        .text_color(p.c(p.text))
                        .child(icon("triangle-alert", 15.0, p.c(p.warn)))
                        .child("Rigel closed unexpectedly last time. Report it?")
                        .child(
                            button(
                                "crash-report",
                                "Report",
                                Some("bug"),
                                BtnKind::Primary,
                                BtnSize::Sm,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.open_report(Kind::Bug, true, w, cx)
                            })),
                        )
                        .child(
                            button(
                                "crash-dismiss",
                                "Dismiss",
                                None,
                                BtnKind::Ghost,
                                BtnSize::Sm,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.dismiss_crash(cx))),
                        ),
                ),
        )
        .with_priority(85)
        .into_any_element()
    }

    /// Demo/screenshot runs only: `RIGEL_DEMO_REPORT=dialog|filled|feature`
    /// opens the sheet in that state (`crash` is set up in `main`).
    pub(crate) fn demo_report(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use std::sync::atomic::{AtomicBool, Ordering};
        static DONE: AtomicBool = AtomicBool::new(false);
        if !self.ephemeral || self.ws.is_none() {
            return;
        }
        let Ok(mode) = std::env::var("RIGEL_DEMO_REPORT") else {
            return;
        };
        if DONE.swap(true, Ordering::Relaxed) {
            return;
        }
        match mode.as_str() {
            "dialog" => self.open_report(Kind::Bug, false, window, cx),
            "feature" => self.open_report(Kind::Feature, false, window, cx),
            "filled" => {
                rigel_diag::log::error(
                    "Cannot send: https://api.example.com/v1/users?api_key=abc123 returned \
                     connection refused (Authorization: Bearer eyJhbGciOi.sig)",
                );
                self.open_report(Kind::Bug, false, window, cx);
                if let Some(s) = self.report.sheet.clone() {
                    s.update(cx, |s, cx| {
                        s.fill(
                            "Send hangs when the server closes the connection",
                            "I sent GET /users to a local server that drops the connection. \
                             The spinner never stops and Cancel does nothing.",
                            "1. Start a server that closes connections\n2. Send any request\n3. Wait",
                            window,
                            cx,
                        );
                        s.set_preview_open(true, cx);
                    });
                }
            }
            _ => {}
        }
    }
}

/// Write a sample crash report and log lines into `dir` (`RIGEL_DEMO_REPORT=crash`).
pub fn seed_demo_crash(dir: &std::path::Path) {
    rigel_diag::log::init(dir);
    rigel_diag::log::warn("Revalidate took 2.4 s for 1,204 requests");
    let r = rigel_diag::crash::report(
        "rigel-desktop",
        "index out of bounds: the len is 3 but the index is 7",
        Some("apps/rigel-desktop/src/tabbar.rs:212:31".into()),
        Some("main"),
        Some(
            "   0: std::panicking::begin_panic_handler\n   1: core::panicking::panic_bounds_check\n   2: rigel_desktop::tabbar::<impl rigel_desktop::app::AppView>::render_tabs\n   3: gpui::window::Window::draw"
                .into(),
        ),
    );
    let _ = rigel_diag::crash::write(&rigel_diag::crash_dir(dir), &r);
}
