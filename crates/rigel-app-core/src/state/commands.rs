//! The command registry: every action the GUI can dispatch.
//!
//! Key strings use `mod` for the platform's primary modifier (Cmd on macOS,
//! Ctrl elsewhere), e.g. `"mod+shift+p"`.

use serde::{Deserialize, Serialize};

/// Operating system, for per-platform default keybindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Os {
    /// macOS.
    Mac,
    /// Windows.
    Windows,
    /// Linux and other Unix.
    Linux,
}

impl Os {
    /// The OS this binary was compiled for.
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(target_os = "windows") {
            Os::Windows
        } else {
            Os::Linux
        }
    }
}

/// Which part of the window has keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Focus {
    /// Nothing specific.
    None,
    /// The collections sidebar.
    Sidebar,
    /// The URL bar.
    Url,
    /// A request-side text editor (body, scripts, docs).
    Editor,
    /// The response viewer.
    Response,
}

const ALL_FOCUS: [Focus; 5] = [
    Focus::None,
    Focus::Sidebar,
    Focus::Url,
    Focus::Editor,
    Focus::Response,
];

/// The state a command's `when` clause is evaluated against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Context {
    /// A request tab is active.
    pub has_tab: bool,
    /// Focused area.
    pub focus: Focus,
}

impl Context {
    /// Every context (for overlap analysis).
    pub fn all() -> impl Iterator<Item = Context> {
        [false, true].into_iter().flat_map(|has_tab| {
            ALL_FOCUS
                .into_iter()
                .map(move |focus| Context { has_tab, focus })
        })
    }
}

/// When a command is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum When {
    /// Always.
    Always,
    /// A request tab is active.
    HasTab,
    /// A request-side editor has focus.
    EditorFocus,
    /// An editor or the response viewer has focus (things you can search).
    Findable,
}

impl When {
    /// Whether the clause holds in `ctx`.
    pub fn matches(self, ctx: Context) -> bool {
        match self {
            When::Always => true,
            When::HasTab => ctx.has_tab,
            When::EditorFocus => ctx.has_tab && ctx.focus == Focus::Editor,
            When::Findable => ctx.has_tab && matches!(ctx.focus, Focus::Editor | Focus::Response),
        }
    }

    /// True if some context satisfies both clauses (so identical keys would clash).
    pub fn overlaps(self, other: When) -> bool {
        Context::all().any(|c| self.matches(c) && other.matches(c))
    }

    /// How many contexts match; fewer means more specific.
    pub fn specificity_rank(self) -> usize {
        Context::all().filter(|c| self.matches(*c)).count()
    }
}

/// One registered command.
#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    /// Stable identifier, e.g. `request.send`.
    pub id: &'static str,
    /// Human title shown in the palette and menus.
    pub title: &'static str,
    /// Group shown in the palette, e.g. `Request`.
    pub category: &'static str,
    /// Availability.
    pub when: When,
    keys: &'static [&'static str],
    mac: Option<&'static [&'static str]>,
    windows: Option<&'static [&'static str]>,
    linux: Option<&'static [&'static str]>,
}

impl CommandSpec {
    const fn new(
        id: &'static str,
        title: &'static str,
        category: &'static str,
        when: When,
        keys: &'static [&'static str],
    ) -> Self {
        Self {
            id,
            title,
            category,
            when,
            keys,
            mac: None,
            windows: None,
            linux: None,
        }
    }
    const fn mac(mut self, k: &'static [&'static str]) -> Self {
        self.mac = Some(k);
        self
    }
    const fn win(mut self, k: &'static [&'static str]) -> Self {
        self.windows = Some(k);
        self
    }
    const fn linux(mut self, k: &'static [&'static str]) -> Self {
        self.linux = Some(k);
        self
    }
    const fn other(self, k: &'static [&'static str]) -> Self {
        self.win(k).linux(k)
    }

    /// Default key strings (with `mod`) for `os`.
    pub fn default_keys(&self, os: Os) -> &'static [&'static str] {
        let over = match os {
            Os::Mac => self.mac,
            Os::Windows => self.windows,
            Os::Linux => self.linux,
        };
        over.unwrap_or(self.keys)
    }
}

use When::{Always as A, EditorFocus as E, Findable as F, HasTab as T};

const fn c(
    id: &'static str,
    title: &'static str,
    category: &'static str,
    when: When,
    keys: &'static [&'static str],
) -> CommandSpec {
    CommandSpec::new(id, title, category, when, keys)
}

/// Every command, in menu order.
pub const COMMANDS: &[CommandSpec] = &[
    // Request
    c("request.send", "Send Request", "Request", T, &["mod+enter"]),
    c("request.cancel", "Cancel Request", "Request", T, &["mod+."]),
    c("request.save", "Save Request", "Request", T, &["mod+s"]),
    c(
        "request.save_as",
        "Save Request As...",
        "Request",
        T,
        &["mod+shift+s"],
    ),
    c("request.new", "New Request", "Request", A, &["mod+n"]),
    c(
        "request.duplicate",
        "Duplicate Request",
        "Request",
        T,
        &["mod+d"],
    ),
    c("request.rename", "Rename Request", "Request", T, &["f2"]),
    c(
        "request.copy_curl",
        "Copy as cURL",
        "Request",
        T,
        &["mod+shift+c"],
    ),
    c("request.revert", "Discard Changes", "Request", T, &[]),
    // Tabs
    c("tab.new", "New Tab", "Tabs", A, &["mod+t"]),
    c("tab.close", "Close Tab", "Tabs", T, &["mod+w"]),
    c(
        "tab.close_others",
        "Close Other Tabs",
        "Tabs",
        T,
        &["mod+alt+w"],
    ),
    c("tab.close_right", "Close Tabs to the Right", "Tabs", T, &[]),
    c(
        "tab.reopen",
        "Reopen Closed Tab",
        "Tabs",
        A,
        &["mod+shift+t"],
    ),
    c("tab.next", "Next Tab", "Tabs", T, &["ctrl+tab"]),
    c("tab.prev", "Previous Tab", "Tabs", T, &["ctrl+shift+tab"]),
    c("tab.pin", "Pin or Unpin Tab", "Tabs", T, &[]),
    c("tab.goto_1", "Go to Tab 1", "Tabs", A, &["mod+1"]),
    c("tab.goto_2", "Go to Tab 2", "Tabs", A, &["mod+2"]),
    c("tab.goto_3", "Go to Tab 3", "Tabs", A, &["mod+3"]),
    c("tab.goto_4", "Go to Tab 4", "Tabs", A, &["mod+4"]),
    c("tab.goto_5", "Go to Tab 5", "Tabs", A, &["mod+5"]),
    c("tab.goto_6", "Go to Tab 6", "Tabs", A, &["mod+6"]),
    c("tab.goto_7", "Go to Tab 7", "Tabs", A, &["mod+7"]),
    c("tab.goto_8", "Go to Tab 8", "Tabs", A, &["mod+8"]),
    c("tab.goto_last", "Go to Last Tab", "Tabs", A, &["mod+9"]),
    // Editor
    c("editor.find", "Find", "Editor", F, &["mod+f"]),
    c("editor.replace", "Replace", "Editor", E, &["mod+h"]).mac(&["mod+alt+f"]),
    c("editor.find_next", "Find Next", "Editor", F, &["f3"]).mac(&["mod+g"]),
    c(
        "editor.find_prev",
        "Find Previous",
        "Editor",
        F,
        &["shift+f3"],
    )
    .mac(&["mod+shift+g"]),
    c("editor.beautify", "Beautify", "Editor", E, &["mod+shift+b"]),
    c("editor.minify", "Minify", "Editor", E, &["mod+shift+m"]),
    c("editor.undo", "Undo", "Editor", E, &["mod+z"]),
    c("editor.redo", "Redo", "Editor", E, &["mod+shift+z"]).other(&["ctrl+y", "ctrl+shift+z"]),
    c("editor.goto_line", "Go to Line", "Editor", F, &["ctrl+g"]),
    c("editor.fold", "Fold", "Editor", F, &["mod+alt+["]),
    c("editor.unfold", "Unfold", "Editor", F, &["mod+alt+]"]),
    c("editor.copy_json_path", "Copy JSON Path", "Editor", F, &[]),
    // View
    c(
        "view.zoom_in",
        "Zoom In (Editor Font)",
        "View",
        A,
        &["mod+=", "mod+shift+="],
    ),
    c(
        "view.zoom_out",
        "Zoom Out (Editor Font)",
        "View",
        A,
        &["mod+-"],
    ),
    c("view.zoom_reset", "Reset Zoom", "View", A, &["mod+0"]),
    c(
        "view.ui_scale_up",
        "Increase UI Scale",
        "View",
        A,
        &["mod+alt+="],
    ),
    c(
        "view.ui_scale_down",
        "Decrease UI Scale",
        "View",
        A,
        &["mod+alt+-"],
    ),
    c(
        "view.ui_scale_reset",
        "Reset UI Scale",
        "View",
        A,
        &["mod+alt+0"],
    ),
    c(
        "view.toggle_sidebar",
        "Toggle Sidebar",
        "View",
        A,
        &["mod+b"],
    ),
    c(
        "view.toggle_layout",
        "Toggle Response Layout",
        "View",
        T,
        &["mod+alt+l"],
    ),
    c("view.focus_url", "Focus URL Bar", "View", T, &["mod+l"]),
    c(
        "view.toggle_console",
        "Open Console",
        "View",
        A,
        &["mod+alt+c"],
    ),
    c("view.fullscreen", "Toggle Full Screen", "View", A, &["f11"]).mac(&["ctrl+mod+f"]),
    // Navigation and workspace
    c("palette.open", "Command Palette", "Go", A, &["mod+shift+p"]),
    c("quick_open.open", "Go to Request...", "Go", A, &["mod+p"]),
    c("history.open", "Open History", "Go", A, &["mod+shift+h"]),
    c(
        "env.switch",
        "Switch Environment",
        "Environment",
        A,
        &["mod+e"],
    ),
    c(
        "env.edit",
        "Edit Environments",
        "Environment",
        A,
        &["mod+alt+e"],
    ),
    c(
        "collection.import",
        "Import...",
        "Collection",
        A,
        &["mod+o"],
    ),
    c(
        "runner.open",
        "Open Collection Runner",
        "Collection",
        A,
        &["mod+shift+r"],
    ),
    // App
    c("app.settings", "Settings", "App", A, &["mod+,"]),
    c("app.shortcuts", "Keyboard Shortcuts", "App", A, &["mod+/"]),
    c("app.new_window", "New Window", "App", A, &["mod+shift+n"]),
    c("app.quit", "Quit", "App", A, &["ctrl+q"])
        .mac(&["mod+q"])
        .win(&["alt+f4"]),
];

/// Look up a command by id.
pub fn command(id: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|c| c.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique() {
        for (i, a) in COMMANDS.iter().enumerate() {
            assert!(COMMANDS[i + 1..].iter().all(|b| b.id != a.id), "{}", a.id);
        }
    }

    #[test]
    fn when_overlap() {
        assert!(When::Always.overlaps(When::EditorFocus));
        assert!(When::Findable.overlaps(When::EditorFocus));
        assert!(When::EditorFocus.specificity_rank() < When::Always.specificity_rank());
    }
}
