//! Embedded Lucide icon set (ISC, see `assets/icons/LICENSE`) served to gpui.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

macro_rules! icons {
    ($($n:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[
            $(($n, include_bytes!(concat!("../assets/icons/", $n, ".svg")))),*
        ];
    };
}

icons!(
    "a-large-small",
    "arrow-down",
    "arrow-left",
    "arrow-right",
    "arrow-up",
    "asterisk",
    "bell",
    "book-open",
    "bot",
    "braces",
    "bug",
    "building-2",
    "calendar",
    "case-sensitive",
    "chart-pie",
    "check",
    "chevron-down",
    "chevron-left",
    "chevron-right",
    "chevron-up",
    "chevrons-up-down",
    "circle-alert",
    "circle-check",
    "circle-dot",
    "circle-stop",
    "circle-user",
    "circle-x",
    "clock",
    "cloud",
    "columns-2",
    "command",
    "cookie",
    "copy",
    "database",
    "download",
    "ellipsis-vertical",
    "ellipsis",
    "external-link",
    "eye-off",
    "eye",
    "file-code",
    "file-down",
    "file-plus",
    "file-text",
    "file",
    "filter",
    "flask-conical",
    "folder-closed",
    "folder-open",
    "folder-plus",
    "folder",
    "frame",
    "gallery-vertical-end",
    "git-branch",
    "globe",
    "heart",
    "history",
    "import",
    "inbox",
    "info",
    "key",
    "keyboard",
    "layers",
    "layout-dashboard",
    "link",
    "list-checks",
    "list-tree",
    "loader-circle",
    "lock",
    "map",
    "maximize",
    "minimize",
    "minus",
    "monitor",
    "moon",
    "network",
    "package",
    "palette",
    "panel-bottom-open",
    "panel-bottom",
    "panel-left-close",
    "panel-left-open",
    "panel-left",
    "panel-right-close",
    "panel-right-open",
    "panel-right",
    "panel-top",
    "pencil",
    "pin",
    "play",
    "plug",
    "plus",
    "radio",
    "redo-2",
    "refresh-cw",
    "repeat",
    "replace",
    "rocket",
    "rows-2",
    "save",
    "search",
    "send",
    "server",
    "settings",
    "shield-check",
    "sliders-horizontal",
    "square-terminal",
    "square",
    "star",
    "sun",
    "tag",
    "terminal",
    "trash-2",
    "triangle-alert",
    "undo-2",
    "unlink",
    "upload",
    "user",
    "wand-sparkles",
    "waypoints",
    "webhook",
    "x",
    "zap",
);

/// Names gpui-component asks for that Lucide spells differently.
const ALIASES: &[(&str, &str)] = &[
    ("close", "x"),
    ("dash", "minus"),
    ("delete", "trash-2"),
    ("window-close", "x"),
    ("window-minimize", "minus"),
    ("window-maximize", "maximize"),
    ("window-restore", "minimize"),
    ("sort-ascending", "arrow-up"),
    ("sort-descending", "arrow-down"),
    ("loader", "loader-circle"),
    ("settings-2", "settings"),
    ("folder-closed", "folder"),
];

/// Serves `icons/<name>.svg` from the embedded table.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let Some(name) = path
            .strip_prefix("icons/")
            .and_then(|n| n.strip_suffix(".svg"))
        else {
            return Ok(None);
        };
        let name = ALIASES
            .iter()
            .find(|(a, _)| *a == name)
            .map_or(name, |(_, t)| *t);
        Ok(ICONS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, b)| Cow::Borrowed(*b)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path.trim_end_matches('/') != "icons" {
            return Ok(Vec::new());
        }
        Ok(ICONS
            .iter()
            .map(|(n, _)| SharedString::from(format!("icons/{n}.svg")))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_icons_and_aliases() {
        let a = Assets;
        assert!(a.load("icons/plus.svg").unwrap().is_some());
        assert!(a.load("icons/close.svg").unwrap().is_some());
        assert!(a.load("icons/nope.svg").unwrap().is_none());
        assert!(a.load("other/plus.svg").unwrap().is_none());
    }

    #[test]
    fn every_icon_is_an_svg() {
        for (n, b) in ICONS {
            let s = std::str::from_utf8(b).unwrap();
            assert!(s.contains("<svg"), "{n}");
        }
    }
}
