//! Test-only accessors for the end-to-end suite (`crate::e2e_tests`): they
//! expose what a user sees (tree, grid, status line) without changing behaviour.

use gpui::Context;

use super::{DatabaseView, Level, Mode};

impl DatabaseView {
    /// Click a connection in the tree.
    pub(crate) fn e2e_connect(&mut self, name: &str, cx: &mut Context<Self>) {
        self.click_connection(name, cx);
    }
    /// Type `sql` into the editor and run every statement.
    pub(crate) fn e2e_run(&mut self, sql: &str, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.set_text(sql, cx));
        self.run(true, cx);
    }
    /// Click Mark prod, then Writes allowed, before the first reconnect finishes.
    pub(crate) fn e2e_toggle_prod_then_writes(&mut self, cx: &mut Context<Self>) {
        self.toggle_prod(cx);
        self.toggle_writes(cx);
    }
    /// The recent collections the "Copy from another collection" picker lists.
    pub(crate) fn e2e_set_recent(cx: &mut gpui::App, recent: &[std::path::PathBuf]) {
        super::copy::set_recent(cx, recent);
    }
    /// The form's field error, if one is shown.
    pub(crate) fn e2e_form_error(&self) -> Option<String> {
        self.form
            .as_ref()
            .and_then(|f| f.error.as_ref())
            .map(|e| e.msg.clone())
    }
    /// The value of form field `name` (`Host`, `Port`...).
    pub(crate) fn e2e_form_field(&self, name: &str, cx: &gpui::App) -> String {
        let Some(f) = &self.form else {
            return String::new();
        };
        f.inputs
            .iter()
            .find(|(k, _)| format!("{k:?}") == name)
            .map(|(_, i)| i.read(cx).value().to_string())
            .unwrap_or_default()
    }
    /// The editor's text.
    pub(crate) fn e2e_editor_text(&self, cx: &gpui::App) -> String {
        self.editor.read(cx).text()
    }
    /// Labels of the schema tree rows.
    pub(crate) fn e2e_tree(&self) -> Vec<String> {
        self.tree.iter().map(|r| r.label.clone()).collect()
    }
    /// Result grid as rows of debug-formatted cells.
    pub(crate) fn e2e_rows(&self) -> Vec<Vec<String>> {
        self.grid
            .rows
            .iter()
            .map(|r| r.iter().map(|v| format!("{v:?}")).collect())
            .collect()
    }
    /// Whether a statement is still running.
    pub(crate) fn e2e_running(&self) -> bool {
        self.running.is_some()
    }
    /// The status line and whether it is an error.
    pub(crate) fn e2e_status(&self) -> Option<(String, bool)> {
        self.status
            .as_ref()
            .map(|(m, l)| (m.clone(), *l == Level::Error))
    }
    /// Whether the typed production confirmation is showing.
    pub(crate) fn e2e_confirming(&self) -> bool {
        matches!(self.mode, Mode::Confirm { .. })
    }
    /// Type `phrase` into the confirmation and press Confirm.
    pub(crate) fn e2e_confirm(&mut self, phrase: &str, cx: &mut Context<Self>) {
        self.typed = phrase.to_owned();
        self.confirm_run(cx);
    }
    /// The connection form's shown tab: `None` without a form, `Some(None)` on Default.
    pub(crate) fn e2e_form_tab(&self) -> Option<Option<String>> {
        self.form.as_ref().map(|f| f.tabs.tab.clone())
    }
    /// The form's environment sections (tabs with their own values).
    pub(crate) fn e2e_form_sections(&self) -> Vec<String> {
        self.form
            .as_ref()
            .map(|f| f.tabs.section_names())
            .unwrap_or_default()
    }
    /// Whether any session holds an open connection.
    pub(crate) fn e2e_connected(&self) -> bool {
        self.sessions.values().any(|s| s.db.is_some())
    }
}
