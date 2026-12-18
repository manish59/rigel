//! Client configuration for `rigel mcp install`: the snippet that registers Rigel's MCP server
//! with a terminal AI agent or editor, and a merge into an existing config file that keeps every
//! other server.
//!
//! The entry never holds an absolute path: it is `rigel mcp` (the project is found from the
//! folder the client starts the server in). Formats and locations, verified against each
//! client's own docs (see `docs/validation.md`):
//!
//! | client | file | format |
//! |---|---|---|
//! | claude | `.mcp.json` (project) or `~/.claude.json` | JSON `mcpServers` |
//! | vscode | `.vscode/mcp.json` (project) or the user `mcp.json` in VS Code's config folder | JSON `servers`, `"type": "stdio"` |
//! | gemini | `.gemini/settings.json` (project) or `~/.gemini/settings.json` | JSON `mcpServers` |
//! | cursor | `.cursor/mcp.json` (project) or `~/.cursor/mcp.json` | JSON `mcpServers` |
//! | codex | `~/.codex/config.toml` or `.codex/config.toml` (project) | TOML `[mcp_servers.rigel]` |
//! | copilot | `~/.copilot/mcp-config.json` | JSON `mcpServers`, `"type": "local"`, `tools` |
//! | antigravity | `~/.gemini/config/mcp_config.json` or `.agents/mcp_config.json` | JSON `mcpServers` |

mod manage;

pub use manage::{
    ConnectOutcome, Detected, Env, RemoveOutcome, Status, Via, candidate_names, check_owner,
    command_for_install, config_file, config_file_env, connect, connect_env, detect, detect_env,
    detect_system, disconnect, disconnect_env, extra_bin_dirs, find_binary, find_binary_env,
    home_dir, install_write, install_write_env, remove, remove_env, remove_text,
    resolve_rigel_command, status, status_env, user_config_path, write_keeping_mode,
};

use serde_json::{Map, Value, json};

/// A supported MCP client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    /// Claude Code: `.mcp.json` in the project.
    Claude,
    /// VS Code: `.vscode/mcp.json`.
    Vscode,
    /// Gemini CLI: `.gemini/settings.json`.
    Gemini,
    /// Cursor: `.cursor/mcp.json`.
    Cursor,
    /// Codex CLI: `~/.codex/config.toml`.
    Codex,
    /// GitHub Copilot CLI: `~/.copilot/mcp-config.json`.
    Copilot,
    /// Google Antigravity: `~/.gemini/config/mcp_config.json`.
    Antigravity,
    /// Any other client: only the plain command is shown.
    Generic,
}

/// Where a client's config file lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Inside the project folder (committable, applies to this project).
    Project,
    /// In the user's home folder (applies to every project).
    User,
}

/// File format of a client's config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// JSON object with a servers table.
    Json,
    /// TOML with `[mcp_servers.<name>]` tables.
    Toml,
}

impl Client {
    /// Every client name accepted by [`Client::parse`].
    pub const NAMES: &'static str =
        "claude, vscode, gemini, cursor, codex, copilot, antigravity, generic";

    /// Parse a client name.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" => Some(Self::Claude),
            "vscode" => Some(Self::Vscode),
            "gemini" => Some(Self::Gemini),
            "cursor" => Some(Self::Cursor),
            "codex" => Some(Self::Codex),
            "copilot" => Some(Self::Copilot),
            "antigravity" => Some(Self::Antigravity),
            "generic" => Some(Self::Generic),
            _ => None,
        }
    }

    /// Every client that has a config file Rigel can write (all but `Generic`).
    pub const ALL: [Client; 7] = [
        Self::Claude,
        Self::Vscode,
        Self::Gemini,
        Self::Cursor,
        Self::Codex,
        Self::Copilot,
        Self::Antigravity,
    ];

    /// The lowercase name accepted by [`Client::parse`] (`--client` value).
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Vscode => "vscode",
            Self::Gemini => "gemini",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
            Self::Copilot => "copilot",
            Self::Antigravity => "antigravity",
            Self::Generic => "generic",
        }
    }

    /// The product name shown to people.
    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Vscode => "VS Code",
            Self::Gemini => "Gemini CLI",
            Self::Cursor => "Cursor",
            Self::Codex => "Codex",
            Self::Copilot => "GitHub Copilot CLI",
            Self::Antigravity => "Antigravity",
            Self::Generic => "another client",
        }
    }

    /// Whether `rigel mcp install --client all` (and the installers) connect this client by
    /// themselves. Antigravity is left out: its docs name `~/.gemini/config/mcp_config.json`
    /// but the IDE may read another file, so it is only connected with an explicit
    /// `--client antigravity`.
    pub fn auto_connect(self) -> bool {
        !matches!(self, Self::Antigravity | Self::Generic)
    }

    /// Whether this client is a desktop GUI application whose environment on macOS/desktop
    /// often omits user-local `PATH` directories such as `~/.local/bin`. User-scope installs
    /// for these clients resolve `rigel` to an absolute executable path; project-scope configs
    /// stay portable (`"rigel"`).
    pub fn is_gui(self) -> bool {
        matches!(self, Self::Antigravity | Self::Cursor | Self::Vscode)
    }

    /// The scope used when none is asked for: the client's user-level file when that is its
    /// documented place for a server (codex, copilot, antigravity), else the project's.
    pub fn default_scope(self) -> Scope {
        match self {
            Self::Codex | Self::Copilot | Self::Antigravity => Scope::User,
            _ => Scope::Project,
        }
    }

    /// The config file for `scope`, `/`-separated, relative to the project folder (project
    /// scope) or the home folder (user scope); `None` when the client has no such file.
    pub fn config_path(self, scope: Scope) -> Option<&'static str> {
        match (self, scope) {
            (Self::Claude, Scope::Project) => Some(".mcp.json"),
            // Claude Code keeps user-scope servers under `mcpServers` in `~/.claude.json`.
            (Self::Claude, Scope::User) => Some(".claude.json"),
            (Self::Vscode, Scope::Project) => Some(".vscode/mcp.json"),
            (Self::Vscode, Scope::User) => Some(if cfg!(target_os = "macos") {
                "Library/Application Support/Code/User/mcp.json"
            } else if cfg!(windows) {
                "AppData/Roaming/Code/User/mcp.json"
            } else {
                ".config/Code/User/mcp.json"
            }),
            (Self::Gemini, Scope::Project | Scope::User) => Some(".gemini/settings.json"),
            (Self::Cursor, _) => Some(".cursor/mcp.json"),
            (Self::Codex, _) => Some(".codex/config.toml"),
            (Self::Copilot, Scope::User) => Some(".copilot/mcp-config.json"),
            (Self::Antigravity, Scope::Project) => Some(".agents/mcp_config.json"),
            (Self::Antigravity, Scope::User) => Some(".gemini/config/mcp_config.json"),
            (Self::Copilot, Scope::Project) | (Self::Generic, _) => None,
        }
    }

    /// The file format.
    pub fn format(self) -> Format {
        if self == Self::Codex {
            Format::Toml
        } else {
            Format::Json
        }
    }

    /// The top-level key that lists the servers (JSON clients).
    pub fn servers_key(self) -> &'static str {
        match self {
            Self::Vscode => "servers",
            _ => "mcpServers",
        }
    }
}

/// The `rigel` server entry for `client` (JSON clients): `command` with `args`.
pub fn entry(client: Client, command: &str, args: &[String]) -> Value {
    let mut e = Map::new();
    match client {
        Client::Vscode => {
            e.insert("type".into(), json!("stdio"));
        }
        Client::Copilot => {
            e.insert("type".into(), json!("local"));
        }
        _ => {}
    }
    e.insert("command".into(), json!(command));
    e.insert("args".into(), json!(args));
    if client == Client::Copilot {
        e.insert("tools".into(), json!(["*"]));
    }
    Value::Object(e)
}

/// The whole config file for a client that has no other servers (JSON clients).
pub fn snippet(client: Client, command: &str, args: &[String]) -> Value {
    json!({ client.servers_key(): { "rigel": entry(client, command, args) } })
}

/// The `[mcp_servers.rigel]` table as TOML text (Codex).
pub fn toml_table(command: &str, args: &[String]) -> String {
    let q = |s: &str| Value::String(s.to_owned()).to_string();
    let list: Vec<String> = args.iter().map(|a| q(a)).collect();
    format!(
        "[mcp_servers.rigel]\ncommand = {}\nargs = [{}]\n",
        q(command),
        list.join(", ")
    )
}

/// What to print for `client`: JSON, TOML, or the plain command for `generic`.
pub fn snippet_text(client: Client, command: &str, args: &[String]) -> String {
    if client == Client::Generic {
        return format!(
            "Command: {command} {}\nTransport: stdio. The client starts it in your project \
             folder; no path arguments are needed.",
            args.join(" ")
        );
    }
    match client.format() {
        Format::Toml => toml_table(command, args),
        Format::Json => {
            serde_json::to_string_pretty(&snippet(client, command, args)).unwrap_or_default()
        }
    }
}

/// Merge the `rigel` entry into the text of an existing config file (`None`: no file yet).
/// JSON: other servers and keys are kept and an existing `rigel` entry is replaced. TOML: a
/// new table is appended as text (comments survive), and an existing `[mcp_servers.rigel]`
/// is refused, so the user's file is never rewritten. Invalid files are refused.
pub fn merge(
    existing: Option<&str>,
    client: Client,
    command: &str,
    args: &[String],
) -> Result<String, String> {
    let label = client
        .config_path(client.default_scope())
        .unwrap_or("the config file");
    merge_at(existing, client, command, args, label)
}

/// [`merge`] with `label` (the real path of the file) used in error messages.
pub fn merge_at(
    existing: Option<&str>,
    client: Client,
    command: &str,
    args: &[String],
    label: &str,
) -> Result<String, String> {
    match client.format() {
        Format::Toml => merge_toml(existing, command, args, label),
        Format::Json => merge_json(existing, client, command, args, label),
    }
}

fn merge_toml(
    existing: Option<&str>,
    command: &str,
    args: &[String],
    label: &str,
) -> Result<String, String> {
    let old = existing.unwrap_or("");
    if !old.trim().is_empty() {
        let t: toml::Table = old.parse().map_err(|e: toml::de::Error| {
            format!(
                "{label} is not valid TOML ({}); fix it, then run this again. \
                 Nothing was changed.",
                e.message()
            )
        })?;
        if t.get("mcp_servers")
            .and_then(|m| m.as_table())
            .is_some_and(|m| m.contains_key("rigel"))
        {
            let q = |s: &str| Value::String(s.to_owned()).to_string();
            let list: Vec<String> = args.iter().map(|a| q(a)).collect();
            return Err(format!(
                "{label} already has [mcp_servers.rigel]; Rigel does not rewrite your file. Edit \
                 that table by hand (command = {}, args = [{}]) or remove it and run this again. \
                 Nothing was changed.",
                q(command),
                list.join(", ")
            ));
        }
    }
    let mut text = old.to_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(&toml_table(command, args));
    // The result must still parse (an inline `mcp_servers = {..}` would clash).
    text.parse::<toml::Table>().map_err(|e| {
        format!(
            "cannot add [mcp_servers.rigel] to {label} ({}); add it by hand. \
             Nothing was changed.",
            e.message()
        )
    })?;
    Ok(text)
}

fn merge_json(
    existing: Option<&str>,
    client: Client,
    command: &str,
    args: &[String],
    file: &str,
) -> Result<String, String> {
    let mut root: Value = match existing.map(str::trim).filter(|t| !t.is_empty()) {
        None => json!({}),
        Some(t) => serde_json::from_str(t).map_err(|e| {
            format!(
                "{file} is not valid JSON ({e}); fix or remove it, then run this again. \
                 Nothing was changed."
            )
        })?,
    };
    let Some(obj) = root.as_object_mut() else {
        return Err(format!(
            "{file} must hold a JSON object at the top level. Nothing was changed."
        ));
    };
    let servers = obj.entry(client.servers_key()).or_insert_with(|| json!({}));
    let Some(servers) = servers.as_object_mut() else {
        return Err(format!(
            "`{}` in {file} must be an object. Nothing was changed.",
            client.servers_key()
        ));
    };
    servers.insert("rigel".into(), entry(client, command, args));
    let mut text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> Vec<String> {
        vec!["mcp".into(), "--trust-project".into()]
    }

    #[test]
    fn snippets_have_each_clients_shape() {
        let c = snippet(Client::Claude, "rigel", &args());
        assert_eq!(c["mcpServers"]["rigel"]["command"], "rigel");
        assert_eq!(c["mcpServers"]["rigel"]["args"][1], "--trust-project");
        let v = snippet(Client::Vscode, "rigel", &args());
        assert_eq!(v["servers"]["rigel"]["type"], "stdio");
        let g = snippet(Client::Gemini, "rigel", &args());
        assert!(g["mcpServers"]["rigel"].get("type").is_none());
        let c = snippet(Client::Copilot, "rigel", &args());
        assert_eq!(c["mcpServers"]["rigel"]["type"], "local");
        assert_eq!(c["mcpServers"]["rigel"]["tools"][0], "*");
        assert_eq!(Client::parse("VSCode"), Some(Client::Vscode));
        assert_eq!(Client::parse("cursor"), Some(Client::Cursor));
        assert_eq!(Client::parse("nope"), None);
        assert_eq!(
            Client::Antigravity.config_path(Scope::User),
            Some(".gemini/config/mcp_config.json")
        );
        assert_eq!(
            Client::Claude.config_path(Scope::User),
            Some(".claude.json")
        );
        assert_eq!(Client::Copilot.config_path(Scope::Project), None);
        assert_eq!(Client::Generic.config_path(Scope::User), None);
        assert!(snippet_text(Client::Generic, "rigel", &args()).contains("rigel mcp"));
        assert!(snippet_text(Client::Codex, "rigel", &args()).contains("[mcp_servers.rigel]"));
    }

    #[test]
    fn merge_keeps_other_servers_and_keys() {
        let old =
            r#"{"theme":"dark","mcpServers":{"other":{"command":"x"},"rigel":{"command":"old"}}}"#;
        for client in [
            Client::Gemini,
            Client::Cursor,
            Client::Copilot,
            Client::Antigravity,
        ] {
            let out = merge(Some(old), client, "rigel", &args()).unwrap();
            let v: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["theme"], "dark");
            assert_eq!(v["mcpServers"]["other"]["command"], "x");
            assert_eq!(v["mcpServers"]["rigel"]["command"], "rigel");
        }
        let fresh = merge(None, Client::Vscode, "rigel", &args()).unwrap();
        assert!(fresh.contains("\"servers\"") && fresh.ends_with('\n'));
    }

    #[test]
    fn merge_refuses_broken_files() {
        for bad in ["{not json", "[1,2]", r#"{"mcpServers": 3}"#] {
            let e = merge(Some(bad), Client::Claude, "rigel", &args()).unwrap_err();
            assert!(e.contains("Nothing was changed"), "{bad}: {e}");
        }
    }

    #[test]
    fn codex_toml_appends_and_never_rewrites() {
        let a = vec!["mcp".to_owned()];
        let fresh = merge(None, Client::Codex, "rigel", &a).unwrap();
        let t: toml::Table = fresh.parse().unwrap();
        assert_eq!(t["mcp_servers"]["rigel"]["command"].as_str(), Some("rigel"));
        let old = "# my settings\nmodel = \"x\"\n\n[mcp_servers.other]\ncommand = \"o\"\n";
        let out = merge(Some(old), Client::Codex, "rigel", &a).unwrap();
        assert!(out.starts_with(old), "{out}");
        let t: toml::Table = out.parse().unwrap();
        assert_eq!(t["mcp_servers"]["other"]["command"].as_str(), Some("o"));
        assert_eq!(t["mcp_servers"]["rigel"]["args"][0].as_str(), Some("mcp"));
        let e = merge(Some(&out), Client::Codex, "rigel", &a).unwrap_err();
        assert!(
            e.contains("already has") && e.contains("Nothing was changed"),
            "{e}"
        );
        assert!(merge(Some("[oops"), Client::Codex, "rigel", &a).is_err());
        assert!(
            merge(
                Some("mcp_servers = { a = 1 }\n"),
                Client::Codex,
                "rigel",
                &a
            )
            .is_err()
        );
    }
}
