//! Root layout and action wiring.

use gpui::prelude::*;
use gpui::{
    Context, FontWeight, IntoElement, MouseButton, MouseMoveEvent, MouseUpEvent, Window, canvas,
    div, relative,
};

use gpui_component::PixelsExt as _;

use crate::actions::*;
use crate::app::{AppView, DragKind, RENDERS};
use crate::panels::host::Tool;
use crate::theme::{font, pal, radius, s};
use crate::ui::{empty_state, kbd, mod_key};

impl AppView {
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_hidden_folders(cx) {
            return;
        }
        if self.dismiss_opening(window, cx)
            || self.close_bulk_import(cx)
            || self.close_export_dialog(cx)
            || self.close_cross_wizard(cx)
            || self.close_assure(cx)
        {
            return;
        }
        if self.welcome.new_collection.is_some() {
            self.close_new_collection(cx);
            return;
        }
        if self.close_report(cx) || self.close_about(cx) {
            window.focus(&self.focus);
            return;
        }
        if self.tools.protocols.picker.take().is_some() {
            cx.notify();
            return;
        }
        if self.close_proto_menu(cx) {
            return;
        }
        if self.tools.open == Some(crate::panels::host::Tool::Kubernetes)
            && self.tools.kube.update(cx, |v, cx| v.dismiss(cx))
        {
            return;
        }
        if self.close_tool(cx) {
            window.focus(&self.focus);
            return;
        }
        if self.close_env_editor(cx) {
            return;
        }
        if self.palette.is_some() {
            self.close_palette(window, cx);
        } else if self.confirm.is_some() {
            self.confirm = None;
            self.autosave_resume(cx);
            cx.notify();
        } else if self.menu.is_some() {
            self.menu = None;
            cx.notify();
        } else if self.rename.is_some() {
            self.rename = None;
            window.focus(&self.focus);
            cx.notify();
        } else if self.method_open || self.env_open || self.colls.menu_open || self.nav.more_open {
            self.method_open = false;
            self.env_open = false;
            self.colls.menu_open = false;
            self.nav.more_open = false;
            cx.notify();
        } else if let Some(l) = self.active_live() {
            let resp = l.resp.clone();
            let closed = resp.update(cx, |r, cx| r.close_find(window, cx));
            if !closed {
                window.focus(&self.focus);
            }
        }
    }

    fn goto_tab(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if n < self.tabs.len() {
            self.activate(n, window, cx);
        }
    }

    fn render_center(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = pal(cx);
        let banner = self.render_trust_banner(cx);
        let disk = self.render_disk_banner(window, cx);
        let tabs = self.render_tabs(cx).into_any_element();
        let body = if self.tabs.is_empty() {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(s(10.))
                .child(empty_state(
                    "No request open",
                    "Pick a request in the sidebar, or start a scratch request.",
                    p,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child(kbd(&format!("{}N", mod_key()), p))
                        .child("new request")
                        .child(kbd(&format!("{}K", mod_key()), p))
                        .child("command palette"),
                )
                .into_any_element()
        } else {
            let vertical = self.settings.split_vertical;
            let ratio = self.settings.split_ratio;
            let hosted = self.active_proto().is_some();
            if let Some(m) = self.active_live().and_then(|l| l.manual.clone()) {
                return div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .children(banner)
                    .child(tabs)
                    .children(disk)
                    .child(div().flex_1().min_h_0().child(m))
                    .into_any_element();
            }
            let req = if hosted {
                self.render_proto_section(window, cx)
            } else {
                self.render_request_section(window, cx)
            };
            let resp = if hosted {
                self.render_proto_response(cx)
            } else {
                match self.active_live().map(|l| l.resp.clone()).map(|r| {
                    // Only the shown tab keeps documents built from its body.
                    crate::panels::response::mark_visible(window, &r, cx);
                    r.into_any_element()
                }) {
                    Some(r) => self.with_attempts(r, cx),
                    None => div().into_any_element(),
                }
            };
            let bounds = self.center_bounds.clone();
            let splitter = crate::qa::idiv("split-handle")
                .flex_none()
                .when(vertical, |d| d.h(s(7.)).w_full().cursor_row_resize())
                .when(!vertical, |d| d.w(s(7.)).h_full().cursor_col_resize())
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.drag = Some(DragKind::Split);
                        cx.notify();
                    }),
                )
                .hover(move |d| d.bg(p.c(p.accent).opacity(0.14)))
                .tooltip(crate::ui::tip(
                    "Drag to resize the request and response panes",
                ))
                .child(
                    div()
                        .bg(p.c(p.border))
                        .when(vertical, |d| d.h(gpui::px(1.)).w_full())
                        .when(!vertical, |d| d.w(gpui::px(1.)).h_full()),
                )
                .child(
                    // A visible grip so the handle can be found.
                    div()
                        .absolute()
                        .rounded_full()
                        .bg(p.c(p.faint))
                        .when(vertical, |d| d.w(s(36.)).h(s(3.)))
                        .when(!vertical, |d| d.h(s(36.)).w(s(3.))),
                );
            div()
                .relative()
                .flex()
                .flex_1()
                .min_h_0()
                .when(vertical, |d| d.flex_col())
                .child(
                    canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                        .absolute()
                        .size_full(),
                )
                .child(
                    div()
                        .flex_none()
                        .min_h_0()
                        .min_w_0()
                        .when(vertical, |d| d.h(relative(ratio)).w_full())
                        .when(!vertical, |d| d.w(relative(ratio)).h_full())
                        .child(req),
                )
                .child(splitter)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .p(s(12.))
                        .pt(s(2.))
                        .child(resp),
                )
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(banner)
            .child(tabs)
            .children(disk)
            .child(body)
            .into_any_element()
    }
}

impl AppView {
    /// Restricted-mode banner with the "Trust this collection" button.
    fn render_trust_banner(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        self.ws.as_ref().filter(|w| w.trust.show_banner())?;
        let p = pal(cx);
        Some(
            div()
                .flex()
                .items_center()
                .flex_none()
                .gap(s(10.))
                .px(s(12.))
                .py(s(6.))
                .bg(p.c(p.warn).opacity(0.14))
                .border_b_1()
                .border_color(p.c(p.warn).opacity(0.5))
                .text_size(s(font::S))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(p.c(p.text))
                        .child(crate::trust::BANNER),
                )
                .child(
                    crate::qa::idiv("trust-btn")
                        .flex_none()
                        .px(s(10.))
                        .py(s(3.))
                        .rounded(s(radius::S))
                        .cursor_pointer()
                        .bg(p.c(p.accent))
                        .text_color(p.c(p.on_accent))
                        .font_weight(FontWeight::MEDIUM)
                        .hover(move |st| st.bg(p.c(p.accent_hi)))
                        .on_click(cx.listener(|this, _, _, cx| this.trust_workspace(cx)))
                        .child(crate::trust::TRUST_BUTTON),
                )
                .into_any_element(),
        )
    }

    /// The user clicked "Trust this collection".
    pub(crate) fn trust_workspace(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.as_mut() else { return };
        match ws.trust.trust_now() {
            Ok(()) => self.toast(
                "Project trusted: scripts and request settings are active",
                cx,
            ),
            Err(e) => self.toast_error(format!("Cannot trust this project: {e}"), cx),
        }
        self.sync_conns(false, cx);
        cx.notify();
    }

    /// "Trust this collection" from a Database window or tab: the same trust flow as the
    /// banner; on success the view may connect right away.
    pub(crate) fn trust_from_db(
        &mut self,
        view: gpui::Entity<crate::panels::database::DatabaseView>,
        cx: &mut Context<Self>,
    ) {
        self.trust_workspace(cx);
        if self
            .ws
            .as_ref()
            .is_some_and(|w| w.trust.level() == rigel_engine::Trust::Full)
        {
            view.update(cx, |v, cx| v.set_trusted(cx));
        }
    }
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.hook_startup(window);
        // Menu bar items are enabled only when their action has a handler on the focused
        // element's path. When focus is lost (a dialog or field that had it closed), nothing
        // is focused and macOS greys out every menu item; give focus back to the app view.
        // Not in a background window, which parks its text focus on purpose (no cursor blink).
        if window.is_window_active() && self.parked_focus.is_none() && window.focused(cx).is_none()
        {
            window.focus(&self.focus);
        }
        self.demo_open_tool(window, cx);
        self.demo_open_item(window, cx);
        self.demo_hooks(window, cx);
        self.demo_report(window, cx);
        self.demo_about(cx);
        if let Some(path) = self.pending_rename.clone()
            && self.rows.iter().any(|r| r.path == path)
        {
            self.pending_rename = None;
            self.start_rename(&path, window, cx);
        }
        let p = pal(cx);
        let titlebar = self.render_titlebar(window, cx).into_any_element();
        let status = self.render_statusbar(cx).into_any_element();

        let main = if self.ws.is_none() {
            self.render_welcome(cx)
        } else {
            let center = self.render_center(window, cx);
            let rail = self.render_rail(cx);
            let sidebar = self.sidebar_open.then(|| self.render_section(cx));
            let sidebar_handle = self.sidebar_open.then(|| {
                crate::qa::idiv("sidebar-handle")
                    .flex_none()
                    .w(s(5.))
                    .h_full()
                    .ml(s(-3.))
                    .cursor_col_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.drag = Some(DragKind::Sidebar);
                            cx.notify();
                        }),
                    )
            });
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(rail)
                .children(sidebar)
                .children(sidebar_handle)
                .child(center)
                .into_any_element()
        };

        let menu = self.render_menu(cx);
        let confirm = self.render_confirm(cx);
        let palette = self.render_palette(cx);
        let new_collection = self.render_new_collection(cx);
        let opening = self.render_opening(cx);
        let bulk_import = self.render_bulk_import(cx);
        let ws_export = self.render_export_dialog(cx);
        let assure = self.render_assure_dialog(cx);
        let cross_wizard = self.render_cross_wizard(cx);
        let project_settings = self.render_project_settings(cx);
        let hidden_folders = self.render_hidden_folders(cx);
        let var_complete = self.var_complete.clone();
        let env_overlays = self.render_env_overlays(cx);

        crate::qa::idiv("app-root")
            .key_context(APP_CTX)
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .relative()
            .bg(p.c(p.bg))
            .text_color(p.c(p.text))
            .font_family(".SystemUIFont")
            .text_size(s(font::M))
            .on_drop(
                cx.listener(|this, paths: &gpui::ExternalPaths, window, cx| {
                    this.import_dropped(paths.paths(), window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &Quit, _, cx| this.request_quit(cx)))
            .on_action(cx.listener(|this, _: &SaveAs, w, cx| this.start_save_as(w, cx)))
            .on_action(cx.listener(|this, _: &OpenFolder, w, cx| this.pick_folder(w, cx)))
            .on_action(
                cx.listener(|this, _: &NewCollection, w, cx| this.open_new_collection(w, cx)),
            )
            .on_action(cx.listener(|this, _: &NewProject, w, cx| this.open_new_project(w, cx)))
            .on_action(cx.listener(|this, _: &NewRequest, _w, cx| {
                let f = this.default_folder();
                this.show_type_picker(f, cx)
            }))
            .on_action(cx.listener(|this, _: &NewFolder, _, cx| {
                let f = this.default_folder();
                this.new_folder_in(&f, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseTab, w, cx| {
                let ix = this.active;
                this.close_tab(ix, false, w, cx)
            }))
            .on_action(cx.listener(|this, _: &Send, w, cx| this.send(w, cx)))
            .on_action(cx.listener(|this, _: &CancelRequest, _, cx| this.cancel(cx)))
            .on_action(cx.listener(|this, _: &GetOAuthToken, w, cx| this.get_oauth_token(w, cx)))
            .on_action(cx.listener(|this, _: &Save, w, cx| this.save(w, cx)))
            .on_action(cx.listener(|this, _: &SaveAll, w, cx| this.save_everything(w, cx)))
            .on_action(cx.listener(|this, _: &FocusUrl, w, cx| {
                if !this.focus_proto_target(w, cx) {
                    this.url_input.update(cx, |s, cx| s.focus(w, cx))
                }
            }))
            .on_action(cx.listener(|this, _: &FocusFilter, w, cx| {
                this.sidebar_open = true;
                this.nav.section = crate::rail::Section::Collections;
                this.filter.update(cx, |s, cx| s.focus(w, cx));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.sidebar_open = !this.sidebar_open;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ShowCollections, _, cx| {
                this.show_section(crate::rail::Section::Collections, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowEnvironments, _, cx| {
                this.show_section(crate::rail::Section::Environments, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowConnections, _, cx| {
                this.show_section(crate::rail::Section::Connections, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowHiddenFolders, _, cx| this.open_hidden_folders(cx)),
            )
            .on_action(cx.listener(|this, _: &ShowHistory, _, cx| {
                this.show_section(crate::rail::Section::History, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleSplit, _, cx| this.toggle_split(cx)))
            .on_action(cx.listener(|this, _: &NextTab, w, cx| this.step_tab(1, w, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, w, cx| this.step_tab(-1, w, cx)))
            .on_action(cx.listener(|this, _: &PinTab, _, cx| {
                let ix = this.active;
                this.toggle_pin(ix, cx)
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom_editor(1, cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom_editor(-1, cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.zoom_editor(0, cx)))
            .on_action(cx.listener(|this, _: &UiZoomIn, _, cx| this.zoom_ui(1, cx)))
            .on_action(cx.listener(|this, _: &UiZoomOut, _, cx| this.zoom_ui(-1, cx)))
            .on_action(cx.listener(|this, _: &OpenPalette, w, cx| this.open_palette(w, cx)))
            .on_action(cx.listener(|this, _: &FindInResponse, w, cx| this.find_in_response(w, cx)))
            .on_action(cx.listener(|this, _: &Escape, w, cx| this.escape(w, cx)))
            .on_action(|_: &ZoomWindow, w: &mut Window, _: &mut gpui::App| w.zoom_window())
            .on_action(|_: &ToggleFullScreen, w: &mut Window, _: &mut gpui::App| {
                w.toggle_fullscreen()
            })
            .on_action(cx.listener(|t, _: &ToggleRunner, w, cx| t.toggle_tool(Tool::Runner, w, cx)))
            .on_action(cx.listener(|t, _: &ToggleRuns, w, cx| t.toggle_tool(Tool::Runs, w, cx)))
            .on_action(cx.listener(|t, _: &ToggleLoad, w, cx| t.toggle_tool(Tool::Load, w, cx)))
            .on_action(
                cx.listener(|t, _: &ToggleHistory, w, cx| t.toggle_tool(Tool::History, w, cx)),
            )
            .on_action(
                cx.listener(|t, _: &ToggleConsole, w, cx| t.toggle_tool(Tool::Console, w, cx)),
            )
            .on_action(cx.listener(|t, _: &ToggleImport, w, cx| t.toggle_tool(Tool::Import, w, cx)))
            .on_action(cx.listener(|t, _: &ToggleExport, w, cx| t.toggle_tool(Tool::Export, w, cx)))
            .on_action(
                cx.listener(|t, _: &ToggleCodegen, w, cx| t.toggle_tool(Tool::Codegen, w, cx)),
            )
            .on_action(cx.listener(|t, _: &ToggleInbox, w, cx| t.toggle_tool(Tool::Inbox, w, cx)))
            .on_action(cx.listener(|t, _: &ToggleMock, w, cx| t.toggle_tool(Tool::Mock, w, cx)))
            .on_action(
                cx.listener(|t, _: &ToggleKubernetes, w, cx| {
                    t.toggle_tool(Tool::Kubernetes, w, cx)
                }),
            )
            .on_action(cx.listener(|t, _: &ToggleProxy, w, cx| t.toggle_tool(Tool::Proxy, w, cx)))
            .on_action(
                cx.listener(|t, _: &ToggleNetCheck, w, cx| t.toggle_tool(Tool::NetCheck, w, cx)),
            )
            .on_action(cx.listener(|t, _: &PreviewRequest, w, cx| t.open_preview(w, cx)))
            .on_action(cx.listener(|t, _: &ToggleNetLog, w, cx| t.toggle_tool(Tool::NetLog, w, cx)))
            .on_action(
                cx.listener(|t, _: &ToggleDatabase, w, cx| t.toggle_tool(Tool::Database, w, cx)),
            )
            .on_action(cx.listener(|t, _: &ToggleRealtime, w, cx| {
                t.new_scratch_kind(rigel_model::RequestKind::Websocket, None, w, cx)
            }))
            .on_action(cx.listener(|t, _: &ToggleGrpc, w, cx| {
                t.new_scratch_kind(rigel_model::RequestKind::Grpc, None, w, cx)
            }))
            .on_action(cx.listener(|t, _: &ToggleKafka, w, cx| {
                t.new_scratch_kind(rigel_model::RequestKind::Kafka, None, w, cx)
            }))
            .on_action(cx.listener(|t, _: &ToggleMessaging, w, cx| {
                t.new_scratch_kind(rigel_model::RequestKind::Message, None, w, cx)
            }))
            .on_action(cx.listener(|t, _: &ToggleSafety, w, cx| t.toggle_tool(Tool::Safety, w, cx)))
            .on_action(cx.listener(|t, _: &ToggleRequirements, w, cx| {
                t.toggle_tool(Tool::Requirements, w, cx)
            }))
            .on_action(
                cx.listener(|t, _: &ToggleExamples, w, cx| t.toggle_tool(Tool::Examples, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SaveExample, _, cx| this.save_response_as_example(cx)),
            )
            .on_action(
                cx.listener(|t, _: &OpenAppSettings, w, cx| {
                    t.toggle_tool(Tool::AppSettings, w, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &CopyAsCurl, _, cx| this.copy_active_as_curl(cx)))
            .on_action(cx.listener(|this, _: &ShowWelcome, _, cx| this.close_workspace(cx)))
            .on_action(cx.listener(|this, _: &ReportProblem, w, cx| {
                this.open_report(rigel_diag::issue::Kind::Bug, false, w, cx)
            }))
            .on_action(cx.listener(|this, _: &RequestFeature, w, cx| {
                this.open_report(rigel_diag::issue::Kind::Feature, false, w, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowAbout, _, cx| this.open_about(cx)))
            .on_action(cx.listener(|this, _: &ImportCurlFromClipboard, w, cx| {
                this.import_curl_clipboard(w, cx)
            }))
            .on_action(cx.listener(|this, _: &Tab1, w, cx| this.goto_tab(0, w, cx)))
            .on_action(cx.listener(|this, _: &Tab2, w, cx| this.goto_tab(1, w, cx)))
            .on_action(cx.listener(|this, _: &Tab3, w, cx| this.goto_tab(2, w, cx)))
            .on_action(cx.listener(|this, _: &Tab4, w, cx| this.goto_tab(3, w, cx)))
            .on_action(cx.listener(|this, _: &Tab5, w, cx| this.goto_tab(4, w, cx)))
            .on_action(cx.listener(|this, _: &Tab6, w, cx| this.goto_tab(5, w, cx)))
            .on_action(cx.listener(|this, _: &Tab7, w, cx| this.goto_tab(6, w, cx)))
            .on_action(cx.listener(|this, _: &Tab8, w, cx| this.goto_tab(7, w, cx)))
            .on_action(cx.listener(|this, _: &Tab9, w, cx| {
                // ⌘9 jumps to the last tab, as in browsers.
                let last = this.tabs.len().saturating_sub(1);
                this.goto_tab(last, w, cx)
            }))
            .on_mouse_move(
                cx.listener(|this, e: &MouseMoveEvent, _, cx| match this.drag {
                    Some(DragKind::Sidebar) => {
                        // The sidebar starts right of the rail.
                        this.settings.sidebar_w = (e.position.x.as_f32()
                            / crate::theme::ui_scale()
                            - crate::rail::RAIL_W)
                            .clamp(180.0, 560.0);
                        cx.notify();
                    }
                    Some(DragKind::Split) => {
                        let b = this.center_bounds.get();
                        let (pos, origin, len) = if this.settings.split_vertical {
                            (
                                e.position.y.as_f32(),
                                b.origin.y.as_f32(),
                                b.size.height.as_f32(),
                            )
                        } else {
                            (
                                e.position.x.as_f32(),
                                b.origin.x.as_f32(),
                                b.size.width.as_f32(),
                            )
                        };
                        if len > 50.0 {
                            this.settings.split_ratio = ((pos - origin) / len).clamp(0.2, 0.8);
                            cx.notify();
                        }
                    }
                    None => {}
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.drag.take().is_some() {
                        this.settings.sanitize();
                        this.save_settings();
                        cx.notify();
                    }
                }),
            )
            .child(titlebar)
            .child(main)
            .child(status)
            .children(menu)
            .children(confirm)
            .children(palette)
            .children(new_collection)
            .children(opening)
            .children(bulk_import)
            .children(ws_export)
            .children(assure)
            .children(cross_wizard)
            .children(project_settings)
            .children(hidden_folders)
            .children(self.render_git_drawer(cx))
            .children(self.render_cookie_drawer(cx))
            .children(self.render_compare_drawer(cx))
            .children(self.render_github_sheets(cx))
            .children(self.render_report(cx))
            .children(self.render_about(cx))
            .children(self.render_tool_window(window, cx))
            .children(env_overlays)
            .child(var_complete)
            .children(self.render_resize_edges(window))
            .children(self.toast.clone().map(|msg| {
                let p = crate::theme::pal(cx);
                let err = self.toast_err.is_some() || crate::ui::is_error_msg(&msg);
                let undo = self.hide_undo_link(cx);
                // An error's text can be selected (and copied in part).
                let body = err.then(|| {
                    crate::widgets::errors::selectable("toast-text", &msg, window, cx)
                        .into_any_element()
                });
                gpui_component::layer::deferred(
                    div()
                        .absolute()
                        .right(crate::theme::s(16.))
                        .bottom(crate::theme::s(38.))
                        .child(crate::ui::toast(&msg, err, self.toast_err, body, p).children(undo)),
                )
                .with_priority(90)
            }))
    }
}

impl AppView {
    /// Demo/screenshot runs only: `RIGEL_OPEN_TOOL=<runner|history|console|import|export|codegen>`
    /// sends the active request once (`RIGEL_SEND=1`) and opens that tool window
    /// when the first request tab is ready.
    fn demo_open_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use std::sync::atomic::{AtomicU8, Ordering};
        static STEP: AtomicU8 = AtomicU8::new(0);
        if !self.ephemeral || self.ws.is_none() {
            return;
        }
        let Ok(name) = std::env::var("RIGEL_OPEN_TOOL") else {
            return;
        };
        // Screenshot runs: `RIGEL_DEMO_ENV=<n>` selects environment `n` first.
        if let Some(ix) = std::env::var("RIGEL_DEMO_ENV")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            && self.ws.as_ref().is_some_and(|w| w.active_env.is_none())
        {
            self.set_env(Some(ix), cx);
        }
        if self.tabs.is_empty() {
            let first = self
                .rows
                .iter()
                .find(|r| matches!(r.kind, crate::app::RowKind::Req { .. }))
                .map(|r| r.path.clone());
            if let Some(path) = first {
                self.open_request(&path, window, cx);
            }
            // The window may be idle: poke it until the tab is open.
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(400))
                    .await;
                this.update(cx, |_, cx| cx.notify()).ok();
            })
            .detach();
            return;
        }
        if STEP.fetch_add(1, Ordering::Relaxed) != 0 {
            return;
        }
        // Screenshot runs: `RIGEL_DEMO_AUTH=<scheme label>` sets the auth scheme and
        // `RIGEL_DEMO_PANEL=<n>` opens that request panel (1 = Authorization).
        if let Ok(kind) = std::env::var("RIGEL_DEMO_AUTH")
            && let Some(k) = crate::panels::request::auth::form::KINDS
                .iter()
                .find(|k| k.label().eq_ignore_ascii_case(&kind))
            && let Some(live) = self.active_live()
        {
            let blank = k.blank();
            live.draft.update(cx, |d, _| d.request.auth = blank);
        }
        if let Some(ix) = std::env::var("RIGEL_DEMO_PANEL")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
        {
            self.set_panel(ix, window, cx);
        }
        if crate::panels::preview::demo_setup(self, &name, window, cx) {
            return;
        }
        if std::env::var("RIGEL_SEND").is_ok() {
            self.send(window, cx);
        }
        if name == "none" {
            return;
        }
        if name == "picker" {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(2500))
                    .await;
                this.update(cx, |this, cx| this.show_type_picker(String::new(), cx))
                    .ok();
            })
            .detach();
            return;
        }
        // `spec`, `spec-problems`, `spec-diff`, `spec-tests`, `spec-docs`, `spec-contract`.
        if let Some(rest) = name.strip_prefix("spec") {
            let tab = crate::panels::spec::Tab::from_name(rest.trim_start_matches('-'))
                .unwrap_or(crate::panels::spec::Tab::Editor);
            self.open_spec(tab, window, cx);
            // Demo state: a baseline for the diff, the spec as contract.
            if let (Some(view), Some(root)) = (
                self.tools.spec.clone(),
                self.ws.as_ref().map(|w| w.root.clone()),
            ) {
                cx.spawn(async move |_, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(1500))
                        .await;
                    cx.update(|cx| {
                        view.update(cx, |v, cx| match tab {
                            crate::panels::spec::Tab::Diff => {
                                v.set_base(root.join("openapi-1.0.yaml"), cx)
                            }
                            crate::panels::spec::Tab::Contract => v.use_as_contract(cx),
                            _ => {}
                        })
                    })
                    .ok();
                })
                .detach();
            }
            return;
        }
        let tool = match name.as_str() {
            "runner" => Tool::Runner,
            "runs" => Tool::Runs,
            "load" => Tool::Load,
            "history" => Tool::History,
            "agent-activity" => Tool::AgentActivity,
            "console" => Tool::Console,
            "import" => Tool::Import,
            "export" => Tool::Export,
            "inbox" => Tool::Inbox,
            "mock" => Tool::Mock,
            "proxy" => Tool::Proxy,
            "netcheck" => Tool::NetCheck,
            "netlog" => Tool::NetLog,
            "requirements" => Tool::Requirements,
            "preview" => Tool::Preview,
            "vcs" | "vcs-changes" => Tool::Vcs,
            "vcs-merge" | "vcs-prs" => {
                let tab = if name == "vcs-merge" {
                    crate::panels::vcs::Tab::Merge
                } else {
                    crate::panels::vcs::Tab::Pulls
                };
                self.open_vcs(tab, None, cx);
                // Screenshot runs: `RIGEL_DEMO_PR=<n>` opens that pull request.
                if let Some(n) = std::env::var("RIGEL_DEMO_PR")
                    .ok()
                    .and_then(|v| v.parse::<u64>().ok())
                {
                    let vcs = self.tools.vcs.clone();
                    cx.spawn(async move |_, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(2500))
                            .await;
                        vcs.update(cx, |v, cx| v.demo_open_pr(n, cx)).ok();
                    })
                    .detach();
                }
                return;
            }
            "examples" => Tool::Examples,
            "settings" => Tool::Settings,
            "app-settings" => Tool::AppSettings,
            "database" => Tool::Database,
            "connections" => Tool::ConnEdit,
            "realtime" => Tool::Realtime,
            "grpc" => Tool::Grpc,
            "kafka" => Tool::Kafka,
            "messaging" => Tool::Messaging,
            other => {
                if let Some(section) = crate::panels::safety::Section::from_name(other) {
                    self.open_safety(section, window, cx);
                    return;
                }
                Tool::Codegen
            }
        };
        // Open right away: a window hidden behind others stops drawing, so a
        // delayed open may never reach the screen in a screenshot run.
        self.toggle_tool(tool, window, cx);
        crate::panels::traffic::demo::seed(tool, window, self, cx);
    }
}

impl AppView {
    /// Demo/screenshot runs only. `RIGEL_DEMO_TABS=n` opens `n` tabs (requests,
    /// then scratch tabs); `RIGEL_DEMO_ACTION=rename|delete-confirm|settings`
    /// puts the UI into that state once the collection has loaded.
    fn demo_hooks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use std::sync::atomic::{AtomicBool, Ordering};
        static DONE: AtomicBool = AtomicBool::new(false);
        if !self.ephemeral || self.ws.is_none() || self.rows.is_empty() {
            return;
        }
        let tabs = std::env::var("RIGEL_DEMO_TABS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok());
        let action = std::env::var("RIGEL_DEMO_ACTION").ok();
        let body_demo = std::env::var("RIGEL_DEMO_BODY").ok();
        if (tabs.is_none() && action.is_none() && body_demo.is_none())
            || DONE.swap(true, Ordering::Relaxed)
        {
            return;
        }
        let reqs: Vec<String> = self
            .rows
            .iter()
            .filter(|r| matches!(r.kind, crate::app::RowKind::Req { .. }))
            .map(|r| r.path.to_string())
            .collect();
        if let Some(n) = tabs {
            for i in 0..n {
                match reqs.get(i) {
                    Some(path) => self.open_request(path, window, cx),
                    None => self.new_scratch(window, cx),
                }
            }
        }
        let first = reqs.first().cloned();
        if let (Some(kind), Some(path)) = (body_demo.as_deref(), first.as_deref()) {
            self.open_request(path, window, cx);
            self.demo_body(kind, window, cx);
        }
        match (action.as_deref(), first) {
            (Some("rename"), Some(path)) => self.start_rename(&path, window, cx),
            (Some("delete-confirm"), Some(path)) => self.ask_delete(&path, false, cx),
            (Some("settings"), _) => self.toggle_tool(Tool::Settings, window, cx),
            (Some("context-menu"), Some(path)) => {
                self.menu = Some(crate::app::CtxMenu {
                    pos: gpui::point(gpui::px(120.), gpui::px(150.)),
                    target: crate::app::MenuTarget::Row {
                        path,
                        is_folder: false,
                    },
                });
            }
            _ => {}
        }
        cx.notify();
    }
}

impl AppView {
    /// `RIGEL_DEMO_BODY=formdata|urlencoded|raw|binary`: fill the active
    /// request with a sample body of that kind and show the Body panel.
    fn demo_body(&mut self, kind: &str, window: &mut Window, cx: &mut Context<Self>) {
        use rigel_model::{Body, KeyValue, MultipartPart};
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            return;
        };
        let files = root.join("files");
        let _ = std::fs::create_dir_all(&files);
        let _ = std::fs::write(files.join("avatar.png"), vec![0u8; 24 * 1024]);
        let _ = std::fs::write(files.join("report.pdf"), vec![0u8; 3 * 1024 * 1024]);
        let _ = std::fs::write(files.join("notes.txt"), b"hello");
        let body = match kind {
            "urlencoded" => Body::FormUrlencoded {
                fields: vec![
                    KeyValue::new("q", "rust & gpui"),
                    KeyValue::new("redirect", "https://example.com/a?b=c"),
                    KeyValue::new("plain", "value"),
                ],
            },
            "raw" => Body::Raw {
                text: "id,name\n1,Ada\n2,Grace\n".into(),
                content_type: Some("text/csv".into()),
            },
            "binary" => Body::Binary {
                path: "files/report.pdf".into(),
                content_type: Some("application/pdf".into()),
            },
            _ => {
                let mut meta = MultipartPart::text("metadata", "{\"user\": \"ada\"}");
                meta.content_type = Some("application/json".into());
                meta.description = Some("Sent as JSON".into());
                let mut docs = MultipartPart::file("documents", "files/report.pdf");
                docs.more_files = vec!["files/avatar.png".into(), "files/missing.bin".into()];
                let mut avatar = MultipartPart::file("avatar", "files/avatar.png");
                avatar.file_name = Some("me.png".into());
                avatar.content_type = Some("image/png".into());
                let mut off = MultipartPart::text("debug", "1");
                off.enabled = false;
                Body::Multipart {
                    parts: vec![
                        MultipartPart::text("title", "Quarterly report"),
                        meta,
                        docs,
                        avatar,
                        off,
                    ],
                }
            }
        };
        if let Some(live) = self.tabs.get(self.active).and_then(|t| t.live.as_ref()) {
            live.draft.update(cx, |d, _| d.request.body = body);
        }
        self.set_panel(3, window, cx);
    }
}
