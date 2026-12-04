//! A saved gRPC item in the screen.

use gpui::{App, Context, Window};
use rigel_model::Request;

use super::GrpcView;
use super::model::{SchemaSource, Security};
use crate::panels::protocols::{bind, form};

impl GrpcView {
    /// Fill the screen from a saved item.
    pub fn load_request(&mut self, req: &Request, window: &mut Window, cx: &mut Context<Self>) {
        let g = req.grpc.clone().unwrap_or_default();
        self.auth = req.auth.clone();
        form::set_text(&self.addr, &g.target, window, cx);
        self.security = if g.insecure {
            Security::TlsInsecure
        } else if g.tls {
            Security::Tls
        } else {
            Security::Plaintext
        };
        self.insecure_from_file = g.insecure;
        match &g.proto {
            Some(p) => {
                self.source = SchemaSource::Proto;
                form::set_text(&self.protos, p, window, cx);
            }
            None => self.source = SchemaSource::Reflection,
        }
        form::set_text(
            &self.metadata,
            &bind::lines_from_headers(&g.metadata),
            window,
            cx,
        );
        let secs = if g.timeout_ms == 0 {
            String::new()
        } else {
            (g.timeout_ms as f64 / 1000.0).to_string()
        };
        form::set_text(&self.timeout, &secs, window, cx);
        self.request.update(cx, |e, cx| e.set_text(&g.message, cx));
        self.want = match (g.service.is_empty(), g.method.is_empty()) {
            (_, true) => None,
            (true, false) => Some(g.method.clone()),
            (false, false) => Some(format!("{}/{}", g.service, g.method)),
        };
        self.items.clear();
        self.selected = None;
        self.loaded = None;
        cx.notify();
    }

    /// The saved item the screen currently describes (on top of `base`).
    pub fn to_request(&self, base: &Request, cx: &App) -> Request {
        let mut g = base.grpc.clone().unwrap_or_default();
        g.target = form::text(&self.addr, cx).trim().to_owned();
        g.tls = self.security != Security::Plaintext;
        g.insecure = self.security == Security::TlsInsecure;
        g.reflection = self.source == SchemaSource::Reflection;
        g.proto = if self.source == SchemaSource::Proto {
            form::text(&self.protos, cx)
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        g.metadata = bind::headers_from_lines(&form::text(&self.metadata, cx));
        g.message = self.request.read(cx).text();
        g.timeout_ms = form::text(&self.timeout, cx)
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && *s > 0.0)
            .map_or(0, |s| (s * 1000.0) as u64);
        if let Some(item) = self.selected.and_then(|ix| self.items.get(ix)) {
            g.service = item.service.clone();
            g.method = item.name.clone();
        }
        let mut r = base.clone();
        r.grpc = Some(g);
        r
    }

    /// The request editor (a multi-line editor, never a single-line input).
    pub fn payload_editor(&self) -> &gpui::Entity<crate::widgets::editor::CodeEditor> {
        &self.request
    }

    /// Current payload editor height (0: default).
    pub fn payload_height(&self) -> f32 {
        self.payload_h
    }
}
