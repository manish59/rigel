//! A saved message item (`kind = "message"`) in the screen.

use gpui::{App, Context, Window};
use rigel_model::Request;

use super::MessagingView;
use crate::panels::protocols::{bind, form};

impl MessagingView {
    /// Fill the screen from a saved item.
    pub fn load_request(&mut self, req: &Request, window: &mut Window, cx: &mut Context<Self>) {
        let m = req.message.clone().unwrap_or_default();
        let (scheme, target) = m.source.split_once(':').unwrap_or((m.source.as_str(), ""));
        if let Some(src) = bind::source_of(scheme) {
            self.set_source(src, window, cx);
        }
        form::set_text(&self.addr, &m.address, window, cx);
        form::set_text(&self.user, &m.user, window, cx);
        form::set_text(&self.secret, &m.secret, window, cx);
        form::set_text(&self.extra, &m.extra, window, cx);
        self.tls = m.tls;
        self.insecure = m.insecure;
        form::set_text(&self.target, target, window, cx);
        // Wait / Subscribe listens where the item publishes by default.
        form::set_text(&self.sub, target, window, cx);
        let p = m.publish.unwrap_or_default();
        self.set_payload(&p.value, window, cx);
        form::set_text(
            &self.headers,
            &bind::lines_from_headers(&p.headers),
            window,
            cx,
        );
        cx.notify();
    }

    /// The saved item the screen currently describes (on top of `base`).
    pub fn to_request(&self, base: &Request, cx: &App) -> Request {
        let mut m = base.message.clone().unwrap_or_default();
        m.source = format!(
            "{}:{}",
            bind::scheme(self.source),
            form::text(&self.target, cx).trim()
        );
        m.address = form::text(&self.addr, cx).trim().to_owned();
        m.user = form::text(&self.user, cx).trim().to_owned();
        m.secret = form::text(&self.secret, cx);
        m.extra = form::text(&self.extra, cx).trim().to_owned();
        m.tls = self.tls;
        m.insecure = self.insecure;
        // A wait-only item keeps waiting; anything else publishes the payload.
        if !(m.publish.is_none() && m.wait.is_some()) {
            let mut p = m.publish.take().unwrap_or_default();
            p.value = self.payload.read(cx).text();
            p.headers = bind::headers_from_lines(&form::text(&self.headers, cx));
            m.publish = Some(p);
        }
        let mut r = base.clone();
        r.message = Some(m);
        r
    }

    /// The payload editor (a multi-line editor, never a single-line input).
    pub fn payload_editor(&self) -> &gpui::Entity<crate::widgets::editor::CodeEditor> {
        &self.payload
    }

    /// Current payload editor height (0: default).
    pub fn payload_height(&self) -> f32 {
        self.payload_h
    }
}
