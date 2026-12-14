//! Welcome screen, project first (ADR 0033): New project…, Open project…, Clone from git…,
//! Import… (every format, into a project), Recent projects, and a small "Just try a
//! request" (scratch). Also the clone, drop and clipboard entry points.

use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, IntoElement, PathPromptOptions, Window, div};
use gpui_component::input::Input;
use rigel_vcs::{CloneOpts, CollectionKind};

use crate::app::AppView;
use crate::exec::runtime;
use crate::theme::{font, pal, radius, s};
use crate::ui::{kbd, label, mod_key};

fn data_dir() -> PathBuf {
    crate::paths::data_dir()
}

/// Last path segment of a repo URL, without `.git`.
pub fn repo_name(url: &str) -> String {
    let t = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let n = t.rsplit(['/', ':']).next().unwrap_or("repo");
    let slug = rigel_model::fs::slugify(n);
    if n.trim().is_empty() {
        "repo".into()
    } else {
        slug
    }
}

/// Collision-free clone directory: `<owner>-<repo>-<hash of the full URL>`, so
/// same-named repos (or forks on other hosts) never share a checkout.
pub fn clone_dir(url: &str) -> String {
    use std::hash::{Hash, Hasher};
    let t = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let mut parts = t.rsplit(['/', ':']);
    let _ = parts.next();
    let owner = rigel_model::fs::slugify(parts.next().unwrap_or(""));
    let owner = if owner.is_empty() {
        String::new()
    } else {
        format!("{owner}-")
    };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut h);
    format!("{owner}{}-{:08x}", repo_name(url), h.finish() as u32)
}

impl AppView {
    /// File → Open: choose a project folder (a folder that is not a project is offered to
    /// become one).
    pub fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open project".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update_in(cx, |this, window, cx| this.open_workspace(p, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Back to the welcome screen.
    pub fn close_workspace(&mut self, cx: &mut Context<Self>) {
        self.flush_session(cx);
        self.forget_secrets();
        self.close_all_protos(cx);
        // Close idle pooled database connections of the project being closed.
        crate::exec::evict_hubs();
        cx.set_global(crate::panels::request::body::graphql::ActiveWorkspace::default());
        self.ws = None;
        self.tools.conns.update(cx, |c, cx| c.close(cx));
        self.welcome.scratch_saved = None;
        self.tabs.clear();
        self.autosave_forget_all();
        self.disk.clear_seen();
        self.rows.clear();
        cx.notify();
    }

    /// Drop the decrypted secrets cached in memory for the open project (on close or switch).
    pub(crate) fn forget_secrets(&self) {
        if let Some(ws) = &self.ws {
            let (store, scope) = crate::panels::env::secrets::store_for(&ws.root);
            store.invalidate(&scope);
        }
    }

    /// Clone the repo typed into the welcome input and open its collection.
    pub fn clone_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.clone_input.read(cx).value().trim().to_owned();
        if raw.is_empty() || self.welcome.busy {
            return;
        }
        let url = rigel_vcs::expand_repo_url(&raw);
        let dest = data_dir().join("workspaces").join(clone_dir(&url));
        self.welcome.busy = true;
        self.welcome.message = Some(format!("Cloning {url}…"));
        let gen_ = self.begin_busy(&dest, window, cx);
        let d2 = dest.clone();
        let job = runtime().spawn_blocking(move || -> Result<Cloned, String> {
            if !d2.join(".git").exists() {
                std::fs::create_dir_all(d2.parent().unwrap_or(Path::new(".")))
                    .map_err(|e| e.to_string())?;
                rigel_vcs::clone(
                    &url,
                    &d2,
                    &CloneOpts {
                        branch: None,
                        depth: Some(1),
                    },
                )
                .map_err(|e| e.to_string())?;
            }
            let found = rigel_vcs::discover(&d2).map_err(|e| e.to_string())?;
            // A Rigel project (or collection): open the repository, which is the project.
            if d2.join(rigel_model::project::PROJECT_FILE).is_file() {
                return Ok(Cloned::Open(d2));
            }
            if let Some(c) = found.iter().find(|c| c.kind == CollectionKind::Rigel) {
                return Ok(Cloned::Open(d2.join(&c.path)));
            }
            if let Some(c) = found.iter().find(|c| c.kind == CollectionKind::Postman) {
                let text = std::fs::read_to_string(d2.join(&c.path)).map_err(|e| e.to_string())?;
                let imported =
                    rigel_import::import(&text, Some("postman")).map_err(|e| e.to_string())?;
                return Ok(Cloned::Import(Box::new(imported.collection)));
            }
            Err("No Rigel or Postman collection found in that repository".into())
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| {
                this.welcome.busy = false;
                this.welcome.message = None;
                if this.open_gen() != gen_ {
                    cx.notify();
                    return; // cancelled
                }
                match res {
                    Ok(Cloned::Open(root)) => this.open_workspace(root, window, cx),
                    Ok(Cloned::Import(c)) => {
                        this.dismiss_opening(window, cx);
                        this.land_import(*c, window, cx);
                    }
                    Err(e) => this.open_failed(dest, e, window, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// A file or folder dropped on the window: open a folder (a folder that is not a project
    /// is offered to become one), import a file (format detected) into a project (the open
    /// one, else the import dialog asks which).
    pub fn import_dropped(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = paths.first().cloned() else {
            return;
        };
        // Several files, or a Postman export folder: the bulk import (ADR 0029).
        if paths.len() > 1 || (path.is_dir() && rigel_import::postman_bulk::is_bulk_dir(&path)) {
            self.open_bulk_import(paths.to_vec(), window, cx);
            return;
        }
        // A folder opens as a collection, unless it is a Bruno collection to import.
        if path.is_dir()
            && (path.join(rigel_model::fs::COLLECTION_FILE).is_file()
                || !path.join("bruno.json").is_file())
        {
            self.open_workspace(path, window, cx);
            return;
        }
        let gen_ = self.begin_busy(&path, window, cx);
        let p2 = path.clone();
        let job = runtime().spawn_blocking(move || {
            let text = if p2.is_dir() {
                String::new()
            } else {
                crate::panels::import::logic::read_text_file(&p2)?
            };
            if rigel_import::postman_bulk::is_dump(&text) {
                return Ok(None); // a Postman data dump: the bulk import
            }
            // From the path: relative OpenAPI `$ref`s and WSDL imports resolve.
            let imported =
                rigel_import::import_path(&p2, &text, None).map_err(|e| e.to_string())?;
            Ok(Some(imported.collection))
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| {
                if this.open_gen() != gen_ {
                    return; // cancelled
                }
                match res {
                    Ok(Some(c)) => {
                        this.dismiss_opening(window, cx);
                        this.land_import(c, window, cx);
                    }
                    Ok(None) => {
                        this.dismiss_opening(window, cx);
                        this.open_bulk_import(vec![path], window, cx);
                    }
                    Err(e) => this.open_failed(
                        path,
                        format!("Cannot import the dropped file: {e}"),
                        window,
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Import a cURL command from the clipboard into a project (the open one, else the
    /// import dialog asks which).
    pub fn import_curl_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        if text.trim().is_empty() {
            self.welcome.message = Some("Clipboard has no text to import".into());
            self.toast("Clipboard is empty", cx);
            return;
        }
        let job = runtime().spawn_blocking(move || {
            rigel_import::import(&text, Some("curl"))
                .map(|i| i.collection)
                .map_err(|e| e.to_string())
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| match res {
                Ok(c) => this.land_import(c, window, cx),
                Err(e) => {
                    let msg = format!("Import failed: {e}");
                    this.welcome.message = Some(msg.clone());
                    this.toast(msg, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Render the welcome screen.
    pub fn render_welcome(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let scratch_title = if self.scratch_saved_count() > 0 {
            "Resume your scratch requests"
        } else {
            "Just try a request"
        };
        let action = |id: &'static str, title: &'static str, sub: &'static str| {
            let primary = id == "w-new";
            let ic = match id {
                "w-new" => "folder-plus",
                "w-open" => "folder-open",
                "w-git" => "git-branch",
                _ => "import",
            };
            crate::qa::idiv(id)
                .flex()
                .flex_col()
                .gap(s(2.))
                .w(s(265.))
                .h(s(84.))
                .px(s(14.))
                .py(s(12.))
                .rounded(s(radius::L))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(if primary { p.accent } else { p.border }))
                .cursor_pointer()
                .hover(move |h| h.border_color(p.c(p.accent)).bg(p.c(p.raised)))
                .focus(move |h| h.border_color(p.c(p.accent)))
                .tab_index(0)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .text_size(s(font::M))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.text))
                        .child(crate::ui::icon(ic, 16.0, p.c(p.accent)))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(sub),
                )
        };
        let version_line = crate::about::welcome_version(p, cx);
        let recent = self.settings.recent_projects.clone();
        let recent_rows = recent.into_iter().enumerate().map(|(i, path)| {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let full = path.display().to_string();
            let pp = path.clone();
            crate::qa::idiv(("recent", i))
                .flex()
                .items_center()
                .gap(s(10.))
                .h(s(32.))
                .px(s(10.))
                .rounded(s(radius::M))
                .cursor_pointer()
                .hover(move |h| h.bg(p.c(p.raised)))
                .focus(move |h| h.bg(p.c(p.raised)))
                .tab_index(0)
                .tooltip(crate::ui::tip(full.clone()))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_workspace_folder(pp.clone(), window, cx)
                }))
                .child(
                    div()
                        .text_size(s(font::M))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.c(p.text))
                        .child(name),
                )
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child(full),
                )
        });
        let has_recent = !self.settings.recent_projects.is_empty();
        // Scrolls when the window is short; the column narrows (cards wrap to
        // one per row, the tagline wraps) when it is narrow. Nothing shrinks.
        crate::qa::idiv("welcome-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .bg(p.c(p.bg))
            .child(div().flex_1().min_h(s(24.)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(s(22.))
                    // A fixed width (capped by the window) rather than `w_full().max_w(..)`:
                    // the page height is then measured with the cards at their real two per
                    // row, so the scroll range reaches the Recent list (QA A1.6).
                    .w(s(582.))
                    .max_w_full()
                    .mx_auto()
                    .px(s(16.))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(s(14.))
                            .child(
                                div()
                                    .flex_none()
                                    .size(s(46.))
                                    .rounded(s(12.))
                                    .bg(p.c(p.accent))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(crate::ui::icon("star", 26.0, p.c(p.on_accent))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(s(26.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(p.c(p.text))
                                            .child("Rigel"),
                                    )
                                    .child(
                                        div()
                                            .text_size(s(font::M))
                                            .text_color(p.c(p.muted))
                                            .child("Fast, open-source end-to-end API testing."),
                                    )
                                    .child(version_line),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .flex_wrap()
                            .gap(s(10.))
                            .child(
                                action(
                                    "w-new",
                                    "New project…",
                                    "One app: environments, connections, folders",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.open_new_project(window, cx),
                                )),
                            )
                            .child(
                                action(
                                    "w-open",
                                    "Open project…",
                                    "A project folder (any folder can become one)",
                                )
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.pick_folder(window, cx)),
                                ),
                            )
                            .child(
                                action(
                                    "w-git",
                                    "Clone from git…",
                                    "A repository with a Rigel project or Postman file",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.clone_input.update(cx, |s, cx| s.focus(window, cx));
                                    },
                                )),
                            )
                            .child(
                                action(
                                    "w-import",
                                    "Import…",
                                    "Postman, Insomnia, Bruno, OpenAPI, HAR, cURL…",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.toggle_tool(
                                            crate::panels::host::Tool::Import,
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(s(6.))
                            .child(label("Clone from git", p))
                            .child(
                                div()
                                    .flex()
                                    .gap(s(8.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .h(s(34.))
                                            .px(s(10.))
                                            .rounded(s(radius::M))
                                            .bg(p.c(p.panel))
                                            .border_1()
                                            .border_color(p.c(p.border))
                                            .child(
                                                Input::new(&self.clone_input)
                                                    .appearance(false)
                                                    .bordered(false)
                                                    .focus_bordered(false),
                                            ),
                                    )
                                    .child(
                                        crate::ui::button(
                                            "w-clone",
                                            "Clone",
                                            Some("git-branch"),
                                            crate::ui::BtnKind::Primary,
                                            crate::ui::BtnSize::Lg,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.clone_from_input(window, cx)
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .children(self.welcome.message.clone().map(|m| {
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.accent))
                            .child(m)
                    }))
                    .when(has_recent, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(s(4.))
                                .child(label("Recent projects", p))
                                .child(div().flex().flex_col().children(recent_rows)),
                        )
                    })
                    .child(
                        div().flex().flex_none().child(
                            crate::qa::idiv("w-scratch")
                                .flex()
                                .items_center()
                                .gap(s(6.))
                                .px(s(4.))
                                .rounded(s(radius::S))
                                .cursor_pointer()
                                .tab_index(0)
                                .text_size(s(font::S))
                                .text_color(p.c(p.accent))
                                .hover(|h| h.underline())
                                .focus(move |h| h.bg(p.c(p.raised)))
                                .tooltip(crate::ui::tip(
                                    "A blank request, no project needed. Save asks which \
                                     project it goes into.",
                                ))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.just_start(window, cx)),
                                )
                                .child(crate::ui::icon("file-plus", 13.0, p.c(p.accent)))
                                .child(scratch_title),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .flex_wrap()
                            .items_center()
                            .gap(s(6.))
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .child("Press")
                            .child(kbd(&format!("{}K", mod_key()), p))
                            .child("for the command palette, or")
                            .child(kbd(&format!("{}O", mod_key()), p))
                            .child("to open a project."),
                    ),
            )
            .child(div().flex_1().min_h(s(24.)))
            .into_any_element()
    }
}

/// What a clone found: a project or collection to open, or a Postman collection to import.
enum Cloned {
    /// Open this folder.
    Open(PathBuf),
    /// Import this collection into a project.
    Import(Box<rigel_model::Collection>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_dirs_do_not_collide() {
        let a = clone_dir("https://github.com/acme/api");
        let b = clone_dir("https://github.com/other/api");
        assert_ne!(a, b);
        assert!(a.starts_with("acme-api-"));
        assert_eq!(a, clone_dir("https://github.com/acme/api.git"));
    }

    #[test]
    fn repo_names() {
        assert_eq!(
            repo_name("https://github.com/acme/api-tests.git"),
            "api-tests"
        );
        assert_eq!(repo_name("git@github.com:acme/My Repo/"), "my-repo");
        assert_eq!(repo_name(""), "repo");
    }
}
