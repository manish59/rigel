//! Settings > AI assistants: connect Rigel's MCP server to the AI assistants on this computer.
//!
//! The view-model ([`Row`], [`Conn`], [`scan`], [`connect`], [`disconnect`]) is plain code that
//! takes an [`Env`] (home folder, `PATH`, the `rigel` program), so tests point it at a fake
//! home. The view runs every file operation on the background executor.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use gpui::{AnyElement, ClipboardItem, Context, FontWeight, SharedString, div, prelude::*};
use rigel_mcp::install::{
    Client, RemoveOutcome, Scope, Status, detect, home_dir, install_write, remove, status,
};

use super::AppSettingsView;
use crate::theme::{Palette, font, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, settings_card, settings_group};

/// Where to look: the home folder, `PATH`, and the `rigel` program to register.
#[derive(Debug, Clone)]
pub struct Env {
    /// The home folder (`None` when it cannot be found).
    pub home: Option<PathBuf>,
    /// `PATH`, used to find the assistants' programs.
    pub path_var: Option<OsString>,
    /// The `rigel` command-line program the assistants will start.
    pub cli: Option<PathBuf>,
}

impl Env {
    /// The real environment of this process.
    pub fn system() -> Self {
        let home = home_dir();
        let path_var = std::env::var_os("PATH");
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf));
        let cli = find_cli(exe_dir.as_deref(), home.as_deref(), path_var.as_deref());
        Self {
            home,
            path_var,
            cli,
        }
    }
}

fn cli_name() -> &'static str {
    if cfg!(windows) { "rigel.exe" } else { "rigel" }
}

/// Find the `rigel` program: next to the app, then `~/.local/bin`, then `PATH`.
pub fn find_cli(
    exe_dir: Option<&Path>,
    home: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    dirs.extend(exe_dir.map(Path::to_path_buf));
    dirs.extend(home.map(|h| h.join(".local").join("bin")));
    if let Some(pv) = path_var {
        dirs.extend(std::env::split_paths(pv));
    }
    dirs.into_iter()
        .map(|d| d.join(cli_name()))
        .find(|p| p.is_file())
}

/// Whether Rigel is connected to one assistant (user level).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conn {
    /// A `rigel` entry that runs Rigel.
    Connected,
    /// No `rigel` entry.
    NotConnected,
    /// An entry named `rigel` runs something else; the text is its command.
    Other(String),
    /// The config file cannot be read; the text is the reason.
    Unreadable(String),
}

/// One assistant's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The assistant.
    pub client: Client,
    /// It was found on this computer.
    pub found: bool,
    /// Its user-level config file.
    pub config: Option<PathBuf>,
    /// The connection state.
    pub conn: Conn,
}

impl Row {
    /// "Found" or "Not found".
    pub fn found_label(&self) -> &'static str {
        if self.found { "Found" } else { "Not found" }
    }

    /// The state in words.
    pub fn state_label(&self) -> String {
        match &self.conn {
            Conn::Connected => "Connected".into(),
            Conn::NotConnected => "Not connected".into(),
            Conn::Other(cmd) if cmd.is_empty() => "Another rigel entry".into(),
            Conn::Other(cmd) => format!("Another rigel entry: {cmd}"),
            Conn::Unreadable(why) => format!("Can't read config: {why}"),
        }
    }

    /// The Connect button works: not connected, and there is a `rigel` program to register.
    pub fn can_connect(&self, has_cli: bool, busy: bool) -> bool {
        !busy && has_cli && self.config.is_some() && self.conn == Conn::NotConnected
    }

    /// The Disconnect button works: there is a Rigel entry to remove.
    pub fn can_disconnect(&self, busy: bool) -> bool {
        !busy && self.conn == Conn::Connected
    }

    /// The terminal command for people who prefer it.
    pub fn terminal_command(&self) -> String {
        format!(
            "rigel mcp install --client {} --scope user --write",
            self.client.name()
        )
    }
}

fn conn_of(st: Status) -> Conn {
    match st {
        Status::NotConfigured => Conn::NotConnected,
        Status::Configured { .. } => Conn::Connected,
        Status::ConfiguredOther { command, .. } => Conn::Other(command),
        Status::Unreadable(why) => Conn::Unreadable(why),
    }
}

/// Look at every assistant under `env`. Blocking file reads: run off the UI thread.
pub fn scan(env: &Env) -> Vec<Row> {
    let Some(home) = env.home.as_deref() else {
        return Vec::new();
    };
    detect(home, env.path_var.as_deref())
        .into_iter()
        .map(|d| Row {
            client: d.client,
            found: d.installed,
            conn: conn_of(status(d.client, Scope::User, home)),
            config: d.user_config,
        })
        .collect()
}

/// Shown when no `rigel` program was found.
pub const NO_CLI: &str = "The rigel command was not found. Install it with the one-line installer (see the Updates page).";

const RESTART: &str = "Restart the assistant to pick it up.";

/// Register Rigel with one assistant at user level; returns the file changed.
pub fn connect(env: &Env, client: Client) -> Result<PathBuf, String> {
    let home = env
        .home
        .as_deref()
        .ok_or("The home folder was not found.")?;
    let cli = env.cli.as_deref().ok_or(NO_CLI)?;
    // Agent writes and project trust stay off: only `mcp`.
    install_write(
        client,
        Scope::User,
        home,
        &cli.display().to_string(),
        &["mcp".to_owned()],
    )
}

/// Remove Rigel from one assistant at user level; returns the file changed.
pub fn disconnect(env: &Env, client: Client) -> Result<PathBuf, String> {
    let home = env
        .home
        .as_deref()
        .ok_or("The home folder was not found.")?;
    match remove(client, Scope::User, home, true)? {
        RemoveOutcome::Removed(p) | RemoveOutcome::WouldRemove(p) => Ok(p),
        RemoveOutcome::LeftAlone(p) => Err(format!(
            "The rigel entry in {} runs something else, so it was left alone.",
            p.display()
        )),
        RemoveOutcome::NotConfigured => Err("Rigel was not connected.".into()),
    }
}

/// The result line after an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// The text.
    pub text: String,
    /// It is an error.
    pub bad: bool,
}

/// Connect every found assistant that is not connected yet; one summary note.
pub fn connect_all(env: &Env, rows: &[Row]) -> Note {
    let mut done: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for r in rows
        .iter()
        .filter(|r| r.found && r.can_connect(true, false))
    {
        match connect(env, r.client) {
            Ok(_) => done.push(r.client.label().to_owned()),
            Err(e) => failed.push(format!("{}: {e}", r.client.label())),
        }
    }
    if done.is_empty() && failed.is_empty() {
        return Note {
            text: "Nothing to connect.".into(),
            bad: false,
        };
    }
    let mut text = String::new();
    if !done.is_empty() {
        text = format!("Connected {}. {RESTART}", done.join(", "));
    }
    if !failed.is_empty() {
        text = format!("{text} Could not connect {}", failed.join("; "));
    }
    Note {
        text: text.trim().to_owned(),
        bad: !failed.is_empty(),
    }
}

/// The state of the page, kept in [`AppSettingsView`].
pub struct Assistants {
    pub(super) env: Env,
    pub(super) rows: Vec<Row>,
    pub(super) loaded: bool,
    pub(super) busy: bool,
    pub(super) note: Option<Note>,
    pub(super) copied: Option<&'static str>,
}

impl Assistants {
    /// A page that looks under `env`.
    pub fn new(env: Env) -> Self {
        Self {
            env,
            rows: Vec::new(),
            loaded: false,
            busy: false,
            note: None,
            copied: None,
        }
    }
}

impl AppSettingsView {
    /// Scan on first visit to the page.
    pub(super) fn ensure_assistants(&mut self, cx: &mut Context<Self>) {
        if !self.assist.loaded && !self.assist.busy {
            self.refresh_assistants(cx);
        }
    }

    /// Re-read every assistant's state in the background.
    pub(super) fn refresh_assistants(&mut self, cx: &mut Context<Self>) {
        let env = self.assist.env.clone();
        self.run_assist(cx, move || (scan(&env), None));
    }

    /// Run `work` off the UI thread; it returns the new rows (empty keeps the old ones) and a note.
    fn run_assist(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> (Vec<Row>, Option<Note>) + Send + 'static,
    ) {
        self.assist.busy = true;
        cx.notify();
        let task = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let (rows, note) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.assist.busy = false;
                this.assist.loaded = true;
                if !rows.is_empty() {
                    this.assist.rows = rows;
                }
                if note.is_some() {
                    this.assist.note = note;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn assist_action(
        &mut self,
        client: Client,
        connect_it: bool,
        cx: &mut Context<Self>,
    ) {
        let env = self.assist.env.clone();
        self.run_assist(cx, move || {
            let verb = if connect_it {
                "Connected"
            } else {
                "Disconnected"
            };
            let res = if connect_it {
                connect(&env, client)
            } else {
                disconnect(&env, client)
            };
            let note = match res {
                Ok(p) => Note {
                    text: format!(
                        "{verb} {}. Changed {}. {RESTART}",
                        client.label(),
                        p.display()
                    ),
                    bad: false,
                },
                Err(e) => Note {
                    text: format!("{}: {e}", client.label()),
                    bad: true,
                },
            };
            (scan(&env), Some(note))
        });
    }

    pub(super) fn assist_connect_all(&mut self, cx: &mut Context<Self>) {
        let env = self.assist.env.clone();
        let rows = self.assist.rows.clone();
        self.run_assist(cx, move || {
            let note = connect_all(&env, &rows);
            (scan(&env), Some(note))
        });
    }

    /// The "AI assistants" page.
    pub(super) fn assistants_section(&mut self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.assist.busy;
        let has_cli = self.assist.env.cli.is_some();
        let rows = self.assist.rows.clone();
        let any_to_connect = rows.iter().any(|r| r.found && r.can_connect(has_cli, busy));

        let head = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .mt(s(12.))
            .child(
                button(
                    "ai-connect-all",
                    "Connect all found",
                    Some("plug"),
                    BtnKind::Primary,
                    BtnSize::Md,
                    busy,
                    p,
                )
                .when(!any_to_connect, |d| d.opacity(0.5))
                .when(any_to_connect, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| this.assist_connect_all(cx)))
                }),
            )
            .child(
                button(
                    "ai-refresh",
                    "Refresh",
                    Some("refresh-cw"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .when(busy, |d| d.opacity(0.5))
                .when(!busy, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| this.refresh_assistants(cx)))
                }),
            );

        let mut card = settings_card(p);
        if rows.is_empty() {
            let text = if self.assist.loaded {
                "The home folder was not found, so assistants cannot be checked."
            } else {
                "Looking for assistants…"
            };
            card = card.child(
                div()
                    .p(s(16.))
                    .text_size(s(font::M))
                    .text_color(p.c(p.muted))
                    .child(text),
            );
        }
        for (i, r) in rows.iter().enumerate() {
            card = card.child(self.assistant_row(i, r, has_cli, busy, p, cx));
        }

        let mut col = settings_group(
            "AI assistants",
            "Let an AI assistant run your Rigel tests. Connecting adds Rigel to the assistant's own config file and touches nothing else in it. The assistant can read your project and run tests; it cannot change files (agent writes stay off).",
            p,
        )
        .child(head);
        if !has_cli {
            col = col.child(
                div()
                    .mt(s(8.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.warn))
                    .child(NO_CLI),
            );
        }
        if let Some(n) = &self.assist.note {
            col = col.child(
                div()
                    .mt(s(8.))
                    .text_size(s(font::S))
                    .text_color(if n.bad { p.c(p.err) } else { p.c(p.ok) })
                    .child(SharedString::from(n.text.clone())),
            );
        }
        col.child(div().mt(s(12.)).child(card))
            .child(self.terminal_block(&rows, p, cx))
            .into_any_element()
    }

    fn assistant_row(
        &self,
        i: usize,
        r: &Row,
        has_cli: bool,
        busy: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let client = r.client;
        let (tone, glyph) = match &r.conn {
            Conn::Connected => (p.c(p.ok), "circle-check"),
            Conn::NotConnected => (p.c(p.muted), "circle-dot"),
            Conn::Other(_) => (p.c(p.warn), "triangle-alert"),
            Conn::Unreadable(_) => (p.c(p.err), "circle-alert"),
        };
        let can_c = r.can_connect(has_cli, busy);
        let can_d = r.can_disconnect(busy);
        let show_c = matches!(r.conn, Conn::NotConnected | Conn::Unreadable(_));
        let show_d = matches!(r.conn, Conn::Connected);
        let path = r.config.as_ref().map(|c| c.display().to_string());
        let mut info = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(s(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.c(p.text))
                            .child(client.label()),
                    )
                    .child(
                        div()
                            .px(s(6.))
                            .rounded(s(radius::S))
                            .border_1()
                            .border_color(p.c(p.border))
                            .text_size(s(font::XS))
                            .text_color(p.c(if r.found { p.text } else { p.faint }))
                            .child(r.found_label()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .child(icon(glyph, 14.0, tone))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(s(font::S))
                            .text_color(tone)
                            .child(SharedString::from(r.state_label())),
                    ),
            );
        if let Some(path) = path.clone() {
            info = info.child(
                div()
                    .truncate()
                    .font_family(font::MONO)
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(SharedString::from(path)),
            );
        }
        let mut actions = div().flex().items_center().gap(s(6.)).flex_none();
        if show_c {
            actions = actions.child(
                button(
                    ("ai-connect", i),
                    "Connect",
                    None,
                    BtnKind::Primary,
                    BtnSize::Sm,
                    false,
                    p,
                )
                .when(!can_c, |d| d.opacity(0.5))
                .when(can_c, |d| {
                    d.on_click(
                        cx.listener(move |this, _, _, cx| this.assist_action(client, true, cx)),
                    )
                }),
            );
        }
        if show_d {
            actions = actions.child(
                button(
                    ("ai-disconnect", i),
                    "Disconnect",
                    None,
                    BtnKind::Secondary,
                    BtnSize::Sm,
                    false,
                    p,
                )
                .when(!can_d, |d| d.opacity(0.5))
                .when(can_d, |d| {
                    d.on_click(
                        cx.listener(move |this, _, _, cx| this.assist_action(client, false, cx)),
                    )
                }),
            );
        }
        if let Some(path) = path {
            actions = actions.child(
                button(
                    ("ai-copy-path", i),
                    "",
                    Some("copy"),
                    BtnKind::Ghost,
                    BtnSize::Sm,
                    false,
                    p,
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                })),
            );
        }
        div()
            .flex()
            .items_center()
            .gap(s(12.))
            .flex_none()
            .px(s(16.))
            .py(s(10.))
            .when(i > 0, |d| d.border_t_1().border_color(p.c(p.border)))
            .child(info)
            .child(actions)
    }

    fn terminal_block(&self, rows: &[Row], p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .mt(s(20.))
            .child(
                div()
                    .text_size(s(font::M))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child("Prefer the terminal?"),
            )
            .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                "Run one of these instead. Leave out --write to see what it would change first.",
            ));
        for (i, r) in rows.iter().enumerate() {
            let cmd = r.terminal_command();
            let copy = cmd.clone();
            let name = r.client.name();
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .pl(s(12.))
                    .pr(s(4.))
                    .h(s(32.))
                    .rounded(s(radius::M))
                    .bg(p.c(p.bg))
                    .border_1()
                    .border_color(p.c(p.border))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(font::MONO)
                            .text_size(s(font::S))
                            .text_color(p.c(p.text))
                            .child(SharedString::from(cmd)),
                    )
                    .child(
                        button(
                            ("ai-copy-cmd", i),
                            if self.assist.copied == Some(name) {
                                "Copied"
                            } else {
                                "Copy"
                            },
                            Some("copy"),
                            BtnKind::Ghost,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            this.assist.copied = Some(name);
                            cx.notify();
                        })),
                    ),
            );
        }
        col.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(home: &Path, cli: Option<PathBuf>) -> Env {
        Env {
            home: Some(home.to_path_buf()),
            path_var: None,
            cli,
        }
    }

    fn row(env: &Env, c: Client) -> Row {
        scan(env).into_iter().find(|r| r.client == c).unwrap()
    }

    #[test]
    fn connect_then_disconnect_in_a_fake_home() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".cursor")).unwrap();
        let e = env(home.path(), Some(PathBuf::from("/opt/rigel")));
        let r = row(&e, Client::Cursor);
        assert!(r.found);
        assert_eq!(r.conn, Conn::NotConnected);
        assert!(r.can_connect(true, false));
        assert!(!r.can_connect(false, false), "no CLI disables Connect");
        assert!(!r.can_connect(true, true), "busy disables Connect");
        assert!(!r.can_disconnect(false));

        let file = connect(&e, Client::Cursor).unwrap();
        let r = row(&e, Client::Cursor);
        assert_eq!(r.conn, Conn::Connected);
        assert!(r.can_disconnect(false) && !r.can_connect(true, false));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("/opt/rigel") && text.contains("\"mcp\""));
        assert!(!text.contains("trust") && !text.contains("allow-agent-writes"));

        disconnect(&e, Client::Cursor).unwrap();
        assert_eq!(row(&e, Client::Cursor).conn, Conn::NotConnected);
    }

    #[test]
    fn another_entry_and_unreadable_config_have_no_overwrite() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".cursor")).unwrap();
        std::fs::write(
            home.path().join(".cursor/mcp.json"),
            r#"{"mcpServers":{"rigel":{"command":"other","args":[]}}}"#,
        )
        .unwrap();
        std::fs::create_dir(home.path().join(".gemini")).unwrap();
        std::fs::write(home.path().join(".gemini/settings.json"), "{ nope").unwrap();
        let e = env(home.path(), Some(PathBuf::from("/opt/rigel")));
        let other = row(&e, Client::Cursor);
        assert_eq!(other.conn, Conn::Other("other".into()));
        assert_eq!(other.state_label(), "Another rigel entry: other");
        assert!(!other.can_connect(true, false) && !other.can_disconnect(false));
        assert!(disconnect(&e, Client::Cursor).is_err());
        let bad = row(&e, Client::Gemini);
        assert!(matches!(bad.conn, Conn::Unreadable(_)));
        assert!(bad.state_label().starts_with("Can't read config"));
        assert!(!bad.can_connect(true, false));
    }

    #[test]
    fn connect_all_only_touches_found_unconnected() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".cursor")).unwrap();
        let e = env(home.path(), Some(PathBuf::from("/opt/rigel")));
        let note = connect_all(&e, &scan(&e));
        assert!(!note.bad && note.text.contains("Cursor") && note.text.contains("Restart"));
        assert!(!home.path().join(".codex").exists());
        assert_eq!(connect_all(&e, &scan(&e)).text, "Nothing to connect.");
        assert_eq!(
            connect(&env(home.path(), None), Client::Codex),
            Err(NO_CLI.into())
        );
    }

    #[test]
    fn finds_cli_next_to_the_app_then_local_bin() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        assert_eq!(find_cli(None, Some(d.path()), None), None);
        std::fs::write(bin.join(cli_name()), "").unwrap();
        assert_eq!(
            find_cli(None, Some(d.path()), None),
            Some(bin.join(cli_name()))
        );
        let app = d.path().join("app");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(app.join(cli_name()), "").unwrap();
        assert_eq!(
            find_cli(Some(&app), Some(d.path()), None),
            Some(app.join(cli_name()))
        );
    }

    #[test]
    fn terminal_command_names_the_client() {
        let r = Row {
            client: Client::Claude,
            found: false,
            config: None,
            conn: Conn::NotConnected,
        };
        assert_eq!(
            r.terminal_command(),
            "rigel mcp install --client claude --scope user --write"
        );
        assert_eq!(r.found_label(), "Not found");
    }
}
