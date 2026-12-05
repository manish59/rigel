//! What the `--qa` driver reads from the Database view, and the one step it cannot click
//! (picking the connection to query; the driver then clicks Run). Only `crate::qa` calls
//! these.

use gpui::{Context, Entity};
use gpui_component::input::InputState;

use super::{DatabaseView, Level, Mode};

impl DatabaseView {
    /// The connection form's text field `field` (`Name`, `Host`, `File`... as `Field`'s
    /// debug name).
    pub fn qa_input(&self, field: &str) -> Option<Entity<InputState>> {
        let f = self.form.as_ref()?;
        f.inputs
            .iter()
            .find(|(k, _)| format!("{k:?}") == field)
            .map(|(_, i)| i.clone())
    }

    /// The form's shown tab: `None` without a form, `Some(None)` on Default.
    pub fn qa_form_tab(&self) -> Option<Option<String>> {
        self.form.as_ref().map(|f| f.tabs.tab.clone())
    }

    /// The status line and whether it is an error.
    pub fn qa_status(&self) -> Option<(String, bool)> {
        self.status
            .as_ref()
            .map(|(m, l)| (m.clone(), *l == Level::Error))
    }

    /// The grid as text, one line per row.
    pub fn qa_rows(&self) -> Vec<String> {
        self.grid
            .rows
            .iter()
            .map(|r| {
                r.iter()
                    .map(|c| format!("{c:?}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }

    /// A query is running.
    pub fn qa_running(&self) -> bool {
        self.running.is_some()
    }

    /// The typed production confirmation is showing.
    pub fn qa_confirming(&self) -> bool {
        matches!(self.mode, Mode::Confirm { .. })
    }

    /// The connections offered in the active environment.
    pub fn qa_connections(&self) -> Vec<String> {
        self.visible().map(|(n, _)| n.clone()).collect()
    }

    /// The problem shown for the item's connection (missing, other environment, not set
    /// up).
    pub fn qa_notice(&self) -> Option<String> {
        self.conn_problem()
    }

    /// Select connection `name` and put `sql` in the editor (what clicking its tree row
    /// and typing do).
    pub fn qa_prepare(&mut self, name: &str, sql: &str, cx: &mut Context<Self>) {
        self.select(name, cx);
        self.editor.update(cx, |e, cx| e.set_text(sql, cx));
        cx.notify();
    }
}
