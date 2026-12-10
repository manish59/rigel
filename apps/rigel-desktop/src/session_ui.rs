//! UI part of session restore: what `rigel-workspace`'s session file does not
//! hold. Next to the session file (`<name>.ui.json`, in the app cache dir, never
//! in the collection) we keep the open tool window and, for the active tab, the
//! request panel, the response view and the response scroll position. Tabs,
//! unsaved drafts and the active tab are restored by the session file itself;
//! the splitter and sidebar width live in the app settings.

use std::path::{Path, PathBuf};

use gpui::{App, Context, Window};
use serde::{Deserialize, Serialize};

use crate::app::AppView;
use crate::exec::runtime;
use crate::panels::host::Tool;

/// Persisted UI state of one collection window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiState {
    /// Open tool window (see [`tool_name`]).
    pub tool: Option<String>,
    /// Request path of the active tab (the state below applies only to it).
    pub active_src: Option<String>,
    /// Index of the active request panel (Params, Auth, ...).
    pub panel: usize,
    /// Response view name (`pretty`, `raw`, `tree`, ...).
    pub resp_view: Option<String>,
    /// Response scroll offset in px.
    pub resp_scroll: f32,
}

/// Stable names for the tool windows worth reopening.
const TOOLS: [(&str, Tool); 10] = [
    ("runner", Tool::Runner),
    ("history", Tool::History),
    ("console", Tool::Console),
    ("inbox", Tool::Inbox),
    ("database", Tool::Database),
    ("realtime", Tool::Realtime),
    ("grpc", Tool::Grpc),
    ("kafka", Tool::Kafka),
    ("messaging", Tool::Messaging),
    ("app-settings", Tool::AppSettings),
];

/// Name of `t` in the sidecar, if it should be restored.
pub fn tool_name(t: Tool) -> Option<&'static str> {
    TOOLS.iter().find(|(_, x)| *x == t).map(|(n, _)| *n)
}

/// The tool window called `name`.
pub fn tool_by_name(name: &str) -> Option<Tool> {
    TOOLS.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

/// Sidecar path for a session file.
pub fn sidecar_path(session_file: &Path) -> PathBuf {
    session_file.with_extension("ui.json")
}

impl UiState {
    /// Read the sidecar; anything unreadable gives the default.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Write the sidecar (best effort, atomic rename).
    pub fn save(&self, path: &Path) {
        let Ok(text) = serde_json::to_string(self) else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

impl AppView {
    fn ui_sidecar(&self) -> Option<PathBuf> {
        let ws = self.ws.as_ref()?;
        Some(sidecar_path(&rigel_workspace::session_file(
            &self.cache_dir,
            &ws.project.project_root,
        )))
    }

    /// Snapshot the UI state (cheap, UI thread).
    pub(crate) fn ui_snapshot(&self, cx: &App) -> UiState {
        let mut st = UiState {
            tool: self.tools.open.and_then(tool_name).map(|n| n.to_owned()),
            ..UiState::default()
        };
        if let Some(t) = self.tabs.get(self.active)
            && let Some(live) = &t.live
        {
            st.active_src = t.src.clone();
            st.panel = live.panel_ix;
            let (view, scroll) = live.resp.read(cx).ui_state(cx);
            st.resp_view = Some(view);
            st.resp_scroll = scroll;
        }
        st
    }

    /// Write the UI sidecar in the background (skipped for demo runs).
    pub(crate) fn save_ui_state(&self, cx: &App) {
        if self.ephemeral {
            return;
        }
        let Some(path) = self.ui_sidecar() else {
            return;
        };
        let st = self.ui_snapshot(cx);
        runtime().spawn_blocking(move || st.save(&path));
    }

    /// Re-apply the sidecar after the session's tabs were restored.
    pub(crate) fn restore_ui_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ephemeral {
            return;
        }
        let Some(path) = self.ui_sidecar() else {
            return;
        };
        let st = UiState::load(&path);
        if let Some(t) = self.tabs.get(self.active)
            && t.src == st.active_src
            && let Some(live) = &t.live
        {
            let resp = live.resp.clone();
            if let Some(v) = &st.resp_view {
                let (v, y) = (v.clone(), st.resp_scroll);
                resp.update(cx, |r, cx| r.restore_ui(&v, y, cx));
            }
        }
        if let Some(live) = self.tabs.get_mut(self.active).and_then(|t| t.live.as_mut())
            && st.panel < live.panels.len()
        {
            live.panel_ix = st.panel;
        }
        if let Some(tool) = st.tool.as_deref().and_then(tool_by_name) {
            self.toggle_tool(tool, window, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_round_trip() {
        for (n, t) in TOOLS {
            assert_eq!(tool_name(t), Some(n));
            assert_eq!(tool_by_name(n), Some(t));
        }
        assert_eq!(tool_name(Tool::Import), None);
        assert_eq!(tool_by_name("nope"), None);
    }

    #[test]
    fn response_view_names_round_trip() {
        use crate::panels::response::RView;
        for (v, _) in RView::ALL {
            assert_eq!(RView::from_name(v.name()), Some(v));
        }
        assert_eq!(RView::from_name("zzz"), None);
    }

    #[test]
    fn sidecar_round_trip_and_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("sessions/abc.bin");
        let f = sidecar_path(&session);
        assert!(f.to_string_lossy().ends_with("abc.ui.json"));
        let st = UiState {
            tool: Some("database".into()),
            active_src: Some("users/get.toml".into()),
            panel: 3,
            resp_view: Some("tree".into()),
            resp_scroll: 412.5,
        };
        st.save(&f);
        assert_eq!(UiState::load(&f), st);
        std::fs::write(&f, "{ nope").unwrap();
        assert_eq!(UiState::load(&f), UiState::default());
        // Unknown and missing fields are tolerated.
        std::fs::write(&f, r#"{"panel": 2, "future": true}"#).unwrap();
        assert_eq!(UiState::load(&f).panel, 2);
    }
}
