//! Opening the app settings window and applying what it reports.

use gpui::{AppContext as _, Context, Window};

use super::{AppSettingsEvent, AppSettingsInit, AppSettingsView, assistants, prefs};
use crate::app::AppView;
use crate::panels::host::Tool;

impl AppView {
    /// Open the app settings sheet.
    pub fn open_app_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Screenshot runs of the update states land on the Updates section.
        let updates = self.ephemeral && std::env::var_os("RIGEL_DEMO_UPDATE").is_some();
        self.open_app_settings_at(updates, window, cx);
    }

    /// Open the app settings sheet on Settings > Updates (the status-bar indicator).
    pub fn open_app_settings_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tool(cx);
        self.open_app_settings_at(true, window, cx);
        cx.notify();
    }

    fn open_app_settings_at(&mut self, updates: bool, window: &mut Window, cx: &mut Context<Self>) {
        let init = AppSettingsInit {
            prefs: prefs::current(),
            theme: self.settings.theme,
            editor_px: self.settings.editor_px,
            outside_files: self.settings.outside_files,
            updater: self.updater.clone(),
            open_updates: updates,
            script_lang: self.settings.default_script_lang,
            autosave: self.settings.autosave,
            assistants_env: assistants::Env::system(),
        };
        let view = cx.new(|cx| AppSettingsView::new(init, window, cx));
        self.tools.sub = Some(cx.subscribe_in(
            &view,
            window,
            |this: &mut Self, _, ev: &AppSettingsEvent, window, cx| match ev {
                AppSettingsEvent::Close => {
                    this.close_tool(cx);
                }
                AppSettingsEvent::Net(p) => this.apply_net_prefs(p.clone(), cx),
                AppSettingsEvent::Theme(m) => {
                    this.settings.theme = *m;
                    this.save_settings();
                    this.apply_theme(window, cx);
                }
                AppSettingsEvent::EditorPx(px) => {
                    this.settings.editor_px = *px;
                    this.settings.sanitize();
                    crate::theme::set_editor_px(this.settings.editor_px);
                    this.save_settings();
                    cx.notify();
                }
                AppSettingsEvent::OutsideFiles(m) => {
                    // The app's observer persists it.
                    cx.set_global(crate::outside_files::OutsideFilesPref(*m));
                }
                AppSettingsEvent::ScriptLang(l) => {
                    this.settings.default_script_lang = *l;
                    crate::panels::request::scripts::set_default_lang(*l);
                    this.save_settings();
                }
                AppSettingsEvent::Autosave(m) => {
                    this.settings.autosave = *m;
                    this.save_settings();
                }
                AppSettingsEvent::ReportProblem => {
                    this.close_tool(cx);
                    this.open_report(rigel_diag::issue::Kind::Bug, false, window, cx);
                }
            },
        ));
        self.tools.app_settings = Some(view);
        self.tools.open = Some(Tool::AppSettings);
    }

    /// Persist network preferences and use them for the next send.
    pub fn apply_net_prefs(&mut self, p: prefs::NetPrefs, cx: &mut Context<Self>) {
        self.client.set_network(p.to_network());
        if !self.ephemeral {
            p.save(&prefs::path());
        }
        prefs::set_current(p);
        cx.notify();
    }
}
