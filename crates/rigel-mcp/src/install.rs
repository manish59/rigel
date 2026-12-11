//! Client configuration for `rigel mcp install`: the snippet that registers Rigel's MCP server
//! with Claude Code, VS Code or the Gemini CLI, and a merge into an existing config file that
//! keeps every other server.
//!
//! Formats (see `docs/ai.md` for the status of each): Claude Code `.mcp.json`
//! (`mcpServers`), VS Code `.vscode/mcp.json` (`servers`, with `"type": "stdio"`) and
//! Gemini CLI `.gemini/settings.json` (`mcpServers`).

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
}

impl Client {
    /// Parse `claude`, `vscode` or `gemini`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" => Some(Self::Claude),
            "vscode" => Some(Self::Vscode),
            "gemini" => Some(Self::Gemini),
            _ => None,
        }
    }

    /// The config file, relative to the project folder, `/`-separated.
    pub fn config_file(self) -> &'static str {
        match self {
            Self::Claude => ".mcp.json",
            Self::Vscode => ".vscode/mcp.json",
            Self::Gemini => ".gemini/settings.json",
        }
    }

    /// The top-level key that lists the servers.
    pub fn servers_key(self) -> &'static str {
        match self {
            Self::Vscode => "servers",
            _ => "mcpServers",
        }
    }
}

/// The `rigel` server entry for `client`: `command` with `args`.
pub fn entry(client: Client, command: &str, args: &[String]) -> Value {
    let mut e = Map::new();
    if client == Client::Vscode {
        e.insert("type".into(), json!("stdio"));
    }
    e.insert("command".into(), json!(command));
    e.insert("args".into(), json!(args));
    Value::Object(e)
}

/// The whole config file for a project that has no other servers.
pub fn snippet(client: Client, command: &str, args: &[String]) -> Value {
    json!({ client.servers_key(): { "rigel": entry(client, command, args) } })
}

/// Merge the `rigel` entry into the text of an existing config file (`None`: no file yet).
/// Other servers and other top-level keys are kept; an existing `rigel` entry is replaced.
/// Invalid JSON, or a file whose top level or server list is not an object, is refused.
pub fn merge(
    existing: Option<&str>,
    client: Client,
    command: &str,
    args: &[String],
) -> Result<String, String> {
    let mut root: Value = match existing.map(str::trim).filter(|t| !t.is_empty()) {
        None => json!({}),
        Some(t) => serde_json::from_str(t).map_err(|e| {
            format!(
                "{} is not valid JSON ({e}); fix or remove it, then run this again. \
                 Nothing was changed.",
                client.config_file()
            )
        })?,
    };
    let Some(obj) = root.as_object_mut() else {
        return Err(format!(
            "{} must hold a JSON object at the top level. Nothing was changed.",
            client.config_file()
        ));
    };
    let servers = obj.entry(client.servers_key()).or_insert_with(|| json!({}));
    let Some(servers) = servers.as_object_mut() else {
        return Err(format!(
            "`{}` in {} must be an object. Nothing was changed.",
            client.servers_key(),
            client.config_file()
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
        vec!["mcp".into(), "/work/shop".into()]
    }

    #[test]
    fn snippets_have_each_clients_shape() {
        let c = snippet(Client::Claude, "rigel", &args());
        assert_eq!(c["mcpServers"]["rigel"]["command"], "rigel");
        assert_eq!(c["mcpServers"]["rigel"]["args"][1], "/work/shop");
        let v = snippet(Client::Vscode, "rigel", &args());
        assert_eq!(v["servers"]["rigel"]["type"], "stdio");
        let g = snippet(Client::Gemini, "/usr/bin/rigel", &args());
        assert_eq!(g["mcpServers"]["rigel"]["command"], "/usr/bin/rigel");
        assert!(g["mcpServers"]["rigel"].get("type").is_none());
        assert_eq!(Client::parse("VSCode"), Some(Client::Vscode));
        assert_eq!(Client::parse("cursor"), None);
    }

    #[test]
    fn merge_keeps_other_servers_and_keys() {
        let old =
            r#"{"theme":"dark","mcpServers":{"other":{"command":"x"},"rigel":{"command":"old"}}}"#;
        let out = merge(Some(old), Client::Gemini, "rigel", &args()).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["mcpServers"]["rigel"]["command"], "rigel");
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
}
