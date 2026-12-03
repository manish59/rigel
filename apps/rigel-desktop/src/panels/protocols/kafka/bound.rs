//! A saved Kafka item in the screen.

use gpui::{App, Context, Window};
use rigel_model::Request;

use super::KafkaView;
use crate::panels::protocols::{bind, form};

impl KafkaView {
    /// Fill the screen from a saved item.
    pub fn load_request(&mut self, req: &Request, window: &mut Window, cx: &mut Context<Self>) {
        let k = req.kafka.clone().unwrap_or_default();
        form::set_text(&self.topic, &k.topic, window, cx);
        form::set_text(&self.p_key, &k.key, window, cx);
        form::set_text(
            &self.p_headers,
            &bind::lines_from_headers(&k.headers).replace('\n', "; "),
            window,
            cx,
        );
        let lang = form::language_for(&k.value);
        self.p_value.update(cx, |e, cx| {
            e.set_language(lang, cx);
            e.set_text(&k.value, cx);
        });
        cx.notify();
    }

    /// The saved item the screen currently describes (on top of `base`).
    pub fn to_request(&self, base: &Request, cx: &App) -> Request {
        let mut k = base.kafka.clone().unwrap_or_default();
        k.topic = form::text(&self.topic, cx).trim().to_owned();
        k.key = form::text(&self.p_key, cx);
        k.value = self.p_value.read(cx).text();
        k.headers = form::text(&self.p_headers, cx)
            .split(';')
            .flat_map(|part| bind::headers_from_lines(part.trim()))
            .collect();
        let mut r = base.clone();
        r.kafka = Some(k);
        r
    }

    /// The value editor (a multi-line editor, never a single-line input).
    pub fn payload_editor(&self) -> &gpui::Entity<crate::widgets::editor::CodeEditor> {
        &self.p_value
    }

    /// Current payload editor height (0: default).
    pub fn payload_height(&self) -> f32 {
        self.payload_h
    }
}
