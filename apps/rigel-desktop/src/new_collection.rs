//! "New collection" and "New project": start empty, or from a template for one kind of
//! testing. The same dialog asks where an import goes when no project is open (ADR 0033).
//!
//! A small dialog asks for a name (default "My API"), what to start from (a
//! picker: Empty first, then the quick example and the starter templates of
//! [`rigel_workspace::scaffold::templates`]), a parent folder (default
//! `~/Documents/Rigel`) and whether to initialize git. The collection is written
//! by [`rigel_workspace::scaffold`] (the same code as `rigel new`), trusted when it
//! starts a new project (the user made all of it; an existing project keeps its own trust)
//! and opened: an empty one with a blank "Untitled" request tab
//! focused on the URL field, a template with its first request.

use std::path::{Path, PathBuf};
use std::sync::Arc;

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

/// What the dialog makes (ADR 0033).
#[derive(Clone)]
pub enum Kind {
    /// A collection: in the open project, or a new project around it.
    Collection,
    /// A new project (green `local` environment with the form's `base_url`) with a first
    /// collection.
    Project,
    /// Where an import goes when no project is open: a new project, or an existing one; the
    /// collection lands in its `collections/` folder.
    Import(Arc<rigel_model::Collection>),
}

/// Open "New collection" / "New project" / "Import into a project" dialog.
pub struct Dialog {
    /// What the dialog makes.
    pub kind: Kind,
    /// `base_url` of a new project's `local` environment (New project only).
    pub base_url: Entity<InputState>,
    /// Recent projects offered as targets (import, scratch save).
    pub projects: Vec<PathBuf>,
    /// `parent` and the project it is in, looked up once per `parent` (not every frame).
    into: std::cell::RefCell<Option<(PathBuf, Option<PathBuf>)>>,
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

impl Dialog {
    /// The project `parent` is in (cached until `parent` changes).
    fn parent_project(&self) -> Option<PathBuf> {
        let mut c = self.into.borrow_mut();
        match &*c {
            Some((p, proj)) if *p == self.parent => proj.clone(),
            _ => {
                let proj = rigel_model::project::find_project(&self.parent);
                *c = Some((self.parent.clone(), proj.clone()));
                proj
            }
        }
    }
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

/// `base_url` the New project form suggests for `t`: the template's own `local` value (an
/// offline template points at its mock), else [`rigel_model::project::DEFAULT_BASE_URL`].
pub fn template_base_url(t: Template) -> String {
    let id = match t {
        Template::Starter(id) => id,
        Template::Example => return "https://httpbin.org".into(),
        _ => return rigel_model::project::DEFAULT_BASE_URL.into(),
    };
    scaffold::templates::files(id)
        .and_then(|files| {
            files
                .iter()
                .find(|(path, _)| *path == "environments/local.toml")
        })
        .and_then(|(_, text)| toml::from_str::<rigel_model::Environment>(text).ok())
        .and_then(|e| {
            e.variables
                .into_iter()
                .find(|v| v.key == rigel_model::project::BASE_URL_KEY)
        })
        .map(|v| v.value)
        .unwrap_or_else(|| rigel_model::project::DEFAULT_BASE_URL.into())
}

/// New project `name` in `parent` (`<parent>/<name>`): `rigel-project.toml`, the green
/// `local` environment with `base_url`, and a first collection from `template` in its
/// `collections/` folder (the template's environments merge in; the form's `base_url`
/// wins). Refuses a folder that exists and is not empty.
pub fn create_project_at(
    parent: &Path,
    name: &str,
    git: bool,
    template: Template,
    base_url: &str,
) -> Result<Created, String> {
    let root = parent.join(scaffold::collection_dir_name(name));
    let busy = root.is_dir()
        && std::fs::read_dir(&root)
            .map_err(|e| e.to_string())?
            .next()
            .is_some();
    if busy || root.is_file() {
        return Err(format!(
            "{} already exists and is not empty",
            root.display()
        ));
    }
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    rigel_model::project::create_project_with(&root, name, Some(base_url))
        .map_err(|e| e.to_string())?;
    create(
        &root.join(rigel_model::project::COLLECTIONS_DIR),
        name,
        git,
        template,
    )
}

/// The project a picked folder means: the project it is in, else the folder itself (which
/// [`import_into`] then makes a project, keeping its files).
pub fn project_for(folder: &Path) -> PathBuf {
    rigel_model::project::find_project(folder).unwrap_or_else(|| folder.to_owned())
}

/// Write the imported collection `c` into the project at `project`, in a fresh
/// `collections/<slug>` folder. Not trusted: its scripts and settings come from someone
/// else, so it opens restricted until the user trusts it (RIGEL-AUDIT-020). With
/// `new_name`, `project`
/// is a new project of that name and must not exist or be empty; without, an existing
/// folder that is not a project becomes one (named after it, its files kept). Returns the
/// collection root.
pub fn import_into(
    project: &Path,
    new_name: Option<&str>,
    c: &rigel_model::Collection,
) -> Result<PathBuf, String> {
    if new_name.is_some() {
        let busy = project.is_dir()
            && std::fs::read_dir(project)
                .map_err(|e| e.to_string())?
                .next()
                .is_some();
        if busy || project.is_file() {
            return Err(format!(
                "{} already exists and is not empty",
                project.display()
            ));
        }
    }
    let name = new_name.map_or_else(|| crate::open_ui::folder_name(project), str::to_owned);
    let root = rigel_model::project::import_into_project(project, &name, c.clone())
        .map_err(|e| e.to_string())?;
    Ok(root)
}

/// Create a collection named `name` under `parent` from `template`, optionally as
/// a git repository; a new project is trusted, a collection added to an existing project
/// keeps that project's trust. Outside a project `<parent>/<name>` becomes a project
/// (`rigel-project.toml`, environment `local` selected) with the collection in its
/// `collections/` folder (ADR 0030).
pub fn create(parent: &Path, name: &str, git: bool, template: Template) -> Result<Created, String> {
    // A project that already exists keeps its own trust: adding a collection to a cloned,
    // untrusted project must not trust everything in it (RIGEL-AUDIT-020).
    let in_existing_project = rigel_model::project::find_project(parent).is_some();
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
            Err(e) => warning = Some(format!("Folder created, but git init failed: {e}")),
        }
    }
    if !in_existing_project {
        // `<parent>/<name>` was empty or missing: everything in this project is ours.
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
                .placeholder("Folder name")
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
        let base_url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rigel_model::project::DEFAULT_BASE_URL)
                .default_value(rigel_model::project::DEFAULT_BASE_URL)
        });
        self.welcome.new_collection = Some(Dialog {
            kind: Kind::Collection,
            base_url,
            projects: self.settings.recent_projects.clone(),
            into: Default::default(),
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

    /// "New project…" (welcome screen, File menu, palette, project switcher): a new project
    /// folder with its `local` environment and a first collection, never inside the open
    /// project.
    pub fn open_new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_collection(window, cx);
        if let Some(d) = self.welcome.new_collection.as_mut() {
            d.kind = Kind::Project;
            d.parent = default_parent();
        }
        cx.notify();
    }

    /// Where does an import go? With a project open: straight into its `collections/`
    /// folder. Without one: the dialog asks for a new project (name and folder) or an
    /// existing one (ADR 0033).
    pub fn land_import(
        &mut self,
        c: rigel_model::Collection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self
            .ws
            .as_ref()
            .filter(|w| !crate::scratch::is_scratch_root(&w.root))
            .map(|w| w.project.project_root.clone());
        if let Some(project) = project {
            self.import_into_project(project, None, Arc::new(c), window, cx);
            return;
        }
        let name = c.meta.name.clone();
        self.open_new_collection(window, cx);
        if let Some(d) = self.welcome.new_collection.as_mut() {
            d.kind = Kind::Import(Arc::new(c));
            d.parent = default_parent();
            let input = d.name.clone();
            input.update(cx, |s, cx| s.set_value(name, window, cx));
        }
        cx.notify();
    }

    /// Write the import into the project at `project` (see [`import_into`]: a new project
    /// named `new_name`, or an existing folder, made a project first keeping its files),
    /// then open it.
    pub(crate) fn import_into_project(
        &mut self,
        project: PathBuf,
        new_name: Option<String>,
        c: Arc<rigel_model::Collection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(d) = self.welcome.new_collection.as_mut() {
            d.busy = true;
            d.error = None;
        }
        cx.notify();
        let job = runtime().spawn_blocking(move || import_into(&project, new_name.as_deref(), &c));
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| match res {
                Ok(root) => {
                    this.welcome.new_collection = None;
                    let root = rigel_model::portable::canonicalize(&root).unwrap_or(root);
                    this.toast(
                        format!("Imported into {}", crate::open_ui::folder_name(&root)),
                        cx,
                    );
                    this.open_workspace(root, window, cx);
                }
                Err(e) => {
                    let msg = format!("Import failed: {e}");
                    match this.welcome.new_collection.as_mut() {
                        Some(d) => {
                            d.busy = false;
                            d.error = Some(msg.clone());
                            crate::widgets::errors::record(
                                cx,
                                crate::widgets::errors::Source::Import,
                                &msg,
                                "",
                            );
                        }
                        // A toast that is an error lands in the error log.
                        None => this.toast(msg, cx),
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// "Existing project…" in the import or scratch dialog: pick a folder; it is used as a
    /// project (made one when it is not).
    fn choose_existing_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Use this project".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update_in(cx, |this, window, cx| this.pick_project(p, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// A project picked in the import or scratch dialog: the import goes into it; scratch
    /// requests get a new collection in its `collections/` folder.
    pub(crate) fn pick_project(
        &mut self,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = self.welcome.new_collection.as_mut() else {
            return;
        };
        let project = project_for(&folder);
        match d.kind.clone() {
            Kind::Import(c) => self.import_into_project(project, None, c, window, cx),
            _ => {
                d.parent = project.join(rigel_model::project::COLLECTIONS_DIR);
                d.error = None;
                cx.notify();
            }
        }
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
        let before_url = template_base_url(d.template);
        d.template = template;
        d.error = None;
        let (name, url) = (d.name.clone(), d.base_url.clone());
        if name.read(cx).value().trim() == before {
            name.update(cx, |s, cx| {
                s.set_value(suggested_name(template), window, cx)
            });
        }
        // A base URL the user has not changed follows the template (its mock, or the default).
        if url.read(cx).value().trim() == before_url {
            url.update(cx, |s, cx| {
                s.set_value(template_base_url(template), window, cx)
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
            d.error = Some(match d.kind {
                Kind::Collection => "Give the folder a name.".into(),
                Kind::Project | Kind::Import(_) => "Give the project a name.".into(),
            });
            cx.notify();
            return;
        }
        let (parent, git) = (d.parent.clone(), d.git);
        if let Kind::Import(c) = d.kind.clone() {
            // A new project named as typed; the import's environments become its own.
            let target = parent.join(scaffold::collection_dir_name(&name));
            self.import_into_project(target, Some(name), c, window, cx);
            return;
        }
        let project_url =
            matches!(d.kind, Kind::Project).then(|| d.base_url.read(cx).value().trim().to_owned());
        // Scratch requests move into an empty collection, never into a template.
        let template = if d.scratch {
            Template::Empty
        } else {
            d.template
        };
        d.busy = true;
        d.error = None;
        cx.notify();
        let job = runtime().spawn_blocking(move || match project_url {
            Some(url) => create_project_at(&parent, &name, git, template, &url),
            None => create(&parent, &name, git, template),
        });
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
        let (is_project, is_import) = (
            matches!(d.kind, Kind::Project),
            matches!(d.kind, Kind::Import(_)),
        );
        let (title, intro, create_label) = if scratch {
            (
                "Save scratch requests",
                "Your scratch requests move into a new folder: pick the project it goes in, \
                 or a folder for a new project. Or add them to a folder you already have.",
                "Create and save",
            )
        } else if is_import {
            (
                "Import into a project",
                "An import always lands in a project, in its collections/ folder. Create a \
                 project for it, or pick one you already have (a folder that is not a project \
                 becomes one; its files stay).",
                "Create project and import",
            )
        } else if is_project {
            (
                "New project",
                "A project is one app: its environments, connections and folders, in one \
                 folder you can keep in git. It starts with a green `local` environment pointing \
                 at your app, and a first folder.",
                "Create project",
            )
        } else {
            (
                "New folder",
                "Start empty, or from a template for the kind of testing you want to do. Every \
                 template is documented and runs as it is.",
                "Create folder",
            )
        };
        let picker = (!scratch && !is_import).then(|| self.render_template_picker(cx));
        // Where it lands: a project picked (or the open one), or a new project.
        let into = d.parent_project();
        let creates = match (&into, is_project || is_import) {
            (Some(proj), false) => format!(
                "Adds {} to project {}",
                target.display(),
                crate::open_ui::folder_name(proj)
            ),
            _ if is_import => format!("Creates project {}", target.display()),
            _ => format!("Creates {}", target.display()),
        };
        let projects = (scratch || is_import).then(|| {
            let rows = d.projects.iter().enumerate().map(|(i, root)| {
                let r2 = root.clone();
                crate::qa::idiv(("nc-project", i))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .h(s(28.))
                    .px(s(8.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .hover(move |h| h.bg(p.c(p.raised)))
                    .focus(move |h| h.bg(p.c(p.raised)))
                    .tab_index(0)
                    .tooltip(crate::ui::tip(root.display().to_string()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_project(r2.clone(), window, cx)
                    }))
                    .child(icon("layers", 14.0, p.c(p.accent)))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .text_color(p.c(p.text))
                            .child(crate::open_ui::folder_name(root)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(root.display().to_string()),
                    )
            });
            div()
                .flex()
                .flex_col()
                .gap(s(4.))
                .child(label("Into a project you have", p))
                .child(
                    crate::qa::idiv("nc-projects")
                        .flex()
                        .flex_col()
                        .max_h(s(150.))
                        .overflow_y_scroll()
                        .children(rows),
                )
                .child(
                    div().flex().child(
                        button(
                            "nc-existing-project",
                            "Existing project…",
                            Some("folder-open"),
                            BtnKind::Secondary,
                            BtnSize::Sm,
                            busy,
                            p,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.choose_existing_project(window, cx)
                        })),
                    ),
                )
                .child(label(
                    if is_import {
                        "Or a new project"
                    } else {
                        "New folder"
                    },
                    p,
                ))
        });
        let base_url_row = is_project.then(|| {
            div()
                .flex()
                .flex_col()
                .gap(s(4.))
                .child(label("Base URL of your app (environment `local`)", p))
                .child(crate::qa::idiv("nc-base-url").child(Input::new(&d.base_url)))
        });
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
                            .w(s(if scratch || is_import { 520. } else { 836. }))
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
                            .children(projects)
                            .child(label(
                                if is_project || is_import {
                                    "Project name"
                                } else {
                                    "Name"
                                },
                                p,
                            ))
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
                                    .child(creates),
                            )
                            .children(base_url_row)
                            .when(!is_import, |d| d.child(checkbox))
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
                                                "Existing folder…",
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

    /// RIGEL-AUDIT-020: a collection added to an existing, untrusted project (a clone) does
    /// not trust the project, and an import is never trusted.
    #[test]
    fn adding_or_importing_does_not_trust_someone_elses_project() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("cloned");
        rigel_model::project::create_project(&project, "Cloned").unwrap();
        let made = create(&project.join("collections"), "Mine", false, Template::Empty).unwrap();
        assert!(crate::trust::WorkspaceTrust::open(&project).show_banner());
        assert!(crate::trust::WorkspaceTrust::open(&made.root).show_banner());

        let src = tempfile::tempdir().unwrap();
        let src_root =
            scaffold::create_collection_in(src.path(), "Downloaded", Template::Empty).unwrap();
        let c = rigel_model::fs::load_collection(&src_root).unwrap();
        let imported = import_into(&dir.path().join("fresh"), Some("Fresh"), &c).unwrap();
        assert!(crate::trust::WorkspaceTrust::open(&imported).show_banner());
    }

    #[test]
    fn git_option_initializes_a_repository() {
        let found = std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok();
        if !crate::panels::git::model::tests::tool_present(found, "git") {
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
        crate::e2e_tests::wait_until_opened(cx, &view, "the new folder to open", |v| {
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
                "AGENTS.md",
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
        crate::e2e_tests::wait_until(cx, "the template folder to open", |c| {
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

    // ---- project first (ADR 0033) -------------------------------------------------------

    #[gpui::test]
    fn welcome_offers_the_project_first_actions(cx: &mut gpui::TestAppContext) {
        let (_view, cx) = welcome(cx);
        cx.run_until_parked();
        for id in [
            "w-new",
            "w-open",
            "w-git",
            "w-import",
            "w-scratch",
            "w-clone",
        ] {
            assert!(
                cx.debug_bounds(id).is_some(),
                "no {id} on the welcome screen"
            );
        }
        for gone in ["w-template", "w-postman", "w-curl"] {
            assert!(
                cx.debug_bounds(gone).is_none(),
                "{gone} is not a welcome action"
            );
        }
    }

    fn env_file(path: &Path) -> rigel_model::Environment {
        rigel_model::fs::load_environment(path).unwrap()
    }

    fn base_url(env: &rigel_model::Environment) -> Option<String> {
        env.variables
            .iter()
            .find(|v| v.key == rigel_model::project::BASE_URL_KEY)
            .map(|v| v.value.clone())
    }

    #[gpui::test]
    fn new_project_writes_local_with_the_form_base_url(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = welcome(cx);
        let parent = dir.path().to_owned();
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.open_new_project(window, cx);
                let d = v.welcome.new_collection.as_mut().unwrap();
                assert!(matches!(d.kind, Kind::Project));
                d.parent = parent;
                let (name, url) = (d.name.clone(), d.base_url.clone());
                assert_eq!(url.read(cx).value(), rigel_model::project::DEFAULT_BASE_URL);
                name.update(cx, |s, cx| s.set_value("Shop", window, cx));
                url.update(cx, |s, cx| s.set_value("http://localhost:8080", window, cx));
            })
        });
        cx.update(|window, app| view.update(app, |v, cx| v.create_new_collection(window, cx)));
        crate::e2e_tests::wait_until_opened(cx, &view, "the new project to open", |v| {
            v.ws.is_some()
        });
        let project = dir.path().join("shop");
        assert!(project.join(rigel_model::project::PROJECT_FILE).is_file());
        assert!(project.join("collections/shop/rigel.toml").is_file());
        let local = env_file(&project.join("environments/local.toml"));
        assert_eq!(local.color.as_deref(), Some("green"));
        assert_eq!(base_url(&local).as_deref(), Some("http://localhost:8080"));
        view.read_with(cx, |v, _| {
            let ws = v.ws.as_ref().unwrap();
            assert_eq!(ws.project.selected_environment(), Some("local"));
            assert_eq!(ws.active_env, Some(0));
        });
        // A starter template's mock address follows the picked template.
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.open_new_project(window, cx);
                v.pick_new_collection_template(Template::Starter("crud-flow"), window, cx);
                let d = v.welcome.new_collection.as_ref().unwrap();
                assert_eq!(
                    d.base_url.read(cx).value(),
                    template_base_url(Template::Starter("crud-flow"))
                );
            })
        });
        assert_ne!(
            template_base_url(Template::Starter("crud-flow")),
            rigel_model::project::DEFAULT_BASE_URL
        );
    }

    fn postman_shop() -> rigel_model::Collection {
        let text = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../crates/rigel-import/tests/fixtures/postman/v21.json"),
        )
        .unwrap();
        rigel_import::import(&text, Some("postman"))
            .unwrap()
            .collection
    }

    #[gpui::test]
    fn import_without_a_project_asks_and_lands_in_collections(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = welcome(cx);
        let parent = dir.path().to_owned();
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.land_import(postman_shop(), window, cx);
                let d = v
                    .welcome
                    .new_collection
                    .as_mut()
                    .expect("asks where it goes");
                assert!(matches!(d.kind, Kind::Import(_)));
                // The project name defaults to the collection's.
                assert_eq!(d.name.read(cx).value(), "Shop API");
                d.parent = parent;
            })
        });
        assert!(
            view.read_with(cx, |v, _| v.ws.is_none()),
            "nothing written yet"
        );
        cx.update(|window, app| view.update(app, |v, cx| v.create_new_collection(window, cx)));
        crate::e2e_tests::wait_until_opened(cx, &view, "the imported folder to open", |v| {
            v.ws.is_some()
        });
        let project = dir.path().join("shop-api");
        let root =
            rigel_model::portable::canonicalize(&project.join("collections/shop-api")).unwrap();
        view.read_with(cx, |v, _| {
            assert_eq!(v.ws.as_ref().unwrap().root, root);
            assert!(v.welcome.new_collection.is_none());
        });
        assert!(project.join(rigel_model::project::PROJECT_FILE).is_file());
        // `local`: green, its base_url from the Postman `baseUrl` variable.
        let local = env_file(&project.join("environments/local.toml"));
        assert_eq!(local.color.as_deref(), Some("green"));
        assert_eq!(base_url(&local).as_deref(), Some("https://api.example.com"));
    }

    #[gpui::test]
    fn import_into_an_existing_project_keeps_its_environments(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("app");
        std::fs::create_dir_all(project.join("environments")).unwrap();
        std::fs::write(
            project.join("environments/staging.toml"),
            "name = \"staging\"\n",
        )
        .unwrap();
        rigel_model::project::create_project(&project, "App").unwrap();
        let (view, cx) = welcome(cx);
        let p2 = project.clone();
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.land_import(postman_shop(), window, cx);
                v.pick_project(p2, window, cx);
            })
        });
        crate::e2e_tests::wait_until_opened(cx, &view, "the import to open", |v| v.ws.is_some());
        assert!(project.join("collections/shop-api/rigel.toml").is_file());
        assert!(!project.join("environments/local.toml").exists());
        let staging = env_file(&project.join("environments/staging.toml"));
        assert!(staging.variables.iter().any(|v| v.key == "baseUrl"));

        // With the project open, the next import goes straight into it.
        cx.update(|window, app| {
            view.update(app, |v, cx| v.land_import(postman_shop(), window, cx))
        });
        assert!(view.read_with(cx, |v, _| v.welcome.new_collection.is_none()));
        crate::e2e_tests::wait_until(cx, "the second import", |_| {
            project.join("collections/shop-api-2/rigel.toml").is_file()
        });
    }
}
