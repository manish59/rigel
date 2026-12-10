//! Import dialog: drop a file or folder, paste cURL/JSON, or give a GitHub
//! URL. Shows what will be created, then writes the collection to a target
//! folder. The host (an `AppView` sheet) subscribes to [`ImportEvent`].
//!
//! Logic lives in [`logic`] and is unit tested; this view is thin.

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{
    Context, Entity, EventEmitter, ExternalPaths, FontWeight, IntoElement, PathPromptOptions,
    Window, div,
};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_model::Collection;

use crate::exec::runtime;
use crate::theme::{font, pal, radius, s};
use crate::ui::pill;

pub mod logic;
pub mod qa_hooks;
#[cfg(test)]
mod tests;

use logic::{Loaded, Plan, Source};

/// What the dialog tells its host.
pub enum ImportEvent {
    /// A collection was written (or found) at this root: open it.
    Done(PathBuf),
    /// Pasted cURL requests were added to the open collection at these
    /// collection-relative paths: open them as tabs.
    Added(Vec<String>),
    /// Postman environments were added to the open collection at `root`: (imported name,
    /// saved name) each, and the collection's environments as they now are on disk.
    EnvsAdded {
        /// The collection the environments were added to.
        root: PathBuf,
        /// (imported name, saved name) per environment.
        added: Vec<(String, String)>,
        /// Every environment of the collection, reloaded.
        envs: Vec<rigel_model::Environment>,
    },
    /// A Postman export or several files: the bulk import takes over (ADR 0029).
    Bulk(Vec<PathBuf>),
    /// No project is open: the host asks which project the collection goes into (ADR 0033).
    NeedsProject(Box<Collection>),
    /// The user dismissed the dialog.
    Close,
}

/// The import dialog entity.
pub struct ImportView {
    input: Entity<InputState>,
    source: Option<Source>,
    plan: Option<(Collection, Plan)>,
    existing: Option<PathBuf>,
    target: PathBuf,
    /// The open collection (root, name): a pasted cURL command or a Postman environment
    /// is added to it instead of becoming a new collection.
    into: Option<(PathBuf, String)>,
    clone_dir: PathBuf,
    status: Option<String>,
    /// The status line is an error (shown in red with an icon).
    status_err: bool,
    /// Error-log entry of the error shown ("Details").
    status_entry: Option<u64>,
    /// Format forced by the user after auto-detection failed.
    format: Option<&'static str>,
    busy: bool,
    generation: u64,
    /// No project is open: a commit hands the collection to the host, which asks where it
    /// goes ([`ImportEvent::NeedsProject`]).
    ask_project: bool,
    _sub: gpui::Subscription,
}

impl EventEmitter<ImportEvent> for ImportView {}

impl ImportView {
    /// Create the dialog. `target` is the folder new collections are written into.
    /// Where new collections are written (tests).
    #[cfg(test)]
    pub fn target(&self) -> &std::path::Path {
        &self.target
    }

    pub fn new(target: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .rows(6)
                .placeholder("Paste a cURL command, Postman/OpenAPI/HAR JSON, or a GitHub URL")
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            |this: &mut Self, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    if text.trim().is_empty() {
                        this.reset(cx);
                    } else {
                        this.set_source(logic::classify_input(&text), cx);
                    }
                }
            },
        );
        let clone_dir = target.join(".clones");
        Self {
            input,
            source: None,
            plan: None,
            existing: None,
            target,
            into: None,
            clone_dir,
            status: None,
            status_err: false,
            status_entry: None,
            format: None,
            busy: false,
            generation: 0,
            ask_project: false,
            _sub: sub,
        }
    }

    /// No project is open: the host asks which project an imported collection goes into.
    pub fn asking_project(mut self) -> Self {
        self.ask_project = true;
        self
    }

    /// Add pasted cURL requests and Postman environments to this open collection (root,
    /// display name).
    pub fn with_open_collection(mut self, root: PathBuf, name: String) -> Self {
        self.into = Some((root, name));
        self
    }

    /// The collection a commit adds to: set when a collection is open and the input is a
    /// cURL command (requests) or a Postman environment, not a collection of its own.
    fn adds_to(&self) -> Option<&(PathBuf, String)> {
        let (_, plan) = self.plan.as_ref()?;
        matches!(plan.format.as_str(), "curl" | "postman-env").then_some(())?;
        self.into.as_ref()
    }

    /// The preview is a Postman environment (added as environments, not requests).
    fn is_env(&self) -> bool {
        self.plan
            .as_ref()
            .is_some_and(|(_, p)| p.format == "postman-env")
    }

    /// A cURL preview is ready to add to the open collection (tests).
    #[cfg(test)]
    pub(crate) fn can_add(&self) -> bool {
        !self.busy && self.adds_to().is_some()
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.source = None;
        self.plan = None;
        self.existing = None;
        self.status = None;
        self.status_err = false;
        self.busy = false;
        cx.notify();
    }

    /// Resolve `source` off the UI thread and build the preview.
    pub fn set_source(&mut self, source: Source, cx: &mut Context<Self>) {
        self.format = None;
        self.load_source(source, cx);
    }

    /// Re-read the current source as `format` (when auto-detection failed).
    fn retry_as(&mut self, format: &'static str, cx: &mut Context<Self>) {
        if let Some(src) = self.source.clone() {
            self.format = Some(format);
            self.load_source(src, cx);
        }
    }

    fn load_source(&mut self, source: Source, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.source = Some(source.clone());
        self.plan = None;
        self.existing = None;
        self.busy = true;
        self.status_err = false;
        self.status = Some(match &source {
            Source::Github(u) => format!("Cloning {u}…"),
            _ => "Reading…".into(),
        });
        cx.notify();
        let clone_dir = self.clone_dir.clone();
        let format = self.format;
        let job = runtime().spawn_blocking(move || {
            // A Postman export (many collections) goes to the bulk import (ADR 0029).
            if let Source::File(p) | Source::Dir(p) = &source
                && format.is_none()
                && rigel_import::postman_bulk::is_bulk_path(p)
            {
                return Ok(Err((p.clone(), true)));
            }
            match logic::load(&source, &clone_dir)? {
                Loaded::Rigel(p) => Ok(Err((p, false))),
                Loaded::Text(t) => logic::plan(&t, format).map(Ok),
                Loaded::Path(p, t) => logic::plan_path(&p, &t, format).map(Ok),
            }
            .map_err(|e: String| e)
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = false;
                match res {
                    Ok(Ok(plan)) => {
                        this.status = None;
                        this.plan = Some(plan);
                    }
                    Ok(Err((root, true))) => {
                        this.status = None;
                        cx.emit(ImportEvent::Bulk(vec![root]));
                    }
                    Ok(Err((root, false))) => {
                        this.status = Some("Already a Rigel collection: it will be opened".into());
                        this.existing = Some(root);
                    }
                    Err(e) => this.fail(e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn drop_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if paths.len() > 1 {
            // Several files at once: one collection each (ADR 0029).
            cx.emit(ImportEvent::Bulk(paths.to_vec()));
            return;
        }
        if let Some(p) = paths.first() {
            let src = if p.is_dir() {
                Source::Dir(p.clone())
            } else {
                Source::File(p.clone())
            };
            self.set_source(src, cx);
        }
    }

    fn pick(&mut self, dir: bool, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !dir,
            directories: dir,
            multiple: !dir,
            prompt: Some("Import".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update(cx, |this, cx| this.drop_paths(&paths, cx)).ok();
            }
        })
        .detach();
    }

    /// Write the pasted requests into the open collection `root`.
    fn add_to_open(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let Some((c, _)) = self.plan.as_ref() else {
            return;
        };
        let reqs: Vec<rigel_model::Request> = c
            .flatten()
            .into_iter()
            .map(|(_, r)| r.request.clone())
            .collect();
        self.busy = true;
        self.status_err = false;
        self.status = Some(format!("Adding {} request(s)…", reqs.len()));
        cx.notify();
        let job = runtime().spawn_blocking(move || crate::scratch::write_requests(&root, &reqs));
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(paths) => cx.emit(ImportEvent::Added(paths)),
                    Err(e) => {
                        let msg = format!("Import failed: {e}");
                        this.fail(msg, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Write the previewed Postman environments into the open collection `root`, never
    /// overwriting one that exists (a same-named one is saved as `<name>-2`).
    fn add_envs_to_open(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let Some((c, _)) = self.plan.as_ref() else {
            return;
        };
        let envs = c.environments.clone();
        self.busy = true;
        self.status_err = false;
        self.status = Some(format!("Adding {} environment(s)…", envs.len()));
        cx.notify();
        let r2 = root.clone();
        let job = runtime().spawn_blocking(move || {
            let added = logic::add_environments(&r2, &envs)?;
            Ok::<_, String>((added, logic::load_environments(&r2)))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok((added, envs)) => cx.emit(ImportEvent::EnvsAdded { root, added, envs }),
                    Err(e) => {
                        let msg = format!("Import failed: {e}");
                        this.fail(msg, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn pick_target(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Import into".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update(cx, |this, cx| {
                    this.target = p;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Show `msg` as the error line and record it in the app-wide error log.
    fn fail(&mut self, msg: String, cx: &mut Context<Self>) {
        self.status_entry = Some(crate::widgets::errors::record(
            cx,
            crate::widgets::errors::Source::Import,
            &msg,
            "",
        ));
        self.status_err = true;
        self.status = Some(msg);
    }

    /// Write the previewed collection and tell the host.
    pub fn commit(&mut self, cx: &mut Context<Self>) {
        if let Some(root) = self.existing.clone() {
            cx.emit(ImportEvent::Done(root));
            return;
        }
        if let Some((root, _)) = self.adds_to().cloned() {
            if self.is_env() {
                self.add_envs_to_open(root, cx);
            } else {
                self.add_to_open(root, cx);
            }
            return;
        }
        if self.ask_project {
            if let Some((c, _)) = self.plan.take() {
                cx.emit(ImportEvent::NeedsProject(Box::new(c)));
            }
            return;
        }
        let Some((c, _)) = self.plan.clone() else {
            return;
        };
        let target = self.target.clone();
        self.busy = true;
        self.status_err = false;
        self.status = Some(format!("Importing {} request(s)…", c.flatten().len()));
        cx.notify();
        let job = runtime().spawn_blocking(move || logic::write_collection(&target, &c));
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(root) => cx.emit(ImportEvent::Done(root)),
                    Err(e) => {
                        let msg = format!("Import failed: {e}");
                        this.fail(msg, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for ImportView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let can_commit = !self.busy && (self.plan.is_some() || self.existing.is_some());
        let preview = match &self.plan {
            Some((_, plan)) => {
                let rows = plan.rows.iter().enumerate().map(|(i, r)| {
                    div()
                        .id(("imp-row", i))
                        .pl(s(12. * r.depth as f32))
                        .text_size(s(font::S))
                        .text_color(if r.folder { p.c(p.text) } else { p.c(p.muted) })
                        .when(r.folder, |d| d.font_weight(FontWeight::MEDIUM))
                        .child(r.label.clone())
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(s(6.))
                    .child(
                        div()
                            .flex()
                            .gap(s(8.))
                            .child(pill(plan.format.clone(), p.c(p.accent)))
                            .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                                format!(
                                    "{} requests, {} folders, {} environments",
                                    plan.requests, plan.folders, plan.environments
                                ),
                            )),
                    )
                    .children(
                        plan.warnings
                            .iter()
                            .take(5)
                            .map(|w| {
                                div()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.warn))
                                    .child(format!("Warning: {w}"))
                            })
                            .collect::<Vec<_>>(),
                    )
                    .child(
                        div()
                            .id("imp-tree")
                            .max_h(s(220.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .children(rows),
                    )
                    .into_any_element()
            }
            None => div().into_any_element(),
        };
        use crate::ui::{BtnKind, BtnSize, button, icon};
        let accent = p.c(p.accent);
        let header = div()
            .flex()
            .items_center()
            .gap(s(12.))
            .child(
                div()
                    .size(s(36.))
                    .flex_none()
                    .rounded(s(radius::L))
                    .bg(accent.opacity(0.12))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("upload", 18.0, accent)),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(s(2.))
                    .child(
                        div()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child("Import"),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child("Postman, OpenAPI, HAR, Insomnia, cURL or a Rigel folder"),
                    ),
            )
            .child(
                crate::ui::icon_btn("imp-x", "@x", "Close (Esc)", p)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ImportEvent::Close))),
            );
        // The big, centered drop target: the main way in.
        let drop_zone = div()
            .id("imp-drop")
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(s(10.))
            .py(s(24.))
            .px(s(16.))
            .rounded(s(radius::L))
            .border_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.raised).opacity(0.5))
            .drag_over::<ExternalPaths>(move |st, _, _, _| {
                st.border_color(accent).bg(accent.opacity(0.08))
            })
            .child(
                div()
                    .size(s(48.))
                    .rounded_full()
                    .bg(p.c(p.panel))
                    .border_1()
                    .border_color(p.c(p.border))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("folder-open", 22.0, accent)),
            )
            .child(
                div()
                    .text_size(s(font::M))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.c(p.text))
                    .child("Drop a file or folder here"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        button(
                            "imp-file",
                            "Choose file…",
                            Some("file-text"),
                            BtnKind::Secondary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.pick(false, cx))),
                    )
                    .child(
                        button(
                            "imp-dir",
                            "Choose folder…",
                            Some("folder"),
                            BtnKind::Secondary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.pick(true, cx))),
                    ),
            );
        let or_paste = div()
            .flex()
            .items_center()
            .gap(s(10.))
            .child(div().flex_1().h(gpui::px(1.)).bg(p.c(p.border)))
            .child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child("OR PASTE"),
            )
            .child(div().flex_1().h(gpui::px(1.)).bg(p.c(p.border)));
        let adds_to = self.adds_to().map(|(_, n)| n.clone());
        let env_count = self.plan.as_ref().map_or(0, |(_, p)| p.environments);
        let target = div()
            .flex()
            .items_center()
            .gap(s(10.))
            .child(
                div()
                    .w(s(96.))
                    .flex_none()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(if adds_to.is_some() {
                        "Add to"
                    } else {
                        "Save to"
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .h(s(32.))
                    .px(s(10.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.border))
                    .child(icon("folder", 15.0, p.c(p.muted)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(s(font::S))
                            .text_color(p.c(p.text))
                            .child(match &adds_to {
                                Some(name) => format!("{name} (open collection)"),
                                None if self.ask_project => {
                                    "A project: you pick one, or create one, next".to_owned()
                                }
                                None => friendly_path(&self.target),
                            }),
                    ),
            )
            .when(adds_to.is_none() && !self.ask_project, |d| {
                d.child(
                    button(
                        "imp-target",
                        "Change…",
                        None,
                        BtnKind::Ghost,
                        BtnSize::Lg,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.pick_target(cx))),
                )
            });
        let footer = div()
            .flex()
            .items_center()
            .justify_center()
            .gap(s(10.))
            .pt(s(14.))
            .border_t_1()
            .border_color(p.c(p.border))
            .child(
                button(
                    "imp-cancel",
                    "Cancel",
                    None,
                    BtnKind::Secondary,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .min_w(s(110.))
                .h(s(38.))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(ImportEvent::Close))),
            )
            .child(
                button(
                    "imp-go",
                    match (&adds_to, self.is_env()) {
                        (Some(_), true) if env_count > 1 => "Add environments",
                        (Some(_), true) => "Add environment",
                        (Some(_), false) => "Add request",
                        (None, _) => "Import",
                    },
                    Some("upload"),
                    BtnKind::Primary,
                    BtnSize::Lg,
                    self.busy,
                    p,
                )
                .min_w(s(180.))
                .h(s(38.))
                .when(!can_commit, |d| d.opacity(0.45).cursor_default())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if can_commit {
                        this.commit(cx)
                    }
                })),
            );
        div()
            .id("import-dialog")
            .size_full()
            .flex()
            .flex_col()
            .gap(s(14.))
            .p(s(20.))
            .can_drop(|v, _, _| v.is::<ExternalPaths>())
            .on_drop(cx.listener(|this, e: &ExternalPaths, _, cx| this.drop_paths(e.paths(), cx)))
            .child(header)
            .child(drop_zone)
            .child(or_paste)
            .child(Input::new(&self.input))
            .children(self.status.clone().map(|m| {
                let err = self.status_err;
                let color = if err { p.c(p.err) } else { p.c(p.muted) };
                div()
                    .flex()
                    .flex_none()
                    .items_start()
                    .gap(s(8.))
                    .px(s(10.))
                    .py(s(8.))
                    .rounded(s(radius::M))
                    .when(err, |d| {
                        d.bg(p.c(p.err).opacity(0.08))
                            .border_1()
                            .border_color(p.c(p.err).opacity(0.35))
                    })
                    .child(crate::ui::icon(
                        if err {
                            "circle-alert"
                        } else if self.busy {
                            "loader-circle"
                        } else {
                            "info"
                        },
                        15.0,
                        color,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(s(font::S))
                            .text_color(color)
                            .map(|d| {
                                if err {
                                    // Selectable, so part of it can be copied.
                                    d.child(crate::widgets::errors::selectable(
                                        "imp-status-text",
                                        &m,
                                        window,
                                        cx,
                                    ))
                                } else {
                                    d.child(m.clone())
                                }
                            }),
                    )
                    .when(err, |d| {
                        d.child(crate::widgets::errors::copy_btn("imp-status-copy", m, p))
                            .when_some(self.status_entry, |d, id| {
                                d.child(crate::widgets::errors::details_link(
                                    "imp-status-details",
                                    id,
                                    p,
                                ))
                            })
                    })
            }))
            .children(self.retry_chips(cx))
            .child(preview)
            .child(target)
            .child(footer)
    }
}

impl ImportView {
    /// "Import as …" buttons when the format could not be detected.
    fn retry_chips(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let m = self.status.as_deref()?;
        if !self.status_err || !m.contains("unrecognized input format") {
            return None;
        }
        let p = pal(cx);
        const FORMATS: [(&str, &str); 5] = [
            ("postman", "Postman"),
            ("openapi", "OpenAPI"),
            ("insomnia", "Insomnia"),
            ("har", "HAR"),
            ("curl", "cURL"),
        ];
        let mut row = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(s(6.))
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Import as:"),
            );
        for (i, (id, label)) in FORMATS.into_iter().enumerate() {
            row = row.child(
                crate::ui::button(
                    ("imp-as", i),
                    label,
                    None,
                    crate::ui::BtnKind::Secondary,
                    crate::ui::BtnSize::Md,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.retry_as(id, cx))),
            );
        }
        Some(row.into_any_element())
    }
}

/// A path with the home folder shortened to `~`.
fn friendly_path(p: &std::path::Path) -> String {
    if let Some(home) = directories::UserDirs::new().map(|d| d.home_dir().to_owned())
        && let Ok(rest) = p.strip_prefix(&home)
    {
        return format!("~/{}", rest.display());
    }
    p.display().to_string()
}
