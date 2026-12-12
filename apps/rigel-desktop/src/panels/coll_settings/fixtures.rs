//! Fixtures tab: the collection's `fixtures/` files (JSON and CSV served by
//! `pm.fixtures.get`, SQL scripts for setup and cleanup hooks).

use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{ClipboardItem, Context, Div, IntoElement, Window, div};

use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, empty_state, label};
use crate::widgets::file_pick;

/// What kind of fixture a file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `pm.fixtures.get(name)` parses it.
    Json,
    /// `pm.fixtures.get(name)` returns its rows.
    Csv,
    /// A SQL script for setup (and `<name>.cleanup.sql` for teardown).
    Sql,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Json => "JSON",
            Kind::Csv => "CSV",
            Kind::Sql => "SQL",
        }
    }
}

/// One fixture file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fixture {
    /// Name without extension, `/`-separated (what `pm.fixtures.get` takes).
    pub name: String,
    /// Kind from the extension.
    pub kind: Kind,
    /// Path relative to the collection root.
    pub rel: String,
    /// Size in bytes.
    pub size: u64,
}

/// Directory name, as the engine uses it.
const DIR: &str = rigel_engine::fixtures::FIXTURES_DIR;
const MAX_PREVIEW: usize = 4000;

/// Every fixture below `<root>/fixtures`, sorted by name.
pub fn list(root: &Path) -> Vec<Fixture> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<Fixture>, depth: usize) {
        if depth > 6 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            if ft.is_dir() {
                walk(base, &path, out, depth + 1);
            } else if ft.is_file() {
                let kind = match path.extension().and_then(|x| x.to_str()) {
                    Some("json") => Kind::Json,
                    Some("csv") => Kind::Csv,
                    Some("sql") => Kind::Sql,
                    _ => continue,
                };
                let Ok(rel) = path.strip_prefix(base) else {
                    continue;
                };
                let rel_s = rel.to_string_lossy().replace('\\', "/");
                let name = rel.with_extension("").to_string_lossy().replace('\\', "/");
                out.push(Fixture {
                    name,
                    kind,
                    rel: format!("{DIR}/{rel_s}"),
                    size: e.metadata().map_or(0, |m| m.len()),
                });
            }
        }
    }
    let dir = root.join(DIR);
    let mut out = vec![];
    walk(&dir, &dir, &mut out, 0);
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// What reading a fixture found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspect {
    /// The file parses (SQL always does).
    pub valid: bool,
    /// One line: row count, columns or the parse error.
    pub summary: String,
    /// First part of the text.
    pub preview: String,
}

/// Parse a fixture file for the preview.
pub fn inspect(root: &Path, f: &Fixture) -> Inspect {
    let path = root.join(&f.rel);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            return Inspect {
                valid: false,
                summary: format!("Cannot read: {e}"),
                preview: String::new(),
            };
        }
    };
    let preview: String = text.chars().take(MAX_PREVIEW).collect();
    let (valid, summary) = match f.kind {
        Kind::Json => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(serde_json::Value::Array(a)) => (true, format!("JSON array, {} items", a.len())),
            Ok(serde_json::Value::Object(o)) => (true, format!("JSON object, {} keys", o.len())),
            Ok(_) => (true, "JSON value".to_owned()),
            Err(e) => (false, format!("Not valid JSON: {e}")),
        },
        Kind::Csv => match rigel_engine::fixtures::parse_csv(&text) {
            Ok(serde_json::Value::Array(rows)) => {
                let cols = rows
                    .first()
                    .and_then(|r| r.as_object())
                    .map_or(0, serde_json::Map::len);
                (true, format!("CSV, {} rows, {cols} columns", rows.len()))
            }
            Ok(_) => (true, "CSV".to_owned()),
            Err(e) => (false, format!("Not valid CSV: {e}")),
        },
        Kind::Sql => (
            true,
            format!("SQL script, {} statements", text.matches(';').count()),
        ),
    };
    Inspect {
        valid,
        summary,
        preview,
    }
}

/// A free file name for `file` inside `fixtures/` (`users.json`, `users-2.json`, ...).
pub fn free_name(root: &Path, file: &str) -> PathBuf {
    let dir = root.join(DIR);
    let p = Path::new(file);
    let stem = p.file_stem().and_then(|x| x.to_str()).unwrap_or("fixture");
    let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("json");
    let mut n = 1;
    loop {
        let name = if n == 1 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}-{n}.{ext}")
        };
        let cand = dir.join(&name);
        if !cand.exists() {
            return cand;
        }
        n += 1;
    }
}

/// Copy `src` (JSON, CSV or SQL) into `fixtures/`.
pub fn add(root: &Path, src: &Path) -> Result<Fixture, String> {
    let file = src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("no file name")?;
    let ext = src.extension().and_then(|x| x.to_str()).unwrap_or("");
    if !matches!(ext, "json" | "csv" | "sql") {
        return Err("Fixtures are .json, .csv or .sql files".into());
    }
    let dest = free_name(root, file);
    std::fs::create_dir_all(root.join(DIR)).map_err(|e| e.to_string())?;
    std::fs::copy(src, &dest).map_err(|e| format!("Cannot copy: {e}"))?;
    list(root)
        .into_iter()
        .find(|f| root.join(&f.rel) == dest)
        .ok_or_else(|| "copied, but not listed".into())
}

/// Create an empty JSON fixture.
pub fn create(root: &Path) -> Result<Fixture, String> {
    let dest = free_name(root, "fixture.json");
    std::fs::create_dir_all(root.join(DIR)).map_err(|e| e.to_string())?;
    std::fs::write(&dest, "[]\n").map_err(|e| e.to_string())?;
    list(root)
        .into_iter()
        .find(|f| root.join(&f.rel) == dest)
        .ok_or_else(|| "created, but not listed".into())
}

/// Delete a fixture file (only paths below `fixtures/`).
pub fn delete(root: &Path, f: &Fixture) -> Result<(), String> {
    if !f.rel.starts_with(&format!("{DIR}/")) || f.rel.contains("..") {
        return Err("Not a fixture path".into());
    }
    std::fs::remove_file(root.join(&f.rel)).map_err(|e| e.to_string())
}

/// The script line that reads the fixture, or the SQL hook snippets.
pub fn snippet(root: &Path, f: &Fixture) -> String {
    match f.kind {
        Kind::Json | Kind::Csv => format!("const data = rigel.fixtures.get({:?});", f.name),
        Kind::Sql => {
            let sql = std::fs::read_to_string(root.join(&f.rel)).unwrap_or_default();
            let lit = |s: &str| serde_json::to_string(s.trim()).unwrap_or_default();
            let cleanup = root.join(&f.rel).with_extension("cleanup.sql");
            let mut out = format!(
                "// setup hook\nrigel.db.exec(\"CONNECTION\", {});",
                lit(&sql)
            );
            if let Ok(c) = std::fs::read_to_string(cleanup) {
                out.push_str(&format!(
                    "\n// teardown hook\nrigel.db.exec(\"CONNECTION\", {});",
                    lit(&c)
                ));
            }
            out
        }
    }
}

/// The path of the cleanup script that pairs with a setup script.
pub fn cleanup_of(root: &Path, f: &Fixture) -> Option<PathBuf> {
    (f.kind == Kind::Sql)
        .then(|| root.join(&f.rel).with_extension("cleanup.sql"))
        .filter(|p| p.is_file())
}

/// Run the statements of `sql` against connection `conn` of the collection at
/// `root` and say what happened. Production-looking connections are refused.
/// `trusted`: the workspace is fully trusted; fixtures never connect otherwise.
pub async fn run_sql(
    root: PathBuf,
    conn: String,
    sql: String,
    trusted: bool,
) -> Result<String, String> {
    use rigel_db::{Dialect, split_statements};
    if !trusted {
        return Err(super::super::database::conn::UNTRUSTED.into());
    }
    if rigel_model::env::is_production(&conn, false) {
        return Err(format!(
            "{conn} looks like a production connection; fixtures never run there"
        ));
    }
    let cfg = rigel_db::load_connection(&crate::project_ui::conns(&root), &conn)
        .map_err(|e| e.to_string())?;
    // A connection that exists in a production environment is production too,
    // whatever its own name says.
    if let Some(env) = cfg.environments.iter().find(|e| production_env(e)) {
        return Err(format!(
            "{conn} is used in the {env} environment; fixtures never run on production connections"
        ));
    }
    // Fixtures write, so the connection itself must allow writes: the file's
    // `allow_writes` is the user's decision, never overridden here.
    if !cfg.allow_writes {
        return Err(format!(
            "{conn} is read-only; set allow_writes = true in databases/{conn}.toml to run fixtures"
        ));
    }
    let ctx = super::super::database::conn::DbContext {
        root,
        trusted,
        ..Default::default()
    };
    let db = super::super::database::conn::open(
        &ctx,
        &cfg,
        cfg.allow_writes,
        false,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
    .await
    .map_err(|e| e.to_string())?;
    let stmts = split_statements(&sql, Dialect::for_kind(&cfg.kind));
    let mut affected = 0u64;
    let mut failure = None;
    for s in &stmts {
        match db.execute(s, &[]).await {
            Ok(n) => affected += n,
            Err(e) => {
                failure = Some(e.to_string());
                break;
            }
        }
    }
    let _ = db.close().await;
    match failure {
        Some(e) => Err(e),
        None => Ok(format!(
            "ran {} statement(s) on {conn}, {affected} row(s) affected",
            stmts.len()
        )),
    }
}

/// An environment name that means production (`prod`, `production`, `live`...): the
/// name rule the database view and the environment colours use.
fn production_env(name: &str) -> bool {
    rigel_model::env::is_production(name, false)
        || crate::panels::env::color::suggest(name)
            == Some(crate::panels::env::color::EnvColor::Red)
}

/// What a pending click on a Run button would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Armed {
    Setup,
    Cleanup,
}

/// The Fixtures tab entity.
pub struct FixturesView {
    /// Connections of `databases/`, the one fixtures run against, and a pending confirm.
    conns: Vec<String>,
    conn_ix: usize,
    armed: Option<Armed>,
    running: bool,
    root: PathBuf,
    items: Vec<Fixture>,
    selected: Option<usize>,
    inspect: Option<Inspect>,
    confirm_delete: bool,
    note: Option<String>,
}

impl FixturesView {
    /// Fixtures of the collection at `root`.
    pub fn new(root: PathBuf) -> Self {
        let items = list(&root);
        let v_root = root.clone();
        let mut v = Self {
            root,
            items,
            selected: None,
            inspect: None,
            confirm_delete: false,
            note: None,
            conns: rigel_db::list_connections(&crate::project_ui::conns(&v_root))
                .map(|l| l.into_iter().map(|(n, _)| n).collect())
                .unwrap_or_default(),
            conn_ix: 0,
            armed: None,
            running: false,
        };
        v.select(0, !v.items.is_empty());
        v
    }

    fn select(&mut self, ix: usize, any: bool) {
        self.confirm_delete = false;
        self.armed = None;
        if !any {
            self.selected = None;
            self.inspect = None;
            return;
        }
        self.selected = Some(ix);
        self.inspect = self.items.get(ix).map(|f| inspect(&self.root, f));
    }

    fn reload(&mut self, keep: Option<String>) {
        self.items = list(&self.root);
        let ix = keep
            .and_then(|rel| self.items.iter().position(|f| f.rel == rel))
            .unwrap_or(0);
        let any = !self.items.is_empty();
        self.select(ix, any);
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        let pick = file_pick::pick_files(cx, true, "Choose JSON, CSV or SQL fixtures");
        cx.spawn(async move |this, cx| {
            let Some(paths) = pick.await else { return };
            this.update(cx, |this, cx| {
                let mut last = None;
                let mut errors = vec![];
                for p in paths {
                    match add(&this.root, &p) {
                        Ok(f) => last = Some(f.rel),
                        Err(e) => errors.push(e),
                    }
                }
                this.note = errors.first().cloned();
                this.reload(last);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn body(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        if self.items.is_empty() {
            // No list column: the empty state is centred in the whole pane and wraps.
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .px(s(24.))
                .pb(s(40.))
                .child(empty_state(
                    "No fixtures",
                    "Add JSON, CSV or SQL files, or create an empty JSON fixture.",
                    p,
                ));
        }
        let rows = self.items.iter().enumerate().map(|(i, f)| {
            let on = self.selected == Some(i);
            crate::qa::idiv(("fx-row", i))
                .flex()
                .flex_none()
                .items_center()
                .gap(s(8.))
                .h(s(30.))
                .px(s(10.))
                .rounded(s(6.))
                .cursor_pointer()
                .text_size(s(font::S + 0.5))
                .when(on, |d| d.bg(p.c(p.raised)))
                .hover(move |h| h.bg(p.c(p.raised)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select(i, true);
                    cx.notify();
                }))
                .child(
                    div()
                        .w(s(36.))
                        .flex_none()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(f.kind.label()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(p.c(p.text))
                        .child(f.name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(crate::model::human_size(f.size)),
                )
        });
        let list = crate::qa::idiv("fx-list")
            .flex()
            .flex_col()
            .w(s(260.))
            .flex_none()
            .min_h_0()
            .overflow_y_scroll()
            .gap(s(2.))
            .children(rows);
        let detail = match (self.selected.and_then(|i| self.items.get(i)), &self.inspect) {
            (Some(f), Some(info)) => {
                let snip = snippet(&self.root, f);
                let snip2 = snip.clone();
                let confirm = self.confirm_delete;
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .gap(s(8.))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child(f.rel.clone()),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(if info.valid { p.muted } else { p.err }))
                            .child(info.summary.clone()),
                    )
                    .child(
                        crate::qa::idiv("fx-preview")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p(s(10.))
                            .rounded(s(radius::M))
                            .bg(p.c(p.panel))
                            .border_1()
                            .border_color(p.c(p.border))
                            .font_family(font::MONO)
                            .text_size(s(font::S))
                            .text_color(p.c(p.text))
                            .child(info.preview.clone()),
                    )
                    .when(f.kind == Kind::Sql, |d| d.child(self.run_bar(f, p, cx)))
                    .child(label("Use in a script", p))
                    .child(
                        div()
                            .p(s(8.))
                            .rounded(s(radius::M))
                            .bg(p.c(p.raised))
                            .font_family(font::MONO)
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(snip),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(s(8.))
                            .child(
                                button(
                                    "fx-copy",
                                    "Copy snippet",
                                    None,
                                    BtnKind::Secondary,
                                    BtnSize::Lg,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |_, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            snip2.clone(),
                                        ));
                                    },
                                )),
                            )
                            .child(
                                button(
                                    "fx-del",
                                    if confirm {
                                        "Click again to delete"
                                    } else {
                                        "Delete"
                                    },
                                    None,
                                    BtnKind::Danger,
                                    BtnSize::Lg,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        if !this.confirm_delete {
                                            this.confirm_delete = true;
                                        } else if let Some(f) =
                                            this.selected.and_then(|i| this.items.get(i)).cloned()
                                        {
                                            this.note = delete(&this.root, &f).err();
                                            this.reload(None);
                                        }
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
            }
            _ => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(empty_state(
                    "Select a fixture",
                    "Pick a file on the left to see its contents and the snippet that loads it.",
                    p,
                )),
        };
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap(s(14.))
            .child(list)
            .child(detail)
    }
}

impl FixturesView {
    /// "Run setup / cleanup" for a SQL fixture, with a confirm click.
    fn run_bar(&self, f: &Fixture, p: Palette, cx: &mut Context<Self>) -> Div {
        let has_cleanup = cleanup_of(&self.root, f).is_some();
        let conn = self.conns.get(self.conn_ix).cloned();
        let label_of = |what: &str, armed: Armed| {
            if self.armed == Some(armed) {
                format!(
                    "Run {what} on {}? Click again",
                    conn.clone().unwrap_or_default()
                )
            } else {
                format!("Run {what}")
            }
        };
        let mut row = div().flex().flex_none().items_center().gap(s(8.));
        match &conn {
            None => {
                row = row.child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child("Add a connection in databases/ to run this script."),
                );
            }
            Some(c) => {
                row = row.child(
                    button(
                        "fx-conn",
                        &format!("Connection: {c}"),
                        None,
                        BtnKind::Ghost,
                        BtnSize::Lg,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.conns.is_empty() {
                            this.conn_ix = (this.conn_ix + 1) % this.conns.len();
                        }
                        this.armed = None;
                        cx.notify();
                    })),
                );
                row = row.child(
                    button(
                        "fx-run-setup",
                        &label_of("setup", Armed::Setup),
                        Some("play"),
                        BtnKind::Secondary,
                        BtnSize::Lg,
                        self.running,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.run(Armed::Setup, cx))),
                );
                if has_cleanup {
                    row = row.child(
                        button(
                            "fx-run-cleanup",
                            &label_of("cleanup", Armed::Cleanup),
                            Some("play"),
                            BtnKind::Secondary,
                            BtnSize::Lg,
                            self.running,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.run(Armed::Cleanup, cx))),
                    );
                }
            }
        }
        row
    }

    fn run(&mut self, what: Armed, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        if self.armed != Some(what) {
            self.armed = Some(what);
            cx.notify();
            return;
        }
        self.armed = None;
        let (Some(f), Some(conn)) = (
            self.selected.and_then(|i| self.items.get(i)).cloned(),
            self.conns.get(self.conn_ix).cloned(),
        ) else {
            return;
        };
        let path = match what {
            Armed::Setup => self.root.join(&f.rel),
            Armed::Cleanup => match cleanup_of(&self.root, &f) {
                Some(p) => p,
                None => return,
            },
        };
        self.running = true;
        self.note = None;
        let root = self.root.clone();
        // Read at run time: trusting the collection takes effect without reopening.
        let trusted = crate::trust::WorkspaceTrust::open(&root).level()
            == rigel_engine::Trust::Full
            || crate::panels::database::conn::is_demo_root(&root);
        let job = crate::exec::runtime().spawn(async move {
            let sql = tokio::fs::read_to_string(&path)
                .await
                .map_err(|e| e.to_string())?;
            run_sql(root, conn, sql, trusted).await
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.running = false;
                this.note = Some(match res {
                    Ok(m) => m,
                    Err(e) => e,
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}

impl Render for FixturesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let note = self.note.clone();
        div()
            .flex()
            .flex_col()
            .size_full()
            .p(s(14.))
            .gap(s(10.))
            .child(
                div()
                    .flex_none()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Files in fixtures/. Scripts read JSON and CSV with rigel.fixtures.get(name); SQL scripts load and clean up test data from setup and teardown hooks."),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        button("fx-add", "Add files", Some("plus"), BtnKind::Primary, BtnSize::Lg, false, p)
                            .on_click(cx.listener(|this, _, _, cx| this.pick(cx))),
                    )
                    .child(
                        button("fx-new", "New JSON fixture", None, BtnKind::Secondary, BtnSize::Lg, false, p)
                            .on_click(cx.listener(|this, _, _, cx| {
                                match create(&this.root) {
                                    Ok(f) => {
                                        this.note = None;
                                        this.reload(Some(f.rel));
                                    }
                                    Err(e) => this.note = Some(e),
                                }
                                cx.notify();
                            })),
                    )
                    .children(note.map(|n| {
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(if n.starts_with("ran ") { p.ok } else { p.err }))
                            .child(n)
                    })),
            )
            .child(self.body(p, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().to_path_buf();
        let f = root.join("fixtures");
        std::fs::create_dir_all(f.join("billing")).unwrap();
        std::fs::write(f.join("users.json"), r#"[{"id":1},{"id":2}]"#).unwrap();
        std::fs::write(f.join("plans.csv"), "id,name\n1,Free\n2,Pro\n").unwrap();
        std::fs::write(f.join("billing/cards.json"), "{not json").unwrap();
        std::fs::write(f.join("seed.sql"), "INSERT INTO t VALUES (1);").unwrap();
        std::fs::write(f.join("seed.cleanup.sql"), "DELETE FROM t;").unwrap();
        std::fs::write(f.join("notes.txt"), "ignored").unwrap();
        (d, root)
    }

    #[test]
    fn lists_json_csv_and_sql_with_engine_names() {
        let (_d, root) = setup();
        let items = list(&root);
        let names: Vec<_> = items.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            ["billing/cards", "plans", "seed", "seed.cleanup", "users"]
        );
        // The engine sees the same JSON and CSV names.
        let eng = rigel_engine::fixtures::Fixtures::new(&root, Default::default()).list();
        for n in ["billing/cards", "plans", "users"] {
            assert!(eng.contains(&n.to_owned()), "{n}");
        }
        assert_eq!(items[4].kind, Kind::Json);
        assert_eq!(items[1].kind, Kind::Csv);
    }

    #[test]
    fn inspect_reports_shape_and_errors() {
        let (_d, root) = setup();
        let items = list(&root);
        let get = |n: &str| items.iter().find(|f| f.name == n).unwrap();
        assert_eq!(inspect(&root, get("users")).summary, "JSON array, 2 items");
        assert_eq!(
            inspect(&root, get("plans")).summary,
            "CSV, 2 rows, 2 columns"
        );
        let bad = inspect(&root, get("billing/cards"));
        assert!(!bad.valid);
        assert!(bad.summary.starts_with("Not valid JSON"));
        assert!(inspect(&root, get("seed")).summary.contains("SQL"));
    }

    #[test]
    fn add_create_delete_and_names() {
        let (d, root) = setup();
        let src = d.path().join("incoming.csv");
        std::fs::write(&src, "a,b\n1,2\n").unwrap();
        let f = add(&root, &src).unwrap();
        assert_eq!(f.name, "incoming");
        let again = add(&root, &src).unwrap();
        assert_eq!(again.name, "incoming-2");
        assert!(add(&root, &d.path().join("x.txt")).is_err());
        let c = create(&root).unwrap();
        assert_eq!(c.name, "fixture");
        assert_eq!(create(&root).unwrap().name, "fixture-2");
        delete(&root, &c).unwrap();
        assert!(!root.join(&c.rel).exists());
        let evil = Fixture {
            rel: "fixtures/../rigel.toml".into(),
            ..c
        };
        assert!(delete(&root, &evil).is_err());
    }

    #[test]
    fn snippets_read_or_run_the_fixture() {
        let (_d, root) = setup();
        let items = list(&root);
        let get = |n: &str| items.iter().find(|f| f.name == n).unwrap();
        assert_eq!(
            snippet(&root, get("users")),
            "const data = rigel.fixtures.get(\"users\");"
        );
        let sql = snippet(&root, get("seed"));
        assert!(sql.contains("INSERT INTO t VALUES (1);"));
        assert!(sql.contains("DELETE FROM t;"));
    }

    #[test]
    fn run_sql_executes_setup_and_cleanup_and_refuses_production() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().to_path_buf();
        std::fs::create_dir_all(root.join("connections/databases")).unwrap();
        let file = root.join("t.sqlite");
        std::fs::write(
            root.join("connections/databases/local.toml"),
            format!(
                "kind = \"sqlite\"\ndatabase = {:?}\nallow_writes = true\n",
                file.to_string_lossy()
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("connections/databases/readonly.toml"),
            format!(
                "kind = \"sqlite\"\ndatabase = {:?}\n",
                file.to_string_lossy()
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("connections/databases/shared.toml"),
            format!(
                "kind = \"sqlite\"\ndatabase = {:?}\nallow_writes = true\nenvironments = [\"dev\", \"live\"]\n",
                file.to_string_lossy()
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("connections/databases/prod-main.toml"),
            "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
        )
        .unwrap();
        let rt = crate::exec::runtime();
        let ok = rt
            .block_on(run_sql(
                root.clone(),
                "local".into(),
                "CREATE TABLE t (a INTEGER); INSERT INTO t VALUES (1); INSERT INTO t VALUES (2);"
                    .into(),
                true,
            ))
            .unwrap();
        assert!(
            ok.contains("3 statement(s)") && ok.contains("2 row(s)"),
            "{ok}"
        );
        let cleaned = rt
            .block_on(run_sql(
                root.clone(),
                "local".into(),
                "DELETE FROM t;".into(),
                true,
            ))
            .unwrap();
        assert!(cleaned.contains("2 row(s) affected"), "{cleaned}");
        let err = rt
            .block_on(run_sql(
                root.clone(),
                "prod-main".into(),
                "SELECT 1".into(),
                true,
            ))
            .unwrap_err();
        assert!(err.contains("production"), "{err}");
        // Tagged with a production environment: refused even with a harmless name.
        let tagged = rt
            .block_on(run_sql(
                root.clone(),
                "shared".into(),
                "SELECT 1".into(),
                true,
            ))
            .unwrap_err();
        assert!(
            tagged.contains("live") && tagged.contains("production"),
            "{tagged}"
        );
        // A read-only connection file stays read-only for fixtures too.
        let ro = rt
            .block_on(run_sql(
                root.clone(),
                "readonly".into(),
                "INSERT INTO t VALUES (3)".into(),
                true,
            ))
            .unwrap_err();
        assert!(ro.contains("read-only"), "{ro}");
        let bad = rt
            .block_on(run_sql(
                root,
                "local".into(),
                "INSERT INTO nope VALUES (1)".into(),
                true,
            ))
            .unwrap_err();
        assert!(!bad.is_empty());
        let refused = rt
            .block_on(run_sql(
                std::path::PathBuf::from("/nonexistent"),
                "local".into(),
                "SELECT 1".into(),
                false,
            ))
            .unwrap_err();
        assert!(refused.contains("rigel trust"), "{refused}");
    }
}
