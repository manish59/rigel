//! "New collection": start empty, or from a template for one kind of testing.
//!
//! A small dialog asks for a name (default "My API"), what to start from (a
//! picker: Empty first, then the quick example and the starter templates of
//! [`rigel_workspace::scaffold::templates`]), a parent folder (default
//! `~/Documents/Rigel`) and whether to initialize git. The collection is written
//! by [`rigel_workspace::scaffold`] (the same code as `rigel new`), trusted (the
//! user made it) and opened: an empty one with a blank "Untitled" request tab
//! focused on the URL field, a template with its first request.

use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Entity, FontWeight, IntoElement, PathPromptOptions, Subscription, Window,
    div,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::layer::deferred;
use rigel_workspace::scaffold::{self, Template};

use crate::actions::Escape;
use crate::app::AppView;
use crate::exec::runtime;
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, kbd, label};

/// Name the dialog suggests.
pub const DEFAULT_NAME: &str = "My API";

/// Open "New collection" dialog.
pub struct Dialog {
    /// Collection name.
    pub name: Entity<InputState>,
    /// Folder the collection folder is created in.
    pub parent: PathBuf,
    /// Run `git init` and write `.gitattributes`.
    pub git: bool,
    /// Last error (shown under the fields).
    pub error: Option<String>,
    /// Creating on a background thread.
    pub busy: bool,
    /// Saving scratch requests: they move into the new collection.
    pub scratch: bool,
    /// What the collection starts with (always empty when saving scratch requests).
    pub template: Template,
    _sub: Subscription,
}

/// What [`create`] made.
#[derive(Debug)]
pub struct Created {
    /// Collection root.
    pub root: PathBuf,
    /// Set when git could not be initialized (the collection is still usable).
    pub warning: Option<String>,
    /// The first request of a template (collection-relative), to open first.
    pub first_request: Option<String>,
}

/// The name the dialog suggests for `t`: its display name for a starter template.
pub fn suggested_name(t: Template) -> &'static str {
    match t {
        Template::Starter(_) => t.name(),
        _ => DEFAULT_NAME,
    }
}

/// Default parent folder: `~/Documents/Rigel` (or the OS equivalent), the same place
/// imports go ([`crate::paths::collections_dir`]). Test builds use a throwaway folder.
pub fn default_parent() -> PathBuf {
    crate::paths::collections_dir()
}

/// Where "New collection" puts a collection: the open project's `collections/` folder
/// (it then shares the project's environments; ADR 0030), else the default folder.
pub fn parent_for(project: Option<&rigel_model::project::ProjectContext>) -> PathBuf {
    match project {
        Some(p) => p.project_root.join("collections"),
        None => default_parent(),
    }
}

/// Create a collection named `name` under `parent` from `template`, optionally as
/// a git repository, and trust it. Outside a project `<parent>/<name>` becomes a project
/// (`rigel-project.toml`, environment `local` selected) with the collection in its
/// `collections/` folder (ADR 0030).
pub fn create(parent: &Path, name: &str, git: bool, template: Template) -> Result<Created, String> {
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let root = scaffold::create_collection_in(parent, name, template).map_err(|e| e.to_string())?;
    let project_root = rigel_model::project::find_project(&root).unwrap_or_else(|| root.clone());
    let first_request = match template {
        Template::Empty => None,
        _ => rigel_workspace::load_collection_parallel(&root)
            .ok()
            .and_then(|c| c.flatten().first().map(|(_, r)| r.path.clone())),
    };
    let mut warning = None;
    if git {
        match rigel_vcs::init(&project_root) {
            Ok(_) => {
                if let Err(e) = scaffold::write_gitattributes(&project_root) {
                    warning = Some(format!("Could not write .gitattributes: {e}"));
                }
            }
            Err(e) => warning = Some(format!("Collection created, but git init failed: {e}")),
        }
    }
    crate::trust::WorkspaceTrust::trust_created(&root);
    if project_root != root {
        crate::trust::WorkspaceTrust::trust_created(&project_root);
    }
    Ok(Created {
        root,
        warning,
        first_request,
    })
}

impl AppView {
    /// Show the "New collection" dialog (welcome screen, File menu, palette).
    pub fn open_new_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_palette(window, cx);
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Collection name")
                .default_value(DEFAULT_NAME)
        });
        let sub = cx.subscribe_in(
            &name,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => this.create_new_collection(window, cx),
                InputEvent::Change => {
                    if let Some(d) = this.welcome.new_collection.as_mut() {
                        d.error = None;
                    }
                    cx.notify();
                }
                _ => {}
            },
        );
        name.update(cx, |s, cx| s.focus(window, cx));
        // Select the default name so typing replaces it.
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        window.on_next_frame(|window, cx| {
            window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        });
        let parent = parent_for(self.ws.as_ref().map(|w| &w.project));
        self.welcome.new_collection = Some(Dialog {
            name,
            parent,
            git: false,
            error: None,
            busy: false,
            scratch: false,
            template: Template::Empty,
            _sub: sub,
        });
        cx.notify();
    }

    /// "Start from a template…": the dialog with the first starter template picked.
    pub fn open_new_collection_from_template(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_new_collection(window, cx);
        if let Some(first) = scaffold::templates::STARTERS.first() {
            self.pick_new_collection_template(Template::Starter(first.id), window, cx);
        }
    }

    /// Pick what the new collection starts with. A name the user has not changed
    /// follows the template ("API checks", or "My API" for empty).
    pub fn pick_new_collection_template(
        &mut self,
        template: Template,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = self.welcome.new_collection.as_mut() else {
            return;
        };
        let before = suggested_name(d.template);
        d.template = template;
        d.error = None;
        let name = d.name.clone();
        if name.read(cx).value().trim() == before {
            name.update(cx, |s, cx| {
                s.set_value(suggested_name(template), window, cx)
            });
        }
        cx.notify();
    }

    /// Close the dialog without creating anything.
    pub fn close_new_collection(&mut self, cx: &mut Context<Self>) {
        self.welcome.new_collection = None;
        cx.notify();
    }

    /// Native folder picker for the parent folder.
    fn choose_new_collection_parent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update(cx, |this, cx| {
                    if let Some(d) = this.welcome.new_collection.as_mut() {
                        d.parent = p;
                        d.error = None;
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Create the collection the dialog describes and open it.
    pub fn create_new_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.welcome.new_collection.as_mut() else {
            return;
        };
        if d.busy {
            return;
        }
        let name = d.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            d.error = Some("Give the collection a name.".into());
            cx.notify();
            return;
        }
        let (parent, git) = (d.parent.clone(), d.git);
        // Scratch requests move into an empty collection, never into a template.
        let template = if d.scratch {
            Template::Empty
        } else {
            d.template
        };
        d.busy = true;
        d.error = None;
        cx.notify();
        let job = runtime().spawn_blocking(move || create(&parent, &name, git, template));
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| match res {
                Ok(Created {
                    root,
                    warning,
                    first_request,
                }) => {
                    if let Some(w) = warning {
                        this.toast(w, cx);
                    }
                    let root = rigel_model::portable::canonicalize(&root).unwrap_or(root);
                    if this
                        .welcome
                        .new_collection
                        .as_ref()
                        .is_some_and(|d| d.scratch)
                    {
                        this.move_scratch_into(root, window, cx);
                        return;
                    }
                    this.welcome.new_collection = None;
                    this.welcome.fresh_root = Some(root.clone());
                    this.welcome.open_after = first_request.into_iter().collect();
                    this.open_workspace(root, window, cx);
                }
                Err(e) => {
                    if let Some(d) = this.welcome.new_collection.as_mut() {
                        d.busy = false;
                        d.error = Some(e);
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Called after a collection opened: a collection just created here gets
    /// one blank "Untitled" request tab with the URL field focused, or the
    /// requests just saved into it (`open_after`).
    pub(crate) fn after_open_new_collection(
        &mut self,
        root: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.welcome.fresh_root.as_deref() != Some(root) {
            return;
        }
        self.welcome.fresh_root = None;
        let open_after = std::mem::take(&mut self.welcome.open_after);
        if !open_after.is_empty() {
            for path in &open_after {
                self.open_request(path, window, cx);
            }
            return;
        }
        if self.tabs.is_empty() {
            self.new_blank_tab(window, cx);
        }
    }

    /// The dialog, as an overlay (`None` when closed).
    pub fn render_new_collection(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let d = self.welcome.new_collection.as_ref()?;
        let name_now = d.name.read(cx).value().trim().to_owned();
        let target = d.parent.join(if name_now.is_empty() {
            String::new()
        } else {
            scaffold::collection_dir_name(&name_now)
        });
        let (git, busy, scratch) = (d.git, d.busy, d.scratch);
        let (title, intro, create_label) = if scratch {
            (
                "Save scratch requests",
                "Your scratch requests move into a new collection, or into one you already have.",
                "Create and save",
            )
        } else {
            (
                "New collection",
                "Start empty, or from a template for the kind of testing you want to do. Every \
                 template is documented and runs as it is.",
                "Create collection",
            )
        };
        let picker = (!scratch).then(|| self.render_template_picker(cx));
        let parent = d.parent.display().to_string();
        let checkbox = crate::qa::idiv("nc-git")
            .flex()
            .items_center()
            .gap(s(8.))
            .cursor_pointer()
            .tab_index(0)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(d) = this.welcome.new_collection.as_mut() {
                    d.git = !d.git;
                }
                cx.notify();
            }))
            .child(
                div()
                    .size(s(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(s(radius::S))
                    .border_1()
                    .border_color(p.c(if git { p.accent } else { p.border }))
                    .bg(p.c(if git { p.accent } else { p.panel }))
                    .when(git, |b| b.child(icon("check", 12.0, p.c(p.on_accent)))),
            )
            .child(
                div()
                    .text_size(s(font::M))
                    .text_color(p.c(p.text))
                    .child("Initialize git repository"),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("(.gitattributes keeps *.toml at LF)"),
            );
        Some(
            deferred(
                crate::qa::idiv("nc-overlay")
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .occlude()
                    .bg(gpui::black().opacity(0.45))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_action(cx.listener(|this, _: &Escape, _, cx| this.close_new_collection(cx)))
                    .child(
                        crate::qa::idiv("nc-dialog")
                            .flex()
                            .flex_col()
                            .gap(s(10.))
                            .w(s(if scratch { 460. } else { 836. }))
                            .max_w(gpui::relative(0.94))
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
                                    .gap(s(8.))
                                    .child(icon("folder-plus", 18.0, p.c(p.accent)))
                                    .child(
                                        div()
                                            .text_size(s(font::L))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.c(p.text))
                                            .child(title),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(s(font::M))
                                    .text_color(p.c(p.muted))
                                    .child(intro),
                            )
                            .children(picker)
                            .child(label("Name", p))
                            .child(Input::new(&d.name))
                            .child(label("Location", p))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(s(8.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .h(s(28.))
                                            .px(s(8.))
                                            .flex()
                                            .items_center()
                                            .rounded(s(radius::M))
                                            .bg(p.c(p.bg))
                                            .border_1()
                                            .border_color(p.c(p.border))
                                            .text_size(s(font::S))
                                            .text_color(p.c(p.text))
                                            .child(div().truncate().child(parent)),
                                    )
                                    .child(
                                        button(
                                            "nc-choose",
                                            "Choose…",
                                            Some("folder-open"),
                                            BtnKind::Secondary,
                                            BtnSize::Md,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.choose_new_collection_parent(window, cx)
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .truncate()
                                    .child(format!("Creates {}", target.display())),
                            )
                            .child(checkbox)
                            .children(d.error.clone().map(|e| {
                                crate::qa::idiv("nc-error")
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.err))
                                    .child(e)
                            }))
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(s(8.))
                                    .pt(s(6.))
                                    .when(scratch, |row| {
                                        row.child(
                                            button(
                                                "nc-existing",
                                                "Existing collection…",
                                                Some("folder-open"),
                                                BtnKind::Ghost,
                                                BtnSize::Md,
                                                false,
                                                p,
                                            )
                                            .on_click(
                                                cx.listener(|this, _, window, cx| {
                                                    this.save_scratch_to_existing(window, cx)
                                                }),
                                            ),
                                        )
                                        .child(div().flex_1())
                                    })
                                    .child(
                                        button(
                                            "nc-cancel",
                                            "Cancel",
                                            None,
                                            BtnKind::Secondary,
                                            BtnSize::Md,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.close_new_collection(cx)
                                            }),
                                        ),
                                    )
                                    .child(
                                        button(
                                            "nc-create",
                                            create_label,
                                            Some("folder-plus"),
                                            BtnKind::Primary,
                                            BtnSize::Md,
                                            busy,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.create_new_collection(window, cx)
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(s(6.))
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(kbd("Enter", p))
                                    .child("creates,")
                                    .child(kbd("Esc", p))
                                    .child("cancels"),
                            ),
                    ),
            )
            .with_priority(60)
            .into_any_element(),
        )
    }
}

impl AppView {
    /// "Start from": one card per template (icon, name, one-line description), Empty
    /// and the quick example first, then a line on what the picked one needs.
    fn render_template_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let picked = self
            .welcome
            .new_collection
            .as_ref()
            .map_or(Template::Empty, |d| d.template);
        let cards = Template::all().into_iter().enumerate().map(|(i, t)| {
            let on = t == picked;
            crate::qa::idiv(("nc-tpl", i))
                .debug_selector(move || format!("nc-tpl-{}", t.id()))
                .flex()
                .flex_col()
                .gap(s(2.))
                .w(s(193.))
                .h(s(70.))
                .px(s(10.))
                .py(s(8.))
                .rounded(s(radius::M))
                .bg(p.c(if on { p.raised } else { p.bg }))
                .border_1()
                .border_color(p.c(if on { p.accent } else { p.border }))
                .cursor_pointer()
                .hover(move |h| h.border_color(p.c(p.accent)))
                .focus(move |h| h.border_color(p.c(p.accent)))
                .tab_index(0)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick_new_collection_template(t, window, cx)
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .text_size(s(font::S))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.text))
                        .child(icon(t.icon(), 14.0, p.c(p.accent)))
                        .child(div().truncate().child(t.name())),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.muted))
                        .line_clamp(2)
                        .child(t.description()),
                )
        });
        let hint = match (picked, picked.needs()) {
            (Template::Empty, _) => "No requests, environments or example data.".to_owned(),
            (Template::Example, Some(n)) => format!("Needs {n}."),
            (_, Some(n)) => format!(
                "Needs {n}. Until it is connected, its tests say what to connect; README.md \
                 explains how."
            ),
            (_, None) => "Runs offline against Rigel's mock of its api.yaml; README.md shows how \
                          to point it at your app."
                .to_owned(),
        };
        div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .child(label("Start from", p))
            .child(
                crate::qa::idiv("nc-templates")
                    .max_h(s(310.))
                    .overflow_y_scroll()
                    .child(div().flex().flex_wrap().gap(s(8.)).children(cards)),
            )
            .child(
                crate::qa::idiv("nc-template-hint")
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(hint),
            )
            .into_any_element()
    }
}

/// Sidebar body of a collection with no requests yet.
pub fn empty_sidebar_hint(cx: &mut Context<AppView>) -> AnyElement {
    let p = pal(cx);
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .flex()
        .flex_col()
        .items_center()
        .gap(s(8.))
        .p(s(16.))
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .child("No requests yet")
        .child(
            button(
                "sb-empty-new",
                "New request",
                Some("file-plus"),
                BtnKind::Secondary,
                BtnSize::Sm,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                let f = this.default_folder();
                this.show_type_picker(f, cx)
            })),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(s(4.))
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child("or press")
                .child(kbd(&format!("{}N", crate::ui::mod_key()), p)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_an_empty_trusted_collection() {
        let dir = tempfile::tempdir().unwrap();
        let Created {
            root,
            warning,
            first_request,
        } = create(&dir.path().join("Rigel"), "My API", false, Template::Empty).unwrap();
        assert!(first_request.is_none());
        assert!(warning.is_none());
        assert_eq!(root, dir.path().join("Rigel/my-api/collections/my-api"));
        assert!(!dir.path().join("Rigel/my-api/.git").exists());
        // Every new collection keeps request files LF (see scaffold::create_collection).
        assert!(root.join(".gitattributes").exists());
        let c = rigel_model::fs::load_collection(&root).unwrap();
        assert!(c.root.items.is_empty());
        assert!(!crate::trust::WorkspaceTrust::open(&root).show_banner());
        // Outside a project its folder became one, with `local` selected.
        let ctx = rigel_model::project::context_for(&root).unwrap();
        assert_eq!(ctx.project_root, dir.path().join("Rigel/my-api"));
        assert_eq!(ctx.selected_environment(), Some("local"));
    }

    #[test]
    fn inside_a_project_it_goes_under_collections_and_shares_environments() {
        let dir = tempfile::tempdir().unwrap();
        rigel_model::project::create_project(dir.path(), "Shop").unwrap();
        let ctx = rigel_model::project::context_for(dir.path()).unwrap();
        let parent = parent_for(Some(&ctx));
        assert_eq!(parent, dir.path().join("collections"));
        let made = create(&parent, "Orders", false, Template::Empty).unwrap();
        assert_eq!(made.root, dir.path().join("collections/orders"));
        assert!(!made.root.join(rigel_model::project::PROJECT_FILE).exists());
        let inner = rigel_model::project::context_for(&made.root).unwrap();
        assert_eq!(inner.project_root, ctx.project_root);
        assert_eq!(parent_for(None), default_parent());
    }

    #[test]
    fn git_option_initializes_a_repository() {
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let Created { root, warning, .. } =
            create(dir.path(), "Shop", true, Template::Empty).unwrap();
        assert!(warning.is_none(), "{warning:?}");
        // The repository is the project folder around the collection.
        assert_eq!(root, dir.path().join("shop/collections/shop"));
        assert!(dir.path().join("shop/.git").exists());
        let attrs = std::fs::read_to_string(dir.path().join("shop/.gitattributes")).unwrap();
        assert!(attrs.contains("*.toml text eol=lf"), "{attrs}");
    }

    #[test]
    fn refuses_a_non_empty_folder_with_a_clear_message() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("my-api")).unwrap();
        std::fs::write(dir.path().join("my-api/x"), "").unwrap();
        let err = create(dir.path(), "My API", false, Template::Empty).unwrap_err();
        assert!(err.contains("already exists and is not empty"), "{err}");
    }

    fn welcome(
        cx: &mut gpui::TestAppContext,
    ) -> (gpui::Entity<AppView>, &mut gpui::VisualTestContext) {
        crate::e2e_tests::open_view(cx, |window, cx| AppView::new(window, cx, None, true))
    }

    fn start_dialog(view: &gpui::Entity<AppView>, cx: &mut gpui::VisualTestContext, parent: &Path) {
        let parent = parent.to_owned();
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.open_new_collection(window, cx);
                v.welcome.new_collection.as_mut().unwrap().parent = parent;
            })
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn welcome_action_opens_an_empty_collection_with_a_blank_tab(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = welcome(cx);
        assert!(view.read_with(cx, |v, _| v.ws.is_none()));
        start_dialog(&view, cx, dir.path());
        let name = view.read_with(cx, |v, cx| {
            let d = v.welcome.new_collection.as_ref().unwrap();
            assert!(!d.git);
            d.name.read(cx).value().to_string()
        });
        assert_eq!(name, DEFAULT_NAME);
        cx.update(|window, app| view.update(app, |v, cx| v.create_new_collection(window, cx)));
        crate::e2e_tests::wait_until_opened(cx, &view, "the new collection to open", |v| {
            v.ws.is_some() && !v.tabs.is_empty()
        });
        let root =
            rigel_model::portable::canonicalize(&dir.path().join("my-api/collections/my-api"))
                .unwrap();
        view.read_with(cx, |v, cx| {
            let ws = v.ws.as_ref().unwrap();
            assert_eq!(ws.root, root);
            assert_eq!(ws.index.collection_name, DEFAULT_NAME);
            assert!(ws.index.requests().is_empty());
            // Its own project: environment `local`, selected.
            assert_eq!(ws.envs.len(), 1);
            assert_eq!(ws.active_env, Some(0));
            assert!(v.rows.is_empty());
            assert!(v.welcome.new_collection.is_none());
            assert_eq!(v.tabs.len(), 1);
            let t = &v.tabs[0];
            assert!(t.src.is_none());
            assert_eq!(t.title, "Untitled");
            let live = t.live.as_ref().unwrap();
            assert_eq!(live.draft.read(cx).request.url, "");
        });
        let focused = cx.update(|window, app| {
            let v = view.read(app);
            gpui::Focusable::focus_handle(v.url_input.read(app), app).is_focused(window)
        });
        assert!(focused, "the URL field has focus");
        // The project: its file, the `local` environment and the collection; nothing else.
        let ls = |d: &Path| {
            let mut names: Vec<String> = std::fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        assert_eq!(
            ls(&dir.path().join("my-api")),
            [
                ".gitattributes",
                ".gitignore",
                "collections",
                "environments",
                "rigel-project.toml"
            ]
        );
        assert_eq!(ls(&dir.path().join("my-api/environments")), ["local.toml"]);
        assert_eq!(ls(&root), [".gitattributes", ".gitignore", "rigel.toml"]);
    }

    #[gpui::test]
    fn a_non_empty_target_shows_an_error_in_the_dialog(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("my-api")).unwrap();
        std::fs::write(dir.path().join("my-api/keep.txt"), "x").unwrap();
        let (view, cx) = welcome(cx);
        start_dialog(&view, cx, dir.path());
        cx.update(|window, app| view.update(app, |v, cx| v.create_new_collection(window, cx)));
        crate::e2e_tests::wait_until(cx, "the error", |c| {
            view.read_with(c, |v, _| {
                v.welcome
                    .new_collection
                    .as_ref()
                    .is_some_and(|d| d.error.is_some())
            })
        });
        view.read_with(cx, |v, _| {
            let d = v.welcome.new_collection.as_ref().unwrap();
            assert!(d.error.as_deref().unwrap().contains("not empty"));
            assert!(!d.busy);
            assert!(v.ws.is_none());
        });
        assert!(!dir.path().join("my-api/rigel.toml").exists());
    }

    #[gpui::test]
    fn the_template_picker_creates_and_opens_a_starter_collection(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = welcome(cx);
        let parent = dir.path().to_owned();
        // Welcome → "Start from a template…": the first starter is picked and named.
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.open_new_collection_from_template(window, cx);
                v.welcome.new_collection.as_mut().unwrap().parent = parent;
            })
        });
        cx.run_until_parked();
        view.read_with(cx, |v, cx| {
            let d = v.welcome.new_collection.as_ref().unwrap();
            assert_eq!(d.template, Template::Starter("api-checks"));
            assert_eq!(d.name.read(cx).value(), "API checks");
        });
        // Every template has a card; click "Chained CRUD flow".
        for t in Template::all() {
            let sel: &'static str = Box::leak(format!("nc-tpl-{}", t.id()).into_boxed_str());
            assert!(cx.debug_bounds(sel).is_some(), "no card for {}", t.id());
        }
        let card = cx.debug_bounds("nc-tpl-crud-flow").unwrap();
        cx.simulate_click(card.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        view.read_with(cx, |v, cx| {
            let d = v.welcome.new_collection.as_ref().unwrap();
            assert_eq!(d.template, Template::Starter("crud-flow"));
            assert_eq!(d.name.read(cx).value(), "Chained CRUD flow");
        });
        cx.update(|window, app| view.update(app, |v, cx| v.create_new_collection(window, cx)));
        crate::e2e_tests::wait_until(cx, "the template collection to open", |c| {
            view.read_with(c, |v, _| v.ws.is_some() && !v.tabs.is_empty())
        });
        let root = rigel_model::portable::canonicalize(
            &dir.path()
                .join("chained-crud-flow/collections/chained-crud-flow"),
        )
        .unwrap();
        view.read_with(cx, |v, _| {
            let ws = v.ws.as_ref().unwrap();
            assert_eq!(ws.root, root);
            assert_eq!(ws.index.collection_name, "Chained CRUD flow");
            assert_eq!(ws.index.requests().len(), 5);
            assert!(v.welcome.new_collection.is_none());
            // The first request opens, not a blank tab.
            assert_eq!(v.tabs.len(), 1);
            assert_eq!(v.tabs[0].src.as_deref(), Some("01-create.req.toml"));
        });
        assert!(root.join("api.yaml").exists() && root.join("README.md").exists());
        assert!(!crate::trust::WorkspaceTrust::open(&root).show_banner());
    }

    #[test]
    fn every_template_icon_exists() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icons");
        for t in Template::all() {
            assert!(
                dir.join(format!("{}.svg", t.icon())).is_file(),
                "{}: no icon {}",
                t.id(),
                t.icon()
            );
        }
    }

    #[gpui::test]
    fn a_typed_name_survives_a_template_change(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = welcome(cx);
        start_dialog(&view, cx, dir.path());
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.pick_new_collection_template(Template::Starter("graphql"), window, cx);
            })
        });
        let name = view.read_with(cx, |v, cx| {
            let d = v.welcome.new_collection.as_ref().unwrap();
            d.name.read(cx).value().to_string()
        });
        assert_eq!(name, "GraphQL");
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                let d = v.welcome.new_collection.as_ref().unwrap().name.clone();
                d.update(cx, |s, cx| s.set_value("Shop API", window, cx));
                v.pick_new_collection_template(Template::Starter("mock"), window, cx);
                v.pick_new_collection_template(Template::Empty, window, cx);
            })
        });
        view.read_with(cx, |v, cx| {
            let d = v.welcome.new_collection.as_ref().unwrap();
            assert_eq!(d.template, Template::Empty);
            assert_eq!(d.name.read(cx).value(), "Shop API");
        });
    }

    #[test]
    fn default_parent_is_a_rigel_folder() {
        // The one place for new and imported collections (a throwaway folder in tests).
        assert_eq!(default_parent(), crate::paths::collections_dir());
        assert!(default_parent().ends_with("collections"));
        assert!(
            !default_parent().starts_with(
                directories::UserDirs::new()
                    .and_then(|u| u.document_dir().map(Path::to_owned))
                    .unwrap_or_else(|| PathBuf::from("/nonexistent"))
            )
        );
    }
}
