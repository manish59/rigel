//! Settings > AI assistants: connect Rigel's MCP server to the AI assistants on this computer.
//!
//! The view-model ([`Row`], [`Conn`], [`scan`], [`connect`], [`disconnect`]) is plain code that
//! takes an [`Env`] (home folder, `PATH`, the `rigel` program), so tests point it at a fake
//! home. The view runs every file operation on the background executor.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use gpui::{AnyElement, ClipboardItem, Context, FontWeight, SharedString, div, prelude::*};
use rigel_mcp::install::{
    Client, Env as LibEnv, RemoveOutcome, Scope, Status, connect_env, detect_env, disconnect_env,
    find_binary_env, home_dir, status_env,
};

use super::AppSettingsView;
use crate::theme::{Palette, font, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, icon_btn, settings_card, settings_group};

/// Where to look: the library's environment (home and config overrides), `PATH`, and where the
/// `rigel` program may be. Building it does no file access; [`Env::resolve_cli`] does, so call it
/// off the UI thread.
#[derive(Debug, Clone)]
pub struct Env {
    /// Home folder and config-location overrides (empty home: nothing can be checked).
    pub lib: LibEnv,
    /// `PATH`, used to find the assistants' programs.
    pub path_var: Option<OsString>,
    /// The folder of the running app (`rigel` may sit next to it).
    pub exe_dir: Option<PathBuf>,
    /// The `rigel` program, when already known (tests); otherwise searched.
    pub cli: Option<PathBuf>,
}

impl Env {
    /// The real environment of this process.
    pub fn system() -> Self {
        let home = home_dir().unwrap_or_default();
        Self {
            lib: LibEnv::from_process(&home),
            path_var: std::env::var_os("PATH"),
            exe_dir: std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(Path::to_path_buf)),
            cli: None,
        }
    }

    /// The `rigel` command-line program (stats files: background only).
    pub fn resolve_cli(&self) -> Option<PathBuf> {
        self.cli.clone().or_else(|| {
            let home = (!self.lib.home.as_os_str().is_empty()).then_some(self.lib.home.as_path());
            find_cli(
                self.exe_dir.as_deref(),
                home,
                self.path_var.as_deref(),
                self.lib.search_system_dirs,
            )
        })
    }
}

fn cli_name() -> &'static str {
    if cfg!(windows) { "rigel.exe" } else { "rigel" }
}

/// Find the `rigel` program: next to the app, then `~/.local/bin`, then `PATH`, then the usual
/// system folders (a desktop app started by the OS has a short `PATH`).
pub fn find_cli(
    exe_dir: Option<&Path>,
    home: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
    system_dirs: bool,
) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    dirs.extend(exe_dir.map(Path::to_path_buf));
    dirs.extend(home.map(|h| h.join(".local").join("bin")));
    if let Some(pv) = path_var {
        dirs.extend(std::env::split_paths(pv));
    }
    if cfg!(not(windows)) && system_dirs {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    dirs.into_iter()
        .map(|d| d.join(cli_name()))
        .find(|p| p.is_file())
}

/// Whether Rigel is connected to one assistant (user level).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conn {
    /// A `rigel` entry that runs Rigel; `extra` names flags beyond the plain `mcp` (empty when
    /// none), for example "agent writes on".
    Connected {
        /// Extra settings in words.
        extra: String,
    },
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
            Conn::Connected { extra } if extra.is_empty() => "Connected".into(),
            Conn::Connected { extra } => format!("Connected ({extra})"),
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
        !busy && matches!(self.conn, Conn::Connected { .. })
    }

    /// The terminal command for people who prefer it.
    pub fn terminal_command(&self) -> String {
        Self::terminal_command_for(self.client, "install")
    }

    /// `rigel mcp install|uninstall --client <name> --scope user --write`; install adds
    /// `--profile all`, like Connect.
    pub fn terminal_command_for(client: Client, verb: &str) -> String {
        let profile = if verb == "install" {
            format!(" --profile {CONNECT_PROFILE}")
        } else {
            String::new()
        };
        format!(
            "rigel mcp {verb} --client {} --scope user --write{profile}",
            client.name()
        )
    }
}

/// The tool profile Connect registers: everything the app can do, validation included
/// (`rigel mcp` alone serves only `core`, ADR 0049).
const CONNECT_PROFILE: &str = "all";

fn conn_of(st: Status) -> Conn {
    match st {
        Status::NotConfigured => Conn::NotConnected,
        Status::Configured { args, .. } => {
            let mut extra = Vec::new();
            // `rigel mcp` without a profile serves `core`: no validation tools (ADR 0049).
            let profile = args
                .iter()
                .position(|a| a == "--profile")
                .and_then(|i| args.get(i + 1))
                .map(String::as_str);
            if !matches!(profile, Some("validation" | "all")) {
                extra.push("core tools only");
            }
            if args.iter().any(|a| a == "--allow-agent-writes") {
                extra.push("agent writes on");
            }
            if args
                .iter()
                .any(|a| a == "--trust-project" || a == "--trust")
            {
                extra.push("trusts project");
            }
            Conn::Connected {
                extra: extra.join(", "),
            }
        }
        Status::ConfiguredOther { command, .. } => Conn::Other(command),
        Status::Unreadable(why) => Conn::Unreadable(why),
    }
}

/// What a scan found: every assistant, and the `rigel` program (if any).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scan {
    /// One row per assistant.
    pub rows: Vec<Row>,
    /// The `rigel` program the assistants would start.
    pub cli: Option<PathBuf>,
}

/// Look at every assistant under `env`. Blocking file reads: run off the UI thread.
pub fn scan(env: &Env) -> Scan {
    let cli = env.resolve_cli();
    if env.lib.home.as_os_str().is_empty() {
        return Scan {
            rows: Vec::new(),
            cli,
        };
    }
    let rows = detect_env(&env.lib, env.path_var.as_deref())
        .into_iter()
        .map(|d| Row {
            client: d.client,
            found: d.installed,
            conn: conn_of(status_env(d.client, Scope::User, &env.lib.home, &env.lib)),
            config: d.user_config,
        })
        .collect();
    Scan { rows, cli }
}

/// Shown when no `rigel` program was found.
pub const NO_CLI: &str = "The rigel command was not found. Install it with the one-line installer (see the Updates page).";

/// Antigravity's settings file location is not confirmed, so it is never connected in bulk.
pub const ANTIGRAVITY_NOTE: &str =
    "Its settings file location is unconfirmed: check \"Copy Config File Path\" in Antigravity.";

const RESTART: &str = "Restart the assistant to pick it up.";

/// The outcome of Connect or Disconnect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    /// What happened, with the file.
    pub line: String,
    /// A file was changed (so the assistant needs a restart).
    pub changed: bool,
}

/// Shown when Claude Code's own `claude` command cannot be found: the terminal route works.
fn claude_missing(command: &str) -> String {
    format!("Claude Code's `claude` command wasn't found. Run this in a terminal: {command}")
}

/// Register Rigel with one assistant at user level (Claude Code through its own command); the
/// one place Connect goes through.
pub fn connect(env: &Env, client: Client) -> Result<Done, String> {
    if env.lib.home.as_os_str().is_empty() {
        return Err("The home folder was not found.".into());
    }
    let cli = env.resolve_cli().ok_or(NO_CLI)?;
    let claude_bin = claude_bin(env, client);
    if client == Client::Claude && claude_bin.is_none() {
        return Err(claude_missing(&Row::terminal_command_for(
            client, "install",
        )));
    }
    // Every tool the app has (validation included); agent writes and project trust stay off.
    let out = connect_env(
        client,
        Scope::User,
        &env.lib.home,
        &env.lib,
        claude_bin.as_deref(),
        &cli.display().to_string(),
        &[
            "mcp".to_owned(),
            "--profile".to_owned(),
            CONNECT_PROFILE.to_owned(),
        ],
    )?;
    if !out.changed {
        return Ok(Done {
            line: format!(
                "Rigel was already connected to {}; nothing was changed.",
                client.label()
            ),
            changed: false,
        });
    }
    let note = out.note.map(|n| format!(" {n}")).unwrap_or_default();
    Ok(Done {
        line: format!(
            "Connected {}. Changed {}.{note}",
            client.label(),
            out.path.display()
        ),
        changed: true,
    })
}

/// Remove Rigel from one assistant at user level; the one place Disconnect goes through.
pub fn disconnect(env: &Env, client: Client) -> Result<Done, String> {
    if env.lib.home.as_os_str().is_empty() {
        return Err("The home folder was not found.".into());
    }
    let claude_bin = claude_bin(env, client);
    if client == Client::Claude && claude_bin.is_none() {
        return Err(claude_missing(&Row::terminal_command_for(
            client,
            "uninstall",
        )));
    }
    match disconnect_env(
        client,
        Scope::User,
        &env.lib.home,
        &env.lib,
        claude_bin.as_deref(),
        true,
    )? {
        RemoveOutcome::Removed(p) | RemoveOutcome::WouldRemove(p) => Ok(Done {
            line: format!("Disconnected {}. Changed {}.", client.label(), p.display()),
            changed: true,
        }),
        RemoveOutcome::LeftAlone(p) => Err(format!(
            "The rigel entry in {} runs something else, so it was left alone.",
            p.display()
        )),
        RemoveOutcome::NotConfigured => Err("Rigel was not connected.".into()),
    }
}

fn claude_bin(env: &Env, client: Client) -> Option<PathBuf> {
    (client == Client::Claude)
        .then(|| find_binary_env(client, env.path_var.as_deref(), &env.lib))
        .flatten()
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
        .filter(|r| r.found && r.client.auto_connect() && r.can_connect(true, false))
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
    pub(super) cli: Option<PathBuf>,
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
            cli: None,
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

    /// Run `work` off the UI thread; it returns a fresh scan (it replaces the rows) and an
    /// optional result note.
    fn run_assist(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> (Scan, Option<Note>) + Send + 'static,
    ) {
        self.assist.busy = true;
        cx.notify();
        let task = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let (found, note) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.assist.busy = false;
                this.assist.loaded = true;
                this.assist.rows = found.rows;
                this.assist.cli = found.cli;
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
            let res = if connect_it {
                connect(&env, client)
            } else {
                disconnect(&env, client)
            };
            let note = match res {
                Ok(done) => Note {
                    text: if done.changed {
                        format!("{} {RESTART}", done.line)
                    } else {
                        done.line
                    },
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
        let has_cli = self.assist.cli.is_some();
        let rows = self.assist.rows.clone();
        let any_to_connect = rows
            .iter()
            .any(|r| r.found && r.client.auto_connect() && r.can_connect(has_cli, busy));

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
            "Let an AI assistant run your Rigel tests. Connecting adds Rigel to the assistant's own config file and touches nothing else in it. The assistant can read your project and run tests. Requests that change data ask you first (agent writes stay off).",
            p,
        )
        .child(head);
        if self.assist.loaded && !has_cli {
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
            Conn::Connected { .. } => (p.c(p.ok), "circle-check"),
            Conn::NotConnected => (p.c(p.muted), "circle-dot"),
            Conn::Other(_) => (p.c(p.warn), "triangle-alert"),
            Conn::Unreadable(_) => (p.c(p.err), "circle-alert"),
        };
        let can_c = r.can_connect(has_cli, busy);
        let can_d = r.can_disconnect(busy);
        let show_c = matches!(r.conn, Conn::NotConnected | Conn::Unreadable(_));
        let show_d = matches!(r.conn, Conn::Connected { .. });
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
        if matches!(r.conn, Conn::Unreadable(_)) {
            info = info.child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.muted))
                    .child("Fix or remove the file, then Refresh."),
            );
        }
        if r.client == Client::Antigravity {
            info = info.child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.muted))
                    .child(ANTIGRAVITY_NOTE),
            );
        }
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
                icon_btn(("ai-copy-path", i), "@copy", "Copy the config file path", p).on_click(
                    cx.listener(move |_, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                    }),
                ),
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
                            cx.spawn(async move |this, cx| {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_secs(2))
                                    .await;
                                let _ = this.update(cx, |this, cx| {
                                    if this.assist.copied == Some(name) {
                                        this.assist.copied = None;
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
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
            lib: LibEnv::bare(home),
            path_var: None,
            exe_dir: None,
            cli,
        }
    }

    fn row(env: &Env, c: Client) -> Row {
        scan(env).rows.into_iter().find(|r| r.client == c).unwrap()
    }

    fn path_of(line: &str) -> PathBuf {
        let rest = line.split("Changed ").nth(1).unwrap();
        PathBuf::from(rest.split(".json").next().unwrap().to_owned() + ".json")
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

        let line = connect(&e, Client::Cursor).unwrap().line;
        assert!(line.starts_with("Connected Cursor. Changed "));
        let file = path_of(&line);
        let r = row(&e, Client::Cursor);
        assert_eq!(
            r.conn,
            Conn::Connected {
                extra: String::new()
            }
        );
        assert!(r.can_disconnect(false) && !r.can_connect(true, false));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("/opt/rigel") && text.contains("\"mcp\""));
        assert!(
            text.contains("\"--profile\"") && text.contains("\"all\""),
            "Connect registers every tool, validation included: {text}"
        );
        assert!(!text.contains("trust") && !text.contains("allow-agent-writes"));

        assert!(
            disconnect(&e, Client::Cursor)
                .unwrap()
                .line
                .starts_with("Disconnected")
        );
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
        assert!(connect(&e, Client::Cursor).is_err());
        let bad = row(&e, Client::Gemini);
        assert!(matches!(bad.conn, Conn::Unreadable(_)));
        assert!(bad.state_label().starts_with("Can't read config"));
        assert!(!bad.can_connect(true, false));
    }

    #[test]
    fn connect_all_skips_clients_that_are_not_auto_connect() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".cursor")).unwrap();
        std::fs::create_dir_all(home.path().join(".gemini/antigravity")).unwrap();
        let e = env(home.path(), Some(PathBuf::from("/opt/rigel")));
        let rows = scan(&e).rows;
        let ag = rows
            .iter()
            .find(|r| r.client == Client::Antigravity)
            .unwrap();
        assert!(
            ag.found && ag.can_connect(true, false),
            "manual Connect stays"
        );
        let note = connect_all(&e, &rows);
        assert!(!note.bad && note.text.contains("Cursor") && note.text.contains("Restart"));
        assert!(!note.text.contains("Antigravity"));
        assert_eq!(
            row(&e, Client::Antigravity).conn,
            Conn::NotConnected,
            "Antigravity was left alone"
        );
        assert!(!home.path().join(".codex").exists());
        assert_eq!(connect_all(&e, &scan(&e).rows).text, "Nothing to connect.");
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
        assert_eq!(find_cli(None, Some(d.path()), None, false), None);
        std::fs::write(bin.join(cli_name()), "").unwrap();
        assert_eq!(
            find_cli(None, Some(d.path()), None, false),
            Some(bin.join(cli_name()))
        );
        let app = d.path().join("app");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(app.join(cli_name()), "").unwrap();
        assert_eq!(
            find_cli(Some(&app), Some(d.path()), None, false),
            Some(app.join(cli_name()))
        );
        // The scan (background) resolves it; building the Env does not touch files.
        let mut e = env(d.path(), None);
        e.exe_dir = Some(app.clone());
        assert_eq!(scan(&e).cli, Some(app.join(cli_name())));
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
            "rigel mcp install --client claude --scope user --write --profile all"
        );
        assert_eq!(r.found_label(), "Not found");
    }

    /// Claude Code goes through its own command when `claude` is on PATH.
    #[cfg(unix)]
    #[test]
    fn claude_connects_through_its_own_command() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let bindir = tempfile::tempdir().unwrap();
        let claude = bindir.path().join("claude");
        let log = home.path().join("claude-args.txt");
        std::fs::write(
            &claude,
            format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut e = env(home.path(), Some(PathBuf::from("/opt/rigel")));
        e.path_var = Some(bindir.path().as_os_str().to_owned());
        let r = connect(&e, Client::Claude);
        let args = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            args.contains("mcp add") && args.contains("--scope user"),
            "{r:?} {args}"
        );
        assert!(args.contains("mcp --profile all"), "{args}");
    }

    #[test]
    fn extra_flags_show_in_the_state() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".cursor")).unwrap();
        std::fs::write(
            home.path().join(".cursor/mcp.json"),
            r#"{"mcpServers":{"rigel":{"command":"/x/rigel","args":["mcp","--trust-project","--allow-agent-writes"]}}}"#,
        )
        .unwrap();
        let e = env(home.path(), Some(PathBuf::from("/opt/rigel")));
        let r = row(&e, Client::Cursor);
        assert_eq!(
            r.state_label(),
            "Connected (core tools only, agent writes on, trusts project)"
        );
        assert!(r.can_disconnect(false));
    }

    /// An entry without `--profile validation|all` (beta.5 and older, or `--profile core`)
    /// serves no validation tools, and the state says so.
    #[test]
    fn the_core_profile_shows_in_the_state() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".cursor")).unwrap();
        let e = env(home.path(), Some(PathBuf::from("/opt/rigel")));
        for (args, label) in [
            (r#"["mcp"]"#, "Connected (core tools only)"),
            (
                r#"["mcp","--profile","core"]"#,
                "Connected (core tools only)",
            ),
            (r#"["mcp","--profile","validation"]"#, "Connected"),
            (r#"["mcp","--profile","all"]"#, "Connected"),
        ] {
            std::fs::write(
                home.path().join(".cursor/mcp.json"),
                format!(r#"{{"mcpServers":{{"rigel":{{"command":"/x/rigel","args":{args}}}}}}}"#),
            )
            .unwrap();
            assert_eq!(row(&e, Client::Cursor).state_label(), label, "{args}");
        }
    }

    #[test]
    fn claude_without_its_command_is_refused_with_the_terminal_line() {
        let home = tempfile::tempdir().unwrap();
        let e = env(home.path(), Some(PathBuf::from("/opt/rigel")));
        let c = connect(&e, Client::Claude).unwrap_err();
        assert!(c.contains("`claude` command wasn't found"), "{c}");
        assert!(c.contains("rigel mcp install --client claude --scope user --write --profile all"));
        let d = disconnect(&e, Client::Claude).unwrap_err();
        assert!(d.contains("rigel mcp uninstall --client claude --scope user --write"));
        assert!(!home.path().join(".claude.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn claude_is_found_in_a_well_known_folder_when_path_is_short() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let claude = bin.join("claude");
        let log = home.path().join("args.txt");
        std::fs::write(
            &claude,
            format!("#!/bin/sh\necho \"$@\" > '{}'\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = env(home.path(), Some(PathBuf::from("/opt/rigel")));
        // PATH is empty, as for an app started by the OS.
        let _ = connect(&e, Client::Claude);
        assert!(
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("mcp add")
        );
    }
}
