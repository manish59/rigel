//! A saved realtime item (`kind = "websocket" | "socketio" | "sse" | "graphql-ws"`) in the screen.

use gpui::{App, Context, Window};
use rigel_model::Request;

use super::RealtimeView;
use super::model::Form;
use crate::panels::protocols::bind;

impl RealtimeView {
    /// Fill the screen from a saved item.
    pub fn load_request(&mut self, req: &Request, window: &mut Window, cx: &mut Context<Self>) {
        let conn = bind::conn_from_request(req);
        self.apply_connection(&conn, window, cx);
    }

    /// The saved item the screen currently describes (on top of `base`).
    pub fn to_request(&self, base: &Request, cx: &App) -> Request {
        let f: Form = self.snapshot(cx);
        let conn = f.to_connection(&base.name, &self.saved);
        bind::request_from_conn(base, &conn)
    }

    /// The compose editor (a multi-line editor, never a single-line input).
    pub fn payload_editor(&self) -> &gpui::Entity<crate::widgets::editor::CodeEditor> {
        &self.body
    }

    /// Current payload editor height (0: default).
    pub fn payload_height(&self) -> f32 {
        self.payload_h
    }
}
