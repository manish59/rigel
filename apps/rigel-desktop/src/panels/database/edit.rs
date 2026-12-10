//! Edit, Duplicate and Delete a saved connection: the right-click menu on a connection in
//! the Database window tree and in a database tab's Connection list, the prefilled form,
//! and the in-app confirmations (never an OS modal).

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, FontWeight, MouseButton, Pixels, Point, Window, anchored, div, px,
};
use rigel_db::ConnectionConfig;
use rigel_db::config::PortValue;

use super::conn::{self, DbContext};
use super::model::{self, Field};
use super::{DatabaseView, DbEvent, FormInputs, Level, Mode, NO_COLLECTION, SavePlan, ops};
use crate::exec::runtime;
use crate::theme::{Palette, font, radius, s};
use crate::ui::{menu_item, menu_sep};

/// The saved connection an open form edits.
pub(super) struct EditOf {
    /// Its name when the form opened.
    pub name: String,
    /// Its file as read when the form opened.
    pub config: ConnectionConfig,
}

/// An in-app confirmation over the Database view.
pub(super) enum Dialog {
    /// "Delete…": `uses` items name the connection.
    Delete { name: String, uses: usize },
    /// Save renames a connection that `uses` items name.
    Rename {
        old: String,
        new: String,
        uses: usize,
    },
}

/// The last connection edited, renamed or deleted (from any view). Every Database view
/// observes it: sessions on the old connection close (and reconnect after an edit), and a
/// view using a renamed connection follows the new name.
#[derive(Default)]
pub struct ConnEdited {
    /// Bumped on every change.
    pub n: u64,
    /// Collection root.
    pub root: PathBuf,
    /// Name before the change.
    pub old: String,
    /// Name after the change; `None` when deleted.
    pub new: Option<String>,
}

impl gpui::Global for ConnEdited {}

/// Tell every Database view that connection `old` of `root` changed.
fn conn_edited(cx: &mut App, root: PathBuf, old: String, new: Option<String>) {
    let n = cx.try_global::<ConnEdited>().map_or(0, |g| g.n);
    cx.set_global(ConnEdited {
        n: n + 1,
        root,
        old,
        new,
    });
}

/// Hint of `f` in the form: an edited credential keeps its saved value when left empty.
pub(super) fn form_hint(fi: &FormInputs, f: Field, existing: bool) -> String {
    if keeps_saved(fi, f, existing) {
        model::KEEP_HINT.into()
    } else if fi.copied_from.is_some()
        && (f == Field::User || (!existing && matches!(f, Field::Password | Field::Url)))
    {
        super::copy::COPY_HINT.into()
    } else {
        model::field_hint(&fi.kind, f, existing)
    }
}

/// `f` is a credential with a saved value in the edited connection.
pub(super) fn keeps_saved(fi: &FormInputs, f: Field, existing: bool) -> bool {
    let Some(e) = &fi.edit else {
        return false;
    };
    match f {
        Field::User => e.config.user_var.is_some(),
        Field::Password => !existing && e.config.password_var.is_some(),
        Field::Url => !existing && e.config.url_var.is_some(),
        _ => false,
    }
}

/// Credential fields left empty keep their saved values (the form reads them as such).
pub(super) fn saved_secrets(fi: &FormInputs) -> Vec<Field> {
    [Field::User, Field::Password, Field::Url]
        .into_iter()
        .filter(|f| keeps_saved(fi, *f, fi.existing_secret))
        .collect()
}

/// `c` (what the form built) on top of `base`: settings the form does not show stay.
pub(super) fn merge_into(base: &ConnectionConfig, c: &mut ConnectionConfig) {
    let mut merged = base.clone();
    merged.kind = c.kind.clone();
    merged.host = c.host.take();
    merged.port = c.port.take();
    merged.database = c.database.take();
    merged.user = c.user.take();
    merged.user_var = c.user_var.take();
    merged.password_var = c.password_var.take();
    merged.url_var = c.url_var.take();
    merged.environments = std::mem::take(&mut c.environments);
    for k in ["region", "endpoint", "profile"] {
        merged.options.shift_remove(k);
    }
    merged.options.extend(std::mem::take(&mut c.options));
    // Sections: what the form shows comes from the form; other keys of a section written
    // by hand (TLS, limits, a section's own `*_var`) stay.
    let mut sections = std::mem::take(&mut c.env);
    for (env, old) in &base.env {
        let Some(new) = sections.get_mut(env) else {
            continue;
        };
        for (k, v) in old {
            match k.as_str() {
                // The form owns these: clearing one on the tab removes it from the file.
                "host" | "port" | "database" | "user" => {}
                // The empty marker the form writes beside an environment's own `user`.
                "user_var" if v.as_str() == Some("") => {}
                "options" => {
                    let (Some(ov), Some(nv)) = (
                        v.as_table(),
                        new.entry("options")
                            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                            .as_table_mut(),
                    ) else {
                        continue;
                    };
                    for (ok, oval) in ov {
                        if !["region", "endpoint", "profile"].contains(&ok.as_str()) {
                            nv.entry(ok.clone()).or_insert_with(|| oval.clone());
                        }
                    }
                    if nv.is_empty() {
                        new.remove("options");
                    }
                }
                _ => {
                    new.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
    }
    merged.env = sections;
    *c = merged;
}

fn port_text(p: &Option<PortValue>) -> String {
    match p {
        Some(PortValue::Num(n)) => n.to_string(),
        Some(PortValue::Text(t)) => t.clone(),
        None => String::new(),
    }
}

impl DatabaseView {
    // ---- context menu ---------------------------------------------------------------

    /// Right-click on connection `name`.
    pub(super) fn open_conn_menu(
        &mut self,
        pos: Point<Pixels>,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        self.conn_menu = Some((pos, name.to_owned()));
        cx.notify();
    }

    /// The open right-click menu: Edit connection…, Duplicate, Delete….
    pub(super) fn conn_menu_el(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (pos, name) = self.conn_menu.clone()?;
        let (n1, n2, n3) = (name.clone(), name.clone(), name);
        let item = |ix: usize, icon: &str, text: &str, danger: bool| {
            menu_item(("db-conn-menu", ix), Some(icon), text, None, danger, p)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        let menu = div()
            .id("db-conn-menu")
            .w(s(210.))
            .p(s(4.))
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .occlude()
            .on_mouse_down_out(cx.listener(|t, _, _, cx| {
                t.conn_menu = None;
                cx.notify();
            }))
            .child(
                item(0, "pencil", "Edit connection…", false).on_click(cx.listener(
                    move |t, _, w, cx| {
                        t.conn_menu = None;
                        t.open_edit(&n1, w, cx);
                    },
                )),
            )
            .child(
                item(1, "copy", "Duplicate", false).on_click(cx.listener(move |t, _, _, cx| {
                    t.conn_menu = None;
                    t.duplicate(&n2, cx);
                })),
            )
            .child(menu_sep(p))
            .child(item(2, "trash-2", "Delete…", true).on_click(cx.listener(
                move |t, _, _, cx| {
                    t.conn_menu = None;
                    t.ask_delete(&n3, cx);
                },
            )));
        // No `deferred`: the Database window already draws inside a deferred sheet, and
        // gpui cannot nest them. As the view's last child it paints on top.
        Some(
            anchored()
                .position(pos)
                .snap_to_window()
                .child(menu)
                .into_any_element(),
        )
    }

    // ---- edit -----------------------------------------------------------------------

    /// "Edit connection…": read the file and the collection's environments, then open the
    /// form prefilled.
    pub(crate) fn open_edit(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_edit_in(name, None, window, cx);
    }

    /// Open the form on connection `name`, showing environment `env`'s tab when given
    /// ("Add <env> values").
    pub(super) fn open_edit_in(
        &mut self,
        name: &str,
        env: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
            self.set_status(NO_COLLECTION, Level::Error);
            cx.notify();
            return;
        };
        let n = name.to_owned();
        let job = runtime().spawn_blocking(move || {
            (
                rigel_db::load_connection(&crate::project_ui::conns(&root), &n)
                    .map_err(|e| e.to_string()),
                conn::load_envs(&root),
            )
        });
        let name = name.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            let Ok((cfg, envs)) = job.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| match cfg {
                Ok(cfg) => {
                    this.prefill_edit(&name, cfg, envs, window, cx);
                    if env.is_some() {
                        this.form_tab(env, window, cx);
                    }
                }
                Err(e) => {
                    this.set_status(e, Level::Error);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Open the form on connection `name`: kind, fields, environments and per-environment
    /// values from the files; credentials stay empty ("Leave empty to keep the saved value").
    pub(super) fn prefill_edit(
        &mut self,
        name: &str,
        cfg: ConnectionConfig,
        envs: Vec<model::EnvInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_form(window, cx);
        let gen_pw = model::secret_var_name(name, "PASSWORD");
        let gen_url = model::secret_var_name(name, "URL");
        let custom_pw = cfg.password_var.clone().filter(|v| *v != gen_pw);
        let custom_url = cfg.url_var.clone().filter(|v| *v != gen_url);
        let sqlite = cfg.kind == "sqlite";
        let opt = |k: &str| cfg.options.get(k).cloned().unwrap_or_default();
        let values = [
            (Field::Name, name.to_owned()),
            (Field::Host, cfg.host.clone().unwrap_or_default()),
            (Field::Port, port_text(&cfg.port)),
            (
                Field::Database,
                if sqlite {
                    String::new()
                } else {
                    cfg.database.clone().unwrap_or_default()
                },
            ),
            (
                Field::File,
                if sqlite {
                    cfg.database.clone().unwrap_or_default()
                } else {
                    String::new()
                },
            ),
            (Field::User, cfg.user.clone().unwrap_or_default()),
            (Field::Password, custom_pw.clone().unwrap_or_default()),
            (Field::Url, custom_url.clone().unwrap_or_default()),
            (Field::Region, opt("region")),
            (Field::Endpoint, opt("endpoint")),
            (Field::Profile, opt("profile")),
        ];
        let Some(fi) = &mut self.form else {
            return;
        };
        fi.kind = cfg.kind.clone();
        // Default values, then each section's overrides (ADR 0027).
        let mut tabs: crate::widgets::env_tabs::EnvTabs<Field> =
            crate::widgets::env_tabs::EnvTabs::new(
                envs.iter()
                    .map(|e| crate::widgets::env_tabs::EnvTab {
                        name: e.name.clone(),
                        production: e.production,
                    })
                    .collect(),
            );
        for (f, v) in &values {
            if !matches!(f, Field::Password | Field::Url) {
                tabs.defaults.insert(*f, v.clone());
            }
        }
        for env in cfg.env.keys() {
            if let Some(key) = tabs.add_env(env) {
                tabs.overrides.insert(key, model::section_values(&cfg, env));
            }
        }
        fi.tabs = tabs;
        fi.envs = envs;
        fi.environments = cfg.environments.clone();
        fi.use_url = cfg.url_var.is_some() && model::offers_url(&cfg.kind);
        fi.existing_secret = custom_pw.is_some() || custom_url.is_some();
        fi.edit = Some(EditOf {
            name: name.to_owned(),
            config: cfg,
        });
        for (f, v) in values {
            if let Some(i) = fi.input(f).cloned() {
                i.update(cx, |i, cx| i.set_value(v, window, cx));
            }
        }
        self.sync_form_hints(window, cx);
        if self.hosted {
            self.goto = Some("connection");
        }
        self.status = None;
        cx.notify();
    }

    /// Edit mode: the file keeps what the form does not show (TLS, SSH, limits, other
    /// options), and credentials left empty keep their saved entries (following a rename).
    pub(super) fn carry_saved(&self, plan: &mut SavePlan) {
        let Some(fi) = &self.form else {
            return;
        };
        let Some(e) = &fi.edit else {
            // A copy keeps the source's other settings (no credentials).
            if let Some(base) = &fi.base {
                merge_into(base, &mut plan.config);
            }
            return;
        };
        let old = &e.config;
        let new_name = plan.name.clone();
        let map = |v: &String, what: &str| {
            if *v == model::secret_var_name(&e.name, what) {
                model::secret_var_name(&new_name, what)
            } else {
                v.clone()
            }
        };
        let use_url = fi.use_url && model::offers_url(&fi.kind);
        let fields = model::fields_for(&fi.kind, use_url);
        let c = &mut plan.config;
        if fields.contains(&Field::User)
            && c.user_var.is_none()
            && c.user.is_none()
            && let Some(v) = &old.user_var
        {
            c.user_var = Some(map(v, "USER"));
        }
        if !fi.existing_secret {
            if fields.contains(&Field::Password)
                && c.password_var.is_none()
                && let Some(v) = &old.password_var
            {
                c.password_var = Some(map(v, "PASSWORD"));
            }
            if fields.contains(&Field::Url)
                && c.url_var.is_none()
                && let Some(v) = &old.url_var
            {
                c.url_var = Some(map(v, "URL"));
            }
        }
        merge_into(old, c);
    }

    /// Save in edit mode: a rename asks first (with how many items follow), then writes.
    pub(super) fn edit_save(&mut self, ctx: DbContext, plan: SavePlan, cx: &mut Context<Self>) {
        let Some(old) = self
            .form
            .as_ref()
            .and_then(|f| f.edit.as_ref())
            .map(|e| e.name.clone())
        else {
            return;
        };
        if plan.name == old {
            self.commit_edit(ctx, plan, cx);
            return;
        }
        let root = ctx.root.clone();
        let o = old.clone();
        let job = runtime().spawn_blocking(move || ops::count_uses(&root, &o));
        let new = plan.name.clone();
        self.pending_save = Some((ctx, plan));
        cx.spawn(async move |this, cx| {
            let uses = job.await.unwrap_or(0);
            this.update(cx, |this, cx| {
                this.dialog = Some(Dialog::Rename { old, new, uses });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Write an edited connection. A rename writes the new file, points every item at it,
    /// moves the keychain entries, then removes the old file.
    fn commit_edit(&mut self, ctx: DbContext, plan: SavePlan, cx: &mut Context<Self>) {
        let Some(old) = self
            .form
            .as_ref()
            .and_then(|f| f.edit.as_ref())
            .map(|e| e.name.clone())
        else {
            return;
        };
        let create = self.form.as_ref().is_some_and(|f| f.create_file);
        let root = ctx.root.clone();
        let new = plan.name.clone();
        let written: Vec<(Option<String>, String)> = plan
            .secrets
            .iter()
            .map(|(e, n, _)| (e.clone(), n.clone()))
            .collect();
        let pairs: Vec<(String, String)> = ops::WHATS
            .iter()
            .map(|w| {
                (
                    model::secret_var_name(&old, w),
                    model::secret_var_name(&new, w),
                )
            })
            .collect();
        self.set_status(format!("Saving {new}…"), Level::Info);
        let (o, n, r) = (old.clone(), new.clone(), root.clone());
        let job = runtime().spawn_blocking(move || -> Result<(usize, Vec<String>), String> {
            super::save_plan(&r, plan, create).map_err(|e| e.msg)?;
            if n == o {
                return Ok((0, Vec::new()));
            }
            let uses = ops::rewrite_uses(&r, &o, &n)?;
            let (store, scope) = crate::panels::env::secrets::store_for(&r);
            let envs = ops::env_names(&r);
            let warnings = ops::move_secrets(store.as_ref(), &scope, &envs, &pairs, &written);
            let path = rigel_db::config::connection_path(&crate::project_ui::conns(&r), &o);
            std::fs::remove_file(&path)
                .map_err(|e| format!("Cannot remove {}: {e}", path.display()))?;
            Ok((uses, warnings))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                match res {
                    Ok((uses, warnings)) => {
                        this.mode = Mode::Main;
                        this.form = None;
                        let mut msg = format!("Saved {}/{new}.toml", super::CONN_DIR_SHOWN);
                        if new != old {
                            msg = format!(
                                "Renamed {old} to {new} ({} updated)",
                                crate::model::count_noun(uses, "request", "requests")
                            );
                        }
                        if let Some(w) = warnings.first() {
                            msg.push_str(&format!(". {w}"));
                        }
                        this.set_status(msg, Level::Ok);
                        conn_edited(cx, root, old, Some(new));
                        this.reload(cx);
                        super::connections_changed(cx);
                    }
                    Err(e) => this.set_status(e, Level::Error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// A connection changed somewhere (this view or another): close sessions on it and
    /// follow a rename. A session that was open reconnects once the list is re-read.
    pub(super) fn on_conn_edited(&mut self, cx: &mut Context<Self>) {
        let Some(g) = cx.try_global::<ConnEdited>() else {
            return;
        };
        if self.ctx.as_ref().is_none_or(|c| c.root != g.root) {
            return;
        }
        let (old, new) = (g.old.clone(), g.new.clone());
        let mut was_open = false;
        if let Some(mut sess) = self.sessions.remove(&old) {
            if let Some(db) = sess.db.take() {
                was_open = true;
                runtime().spawn(async move {
                    let _ = db.close().await;
                });
            }
            sess.connecting = false;
            if let Some(n) = &new {
                self.sessions.insert(n.clone(), sess);
            }
        }
        self.states.remove(&old);
        let active = self.active.as_deref() == Some(old.as_str());
        match &new {
            Some(n) => {
                if active && *n != old {
                    self.active = Some(n.clone());
                    if self.hosted {
                        cx.emit(DbEvent::Renamed {
                            old: old.clone(),
                            new: n.clone(),
                        });
                    }
                }
                if was_open {
                    self.reconnect_after_reload = Some(n.clone());
                }
            }
            None if active => {
                self.grid = model::Grid::default();
                if !self.hosted {
                    self.active = None;
                }
            }
            None => {}
        }
        self.rebuild_tree();
        cx.notify();
    }

    // ---- duplicate & delete -----------------------------------------------------------

    /// "Duplicate": `<name>-copy` with its own credential entries and environment values.
    pub(super) fn duplicate(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
            self.set_status(NO_COLLECTION, Level::Error);
            cx.notify();
            return;
        };
        let taken: Vec<String> = self.conns.iter().map(|(n, _)| n.clone()).collect();
        let new = ops::copy_name(name, &taken);
        let (n, nn) = (name.to_owned(), new.clone());
        let job = runtime().spawn_blocking(move || {
            let (store, scope) = crate::panels::env::secrets::store_for(&root);
            ops::duplicate_connection(&root, &n, &nn, store.as_ref(), &scope)
        });
        let name = name.to_owned();
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                match res {
                    Ok(()) => {
                        this.set_status(
                            format!("Duplicated {name} as {new} (databases/{new}.toml)"),
                            Level::Ok,
                        );
                        this.reload(cx);
                        super::connections_changed(cx);
                    }
                    Err(e) => this.set_status(e, Level::Error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// "Delete…": count the items that use it, then ask.
    pub(super) fn ask_delete(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
            return;
        };
        let n = name.to_owned();
        let job = runtime().spawn_blocking(move || ops::count_uses(&root, &n));
        let name = name.to_owned();
        cx.spawn(async move |this, cx| {
            let uses = job.await.unwrap_or(0);
            this.update(cx, |this, cx| {
                this.dialog = Some(Dialog::Delete { name, uses });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Delete confirmed: remove the file and its keychain entries (every environment).
    pub(super) fn confirm_delete(&mut self, name: &str, cx: &mut Context<Self>) {
        self.dialog = None;
        let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
            return;
        };
        let (n, r) = (name.to_owned(), root.clone());
        let job = runtime().spawn_blocking(move || {
            let (store, scope) = crate::panels::env::secrets::store_for(&r);
            let envs = ops::env_names(&r);
            ops::delete_connection(&r, &n, store.as_ref(), &scope, &envs)
        });
        let name = name.to_owned();
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                match res {
                    Ok(()) => {
                        this.set_status(
                            format!("Deleted databases/{name}.toml and its saved credentials"),
                            Level::Ok,
                        );
                        conn_edited(cx, root, name, None);
                        this.reload(cx);
                        super::connections_changed(cx);
                    }
                    Err(e) => this.set_status(e, Level::Error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Rename confirmed: write it all.
    pub(super) fn confirm_rename(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        if let Some((ctx, plan)) = self.pending_save.take() {
            self.commit_edit(ctx, plan, cx);
        }
        cx.notify();
    }

    pub(super) fn cancel_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        self.pending_save = None;
        cx.notify();
    }

    /// The open confirmation, drawn over the view.
    pub(super) fn dialog_el(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.dialog.as_ref()?;
        let requests = |n: usize| crate::model::count_noun(n, "request uses", "requests use");
        let (title, body, ok, danger) = match d {
            Dialog::Delete { name, uses } => (
                format!("Delete connection {name}?"),
                format!(
                    "This removes databases/{name}.toml and its saved user name, password and \
                     URL from the OS keychain, in every environment. {}",
                    match *uses {
                        0 => "No request uses it.".to_owned(),
                        1 => "1 request uses it; it will show the connection as missing until \
                              you pick another."
                            .to_owned(),
                        n => format!(
                            "{n} requests use it; they will show the connection as missing \
                             until you pick another."
                        ),
                    }
                ),
                "Delete",
                true,
            ),
            Dialog::Rename { old, new, uses } => (
                format!("Rename {old} to {new}?"),
                format!(
                    "{} The file becomes databases/{new}.toml and saved credentials move \
                     with it.",
                    match *uses {
                        0 => format!("No request uses {old}."),
                        n => format!(
                            "{} {old} in this project and will be updated to {new}.",
                            requests(n)
                        ),
                    }
                ),
                "Rename and save",
                false,
            ),
        };
        let del_name = match d {
            Dialog::Delete { name, .. } => Some(name.clone()),
            Dialog::Rename { .. } => None,
        };
        let ok_btn = Self::btn("db-dialog-ok", ok, ok, !danger, p)
            .when(danger, |b| {
                b.bg(p.c(p.err))
                    .text_color(gpui::white())
                    .border_color(p.c(p.err))
            })
            .on_click(cx.listener(move |t, _, _, cx| match &del_name {
                Some(n) => t.confirm_delete(&n.clone(), cx),
                None => t.confirm_rename(cx),
            }));
        Some(
            div()
                .id("db-dialog")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(p.c(p.bg).opacity(0.75))
                .occlude()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(s(10.))
                        .w(px(460.))
                        .p(s(18.))
                        .rounded(s(radius::L))
                        .bg(p.c(p.panel))
                        .border_1()
                        .border_color(if danger { p.c(p.err) } else { p.c(p.border) })
                        .shadow_lg()
                        .child(
                            div()
                                .text_size(s(font::L))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if danger { p.c(p.err) } else { p.c(p.text) })
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child(body),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(s(8.))
                                .pt(s(4.))
                                .child(
                                    Self::btn("db-dialog-cancel", "Cancel", "Keep it", false, p)
                                        .on_click(cx.listener(|t, _, _, cx| t.cancel_dialog(cx))),
                                )
                                .child(ok_btn),
                        ),
                )
                .into_any_element(),
        )
    }
}
