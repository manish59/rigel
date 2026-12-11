//! Import connections from a Docker Compose file (ADR 0042). The New connection dialog has
//! "Import from Docker Compose…" (also the Import button of the sidebar header): Rigel finds `compose.yaml` in the project (or you pick
//! one), lists every service with what it is, and you tick the ones to add. Passwords go to
//! the project vault; connection files only name them.
//!
//! The screen shows the two files it uses: the compose file and an optional `.env` file
//! (the one beside the compose file unless another is picked). The `.env` file is only
//! read into memory: its path is not remembered, and its values are dropped (and
//! overwritten, best effort) when the import ends, is cancelled or the window closes.
//!
//! Reading the file, building the connections and writing them is
//! [`rigel_import::compose`]; nothing here blocks the UI thread.

/// Shows the Docker Compose import entry points (sidebar Import button, New connection
/// dialog button). Hidden for now (owner, 2026-12-11); set to `true` to bring them back.
pub(super) const COMPOSE_IMPORT_ENABLED: bool = false;

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{Context, Entity, FontWeight, SharedString, Window, div};
use gpui_component::input::{Input, InputState};
use rigel_import::compose::{
    self, Compose, Draft, EnvSource, HostChoice, SecretSink, ServiceInfo, default_name,
    name_problem,
};
use rigel_secrets::{SecretKey, SecretStore};

use super::{ConnWindow, ConnWindowEvent};
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, settings_group};

/// One service in the preview.
pub(super) struct Row {
    /// What the compose file says.
    svc: ServiceInfo,
    /// Tick: add this connection.
    checked: bool,
    /// The connection's name (supported services only).
    name: Option<Entity<InputState>>,
    /// Which address it uses.
    host: HostChoice,
    /// Also map the host name to 127.0.0.1 in the active environment.
    alias: bool,
}

/// The import screen's state.
pub(super) struct ComposeUi {
    /// The file is being read or the connections are being written.
    busy: bool,
    /// The connections are being written (Cancel is off until that ends).
    writing: bool,
    /// The compose file shown.
    file: Option<PathBuf>,
    /// Which `.env` file is used. Never saved anywhere: it lives and dies with this screen.
    env: EnvSource,
    /// What went wrong (shown in red).
    error: Option<String>,
    /// Notes about the file (not everything could be read).
    warnings: Vec<String>,
    /// Other files read with it.
    also_read: Vec<PathBuf>,
    /// The services.
    rows: Vec<Row>,
}

/// The project vault as a [`SecretSink`].
struct VaultSink {
    store: Arc<dyn SecretStore>,
    scope: String,
}

impl SecretSink for VaultSink {
    fn put_new(&mut self, name: &str, value: &str) -> Result<bool, String> {
        self.store
            .set_new(&SecretKey::new(&self.scope, None, name), value)
            .map_err(|e| e.to_string())
    }

    fn exists(&self, name: &str) -> Result<bool, String> {
        // Asks without taking the value out of the vault.
        self.store
            .contains(&SecretKey::new(&self.scope, None, name))
            .map_err(|e| e.to_string())
    }

    fn forget(&mut self, name: &str) -> Result<(), String> {
        self.store
            .delete(&SecretKey::new(&self.scope, None, name))
            .map_err(|e| e.to_string())
    }
}

/// Whether the host name of a service needs an alias with the chosen address. A Kafka
/// broker's announced name never gets one: the operating system resolves it, not Rigel
/// (docs/host-aliases.md).
fn needs_alias(r: &Row) -> Option<String> {
    r.svc.found.as_ref()?;
    (r.host == HostChoice::ServiceName && compose::is_service_host(&r.svc.service))
        .then(|| r.svc.service.clone())
}

/// A file's name for display: no folders.
fn base_name(p: &std::path::Path) -> String {
    p.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

impl Row {
    fn supported(&self) -> bool {
        self.svc
            .found
            .as_ref()
            .is_some_and(|f| f.product.supported())
    }

    /// `localhost:55432` or `db:5432`.
    fn address(&self) -> Option<String> {
        let f = self.svc.found.as_ref()?;
        match self.host {
            HostChoice::Localhost => f.published.map(|p| format!("localhost:{p}")),
            HostChoice::ServiceName => Some(format!("{}:{}", self.svc.service, f.container_port)),
        }
    }
}

impl ConnWindow {
    /// Open the import screen: find a compose file in the project, or ask for one.
    pub fn start_compose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.here.as_ref().map(|h| h.root.clone()) else {
            return;
        };
        if self.composing_write() {
            return;
        }
        self.close_editors(cx);
        self.note = None;
        self.picking = false;
        self.compose = Some(ComposeUi {
            busy: true,
            writing: false,
            file: None,
            env: EnvSource::Beside,
            error: None,
            warnings: Vec::new(),
            also_read: Vec::new(),
            rows: Vec::new(),
        });
        cx.emit(ConnWindowEvent::Editor(true));
        let generation = self.bump_compose();
        let job = runtime().spawn_blocking(move || compose::find(&root));
        cx.spawn_in(window, async move |this, cx| {
            let found = job.await.ok().flatten();
            this.update_in(cx, |this, window, cx| {
                if this.compose_gen() != generation || this.compose.is_none() {
                    return;
                }
                match found {
                    Some(p) => this.open_compose(p, window, cx),
                    None => {
                        if let Some(c) = this.compose.as_mut() {
                            c.busy = false;
                            c.error = Some(
                                "No compose file in this project. Choose a docker-compose.yml \
                                 or compose.yaml."
                                    .into(),
                            );
                        }
                        this.choose_compose(window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The window-level counter (the one the raw file editor uses): an answer that comes
    /// back under an older number is dropped.
    fn compose_gen(&self) -> u64 {
        self.file_gen
    }

    fn bump_compose(&mut self) -> u64 {
        self.file_gen += 1;
        self.file_gen
    }

    /// The connections are being written: nothing else may change the screen.
    fn composing_write(&self) -> bool {
        self.compose.as_ref().is_some_and(|c| c.writing)
    }

    /// Ask for a compose file.
    pub fn choose_compose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing_write() {
            return;
        }
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Read this file".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update_in(cx, |this, window, cx| {
                    if this.compose.is_some() {
                        this.open_compose(p, window, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    /// Ask for a `.env` file (any file, anywhere; it is only read).
    pub fn choose_dotenv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing_write() {
            return;
        }
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Read this .env file".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update_in(cx, |this, window, cx| this.use_dotenv(Some(p), window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Use `path` as the `.env` file (`None`: no `.env` file) and read the compose file again.
    pub fn use_dotenv(
        &mut self,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_env_source(path.map_or(EnvSource::Nothing, EnvSource::File), window, cx);
    }

    /// Use the `.env` beside the compose file again.
    pub fn use_env_beside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_env_source(EnvSource::Beside, window, cx);
    }

    fn set_env_source(&mut self, env: EnvSource, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.compose.as_mut() else {
            return;
        };
        if c.writing {
            return;
        }
        c.env = env;
        if let Some(file) = c.file.clone() {
            self.open_compose(file, window, cx);
        } else {
            cx.notify();
        }
    }

    /// Read `path` (off the UI thread) and show its services.
    pub fn open_compose(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing_write() {
            return;
        }
        let generation = self.bump_compose();
        if let Some(c) = self.compose.as_mut() {
            c.busy = true;
            c.error = None;
            c.file = Some(path.clone());
            c.rows.clear();
            c.warnings.clear();
        }
        let job = {
            let path = path.clone();
            let env = self
                .compose
                .as_ref()
                .map_or(EnvSource::Beside, |c| c.env.clone());
            runtime().spawn_blocking(move || compose::load_with(&path, &env))
        };
        cx.spawn_in(window, async move |this, cx| {
            let read = match job.await {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            this.update_in(cx, |this, window, cx| {
                if this.compose_gen() != generation || this.compose.is_none() {
                    return;
                }
                this.show_compose(read, window, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn show_compose(
        &mut self,
        read: Result<Compose, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let env_active = self.here.as_ref().is_some_and(|h| h.env.is_some());
        let Some(c) = self.compose.as_mut() else {
            return;
        };
        c.busy = false;
        match read {
            Err(e) => c.error = Some(e),
            Ok(data) => {
                c.warnings = data.warnings;
                c.also_read = data.also_read;
                let mut rows = Vec::new();
                for svc in data.services {
                    let supported = svc.found.as_ref().is_some_and(|f| f.product.supported());
                    let published = svc.found.as_ref().is_some_and(|f| f.published.is_some());
                    let name = supported.then(|| {
                        let text = default_name(&svc.service);
                        cx.new(|cx| {
                            let mut st = InputState::new(window, cx).placeholder("connection-name");
                            st.set_value(text, window, cx);
                            st
                        })
                    });
                    let mut row = Row {
                        checked: supported && !svc.inactive,
                        host: if published {
                            HostChoice::Localhost
                        } else {
                            HostChoice::ServiceName
                        },
                        alias: false,
                        name,
                        svc,
                    };
                    row.alias = env_active && needs_alias(&row).is_some();
                    rows.push(row);
                }
                if rows.iter().all(|r| !r.supported()) {
                    c.error = Some("No service in this file is one Rigel can connect to.".into());
                }
                c.rows = rows;
            }
        }
        cx.notify();
    }

    /// Close the import screen (not while the connections are being written). What was
    /// read, `.env` values included, is dropped; an answer still on its way is ignored.
    pub fn close_compose(&mut self, cx: &mut Context<Self>) {
        if self.compose.as_ref().is_some_and(|c| c.writing) {
            return;
        }
        self.file_gen += 1;
        if self.compose.take().is_some() {
            cx.emit(ConnWindowEvent::Editor(false));
        }
        cx.notify();
    }

    /// The names being used or asked for: problems per row, in order (for checked rows).
    fn compose_problems(&self, cx: &gpui::App) -> Vec<Option<String>> {
        let Some(c) = self.compose.as_ref() else {
            return Vec::new();
        };
        let taken: Vec<String> = self.grid.rows.iter().map(|r| r.name.clone()).collect();
        let names: Vec<Option<String>> = c
            .rows
            .iter()
            .map(|r| {
                (r.checked && r.supported())
                    .then(|| {
                        r.name
                            .as_ref()
                            .map(|n| n.read(cx).value().trim().to_owned())
                    })
                    .flatten()
            })
            .collect();
        names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let n = n.as_ref()?;
                let others: Vec<&str> = names
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != i)
                    .filter_map(|(_, o)| o.as_deref())
                    .collect();
                name_problem(n, &taken, &others)
            })
            .collect()
    }

    /// Create the ticked connections: files and secrets are written off the UI thread.
    pub fn create_from_compose(&mut self, cx: &mut Context<Self>) {
        let Some(here) = self.here.clone() else {
            return;
        };
        let problems = self.compose_problems(cx);
        let taken: Vec<String> = self.grid.rows.iter().map(|r| r.name.clone()).collect();
        let Some(c) = self.compose.as_mut() else {
            return;
        };
        if c.busy {
            return;
        }
        if problems.iter().any(Option::is_some) {
            c.error = Some("Fix the names marked in red.".into());
            cx.notify();
            return;
        }
        let mut drafts: Vec<Draft> = Vec::new();
        for r in c.rows.iter().filter(|r| r.checked && r.supported()) {
            let name = r
                .name
                .as_ref()
                .map(|n| n.read(cx).value().trim().to_owned())
                .unwrap_or_default();
            match compose::build(&r.svc, &name, r.host, r.alias) {
                Ok(d) => drafts.push(d),
                Err(e) => {
                    c.error = Some(e);
                    cx.notify();
                    return;
                }
            }
        }
        if drafts.is_empty() {
            c.error = Some("Tick at least one service.".into());
            cx.notify();
            return;
        }
        c.error = None;
        c.busy = true;
        c.writing = true;
        let generation = self.compose_gen();
        let file_name = self
            .compose
            .as_ref()
            .and_then(|c| c.file.as_ref())
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let count = drafts.len();
        let job = runtime().spawn_blocking(move || {
            let connections = crate::project_ui::conns(&here.root);
            let (store, scope) = crate::panels::env::secrets::store_for(&here.root);
            let mut sink = VaultSink { store, scope };
            let alias_to = here.env.as_deref().map(|e| (here.root.as_path(), e));
            compose::write(&connections, &drafts, &taken, &mut sink, alias_to)
        });
        cx.spawn(async move |this, cx| {
            let r = match job.await {
                Ok(r) => r,
                Err(e) => Err(e.to_string()),
            };
            this.update(cx, |this, cx| {
                // Cancel is off while writing, so the screen is normally still the same.
                // Either way the files exist now: list them and say what happened. The
                // screen is only closed when it is still the one that wrote.
                let same = this.compose_gen() == generation && this.compose.is_some();
                if let Some(c) = this.compose.as_mut() {
                    c.busy = false;
                    c.writing = false;
                }
                match r {
                    Ok(w) => {
                        let mut text = format!(
                            "Added {count} connection{} from {file_name}. Passwords are in the \
                             project vault.",
                            if count == 1 { "" } else { "s" }
                        );
                        if !w.aliases.is_empty() {
                            text.push_str(&format!(
                                " Mapped {} to 127.0.0.1 for you only.",
                                w.aliases.join(", ")
                            ));
                        }
                        for m in &w.warnings {
                            text.push(' ');
                            text.push_str(m);
                        }
                        if same && this.compose.take().is_some() {
                            cx.emit(ConnWindowEvent::Editor(false));
                        }
                        this.note = Some((true, text));
                    }
                    Err(e) => {
                        if same && let Some(c) = this.compose.as_mut() {
                            c.error = Some(e);
                        } else {
                            this.note = Some((false, e));
                        }
                    }
                }
                this.reload(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ------------------------------------------------------------------ render

    /// The import screen.
    pub(super) fn compose_el(&self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let Some(c) = self.compose.as_ref() else {
            return div();
        };
        let problems = self.compose_problems(cx);
        let env = self.here.as_ref().and_then(|h| h.env.clone());
        let ticked = c.rows.iter().filter(|r| r.checked && r.supported()).count();
        let blocked = problems.iter().any(Option::is_some) || ticked == 0 || c.busy;
        let mut col = div().flex().flex_col().gap(s(8.)).p(s(14.)).child(
            div()
                .flex()
                .items_start()
                .gap(s(8.))
                .child(div().flex_1().min_w(s(160.)).child(settings_group(
                    "Import from Docker Compose",
                    "Tick the services to add as connections. Passwords go to the project \
                     vault, never into the connection files.",
                    p,
                )))
                .child(
                    button(
                        "compose-cancel",
                        "Cancel",
                        None,
                        BtnKind::Ghost,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .when(c.writing, |b| b.opacity(0.4))
                    .on_click(cx.listener(|this, _, _, cx| this.close_compose(cx))),
                ),
        );
        let compose_name = match &c.file {
            Some(f) => base_name(f),
            None => "looking in the project…".to_owned(),
        };
        let env_name = match &c.env {
            EnvSource::File(f) => base_name(f),
            EnvSource::Nothing => "none".to_owned(),
            EnvSource::Beside => {
                if c.also_read.iter().any(|p| base_name(p) == ".env") {
                    ".env".to_owned()
                } else {
                    "none".to_owned()
                }
            }
        };
        let file_line = |id: &'static str, label: &str, name: String| {
            div().flex().flex_wrap().items_center().gap(s(8.)).child(
                crate::qa::idiv(id)
                    .flex_1()
                    .min_w_0()
                    .font_family(font::MONO)
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(SharedString::from(format!("{label}: {name}"))),
            )
        };
        col = col
            .child(
                file_line("compose-file-line", "Compose file", compose_name).child(
                    button(
                        "compose-choose",
                        "Choose…",
                        None,
                        BtnKind::Secondary,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .when(c.writing, |b| b.opacity(0.4))
                    .on_click(cx.listener(|this, _, window, cx| this.choose_compose(window, cx))),
                ),
            )
            .child(
                file_line("compose-env-line", ".env file", env_name)
                    .child(
                        button(
                            "compose-choose-env",
                            "Choose…",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .when(c.writing, |b| b.opacity(0.4))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.choose_dotenv(window, cx)),
                        ),
                    )
                    .child(
                        button(
                            "compose-clear-env",
                            "Clear",
                            None,
                            BtnKind::Ghost,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .when(c.writing, |b| b.opacity(0.4))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.use_dotenv(None, window, cx)),
                        ),
                    )
                    .children((c.env != EnvSource::Beside).then(|| {
                        button(
                            "compose-env-beside",
                            "Use the .env beside it",
                            None,
                            BtnKind::Ghost,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .when(c.writing, |b| b.opacity(0.4))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.use_env_beside(window, cx)),
                        )
                    })),
            );
        let others: Vec<String> = c
            .also_read
            .iter()
            .map(|p| base_name(p))
            .filter(|n| n != ".env")
            .collect();
        if !others.is_empty() {
            col = col.child(hint(&format!("Also read: {}", others.join(", ")), p));
        }
        if c.busy && c.rows.is_empty() {
            col = col.child(hint("Reading…", p));
        }
        if let Some(e) = &c.error {
            col = col.child(
                crate::qa::idiv("compose-error")
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(SharedString::from(e.clone())),
            );
        }
        for w in &c.warnings {
            col = col.child(hint(w, p));
        }
        for (i, r) in c.rows.iter().enumerate() {
            col =
                col.child(self.compose_row(i, r, problems.get(i).cloned().flatten(), &env, p, cx));
        }
        if !c.rows.is_empty() {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .pt(s(4.))
                    .child(
                        button(
                            "compose-create",
                            &match ticked {
                                1 => "Add 1 connection".to_owned(),
                                n => format!("Add {n} connections"),
                            },
                            None,
                            BtnKind::Primary,
                            BtnSize::Md,
                            c.busy,
                            p,
                        )
                        .when(blocked, |b| b.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| this.create_from_compose(cx))),
                    )
                    .child(hint("Nothing is changed until you add.", p)),
            );
        }
        col
    }

    fn compose_row(
        &self,
        i: usize,
        r: &Row,
        problem: Option<String>,
        env: &Option<String>,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let card = div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .px(s(12.))
            .py(s(8.))
            .rounded(s(radius::L))
            .border_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.panel));
        let Some(f) = r.svc.found.as_ref().filter(|f| f.product.supported()) else {
            let why = match &r.svc.found {
                Some(f) => format!(
                    "{} is known, but Rigel cannot connect to it yet.",
                    f.product.label()
                ),
                None => "Not a supported service".to_owned(),
            };
            return card.opacity(0.55).child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(r.svc.service.clone())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(SharedString::from(format!("{}: {why}", r.svc.image))),
                    ),
            );
        };
        let on = r.checked;
        let head = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(s(10.))
            .child(
                check_box(format!("compose-chk-{i}"), on, p).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(r) = this.compose.as_mut().and_then(|c| c.rows.get_mut(i)) {
                            r.checked = !r.checked;
                        }
                        cx.notify();
                    },
                )),
            )
            .child(
                div()
                    .min_w(s(120.))
                    .text_size(s(font::M))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(SharedString::from(r.svc.service.clone())),
            )
            .child(crate::ui::pill(f.product.label(), p.c(p.muted)))
            .children(r.svc.inactive.then(|| {
                crate::ui::pill(
                    format!("Profile {} is not active", r.svc.profiles.join(", ")),
                    p.c(p.warn),
                )
            }))
            .child(
                div()
                    .font_family(font::MONO)
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(SharedString::from(
                        r.address().unwrap_or_else(|| "not published".to_owned()),
                    )),
            );
        let mut c = card.child(head);
        if let Some(n) = &r.name {
            c = c.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child("Name"),
                    )
                    .child(
                        div().w(s(240.)).max_w_full().child(
                            crate::ui::field_box(p)
                                .child(Input::new(n).appearance(false).bordered(false)),
                        ),
                    ),
            );
        }
        if on && let Some(m) = problem {
            c = c.child(
                crate::qa::idiv(SharedString::from(format!("compose-name-error-{i}")))
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(SharedString::from(m)),
            );
        }
        let mut facts = Vec::new();
        if f.product == compose::Product::Minio {
            facts.push("access key \u{2192} saved to vault".to_owned());
        } else if let Some(u) = &f.user {
            facts.push(format!("user {u}"));
        }
        if let Some(d) = &f.database {
            facts.push(format!("database {d}"));
        }
        facts.push(match &f.password {
            Some(pw) if pw.variable().is_some() => {
                format!("password from {}", pw.variable().unwrap_or_default())
            }
            Some(pw) if pw.is_partial() => "password not stored (unset variable)".to_owned(),
            Some(_) => "password \u{2192} saved to vault".to_owned(),
            None => "no password".to_owned(),
        });
        c = c.child(
            div()
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(SharedString::from(facts.join(" · "))),
        );
        for n in &f.notes {
            c = c.child(hint(n, p));
        }
        // Address choice.
        let chip = |id: String, label: String, active: bool, usable: bool, choice: HostChoice| {
            crate::qa::idiv(SharedString::from(id))
                .px(s(8.))
                .py(s(3.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(if active { p.accent } else { p.border }))
                .text_size(s(font::S))
                .font_family(font::MONO)
                .text_color(p.c(if usable { p.text } else { p.faint }))
                .when(usable, |d| d.cursor_pointer())
                .child(SharedString::from(label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !usable {
                        return;
                    }
                    if let Some(r) = this.compose.as_mut().and_then(|c| c.rows.get_mut(i)) {
                        r.host = choice;
                        r.alias = needs_alias(r).is_some();
                    }
                    cx.notify();
                }))
        };
        c = c.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(s(6.))
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child("Connect to"),
                )
                .child(chip(
                    format!("compose-host-local-{i}"),
                    match f.published {
                        Some(port) => format!("localhost:{port}"),
                        None => "localhost (port not published)".to_owned(),
                    },
                    r.host == HostChoice::Localhost,
                    f.published.is_some(),
                    HostChoice::Localhost,
                ))
                .child(chip(
                    format!("compose-host-name-{i}"),
                    format!("{}:{} (Docker name)", r.svc.service, f.container_port),
                    r.host == HostChoice::ServiceName,
                    true,
                    HostChoice::ServiceName,
                )),
        );
        // A broker that announces a name this computer cannot find: an alias cannot fix
        // that (the operating system resolves it), so say what does.
        if on && let Some(k) = f.kafka.as_ref().filter(|k| k.resolves == Some(false)) {
            let line = rigel_model::hosts::hosts_file_line(
                &k.advertised_host,
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            );
            c = c.child(hint(
                &format!(
                    "{} Set advertised.listeners on the broker to an address clients can \
                     reach, or add this line to your hosts file: {line}",
                    rigel_model::hosts::unresolvable_message(
                        &k.advertised_host,
                        Some(&k.advertised_port.to_string()),
                        "broker"
                    )
                ),
                p,
            ));
            c = c.child(
                button(
                    SharedString::from(format!("compose-copy-hosts-{i}")),
                    "Copy hosts line",
                    None,
                    BtnKind::Secondary,
                    BtnSize::Sm,
                    false,
                    p,
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(line.clone()));
                })),
            );
        }
        // The Docker name: this computer may not find it by itself.
        if on && let Some(host) = needs_alias(r) {
            c = c.child(hint(
                &format!("This computer can't find the name `{host}` by itself."),
                p,
            ));
            c = c.child(match env {
                Some(e) => {
                    let alias_on = r.alias;
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(
                            check_box(format!("compose-alias-{i}"), alias_on, p).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(r) =
                                        this.compose.as_mut().and_then(|c| c.rows.get_mut(i))
                                    {
                                        r.alias = !r.alias;
                                    }
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(div().text_size(s(font::S)).text_color(p.c(p.text)).child(
                            SharedString::from(format!(
                                "Map `{host}` to 127.0.0.1 in {e} (your computer only; \
                                     the system hosts file is not touched)"
                            )),
                        ))
                }
                None => div().child(hint("Select an environment to add a host alias.", p)),
            });
        }
        c
    }
}

fn hint(text: &str, p: Palette) -> gpui::Div {
    div()
        .text_size(s(font::S))
        .text_color(p.c(p.faint))
        .child(SharedString::from(text.to_owned()))
}

/// A square tick box.
fn check_box(id: String, on: bool, p: Palette) -> gpui::Stateful<gpui::Div> {
    crate::qa::idiv(SharedString::from(id))
        .size(s(16.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(s(radius::S))
        .border_1()
        .border_color(p.c(if on { p.accent } else { p.border }))
        .bg(p.c(if on { p.accent } else { p.panel }))
        .cursor_pointer()
        .tab_index(0)
        .when(on, |b| b.child(icon("check", 12.0, p.c(p.on_accent))))
}

/// Read access for tests.
#[cfg(test)]
impl ConnWindow {
    /// The import screen is shown.
    pub fn composing(&self) -> bool {
        self.compose.is_some()
    }

    /// The import screen is reading or writing.
    pub fn compose_busy(&self) -> bool {
        self.compose.as_ref().is_some_and(|c| c.busy)
    }

    /// The error shown on the import screen.
    pub fn compose_error(&self) -> Option<String> {
        self.compose.as_ref().and_then(|c| c.error.clone())
    }

    /// `(service, ticked, supported, address)` per row.
    pub fn compose_rows(&self) -> Vec<(String, bool, bool, Option<String>)> {
        self.compose.as_ref().map_or_else(Vec::new, |c| {
            c.rows
                .iter()
                .map(|r| (r.svc.service.clone(), r.checked, r.supported(), r.address()))
                .collect()
        })
    }

    /// Whether the screen still holds anything read from the files (services, notes, the
    /// chosen `.env`).
    pub fn compose_holds_values(&self) -> bool {
        self.compose.as_ref().is_some_and(|c| {
            !c.rows.is_empty() || !c.also_read.is_empty() || c.env != EnvSource::Beside
        })
    }

    /// The `.env` line of the screen.
    pub fn compose_env_choice(&self) -> Option<EnvSource> {
        self.compose.as_ref().map(|c| c.env.clone())
    }

    /// Set the name of row `i`.
    pub fn compose_name(&self, i: usize, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(n) = self
            .compose
            .as_ref()
            .and_then(|c| c.rows.get(i))
            .and_then(|r| r.name.clone())
        {
            n.update(cx, |st, cx| st.set_value(name.to_owned(), window, cx));
        }
    }
}
