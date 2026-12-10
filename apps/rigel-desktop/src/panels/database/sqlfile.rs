//! "Run SQL file…": import a `.sql` file (picked or dropped), preview its statements
//! (split for the connection's dialect: strings, comments, Postgres dollar quotes, MySQL
//! `DELIMITER`, SQL Server `GO`), choose which to run, stop at the first error or keep
//! going, and see a result per statement.
//!
//! It runs on the selected connection in the active environment, through the same guards
//! as typed SQL: read-only until "Allow writes", and a production write asks for the
//! typed connection name first.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, div};
use rigel_db::{
    Dialect, OnError, ScriptOptions, ScriptStatement, StatementOutcome, StatementStatus,
};

use super::model::{self, Guard};
use super::{DatabaseView, Level, Mode};
use crate::exec::runtime;
use crate::theme::{Palette, font, radius, s};
use crate::ui::{empty_state, icon, icon_btn};

/// Largest file opened (bytes).
const MAX_FILE: u64 = 50 * 1024 * 1024;

/// An imported SQL file and its run.
pub(super) struct SqlFile {
    /// The file.
    pub path: PathBuf,
    /// Its statements.
    pub stmts: Vec<ScriptStatement>,
    /// Which statements run.
    pub selected: Vec<bool>,
    /// Keep going after a failure.
    pub keep_going: bool,
    /// Result per statement (after a run).
    pub results: Vec<Option<StatementOutcome>>,
    /// A run is in flight.
    pub running: bool,
    /// Waiting for the connection to open; then run (`true`: production confirmed).
    pub waiting: Option<bool>,
    /// Connection the statements were split for.
    pub conn: String,
}

impl SqlFile {
    /// Indexes of the selected statements.
    pub fn chosen(&self) -> Vec<usize> {
        self.selected
            .iter()
            .enumerate()
            .filter_map(|(i, on)| on.then_some(i))
            .collect()
    }
}

/// True for a path that looks like a SQL script.
pub fn is_sql_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
}

/// Split `text` for connection `kind` into the file's statements.
pub fn statements(text: &str, kind: &str) -> Vec<ScriptStatement> {
    rigel_db::split_script(text, Dialect::for_kind(kind))
}

impl DatabaseView {
    /// "Run SQL file…": pick a `.sql` file.
    pub(super) fn pick_sql_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open SQL file".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update(cx, |this, cx| this.open_sql_file(p, cx)).ok();
            }
        })
        .detach();
    }

    /// Files dropped on the window: the first `.sql` one opens.
    pub(super) fn drop_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if let Some(p) = paths.iter().find(|p| is_sql_path(p)) {
            self.open_sql_file(p.clone(), cx);
        } else if !paths.is_empty() {
            self.set_status("Drop a .sql file to run it", Level::Info);
            cx.notify();
        }
    }

    /// Read `path` off the UI thread and preview its statements.
    pub(super) fn open_sql_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(conn) = self.active.clone() else {
            self.set_status(
                "Select a connection first, then open the SQL file",
                Level::Info,
            );
            cx.notify();
            return;
        };
        let kind = self.kind_of(&conn);
        let p2 = path.clone();
        let job = runtime().spawn_blocking(move || -> Result<Vec<ScriptStatement>, String> {
            let meta = std::fs::metadata(&p2).map_err(|e| e.to_string())?;
            if meta.len() > MAX_FILE {
                return Err(format!(
                    "the file is {} MB; the limit is {} MB (use `rigel db run-file`)",
                    meta.len() >> 20,
                    MAX_FILE >> 20
                ));
            }
            let text = std::fs::read_to_string(&p2).map_err(|e| e.to_string())?;
            Ok(statements(&text, &kind))
        });
        self.set_status(format!("Reading {}…", path.display()), Level::Info);
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                match res {
                    Ok(stmts) if stmts.is_empty() => this.set_status(
                        format!("No SQL statements in {}", path.display()),
                        Level::Error,
                    ),
                    Ok(stmts) => {
                        let n = stmts.len();
                        this.sql_file = Some(SqlFile {
                            path: path.clone(),
                            selected: vec![true; n],
                            results: vec![None; n],
                            stmts,
                            keep_going: false,
                            running: false,
                            waiting: None,
                            conn,
                        });
                        this.mode = Mode::Main;
                        this.set_status(
                            format!(
                                "{} statement{} in {}",
                                n,
                                if n == 1 { "" } else { "s" },
                                file_name(&path)
                            ),
                            Level::Info,
                        );
                    }
                    Err(e) => this
                        .set_status(format!("Cannot open {}: {e}", path.display()), Level::Error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Close the SQL file view.
    pub(super) fn close_sql_file(&mut self, cx: &mut Context<Self>) {
        self.sql_file = None;
        cx.notify();
    }

    /// Run the selected statements. `confirmed` is true only straight after the typed
    /// production confirmation.
    pub(super) fn run_sql_file(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        let Some(name) = self.active.clone() else {
            self.set_status("Select a connection first", Level::Info);
            cx.notify();
            return;
        };
        if let Some(why) = self.conn_problem() {
            self.set_status(why, Level::Error);
            cx.notify();
            return;
        }
        if self.refuse_untrusted(cx) {
            return;
        }
        let Some(f) = self.sql_file.as_ref() else {
            return;
        };
        if f.running {
            return;
        }
        if f.conn != name {
            self.set_status(
                format!(
                    "The file was read for {}; open it again to run it on {name}",
                    f.conn
                ),
                Level::Error,
            );
            cx.notify();
            return;
        }
        let chosen = f.chosen();
        if chosen.is_empty() {
            self.set_status("Select at least one statement", Level::Info);
            cx.notify();
            return;
        }
        let texts: Vec<String> = chosen.iter().map(|&i| f.stmts[i].sql.clone()).collect();
        let kind = self.kind_of(&name);
        self.refused = None;
        match model::guard(
            &texts,
            &kind,
            self.allow_writes(),
            self.production(),
            confirmed,
        ) {
            Guard::Run => {}
            Guard::Refused(why) => {
                self.set_status(format!("Refused: {why}"), Level::Error);
                // "Allow writes for this session" runs the file again.
                self.refused = Some((name, Vec::new()));
                cx.notify();
                return;
            }
            Guard::NeedsConfirm { reason } => {
                self.typed.clear();
                self.confirm_file = true;
                self.mode = Mode::Confirm {
                    stmts: texts,
                    reason,
                };
                cx.notify();
                return;
            }
        }
        let Some(db) = self.sessions.get(&name).and_then(|s| s.db.clone()) else {
            if let Some(f) = self.sql_file.as_mut() {
                f.waiting = Some(confirmed);
            }
            self.connect(&name, None, cx);
            cx.notify();
            return;
        };
        let confirmed_flag = self.sessions.get(&name).map(|s| s.confirmed.clone());
        if let Some(c) = &confirmed_flag {
            c.store(confirmed, Ordering::SeqCst);
        }
        let Some(f) = self.sql_file.as_mut() else {
            return;
        };
        f.running = true;
        f.waiting = None;
        f.results = vec![None; f.stmts.len()];
        let stmts = f.stmts.clone();
        let opts = ScriptOptions {
            on_error: if f.keep_going {
                OnError::Continue
            } else {
                OnError::Stop
            },
            only: Some(chosen),
            query: None,
            sql_driver: !matches!(
                kind.to_ascii_lowercase().as_str(),
                "mongodb" | "mongo" | "redis" | "dynamodb" | "dynamo"
            ),
        };
        let total = texts.len();
        self.set_status(
            format!(
                "Running {total} statement{}…",
                if total == 1 { "" } else { "s" }
            ),
            Level::Info,
        );
        let job =
            runtime().spawn(async move { rigel_db::run_script(&db, &stmts, &opts, None).await });
        cx.spawn(async move |this, cx| {
            let out = job.await;
            if let Some(c) = confirmed_flag {
                c.store(false, Ordering::SeqCst);
            }
            this.update(cx, |this, cx| {
                let Some(f) = this.sql_file.as_mut() else {
                    return;
                };
                f.running = false;
                match out {
                    Ok(results) => {
                        let failed = results.iter().filter(|o| o.failed()).count();
                        let ran = results
                            .iter()
                            .filter(|o| !matches!(o.status, StatementStatus::Skipped(_)))
                            .count();
                        let first_err = results.iter().find_map(|o| match &o.status {
                            StatementStatus::Failed(e) => {
                                Some(format!("statement {} (line {}): {e}", o.index + 1, o.line))
                            }
                            _ => None,
                        });
                        for o in results {
                            let i = o.index;
                            if let Some(slot) = f.results.get_mut(i) {
                                *slot = Some(o);
                            }
                        }
                        match first_err {
                            Some(e) => this.set_status(
                                format!("{ran} run, {failed} failed. First error: {e}"),
                                Level::Error,
                            ),
                            None => {
                                this.result_rev += 1;
                                this.set_status(format!("{ran} statements run"), Level::Ok)
                            }
                        }
                    }
                    Err(e) => this.set_status(format!("The run stopped: {e}"), Level::Error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The connection a waiting file run needed is open: run it.
    pub(super) fn resume_sql_file(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(confirmed) = self
            .sql_file
            .as_ref()
            .filter(|f| f.conn == name)
            .and_then(|f| f.waiting)
        else {
            return;
        };
        if let Some(f) = self.sql_file.as_mut() {
            f.waiting = None;
        }
        self.run_sql_file(confirmed, cx);
    }

    /// The file view: statements with checkboxes and results, options and Run.
    pub(super) fn sql_file_panel(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let f = self.sql_file.as_ref()?;
        let n = f.stmts.len();
        let chosen = f.selected.iter().filter(|s| **s).count();
        let all_on = chosen == n;
        let header = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .px(s(12.))
            .h(s(38.))
            .flex_none()
            .border_b_1()
            .border_color(p.c(p.border))
            .child(icon("file", 14.0, p.c(p.muted)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(s(font::M))
                    .child(format!(
                        "{} · {} on {}",
                        file_name(&f.path),
                        plural(n),
                        f.conn
                    )),
            )
            .child(
                Self::btn(
                    "db-file-all",
                    if all_on { "Select none" } else { "Select all" },
                    "Select every statement, or none",
                    false,
                    p,
                )
                .on_click(cx.listener(move |t, _, _, cx| {
                    if let Some(f) = t.sql_file.as_mut() {
                        f.selected.iter_mut().for_each(|s| *s = !all_on);
                    }
                    cx.notify();
                })),
            )
            .child(
                Self::btn(
                    "db-file-keep-going",
                    if f.keep_going {
                        "On error: continue"
                    } else {
                        "On error: stop"
                    },
                    "Stop at the first failing statement, or run the rest anyway",
                    false,
                    p,
                )
                .on_click(cx.listener(|t, _, _, cx| {
                    if let Some(f) = t.sql_file.as_mut() {
                        f.keep_going = !f.keep_going;
                    }
                    cx.notify();
                })),
            )
            .child(
                Self::btn(
                    "db-file-run",
                    &if f.running {
                        "Running…".to_owned()
                    } else if all_on {
                        "Run all".to_owned()
                    } else {
                        format!("Run {chosen} selected")
                    },
                    "Run the selected statements in order on this connection",
                    true,
                    p,
                )
                .when(f.running || chosen == 0, |d| d.opacity(0.5))
                .on_click(cx.listener(|t, _, _, cx| t.run_sql_file(false, cx))),
            )
            .child(
                icon_btn("db-file-close", "@x", "Close the SQL file", p)
                    .on_click(cx.listener(|t, _, _, cx| t.close_sql_file(cx))),
            );
        let mut list = div()
            .id("db-file-stmts")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        if n == 0 {
            list = list.child(empty_state("No statements", "The file holds no SQL.", p));
        }
        for (i, st) in f.stmts.iter().enumerate() {
            let on = f.selected.get(i).copied().unwrap_or(false);
            let res = f.results.get(i).and_then(|r| r.as_ref());
            let (mark, color) = match res.map(|r| &r.status) {
                Some(StatementStatus::Failed(_)) => ("FAIL", p.err),
                Some(StatementStatus::Skipped(_)) => ("skip", p.faint),
                Some(_) => ("ok", p.ok),
                None => ("", p.faint),
            };
            let preview: String = st.sql.chars().take(600).collect();
            list = list.child(
                crate::ui::id_div(("db-file-stmt", i))
                    .flex()
                    .items_start()
                    .gap(s(8.))
                    .px(s(12.))
                    .py(s(6.))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .child(
                        crate::ui::id_div(("db-file-check", i))
                            .flex_none()
                            .mt(s(2.))
                            .size(s(14.))
                            .rounded(s(radius::S))
                            .border_1()
                            .border_color(p.c(if on { p.accent } else { p.border }))
                            .when(on, |d| d.bg(p.c(p.accent)))
                            .cursor_pointer()
                            .on_click(cx.listener(move |t, _, _, cx| {
                                if let Some(f) = t.sql_file.as_mut()
                                    && let Some(s) = f.selected.get_mut(i)
                                {
                                    *s = !*s;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .w(s(64.))
                            .flex_none()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(format!("#{} · L{}", i + 1, st.line)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(s(2.))
                            .child(
                                div()
                                    .font_family(font::MONO)
                                    .text_size(s(font::S))
                                    .line_clamp(4)
                                    .child(preview),
                            )
                            .children(res.map(|r| {
                                let text = r.summary();
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(s(6.))
                                    .text_size(s(font::XS))
                                    .text_color(p.c(color))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(format!("{} ms · {text}", r.elapsed_ms)),
                                    )
                                    .when(r.failed(), |d| {
                                        d.child(crate::widgets::errors::copy_btn(
                                            ("db-file-err-copy", i),
                                            format!(
                                                "statement {} (line {}): {text}\n\n{}",
                                                i + 1,
                                                st.line,
                                                st.sql
                                            ),
                                            p,
                                        ))
                                    })
                            })),
                    )
                    .child(
                        div()
                            .w(s(34.))
                            .flex_none()
                            .text_size(s(font::XS))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(color))
                            .child(mark),
                    ),
            );
        }
        Some(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(header)
                .child(list)
                .into_any_element(),
        )
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

fn plural(n: usize) -> String {
    format!("{n} statement{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::database::tests_view::{collection, seed};
    use gpui::TestAppContext;

    fn settle<V: 'static>(
        view: &gpui::Entity<V>,
        vcx: &mut gpui::VisualTestContext,
        done: impl Fn(&V) -> bool,
    ) {
        for _ in 0..200 {
            vcx.run_until_parked();
            if view.read_with(vcx, |v, _| done(v)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    #[gpui::test]
    async fn sql_file_previews_guards_writes_and_runs_per_statement(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let ctx = collection(dir.path());
        crate::exec::runtime().block_on(seed(&ctx));
        let file = dir.path().join("fix.sql");
        std::fs::write(
            &file,
            "-- fixture\nINSERT INTO users (id, email) VALUES (10, 'a@x.io');\n\
             SELECT nope FROM users;\nINSERT INTO users (id, email) VALUES (11, 'b@x.io');\n",
        )
        .unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::set_dark(cx, true);
        });
        let (view, vcx) = cx.add_window_view(DatabaseView::new);
        view.update(vcx, |v, cx| v.set_context(ctx, cx));
        settle(&view, vcx, |v| !v.conns.is_empty());
        view.update(vcx, |v, cx| v.click_connection("seed", cx));
        settle(&view, vcx, |v| {
            v.sessions.get("seed").is_some_and(|s| s.db.is_some())
        });

        // Preview: three statements with their lines.
        view.update(vcx, |v, cx| v.open_sql_file(file.clone(), cx));
        settle(&view, vcx, |v| v.sql_file.is_some());
        view.read_with(vcx, |v, _| {
            let f = v.sql_file.as_ref().unwrap();
            assert_eq!(f.stmts.len(), 3);
            assert_eq!(
                f.stmts.iter().map(|s| s.line).collect::<Vec<_>>(),
                [2, 3, 4]
            );
        });

        // Read-only session: the writes are refused before anything runs.
        view.update(vcx, |v, cx| v.run_sql_file(false, cx));
        view.read_with(vcx, |v, _| {
            let (m, _) = v.status.clone().unwrap();
            assert!(m.starts_with("Refused"), "{m}");
            assert!(
                v.sql_file
                    .as_ref()
                    .unwrap()
                    .results
                    .iter()
                    .all(|r| r.is_none())
            );
        });

        // Allow writes: the file runs again and stops at the failing statement.
        view.update(vcx, |v, cx| v.allow_writes_and_rerun(cx));
        settle(&view, vcx, |v| {
            v.sql_file
                .as_ref()
                .is_some_and(|f| !f.running && f.results.iter().any(|r| r.is_some()))
        });
        view.read_with(vcx, |v, _| {
            let f = v.sql_file.as_ref().unwrap();
            let st: Vec<_> = f
                .results
                .iter()
                .map(|r| r.as_ref().map(|o| o.status.clone()))
                .collect();
            assert!(
                matches!(st[0], Some(StatementStatus::Affected(1))),
                "{st:?}"
            );
            assert!(matches!(st[1], Some(StatementStatus::Failed(_))), "{st:?}");
            assert!(matches!(st[2], Some(StatementStatus::Skipped(_))), "{st:?}");
        });

        // Only the last statement, continue on error: it runs.
        view.update(vcx, |v, cx| {
            let f = v.sql_file.as_mut().unwrap();
            f.selected = vec![false, false, true];
            f.keep_going = true;
            v.run_sql_file(false, cx);
        });
        settle(&view, vcx, |v| {
            v.sql_file
                .as_ref()
                .is_some_and(|f| !f.running && f.results[2].is_some())
        });
        view.read_with(vcx, |v, _| {
            let f = v.sql_file.as_ref().unwrap();
            assert!(matches!(
                f.results[2].as_ref().unwrap().status,
                StatementStatus::Affected(1)
            ));
            assert!(matches!(
                f.results[0].as_ref().unwrap().status,
                StatementStatus::Skipped(_)
            ));
        });
    }

    #[test]
    fn sql_paths_and_dialect_split() {
        assert!(is_sql_path(Path::new("seed.SQL")));
        assert!(!is_sql_path(Path::new("seed.sqlite")));
        let pg =
            "CREATE FUNCTION f() RETURNS int AS $$ SELECT 1; $$ LANGUAGE sql;\n-- c;\nSELECT f();";
        let v = statements(pg, "postgres");
        assert_eq!(
            v.len(),
            2,
            "{:?}",
            v.iter().map(|s| &s.sql).collect::<Vec<_>>()
        );
        assert_eq!(v[1].line, 3);
        let my = "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END//\nDELIMITER ;\nCALL p();";
        assert_eq!(statements(my, "mysql").len(), 2);
    }
}
