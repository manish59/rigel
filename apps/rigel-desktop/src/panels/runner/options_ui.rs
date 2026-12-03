//! Runner window sections: the extra options and the code-first tests list.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{Context, Div, Entity, FontWeight, Window, div};
use gpui_component::input::InputState;
use rigel_engine::runner::RunOptions;

use super::RunnerView;
use super::options::{self, REPORTERS};
use super::tests_mode::{self, TestEntry};
use crate::panels::request::scripts::side::field;
use crate::theme::{Palette, font, s};
use crate::ui::{BtnKind, BtnSize, button, icon_btn, label};
use crate::widgets::file_pick;

/// What the runner window is showing.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    /// The collection's requests.
    #[default]
    Collection,
    /// Code-first test files.
    Tests,
}

/// Start the capture servers for a run and hand scripts their service.
pub async fn start_capture(opts: &mut RunOptions) -> Result<rigel_capture::Capture, String> {
    let cap = rigel_capture::Capture::start(rigel_capture::CaptureOptions {
        smtp: Some(rigel_capture::DEFAULT_SMTP),
        http: Some(rigel_capture::DEFAULT_HTTP),
        allow_remote: false,
        ..Default::default()
    })
    .await
    .map_err(|e| format!("Cannot start the capture servers: {e:#}"))?;
    let id = rigel_capture::new_run_id();
    opts.capture = Some(cap.handler(Some(id.clone())) as Arc<dyn rigel_script::CaptureService>);
    opts.run_id = Some(id);
    Ok(cap)
}

impl RunnerView {
    fn input(
        window: &mut Window,
        cx: &mut Context<Self>,
        slot: &mut Option<Entity<InputState>>,
        hint: &'static str,
    ) -> Entity<InputState> {
        slot.get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx).placeholder(hint)))
            .clone()
    }

    /// Copy the typed seed and overrides into `options`.
    pub(super) fn sync_option_inputs(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = &self.seed_input {
            self.options.seed = i.read(cx).value().to_string();
        }
        if let Some(i) = &self.overrides_input {
            self.options.overrides = i.read(cx).value().to_string();
        }
    }

    fn pick_hook(&mut self, before: bool, cx: &mut Context<Self>) {
        let pick = file_pick::pick_files(cx, false, "Choose a script (.js or .py)");
        cx.spawn(async move |this, cx| {
            let Some(paths) = pick.await else { return };
            this.update(cx, |this, cx| {
                let p = paths.into_iter().next();
                if before {
                    this.options.before_all = p;
                } else {
                    this.options.after_all = p;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn stepper(
        &self,
        id: &'static str,
        value: String,
        p: Palette,
        cx: &mut Context<Self>,
        step: fn(&mut super::options::Options, i32),
    ) -> Div {
        div()
            .flex()
            .items_center()
            .gap(s(6.))
            .child(
                icon_btn((id, 0usize), "-", "Less", p).on_click(cx.listener(
                    move |this, _, _, cx| {
                        step(&mut this.options, -1);
                        cx.notify();
                    },
                )),
            )
            .child(
                div()
                    .min_w(s(48.))
                    .text_size(s(font::M))
                    .text_color(p.c(p.text))
                    .child(value),
            )
            .child(
                icon_btn((id, 1usize), "+", "More", p).on_click(cx.listener(
                    move |this, _, _, cx| {
                        step(&mut this.options, 1);
                        cx.notify();
                    },
                )),
            )
    }

    /// The extra options section.
    pub(super) fn options_panel(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut seed = self.seed_input.take();
        let seed_in = Self::input(window, cx, &mut seed, "random (the run reports its seed)");
        self.seed_input = seed;
        let mut ov = self.overrides_input.take();
        let ov_in = Self::input(window, cx, &mut ov, "token=abc, region=eu");
        self.overrides_input = ov;
        let row = |name: &str| {
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(Self::field(name, p))
        };
        let file_chip = |id: &'static str, path: &Option<PathBuf>, empty: &str| {
            Self::chip(
                id,
                path.as_ref()
                    .and_then(|f| f.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| empty.to_owned()),
                path.is_some(),
                p,
            )
        };
        let o = &self.options;
        let parallel = if o.parallel > 1 {
            o.parallel.to_string()
        } else {
            "off".to_owned()
        };
        let retries = o
            .retries
            .map_or("default".to_owned(), |r| r.to_string());
        let (cap, exp) = (o.capture, o.export_env);
        let reps = o.reporters.clone();
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .child(row("Seed").child(div().flex_1().child(field(p, &seed_in))))
            .child(row("Overrides").child(div().flex_1().child(field(p, &ov_in))))
            .child(row("Parallel").child(self.stepper(
                "opt-par",
                parallel,
                p,
                cx,
                |o, d| {
                    let v = (o.parallel as i32 + d).clamp(0, 32);
                    o.parallel = if v == 1 { if d > 0 { 2 } else { 0 } } else { v as usize };
                },
            )))
            .child(row("Retries").child(self.stepper(
                "opt-ret",
                retries,
                p,
                cx,
                |o, d| {
                    let v = o.retries.map_or(-1, i64::from) + i64::from(d);
                    o.retries = (v >= 0).then_some(v.min(10) as u32);
                },
            )))
            .child(
                row("Hooks")
                    .child(
                        file_chip("opt-before", &o.before_all, "Before all: none")
                            .on_click(cx.listener(|this, _, _, cx| this.pick_hook(true, cx))),
                    )
                    .children(o.before_all.is_some().then(|| {
                        icon_btn("opt-before-x", "x", "Remove", p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.options.before_all = None;
                                cx.notify();
                            },
                        ))
                    }))
                    .child(
                        file_chip("opt-after", &o.after_all, "After all: none")
                            .on_click(cx.listener(|this, _, _, cx| this.pick_hook(false, cx))),
                    )
                    .children(o.after_all.is_some().then(|| {
                        icon_btn("opt-after-x", "x", "Remove", p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.options.after_all = None;
                                cx.notify();
                            },
                        ))
                    })),
            )
            .child(
                row("Capture").child(
                    Self::chip("opt-capture", "Start mail, webhook and SMS capture", cap, p)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.options.capture = !this.options.capture;
                            cx.notify();
                        })),
                ),
            )
            .child(
                row("Reporters")
                    .children(REPORTERS.iter().map(|(key, name)| {
                        let on = reps.iter().any(|r| r == key);
                        let key = *key;
                        Self::chip(
                            match key {
                                "json" => "rep-json",
                                "junit" => "rep-junit",
                                _ => "rep-html",
                            },
                            *name,
                            on,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let r = &mut this.options.reporters;
                            match r.iter().position(|x| x == key) {
                                Some(i) => {
                                    r.remove(i);
                                }
                                None => r.push(key.to_owned()),
                            }
                            cx.notify();
                        }))
                    }))
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child("written next to the run record"),
                    ),
            )
            .child(
                row("Environment").child(
                    Self::chip("opt-export", "Export variables the run ended with", exp, p)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.options.export_env = !this.options.export_env;
                            cx.notify();
                        })),
                ),
            )
    }

    /// Mode switch: collection requests or code-first tests.
    pub(super) fn mode_switch(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mode = self.mode;
        div()
            .flex()
            .items_center()
            .gap(s(6.))
            .child(
                Self::chip("mode-coll", "Requests", mode == Mode::Collection, p).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.mode = Mode::Collection;
                        cx.notify();
                    }),
                ),
            )
            .child(
                Self::chip(
                    "mode-tests",
                    format!("Code tests ({})", self.tests.len()),
                    mode == Mode::Tests,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.mode = Mode::Tests;
                    this.scan_tests();
                    cx.notify();
                })),
            )
    }

    /// Look for `*.test.js` / `*_test.py` files again.
    pub(super) fn scan_tests(&mut self) {
        self.tests = tests_mode::discover(&self.base_dir);
    }

    /// The code-first tests section: file list with run buttons.
    pub(super) fn tests_panel(&mut self, p: Palette, cx: &mut Context<Self>) -> Div {
        let running = self.state.is_running();
        let rows = self.tests.iter().enumerate().map(|(i, t)| {
            let TestEntry { rel, python, .. } = t.clone();
            div()
                .id(("test-file", i))
                .flex()
                .items_center()
                .gap(s(8.))
                .h(s(28.))
                .px(s(8.))
                .rounded(s(6.))
                .text_size(s(font::S))
                .hover(move |h| h.bg(p.c(p.raised)))
                .child(
                    div()
                        .w(s(28.))
                        .flex_none()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(if python { "PY" } else { "JS" }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(p.c(p.text))
                        .child(rel),
                )
                .child(
                    Self::chip("test-run-one", "Run", false, p)
                        .when(running, |d| d.opacity(0.4))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.start_tests(Some(i), cx)
                        })),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .p(s(12.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(label("Code-first tests", p))
                    .child(div().flex_1())
                    .child(
                        Self::chip("tests-refresh", "Rescan", false, p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.scan_tests();
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        button(
                            "tests-run-all",
                            "Run all",
                            None,
                            BtnKind::Primary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .when(running || self.tests.is_empty(), |d| d.opacity(0.4))
                        .on_click(cx.listener(|this, _, _, cx| this.start_tests(None, cx))),
                    )
                    .children(running.then(|| {
                        Self::chip("tests-stop", "Stop", true, p)
                            .text_color(p.c(p.err))
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                    })),
            )
            .child(
                div()
                    .id("tests-list")
                    .flex()
                    .flex_col()
                    .max_h(s(180.))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .children(self.tests.is_empty().then(|| {
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .font_weight(FontWeight::NORMAL)
                    .child("No *.test.js or *_test.py files in this collection.")
            }))
    }

    /// Run one test file (`Some(index)`) or all of them.
    pub(super) fn start_tests(&mut self, which: Option<usize>, cx: &mut Context<Self>) {
        if self.state.is_running() {
            return;
        }
        let entries: Vec<&TestEntry> = match which {
            Some(i) => self.tests.get(i).into_iter().collect(),
            None => self.tests.iter().collect(),
        };
        if entries.is_empty() {
            return;
        }
        let (files, errors) = tests_mode::load(&entries);
        self.sync_option_inputs(cx);
        self.run_id += 1;
        let id = self.run_id;
        self.state.start(files.len());
        self.shown.clear();
        self.note = errors.first().cloned().map(Into::into);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<super::Msg>();
        let (ctx, mut crx) = tokio::sync::oneshot::channel::<()>();
        self.cancel = Some(ctx);
        let collection = self.collection.clone();
        let mut base = self.config.to_options(
            &collection,
            Vec::new(),
            &self.base_dir,
            self.allow_outside_files,
            self.trust,
        );
        if let Err(e) = self.options.apply(&mut base) {
            self.state.fail(e);
            self.cancel = None;
            cx.notify();
            return;
        }
        let capture = self.options.capture;
        let root = self.base_dir.clone();
        let n = files.len();
        crate::exec::runtime().spawn_blocking(move || {
            let _ = tx.send(super::Msg::Started(n));
            tokio::runtime::Handle::current().block_on(async move {
                let _cap = if capture {
                    match start_capture(&mut base).await {
                        Ok(c) => Some(c),
                        Err(e) => {
                            let _ = tx.send(super::Msg::Error(e));
                            return;
                        }
                    }
                } else {
                    None
                };
                let tx2 = tx.clone();
                let run = async {
                    let summary = rigel_engine::Runner::default()
                        .run_test_files(&collection, &files, &base, None, |r| {
                            let _ = tx2.send(super::Msg::Result(Box::new(r.clone())));
                        })
                        .await;
                    // Test runs land in the history like any other run.
                    let info = rigel_engine::run_store::RunInfo {
                        source: "desktop".into(),
                        ..Default::default()
                    };
                    let _ = rigel_engine::run_store::save_run(&root, &summary, &info);
                    let _ = tx.send(super::Msg::Done(Box::new(summary)));
                };
                tokio::select! {
                    () = run => {}
                    _ = &mut crx => {}
                }
            });
        });
        cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.recv().await {
                let alive = this
                    .update(cx, |this, cx| this.on_msg(id, msg, cx))
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }
}
