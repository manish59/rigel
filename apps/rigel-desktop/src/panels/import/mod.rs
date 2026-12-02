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
use crate::ui::{label, pill};

pub mod logic;

use logic::{Loaded, Plan, Source};

/// What the dialog tells its host.
pub enum ImportEvent {
    /// A collection was written (or found) at this root: open it.
    Done(PathBuf),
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
    clone_dir: PathBuf,
    status: Option<String>,
    busy: bool,
    generation: u64,
    _sub: gpui::Subscription,
}

impl EventEmitter<ImportEvent> for ImportView {}

impl ImportView {
    /// Create the dialog. `target` is the folder new collections are written into.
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
            clone_dir,
            status: None,
            busy: false,
            generation: 0,
            _sub: sub,
        }
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.source = None;
        self.plan = None;
        self.existing = None;
        self.status = None;
        self.busy = false;
        cx.notify();
    }

    /// Resolve `source` off the UI thread and build the preview.
    pub fn set_source(&mut self, source: Source, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.source = Some(source.clone());
        self.plan = None;
        self.existing = None;
        self.busy = true;
        self.status = Some(match &source {
            Source::Github(u) => format!("Cloning {u}…"),
            _ => "Reading…".into(),
        });
        cx.notify();
        let clone_dir = self.clone_dir.clone();
        let job = runtime().spawn_blocking(move || {
            match logic::load(&source, &clone_dir)? {
                Loaded::Rigel(p) => Ok(Err(p)),
                Loaded::Text(t) => logic::plan(&t, None).map(Ok),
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
                    Ok(Err(root)) => {
                        this.status = Some("Already a Rigel collection: it will be opened".into());
                        this.existing = Some(root);
                    }
                    Err(e) => this.status = Some(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn drop_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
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
            multiple: false,
            prompt: Some("Import".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update(cx, |this, cx| this.drop_paths(&paths, cx)).ok();
            }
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

    /// Write the previewed collection and tell the host.
    pub fn commit(&mut self, cx: &mut Context<Self>) {
        if let Some(root) = self.existing.clone() {
            cx.emit(ImportEvent::Done(root));
            return;
        }
        let Some((c, _)) = self.plan.clone() else {
            return;
        };
        let target = self.target.clone();
        self.busy = true;
        cx.notify();
        let job = runtime().spawn_blocking(move || logic::write_collection(&target, &c));
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(root) => cx.emit(ImportEvent::Done(root)),
                    Err(e) => this.status = Some(format!("Import failed: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for ImportView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let btn = |id: &'static str, text: &'static str, primary: bool| {
            div()
                .id(id)
                .h(s(28.))
                .px(s(12.))
                .flex()
                .items_center()
                .rounded(s(radius::M))
                .cursor_pointer()
                .text_size(s(font::S))
                .border_1()
                .border_color(p.c(p.border))
                .when(primary, |d| {
                    d.bg(p.c(p.accent))
                        .text_color(p.c(p.bg))
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(!primary, |d| {
                    d.text_color(p.c(p.text))
                        .hover(move |h| h.bg(p.c(p.raised)))
                })
                .focus(move |st| st.border_color(p.c(p.accent)))
                .tab_index(0)
                .child(text)
        };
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
        div()
            .id("import-dialog")
            .flex()
            .flex_col()
            .gap(s(10.))
            .w(s(560.))
            .p(s(16.))
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .can_drop(|v, _, _| v.is::<ExternalPaths>())
            .on_drop(cx.listener(|this, e: &ExternalPaths, _, cx| this.drop_paths(e.paths(), cx)))
            .child(
                div()
                    .text_size(s(font::L))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child("Import"),
            )
            .child(label(
                "Paste, drop a file or folder, or enter a GitHub URL",
                p,
            ))
            .child(Input::new(&self.input))
            .child(
                div()
                    .flex()
                    .gap(s(8.))
                    .child(
                        btn("imp-file", "Choose file…", false)
                            .on_click(cx.listener(|this, _, _, cx| this.pick(false, cx))),
                    )
                    .child(
                        btn("imp-dir", "Choose folder…", false)
                            .on_click(cx.listener(|this, _, _, cx| this.pick(true, cx))),
                    ),
            )
            .children(self.status.clone().map(|m| {
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(m)
            }))
            .child(preview)
            .child(label("Target folder", p))
            .child(
                div()
                    .id("imp-target")
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .hover(move |h| h.text_color(p.c(p.text)))
                    .on_click(cx.listener(|this, _, _, cx| this.pick_target(cx)))
                    .child(friendly_path(&self.target)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(s(8.))
                    .child(
                        btn("imp-cancel", "Cancel", false)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ImportEvent::Close))),
                    )
                    .child(
                        btn("imp-go", "Import", true)
                            .when(!can_commit, |d| d.opacity(0.4))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if can_commit {
                                    this.commit(cx)
                                }
                            })),
                    ),
            )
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
