//! A database item hosted in an editor tab: the SQL editor is the Query
//! sub-tab, the grid and footer are the response pane, the connection is
//! chosen in the request bar. Sessions belong to the tab and close with it.

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Window, div};
use rigel_model::{DbSpec, Request};

use super::conn::DbContext;
use super::{DatabaseView, Level};
use crate::panels::protocols::tab::{Bar, Status, SubTab, Tone, Watch, page};
use crate::theme::{font, pal, s};

impl DatabaseView {
    /// Fill the tab from a saved `[db]` item: its connection and SQL.
    pub fn load_request(&mut self, req: &Request, _window: &mut Window, cx: &mut Context<Self>) {
        let d = req.db.clone().unwrap_or_default();
        self.hosted = true;
        if !d.connection.is_empty() {
            self.active = Some(d.connection.clone());
        }
        self.editor.update(cx, |e, cx| e.set_text(&d.sql, cx));
        cx.notify();
    }

    /// The saved item the tab currently describes (on top of `base`).
    pub fn to_request(&self, base: &Request, cx: &App) -> Request {
        let mut d = base.db.clone().unwrap_or_default();
        if let Some(c) = &self.active {
            d.connection = c.clone();
        }
        d.sql = self.editor.read(cx).text();
        let mut r = base.clone();
        r.db = Some(DbSpec { ..d });
        r
    }

    /// Point the tab at the collection and environment; connections reload
    /// only when they changed.
    pub fn tab_context(&mut self, ctx: DbContext, cx: &mut Context<Self>) {
        self.hosted = true;
        let first = self.ctx.is_none();
        let changed =
            self.ctx.as_ref().map(|c| (&c.root, &c.env_name)) != Some((&ctx.root, &ctx.env_name));
        if first || changed {
            self.set_context(ctx, cx);
        } else {
            self.ctx = Some(ctx);
        }
    }

    /// Replace the SQL of the item (tests).
    #[cfg(test)]
    pub fn tab_set_sql(&mut self, sql: &str, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.set_text(sql, cx));
        cx.notify();
    }

    pub(crate) fn tab_bar(&self, cx: &App) -> Bar {
        let running = self.running.is_some();
        let _ = cx;
        Bar {
            badge: "DB".into(),
            target: None,
            placeholder: "Select a connection",
            target_text: self.active.clone().unwrap_or_default(),
            kinds: Vec::new(),
            kind_ix: 0,
            choices: self.conns.iter().map(|(n, _)| n.clone()).collect(),
            action: if running { "Cancel" } else { "Run" }.into(),
            busy: running,
            icon: if running { "circle-stop" } else { "play" },
        }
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
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.hosted = true;
        let p = pal(cx);
        match id {
            "query" => {
                let overlay = self.confirm_overlay(p, cx);
                Some(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .size_full()
                        .min_h_0()
                        .child(self.editor_pane(p, cx))
                        .children(overlay)
                        .into_any_element(),
                )
            }
            "connection" => {
                // The New connection form, right here: a tab is often the only place the
                // user is (scratch mode), so pointing at another window was a dead end.
                if matches!(self.mode, super::Mode::NewConn) {
                    let status = self.status.clone().map(|(m, l)| {
                        let c = match l {
                            Level::Error => p.c(p.err),
                            Level::Ok => p.c(p.ok),
                            _ => p.c(p.muted),
                        };
                        div()
                            .id("dbtab-form-status")
                            .px(s(16.))
                            .py(s(6.))
                            .text_size(s(font::S))
                            .text_color(c)
                            .child(m)
                            .into_any_element()
                    });
                    return Some(
                        div()
                            .flex()
                            .flex_col()
                            .size_full()
                            .min_h_0()
                            .child(self.form_panel(p, cx))
                            .children(status)
                            .into_any_element(),
                    );
                }
                let top = self.top_bar(p, cx);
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
                for (ix, (name, cfg)) in self.conns.iter().enumerate() {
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
                Some(page("db-p-connection", vec![top, list.into_any_element()]))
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
            self.run(false, cx);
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
        if let Some((name, _)) = self.conns.get(ix) {
            let name = name.clone();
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
