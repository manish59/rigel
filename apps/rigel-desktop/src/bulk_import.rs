//! Bulk import (ADR 0029, 0030): a Postman "Export data" dump (the extracted folder or a
//! dump file) or several collection files at once. The target folder becomes a project:
//! each collection its own folder under `collections/`, every environment in the
//! project's one shared `environments/` folder, globals and collection variables copied
//! into every environment. A preview comes first; after the import the project opens in
//! Project view and a toast says what was done with the environments and globals. The
//! logic is `rigel_import::postman_bulk` (shared with `rigel import <export> --into <dir>`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, IntoElement, PathPromptOptions, Window, div};
use gpui_component::layer::deferred;
use rigel_import::postman_bulk::{self, BulkPlan};

use crate::app::AppView;
use crate::exec::runtime;
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, kbd};

/// Preview rows shown at most (the counts cover everything).
const SHOW_ROWS: usize = 200;
/// Warnings shown at most.
const SHOW_WARNINGS: usize = 6;
/// Folder name for a new project made by an import.
const NEW_WORKSPACE: &str = "Postman project";

/// Where the dialog is.
pub enum BulkState {
    /// Reading and planning (background).
    Reading,
    /// The plan, ready to import.
    Preview(Arc<BulkPlan>),
    /// Writing the collections (background).
    Writing(Arc<BulkPlan>),
    /// Reading or writing failed.
    Failed(String),
}

/// The bulk-import dialog.
pub struct BulkDialog {
    /// What was dropped or chosen.
    pub paths: Vec<PathBuf>,
    /// The workspace folder the collections go into.
    pub into: PathBuf,
    /// `into` does not exist yet (a new workspace).
    pub into_is_new: bool,
    /// Current state.
    pub state: BulkState,
    generation: u64,
}

/// A new workspace folder under `parent` that does not exist yet.
pub fn new_workspace_dir(parent: &Path) -> PathBuf {
    postman_bulk::unique_dir(parent, NEW_WORKSPACE)
}

/// One line per collection for the preview: name, requests, environments.
pub fn preview_lines(plan: &BulkPlan) -> Vec<(String, usize, Vec<String>)> {
    plan.collections
        .iter()
        .map(|c| {
            (
                c.collection.meta.name.clone(),
                c.requests,
                c.environments.clone(),
            )
        })
        .collect()
}

/// What happens to the environments and globals: they all go to the project's one
/// shared `environments/` folder (ADR 0030), not to each collection.
pub fn summary_lines(plan: &BulkPlan) -> Vec<String> {
    let mut envs: Vec<&str> = Vec::new();
    for e in plan
        .collections
        .iter()
        .flat_map(|c| c.environments.iter())
        .chain(plan.shared_environments.iter())
    {
        if !envs.contains(&e.as_str()) {
            envs.push(e);
        }
    }
    let mut out = Vec::new();
    if !envs.is_empty() {
        out.push(format!(
            "Environment{} {} → the project's environments/ folder, shared by every folder",
            if envs.len() == 1 { "" } else { "s" },
            envs.join(", ")
        ));
    }
    if plan.globals > 0 {
        out.push(format!(
            "Globals ({} variable{}) → copied into every environment",
            plan.globals,
            if plan.globals == 1 { "" } else { "s" }
        ));
    }
    out
}

/// The toast after an import.
pub fn done_message(plan: &BulkPlan, into: &Path) -> String {
    let mut parts = vec![format!(
        "Imported {} folder{} ({} requests) into {}",
        plan.collections.len(),
        if plan.collections.len() == 1 { "" } else { "s" },
        plan.requests(),
        crate::open_ui::folder_name(into)
    )];
    parts.extend(summary_lines(plan));
    parts.join(". ")
}

impl AppView {
    /// Open the dialog for `paths` (a dump, an export folder, or several files).
    pub fn open_bulk_import(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (into, into_is_new) = match &self.wsh.view {
            // Into the open workspace.
            Some(v) if self.in_workspace() => (v.root.clone(), false),
            _ => (new_workspace_dir(&self.bulk_parent()), true),
        };
        let generation = self.wsh.bulk.as_ref().map_or(0, |b| b.generation) + 1;
        self.wsh.bulk = Some(BulkDialog {
            paths: paths.clone(),
            into,
            into_is_new,
            state: BulkState::Reading,
            generation,
        });
        let _ = window;
        let job = runtime().spawn_blocking(move || {
            postman_bulk::load(&paths)
                .map(postman_bulk::plan)
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                let Some(b) = this
                    .wsh
                    .bulk
                    .as_mut()
                    .filter(|b| b.generation == generation)
                else {
                    return;
                };
                b.state = match res {
                    Ok(plan) => BulkState::Preview(Arc::new(plan)),
                    Err(e) => BulkState::Failed(e),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Where a new workspace folder goes: the collections folder.
    fn bulk_parent(&self) -> PathBuf {
        // The one place imports go (the collections folder, as the Import dialog).
        crate::paths::collections_dir()
    }

    /// Close the dialog (Esc, Cancel). Returns whether it was open.
    pub fn close_bulk_import(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.wsh.bulk.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    /// Choose another workspace folder (OS dialog).
    fn bulk_pick_into(&mut self, cx: &mut Context<Self>) {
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
                this.update(cx, |this, cx| this.bulk_set_into(p, cx)).ok();
            }
        })
        .detach();
    }

    /// Import into `dir` (what "Change…" does with the picked folder).
    pub fn bulk_set_into(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if let Some(b) = &mut self.wsh.bulk {
            b.into_is_new = !dir.exists();
            b.into = dir;
            cx.notify();
        }
    }

    /// Write the collections, then open the workspace in Workspace view.
    pub fn bulk_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &mut self.wsh.bulk else { return };
        let BulkState::Preview(plan) = &b.state else {
            return;
        };
        let plan = plan.clone();
        b.state = BulkState::Writing(plan.clone());
        let generation = b.generation;
        let into = b.into.clone();
        let (p2, i2) = (plan.clone(), into.clone());
        let job = runtime().spawn_blocking(move || postman_bulk::write(&i2, &p2));
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| {
                if this.wsh.bulk.as_ref().map(|b| b.generation) != Some(generation) {
                    return;
                }
                match res {
                    Ok(_) => {
                        this.wsh.bulk = None;
                        let folder =
                            rigel_model::portable::canonicalize(&into).unwrap_or(into.clone());
                        this.bulk_open_workspace(folder, window, cx);
                        this.toast(done_message(&plan, &into), cx);
                    }
                    Err(e) => {
                        if let Some(b) = &mut this.wsh.bulk {
                            b.state = BulkState::Failed(format!("Import failed: {e}"));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Open the project `folder` (or refresh its tree when it is open).
    fn bulk_open_workspace(
        &mut self,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Into the open project: its tree picks up the new top-level folders.
        if self.wsh.view.as_ref().is_some_and(|v| v.root == folder) {
            self.ws_refresh_members(cx);
            return;
        }
        if !self.settings.projects.iter().any(|w| w.path == folder) {
            self.settings.projects.insert(
                0,
                crate::model::WorkspacePref {
                    path: folder.clone(),
                    ..Default::default()
                },
            );
        }
        self.save_settings();
        self.open_workspace_folder(folder, window, cx);
    }

    /// The dialog, as an overlay (`None` when closed).
    pub fn render_bulk_import(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let b = self.wsh.bulk.as_ref()?;
        let what = match b.paths.as_slice() {
            [one] => crate::open_ui::folder_name(one),
            more => format!("{} files", more.len()),
        };
        let into = b.into.display().to_string();
        let into_note = if b.into_is_new {
            "a new project folder"
        } else {
            "the project folder"
        };
        let (title, body, can_import): (String, AnyElement, bool) =
            match &b.state {
                BulkState::Reading => (
                    format!("Reading {what}…"),
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(crate::open_ui::spinner("bulk-spin", 16.0, p.c(p.accent)))
                        .child(
                            div()
                                .text_color(p.c(p.muted))
                                .child("Finding folders and environments"),
                        )
                        .into_any_element(),
                    false,
                ),
                BulkState::Failed(e) => (
                    format!("Cannot import {what}"),
                    crate::qa::idiv("bulk-error")
                        .flex()
                        .gap(s(8.))
                        .text_color(p.c(p.err))
                        .child(icon("triangle-alert", 16.0, p.c(p.err)))
                        .child(div().flex_1().min_w_0().child(e.clone()))
                        .into_any_element(),
                    false,
                ),
                BulkState::Preview(plan) | BulkState::Writing(plan) => {
                    let lines = preview_lines(plan);
                    let rows = lines.into_iter().take(SHOW_ROWS).enumerate().map(
                        |(i, (name, n, envs))| {
                            crate::qa::idiv(("bulk-row", i))
                                .flex()
                                .items_center()
                                .gap(s(8.))
                                .min_h(s(30.))
                                .px(s(8.))
                                .rounded(s(radius::M))
                                .hover(move |h| h.bg(p.c(p.raised)))
                                .child(icon("layers", 14.0, p.c(p.accent)))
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
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.c(p.text))
                                                .child(name),
                                        )
                                        .when(!envs.is_empty(), |d| {
                                            d.child(
                                                div()
                                                    .truncate()
                                                    .text_size(s(font::XS))
                                                    .text_color(p.c(p.faint))
                                                    .child(format!(
                                                        "Environments: {}",
                                                        envs.join(", ")
                                                    )),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(s(font::S))
                                        .text_color(p.c(p.muted))
                                        .child(format!(
                                            "{n} request{}",
                                            if n == 1 { "" } else { "s" }
                                        )),
                                )
                        },
                    );
                    let warnings: Vec<String> = plan
                        .warnings
                        .iter()
                        .cloned()
                        .chain(plan.collections.iter().flat_map(|c| {
                            c.warnings
                                .iter()
                                .map(move |w| format!("{}: {w}", c.collection.meta.name))
                        }))
                        .collect();
                    let more = warnings.len().saturating_sub(SHOW_WARNINGS);
                    let summary = summary_lines(plan);
                    (
                        format!(
                            "Import {} folder{} ({} requests)",
                            plan.collections.len(),
                            if plan.collections.len() == 1 { "" } else { "s" },
                            plan.requests()
                        ),
                        div()
                            .flex()
                            .flex_col()
                            .gap(s(8.))
                            .child(
                                crate::qa::idiv("bulk-rows")
                                    .flex()
                                    .flex_col()
                                    .max_h(s(240.))
                                    .overflow_y_scroll()
                                    .children(rows),
                            )
                            .when(!summary.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(s(2.))
                                        .text_size(s(font::S))
                                        .text_color(p.c(p.muted))
                                        .children(summary.into_iter().map(|l| div().child(l))),
                                )
                            })
                            .when(!warnings.is_empty(), |d| {
                                d.child(
                                    crate::qa::idiv("bulk-warnings")
                                        .flex()
                                        .flex_col()
                                        .gap(s(2.))
                                        .text_size(s(font::S))
                                        .text_color(p.c(p.warn))
                                        .children(
                                            warnings
                                                .into_iter()
                                                .take(SHOW_WARNINGS)
                                                .map(|w| div().child(format!("Warning: {w}"))),
                                        )
                                        .when(more > 0, |d| d.child(format!("…and {more} more"))),
                                )
                            })
                            .into_any_element(),
                        matches!(b.state, BulkState::Preview(_)),
                    )
                }
            };
        let writing = matches!(b.state, BulkState::Writing(_));
        let card = crate::qa::idiv("bulk-import")
            .flex()
            .flex_col()
            .gap(s(10.))
            .w(s(540.))
            .max_w_full()
            .max_h_full()
            .p(s(18.))
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .child(icon("import", 18.0, p.c(p.accent)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child(title),
                    ),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(format!(
                        "From {what}. Each one gets its own folder in {into_note}; \
                         nothing is overwritten."
                    )),
            )
            .child(body)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .text_size(s(font::S))
                    .child(icon("folder", 14.0, p.c(p.faint)))
                    .child(
                        crate::qa::idiv("bulk-into")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(p.c(p.muted))
                            .tooltip(crate::ui::tip(into.clone()))
                            .child(into),
                    )
                    .child(
                        button(
                            "bulk-change",
                            "Change…",
                            None,
                            BtnKind::Ghost,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.bulk_pick_into(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(s(8.))
                    .pt(s(4.))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .gap(s(6.))
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(kbd("Esc", p))
                            .child("cancels"),
                    )
                    .child(
                        button(
                            "bulk-cancel",
                            "Cancel",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_bulk_import(cx);
                        })),
                    )
                    .child(
                        button(
                            "bulk-import-go",
                            "Import",
                            Some("import"),
                            BtnKind::Primary,
                            BtnSize::Md,
                            writing,
                            p,
                        )
                        .when(!can_import, |d| d.opacity(0.5))
                        .on_click(cx.listener(|this, _, window, cx| this.bulk_commit(window, cx))),
                    ),
            );
        Some(
            deferred(
                crate::qa::idiv("bulk-overlay")
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .occlude()
                    .bg(gpui::black().opacity(0.35))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(s(16.))
                    .child(card),
            )
            .with_priority(56)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/rigel-import/tests/fixtures/postman-export")
    }

    #[test]
    fn preview_and_message() {
        let src = postman_bulk::load(&[fixture()]).unwrap();
        let plan = postman_bulk::plan(src);
        let lines = preview_lines(&plan);
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().any(|(n, r, _)| n == "Shop API" && *r == 3));
        let msg = done_message(&plan, Path::new("/x/ws"));
        assert!(
            msg.starts_with("Imported 3 folders (6 requests) into ws"),
            "{msg}"
        );
        assert!(
            msg.contains("the project's environments/ folder, shared by every folder")
                && !msg.contains("copied to every folder"),
            "{msg}"
        );
        assert!(msg.contains("Globals (1 variable)"), "{msg}");
    }

    #[test]
    fn new_workspace_folders_are_unique() {
        let t = tempfile::tempdir().unwrap();
        let a = new_workspace_dir(t.path());
        std::fs::create_dir_all(&a).unwrap();
        let b = new_workspace_dir(t.path());
        assert_ne!(a, b);
        assert!(b.ends_with("postman-project-2"));
    }
}
