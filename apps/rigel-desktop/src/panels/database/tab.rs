//! A database item hosted in an editor tab: the SQL editor is the Query
//! sub-tab, the grid and footer are the response pane, the connection is
//! chosen in the request bar. Sessions belong to the tab and close with it.

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, MouseButton, Window, div};
use gpui_component::input::{InputEvent, InputState};
use rigel_model::{DbSpec, Request};
use rigel_script::VariableScopes;

use super::conn::DbContext;
use super::{DatabaseView, Level};
use crate::panels::protocols::tab::{Bar, Status, SubTab, Tone, Watch, page};
use crate::theme::{font, pal, s};

impl DatabaseView {
    /// Fill the tab from a saved `[db]` item: its connection, SQL and params.
    pub fn load_request(&mut self, req: &Request, window: &mut Window, cx: &mut Context<Self>) {
        let d = req.db.clone().unwrap_or_default();
        self.hosted = true;
        if !d.connection.is_empty() {
            self.active = Some(d.connection.clone());
        }
        self.editor.update(cx, |e, cx| e.set_text(&d.sql, cx));
        self.params.clear();
        self._param_subs.clear();
        for v in &d.params {
            self.push_param(v.clone(), window, cx);
        }
        cx.notify();
    }

    /// The saved item the tab currently describes (on top of `base`): the selected
    /// connection, the SQL and the Params rows.
    pub fn to_request(&self, base: &Request, cx: &App) -> Request {
        let mut d = base.db.clone().unwrap_or_default();
        if let Some(c) = &self.active {
            d.connection = c.clone();
        }
        d.sql = self.editor.read(cx).text();
        d.params = self.param_values(cx);
        let mut r = base.clone();
        r.db = Some(DbSpec { ..d });
        r
    }

    /// The Params rows' values, in order.
    pub(crate) fn param_values(&self, cx: &App) -> Vec<String> {
        self.params
            .iter()
            .map(|i| i.read(cx).value().to_string())
            .collect()
    }

    /// Add a Params row holding `value`.
    fn push_param(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Value, or {{variable}}")
                .default_value(value)
        });
        crate::widgets::var_complete::attach_input(&input, window, cx);
        // An edited value marks the tab dirty (the host observes this view).
        let sub = cx.subscribe(&input, |_: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        self.params.push(input);
        self._param_subs.push(sub);
    }

    /// "+ Add param".
    pub(crate) fn add_param(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.push_param(String::new(), window, cx);
        cx.notify();
    }

    /// Remove Params row `ix`.
    pub(crate) fn remove_param(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.params.len() {
            self.params.remove(ix);
            drop(self._param_subs.remove(ix));
            cx.notify();
        }
    }

    /// The placeholder style of the selected connection (`None`: a document store).
    pub(crate) fn param_style(&self) -> Option<super::params::Style> {
        let kind = self
            .active
            .as_deref()
            .map(|n| self.kind_of(n))
            .unwrap_or_default();
        super::params::style(&kind)
    }

    /// `{{variables}}` written in the SQL that "Turn into a parameter" can convert (SQL
    /// connections only: document statements take variables escaped).
    pub(crate) fn convertible_vars(&self, cx: &App) -> Vec<String> {
        if self.param_style().is_none() {
            return Vec::new();
        }
        super::params::sql_variables(&self.editor.read(cx).text())
    }

    /// "Turn {{name}} into a parameter": the SQL gets the driver's placeholder, the Params
    /// table a `{{name}}` row (resolved and bound at run time).
    pub(crate) fn turn_into_param(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(style) = self.param_style() else {
            return;
        };
        let mut values = self.param_values(cx);
        let sql = self.editor.read(cx).text();
        let Some(new_sql) = super::params::to_parameter(&sql, name, style, &mut values) else {
            return;
        };
        self.editor.update(cx, |e, cx| e.set_text(&new_sql, cx));
        self.params.clear();
        self._param_subs.clear();
        for v in values {
            self.push_param(v, window, cx);
        }
        if self
            .status
            .as_ref()
            .is_some_and(|(m, l)| *l == Level::Error && m.contains("{{"))
        {
            self.status = None;
        }
        cx.notify();
    }

    /// Run of the item (Run button, Cmd+Enter): pre-request scripts (by the host), then
    /// the statement with its Params resolved from the variables and bound, then the tests
    /// (the host runs them on the result). Ad-hoc text in the Database window uses
    /// [`DatabaseView::run`] instead.
    pub(crate) fn item_run(&mut self, all: bool, cx: &mut Context<Self>) {
        let stmts = self.statements(all, cx);
        if self.active.is_none() {
            self.set_status("Select a connection first", Level::Info);
            cx.notify();
            return;
        }
        if stmts.is_empty() {
            self.set_status("Nothing to run", Level::Info);
            cx.notify();
            return;
        }
        self.refused = None;
        if self.host_scripts {
            self.awaiting_pre = Some(stmts);
            self.set_status("Running pre-request scripts…", Level::Info);
            cx.emit(super::DbEvent::RunItem);
            cx.notify();
            return;
        }
        let vars = self
            .ctx
            .as_ref()
            .map(|c| c.scopes.clone())
            .unwrap_or_default();
        self.run_bound(stmts, &vars, cx);
    }

    /// The host ran the item's pre-request scripts: `vars` are the variables they left
    /// (environment, run values), `error` a failed script (the statement is not sent, as
    /// in a collection run).
    pub(crate) fn item_pre_done(
        &mut self,
        vars: Option<VariableScopes>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(stmts) = self.awaiting_pre.take() else {
            return;
        };
        if let Some(e) = error {
            self.set_status(format!("Pre-request script failed: {e}"), Level::Error);
            cx.notify();
            return;
        }
        let vars = vars
            .or_else(|| self.ctx.as_ref().map(|c| c.scopes.clone()))
            .unwrap_or_default();
        self.run_bound(stmts, &vars, cx);
    }

    /// Resolve the statements and Params the way a collection run does
    /// ([`rigel_engine::protocol::db_bind`]), then run them on the selected connection.
    fn run_bound(&mut self, stmts: Vec<String>, vars: &VariableScopes, cx: &mut Context<Self>) {
        let params = self.param_values(cx);
        let mut out = Vec::with_capacity(stmts.len());
        let mut bound = Vec::new();
        for sql in stmts {
            let spec = DbSpec {
                connection: String::new(),
                sql,
                params: params.clone(),
            };
            match rigel_engine::protocol::db_bind(&spec, vars) {
                Ok((sql, p)) => {
                    out.push(sql);
                    bound = p;
                }
                Err(e) => {
                    let names = super::params::sql_variables(&spec.sql);
                    let msg = match (names.first(), self.param_style()) {
                        (Some(n), Some(_)) => format!(
                            "{{{{{n}}}}} in SQL text is not sent (pasting values into SQL \
                             allows SQL injection). Click \"Turn {{{{{n}}}}} into a \
                             parameter\" under the editor"
                        ),
                        _ => e,
                    };
                    self.set_status(msg, Level::Error);
                    cx.notify();
                    return;
                }
            }
        }
        if let Some((ix, v)) = bound.iter().enumerate().find(|(_, v)| v.contains("{{")) {
            let env = self.env_name().unwrap_or("this environment").to_owned();
            self.set_status(
                format!("Param {} is {v}: no value in {env}", ix + 1),
                Level::Error,
            );
            cx.notify();
            return;
        }
        self.bound = bound;
        self.run_stmts(out, false, cx);
    }

    /// Point the tab at the collection and environment. Sessions reset only when
    /// those changed; the connection list is always re-read (in the background).
    pub fn tab_context(&mut self, ctx: DbContext, cx: &mut Context<Self>) {
        self.hosted = true;
        let first = self.ctx.is_none();
        let changed =
            self.ctx.as_ref().map(|c| (&c.root, &c.env_name)) != Some((&ctx.root, &ctx.env_name));
        if first || changed {
            self.set_context(ctx, cx);
        } else {
            self.ctx = Some(ctx);
            self.reload(cx);
        }
    }

    /// The item names a connection that has no `databases/<name>.toml` (once the list
    /// was read).
    pub(crate) fn missing_connection(&self) -> Option<&str> {
        let name = self.active.as_deref()?;
        (self.loaded && !self.conns.iter().any(|(n, _)| n == name)).then_some(name)
    }

    /// The problem shown under the request bar.
    pub(crate) fn tab_notice(&self) -> Option<String> {
        if !self.trusted() {
            return Some(super::conn::UNTRUSTED.into());
        }
        self.conn_problem()
    }

    /// "Create it": the New connection form with the missing name filled in.
    pub(crate) fn create_missing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.missing_connection().map(str::to_owned);
        self.open_form(window, cx);
        if let (Some(name), Some(input)) = (
            name,
            self.form
                .as_ref()
                .and_then(|f| f.input(super::model::Field::Name))
                .cloned(),
        ) {
            input.update(cx, |i, cx| i.set_value(name, window, cx));
        }
        self.goto = Some("connection");
        cx.notify();
    }

    /// Replace the SQL of the item (tests).
    #[cfg(test)]
    pub fn tab_set_sql(&mut self, sql: &str, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.set_text(sql, cx));
        cx.notify();
    }

    /// The Params table under the SQL editor: one row per placeholder, values may use
    /// `{{variables}}`; "Turn {{name}} into a parameter" for variables written in the SQL.
    pub(crate) fn params_pane(
        &self,
        p: crate::theme::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use gpui_component::input::Input;
        let style = self.param_style();
        let mut col = crate::ui::id_div("db-params")
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(4.))
            .px(s(12.))
            .py(s(6.))
            .border_t_1()
            .border_color(p.c(p.border));
        let Some(style) = style else {
            return col
                .child(div().text_size(s(font::XS)).text_color(p.c(p.faint)).child(
                    "This connection takes {{variables}} in the statement itself \
                             (escaped as JSON strings); it has no params.",
                ))
                .into_any_element();
        };
        let example = super::params::placeholder(style, 1);
        col = col.child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(
                    div()
                        .text_size(s(font::S))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Params"),
                )
                .child(
                    div()
                        .flex_1()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(format!(
                            "Bound to {example}… in order at run time; values may use \
                             {{{{variables}}}}"
                        )),
                )
                .child(
                    Self::btn(
                        "db-param-add",
                        "+ Add param",
                        "Add a parameter row",
                        false,
                        p,
                    )
                    .on_click(cx.listener(|t, _, w, cx| t.add_param(w, cx))),
                ),
        );
        for (ix, input) in self.params.iter().enumerate() {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .w(s(48.))
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(super::params::row_label(style, ix + 1)),
                    )
                    .child(
                        crate::ui::field_box(p)
                            .flex_1()
                            .child(Input::new(input).appearance(false).bordered(false)),
                    )
                    .child(
                        crate::ui::icon_btn(("db-param-remove", ix), "×", "Remove this param", p)
                            .on_click(cx.listener(move |t, _, _, cx| t.remove_param(ix, cx))),
                    ),
            );
        }
        let vars = self.convertible_vars(cx);
        if !vars.is_empty() {
            let mut row = div().flex().flex_wrap().items_center().gap(s(6.)).child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.warn))
                    .child("Variables in SQL text are not sent (SQL injection):"),
            );
            for (ix, n) in vars.into_iter().enumerate() {
                let name = n.clone();
                row = row.child(
                    crate::ui::id_div(("db-to-param", ix))
                        .px(s(8.))
                        .h(s(22.))
                        .flex()
                        .items_center()
                        .rounded(s(crate::theme::radius::M))
                        .border_1()
                        .border_color(p.c(p.accent))
                        .text_color(p.c(p.accent))
                        .text_size(s(font::S))
                        .cursor_pointer()
                        .tooltip(crate::ui::tip(format!(
                            "Replace {{{{{n}}}}} with {example}-style placeholders and add a \
                             Params row {{{{{n}}}}}"
                        )))
                        .on_click(cx.listener(move |t, _, w, cx| t.turn_into_param(&name, w, cx)))
                        .child(format!("Turn {{{{{n}}}}} into a parameter")),
                );
            }
            col = col.child(row);
        }
        col.into_any_element()
    }

    pub(crate) fn tab_bar(&self, cx: &App) -> Bar {
        let running = self.running.is_some();
        let _ = cx;
        Bar {
            badge: "DB".into(),
            target: None,
            placeholder: "Select a connection",
            target_text: match (self.missing_connection(), &self.active) {
                (Some(name), _) => format!("{name} (missing)"),
                (None, Some(a)) if self.conn_problem().is_some() => match self.env_name() {
                    Some(e) if self.not_set_up_env().is_some() => {
                        format!("{a} (not set up for {e})")
                    }
                    Some(e) => format!("{a} (not in {e})"),
                    None => a.clone(),
                },
                (None, a) => a.clone().unwrap_or_default(),
            },
            kinds: Vec::new(),
            kind_ix: 0,
            choices: self.visible().map(|(n, _)| n.clone()).collect(),
            action: if running { "Cancel" } else { "Run" }.into(),
            busy: running,
            icon: if running { "circle-stop" } else { "play" },
        }
    }

    /// "N more connections in other environments" under the request-bar dropdown.
    pub(crate) fn tab_hidden_hint(&self) -> Option<String> {
        let n = self.hidden_count();
        (n > 0).then(|| super::model::hidden_hint(n, self.env_name()))
    }

    pub(crate) fn tab_subtabs(&self) -> Vec<SubTab> {
        vec![
            SubTab::new("query", "Query"),
            SubTab::new("connection", "Connection"),
            SubTab::new("history", "History"),
        ]
    }

    pub(crate) fn tab_panel(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.hosted = true;
        // Screenshot-only (`--demo`, `RIGEL_DB_DEMO=tab-form`): the New connection form in
        // the tab's Connection sub-tab.
        if id == "connection"
            && self
                .demo
                .as_ref()
                .is_some_and(|(sc, st)| sc == "tab-form" && *st == 0)
            && self
                .ctx
                .as_ref()
                .is_some_and(|c| super::conn::is_demo_root(&c.root))
        {
            self.demo = Some(("tab-form".into(), 1));
            cx.defer_in(window, |t, w, cx| t.open_form(w, cx));
        }
        self.apply_pending_file(window, cx);
        self.apply_pending_tab(window, cx);
        self.apply_pending_sign_in(window, cx);
        let p = pal(cx);
        match id {
            "query" => {
                if std::mem::take(&mut self.focus_editor) {
                    self.editor.read(cx).focus(window);
                }
                let overlay = self.confirm_overlay(p, cx);
                Some(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .size_full()
                        .min_h_0()
                        .child(self.editor_pane(p, cx))
                        .child(self.params_pane(p, cx))
                        .children(overlay)
                        .into_any_element(),
                )
            }
            "connection" if matches!(self.mode, super::Mode::NewConn) => Some(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .size_full()
                    .min_h_0()
                    .child(self.form_panel(p, cx))
                    .child(self.form_status(p))
                    .children(self.dialog_el(p, cx))
                    .into_any_element(),
            ),
            "connection" => {
                let top = self.top_bar(p, cx);
                let trust = self.trust_callout(p, cx);
                let sign_in = self.sign_in_panel(p, cx);
                let missing = self.missing_callout(p, cx);
                let saved = self.saved_callout(p, cx);
                let mut list = div().flex().flex_col().gap(s(4.));
                list = list.child(
                    div().flex().child(
                        Self::btn(
                            "dbtab-new-conn",
                            "+ New connection",
                            "Add a database connection to this collection",
                            self.conns.is_empty(),
                            p,
                        )
                        .on_click(cx.listener(|t, _, w, cx| t.open_form(w, cx))),
                    ),
                );
                if self.conns.is_empty() {
                    list =
                        list.child(div().text_size(s(font::S)).text_color(p.c(p.faint)).child(
                            "No connections yet. Add one to query a database from this tab.",
                        ));
                }
                let visible: Vec<_> = self.visible().cloned().collect();
                for (ix, (name, cfg)) in visible.iter().enumerate() {
                    let on = self.active.as_deref() == Some(name.as_str());
                    let n = name.clone();
                    list = list.child(
                        div()
                            .id(("dbtab-conn", ix))
                            .flex()
                            .items_center()
                            .gap(s(10.))
                            .h(s(30.))
                            .px(s(10.))
                            .rounded(s(crate::theme::radius::M))
                            .cursor_pointer()
                            .border_1()
                            .border_color(if on { p.c(p.accent) } else { p.c(p.border) })
                            .when(on, |d| d.bg(p.c(p.selection)))
                            .hover(move |st| st.bg(p.c(p.raised)))
                            .on_mouse_down(MouseButton::Right, {
                                let n = n.clone();
                                cx.listener(move |t, e: &gpui::MouseDownEvent, _, cx| {
                                    t.open_conn_menu(e.position, &n, cx)
                                })
                            })
                            .on_click(cx.listener(move |t, _, w, cx| t.tab_choose_name(&n, w, cx)))
                            .child(div().text_color(p.c(p.text)).child(name.clone()))
                            .child(
                                div()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(cfg.kind.clone()),
                            ),
                    );
                }
                let hidden = self.hidden_count();
                if hidden > 0 {
                    list = list.child(
                        div()
                            .id("dbtab-hidden")
                            .pt(s(4.))
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(super::model::hidden_hint(hidden, self.env_name())),
                    );
                }
                let mut parts = vec![top];
                parts.extend(trust);
                parts.extend(sign_in);
                parts.extend(missing);
                parts.extend(saved);
                let any = !visible.is_empty();
                parts.push(list.into_any_element());
                parts.extend(any.then(|| {
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child("Right-click a connection to edit, duplicate or delete it.")
                        .into_any_element()
                }));
                Some(
                    div()
                        .relative()
                        .size_full()
                        .min_h_0()
                        .child(page("db-p-connection", parts))
                        .children(self.dialog_el(p, cx))
                        .children(self.conn_menu_el(p, cx))
                        .into_any_element(),
                )
            }
            "history" => Some(
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .min_h_0()
                    .child(self.history_panel(p, cx))
                    .into_any_element(),
            ),
            _ => None,
        }
    }

    /// "Connection 'x' is not in this collection" with Create it / Pick another.
    fn missing_callout(
        &self,
        p: crate::theme::Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let problem = self.conn_problem()?;
        let in_collection = self.missing_connection().is_none();
        let name = self.active.clone().unwrap_or_default();
        let others = self.visible().next().is_some();
        let not_set_up = self.not_set_up_env();
        Some(
            crate::ui::id_div("dbtab-missing")
                .flex()
                .flex_col()
                .gap(s(8.))
                .p(s(12.))
                .rounded(s(crate::theme::radius::M))
                .border_1()
                .border_color(p.c(p.err).opacity(0.5))
                .bg(p.c(p.err).opacity(0.06))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .text_color(p.c(p.err))
                        .child(crate::ui::icon("circle-alert", 14.0, p.c(p.err)))
                        .child(problem),
                )
                .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                    if let Some(env) = &not_set_up {
                        format!(
                            "{name} has no values for {env}, so it is not used there (never \
                             another environment's values). Add {env} values to it, or pick \
                             another connection."
                        )
                    } else if in_collection {
                        format!(
                            "databases/{name}.toml lists the environments it exists in. Pick \
                                 a connection of this environment, or switch environments."
                        )
                    } else {
                        format!(
                            "This item uses databases/{name}.toml, which this collection does \
                                 not have. Create it here, or pick one of the collection's \
                                 connections."
                        )
                    },
                ))
                .child(
                    div()
                        .flex()
                        .gap(s(8.))
                        .when(!in_collection, |d| {
                            d.child(
                                Self::btn(
                                    "dbtab-create-missing",
                                    "Create it",
                                    "Open the New connection form with this name",
                                    true,
                                    p,
                                )
                                .on_click(cx.listener(|t, _, w, cx| t.create_missing(w, cx))),
                            )
                        })
                        .when_some(not_set_up.clone(), |d, env| {
                            d.child(
                                Self::btn(
                                    "dbtab-add-env-values",
                                    &format!("Add {env} values"),
                                    "Open this connection's editor on the environment's tab",
                                    true,
                                    p,
                                )
                                .on_click(cx.listener(|t, _, w, cx| t.add_env_values(w, cx))),
                            )
                        })
                        .when(others || not_set_up.is_some(), |d| {
                            d.child(
                                Self::btn(
                                    "dbtab-pick-other",
                                    if not_set_up.is_some() {
                                        "Pick another connection"
                                    } else {
                                        "Pick another"
                                    },
                                    "Choose another connection for this item",
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |t, _, _, cx| {
                                        t.open_choices = true;
                                        cx.notify();
                                    },
                                )),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn tab_resp_tabs(&self) -> Vec<&'static str> {
        vec!["Results"]
    }

    pub(crate) fn tab_response(&mut self, _ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(self.grid_view(p, cx)),
            )
            .child(self.footer(p, cx))
            .into_any_element()
    }

    pub(crate) fn tab_status(&self, _cx: &App) -> Status {
        let g = &self.grid;
        let (text, tone) = match &self.status {
            _ if self.running.is_some() => ("Running".to_owned(), Tone::Warn),
            Some((_, Level::Error)) if !matches!(self.mode, super::Mode::NewConn) => {
                ("Failed".to_owned(), Tone::Err)
            }
            _ if !g.columns.is_empty() => ("Done".to_owned(), Tone::Ok),
            _ => ("Ready".to_owned(), Tone::Faint),
        };
        let mut stats = Vec::new();
        if !g.columns.is_empty() {
            stats.push((
                "Rows",
                format!("{}{}", g.rows.len(), if g.truncated { "+" } else { "" }),
            ));
            stats.push(("Time", format!("{} ms", g.elapsed_ms)));
        }
        Status { text, tone, stats }
    }

    /// The finished result as scripts see it: `{ "rows": [{col: value}] }`.
    pub(crate) fn script_snapshot(&self, _cx: &App) -> Option<(u64, serde_json::Value, String)> {
        if self.result_rev == 0 {
            return None;
        }
        let names: Vec<&str> = self.grid.columns.iter().map(|c| c.name.as_str()).collect();
        let rows: Vec<serde_json::Value> = self
            .grid
            .rows
            .iter()
            .map(|r| {
                let mut o = serde_json::Map::new();
                for (n, v) in names.iter().zip(r) {
                    o.insert((*n).to_owned(), v.to_json());
                }
                serde_json::Value::Object(o)
            })
            .collect();
        let summary = crate::model::count_noun(rows.len(), "row", "rows");
        Some((
            self.result_rev,
            serde_json::json!({ "rows": rows }),
            summary,
        ))
    }

    pub(crate) fn tab_primary(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.cancel(cx);
        } else {
            self.item_run(false, cx);
        }
    }

    pub(crate) fn tab_stop(&mut self, cx: &mut Context<Self>) {
        self.cancel(cx);
    }

    pub(crate) fn tab_close(&mut self, cx: &mut Context<Self>) {
        self.cancel(cx);
        self.close_sessions();
    }

    pub(crate) fn tab_choose(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.visible().nth(ix).map(|(n, _)| n.clone());
        if let Some(name) = name {
            self.tab_choose_name(&name, window, cx);
        }
    }

    /// Use connection `name` for this item (the SQL stays).
    pub(crate) fn tab_choose_name(
        &mut self,
        name: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active.as_deref() != Some(name) {
            self.active = Some(name.to_owned());
            self.grid = super::model::Grid::default();
            self.status = None;
        }
        cx.notify();
    }

    pub(crate) fn tab_watch(&self) -> Watch {
        Watch {
            inputs: Vec::new(),
            editors: vec![self.editor.clone()],
        }
    }
}
