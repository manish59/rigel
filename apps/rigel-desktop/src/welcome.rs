//! Welcome screen and the ways to get a collection open: folder picker,
//! clone from GitHub (`rigel-vcs`), Postman/cURL import (`rigel-import`),
//! recent workspaces.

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
    /// File → Open: choose a collection folder.
    pub fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open collection".into()),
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
        self.close_all_protos(cx);
        self.ws = None;
        self.welcome.scratch_saved = None;
        self.tabs.clear();
        self.rows.clear();
        cx.notify();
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
        let job = runtime().spawn_blocking(move || -> Result<PathBuf, String> {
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
            if let Some(c) = found.iter().find(|c| c.kind == CollectionKind::Rigel) {
                return Ok(d2.join(&c.path));
            }
            if let Some(c) = found.iter().find(|c| c.kind == CollectionKind::Postman) {
                let text = std::fs::read_to_string(d2.join(&c.path)).map_err(|e| e.to_string())?;
                return import_into_workspace(&text, Some("postman"));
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
                    Ok(root) => this.open_workspace(root, window, cx),
                    Err(e) => this.open_failed(dest, e, window, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Import a Postman collection JSON file.
    pub fn import_postman_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import Postman collection".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let Ok(gen_) =
                this.update_in(cx, |this, window, cx| this.begin_busy(&path, window, cx))
            else {
                return;
            };
            let p2 = path.clone();
            let job = runtime().spawn_blocking(move || {
                let text = std::fs::read_to_string(&p2).map_err(|e| e.to_string())?;
                import_into_workspace(&text, Some("postman"))
            });
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| {
                if this.open_gen() != gen_ {
                    return; // cancelled
                }
                match res {
                    Ok(root) => this.open_workspace(root, window, cx),
                    Err(e) => this.open_failed(path, format!("Import failed: {e}"), window, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// A file or folder dropped on the window: open a folder as a collection,
    /// import a file (format detected) into a fresh workspace.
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
            write_workspace(&imported).map(Some)
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| {
                if this.open_gen() != gen_ {
                    return; // cancelled
                }
                match res {
                    Ok(Some(root)) => this.open_workspace(root, window, cx),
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

    /// Import a cURL command from the clipboard.
    pub fn import_curl_clipboard(&mut self, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        if text.trim().is_empty() {
            self.welcome.message = Some("Clipboard has no text to import".into());
            self.toast("Clipboard is empty", cx);
            return;
        }
        let job = runtime().spawn_blocking(move || import_into_workspace(&text, Some("curl")));
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| match res {
                Ok(root) => {
                    this.toast("Imported cURL as a collection", cx);
                    // `open_workspace` needs a window; defer through the focus path.
                    this.pending_open = Some(root);
                    cx.notify();
                }
                Err(e) => {
                    this.welcome.message = Some(format!("Import failed: {e}"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Render the welcome screen.
    pub fn render_welcome(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let (scratch_title, scratch_sub) = if self.scratch_saved_count() > 0 {
            (
                "Resume scratch",
                "Your unsaved scratch requests, as you left them",
            )
        } else {
            ("Just start", "A blank request, no folder needed")
        };
        let action = |id: &'static str, title: &'static str, sub: &'static str| {
            let primary = id == "w-new" || id == "w-scratch";
            let ic = match id {
                "w-new" => "folder-plus",
                "w-template" => "layers",
                "w-scratch" => "file-plus",
                "w-open" => "folder-open",
                "w-postman" => "download",
                "w-curl" => "terminal",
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
        let recent = self.settings.recent.clone();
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
                    this.open_workspace(pp.clone(), window, cx)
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
        let has_recent = !self.settings.recent.is_empty();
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
                                    "New collection…",
                                    "Start from scratch — an empty collection",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.open_new_collection(window, cx),
                                )),
                            )
                            .child(action("w-scratch", scratch_title, scratch_sub).on_click(
                                cx.listener(|this, _, window, cx| this.just_start(window, cx)),
                            ))
                            .child(
                                action(
                                    "w-template",
                                    "Start from a template…",
                                    "API checks, auth, CRUD, contract, load, mock…",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.open_new_collection_from_template(window, cx)
                                    },
                                )),
                            )
                            .child(
                                action(
                                    "w-open",
                                    "Open folder…",
                                    "Open a Rigel collection directory",
                                )
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.pick_folder(window, cx)),
                                ),
                            )
                            .child(
                                action(
                                    "w-postman",
                                    "Import Postman…",
                                    "Convert a Postman collection file",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| this.import_postman_file(window, cx),
                                )),
                            )
                            .child(
                                action(
                                    "w-curl",
                                    "Import cURL",
                                    "From the clipboard, as a new collection",
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.import_curl_clipboard(cx)),
                                ),
                            )
                            .child(
                                action(
                                    "w-import",
                                    "Import OpenAPI, HAR…",
                                    "Paste or choose a spec, HAR or other format",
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
                            .child(label("Clone from GitHub", p))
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
                                .child(label("Recent", p))
                                .child(div().flex().flex_col().children(recent_rows)),
                        )
                    })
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
                            .child("to open a folder."),
                    ),
            )
            .child(div().flex_1().min_h(s(24.)))
            .into_any_element()
    }
}

/// Import `text` and write it to a fresh workspace folder. Returns its root.
fn import_into_workspace(text: &str, format: Option<&str>) -> Result<PathBuf, String> {
    let imported = rigel_import::import(text, format).map_err(|e| e.to_string())?;
    write_workspace(&imported)
}

/// Write an imported collection to a fresh folder under the collections folder
/// (`~/Documents/Rigel`, where new collections go too). Returns its root.
fn write_workspace(imported: &rigel_import::Imported) -> Result<PathBuf, String> {
    write_workspace_in(&crate::paths::collections_dir(), imported)
}

/// Write an imported collection to a fresh folder under `base`, never reusing one
/// (`shop`, then `shop-2`…). Returns its root.
fn write_workspace_in(base: &Path, imported: &rigel_import::Imported) -> Result<PathBuf, String> {
    let name = imported.collection.meta.name.clone();
    let slug = rigel_model::fs::slugify(&name);
    let mut dest = base.join(&slug);
    let mut n = 2;
    while dest.exists() {
        dest = base.join(format!("{slug}-{n}"));
        n += 1;
    }
    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    // Outside a project the folder becomes one (ADR 0030).
    rigel_model::project::save_collection_in_project(&dest, &imported.collection)
        .map_err(|e| e.to_string())?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_get_a_fresh_folder_under_the_base() {
        let base = tempfile::tempdir().unwrap();
        let imp = rigel_import::import("curl https://x.test/a", Some("curl")).unwrap();
        let a = write_workspace_in(base.path(), &imp).unwrap();
        let b = write_workspace_in(base.path(), &imp).unwrap();
        assert!(a.starts_with(base.path()) && b.starts_with(base.path()));
        assert_ne!(a, b, "a second import never reuses the first folder");
        assert!(a.join(rigel_model::fs::COLLECTION_FILE).is_file());
        // Without a base: the collections folder, as for new collections.
        let c = import_into_workspace("curl https://x.test/b", Some("curl")).unwrap();
        assert!(
            c.starts_with(crate::paths::collections_dir()),
            "{}",
            c.display()
        );
    }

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
