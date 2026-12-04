//! A saved Kafka item in the screen.

use gpui::{App, Context, Window};
use rigel_model::Request;

use super::KafkaView;
use super::model::Sasl;
use crate::panels::protocols::{bind, form};

impl KafkaView {
    /// Fill the screen from a saved item.
    pub fn load_request(&mut self, req: &Request, window: &mut Window, cx: &mut Context<Self>) {
        let k = req.kafka.clone().unwrap_or_default();
        // A named connection, unless the item carries its own brokers.
        let named =
            Some(k.connection_name().to_owned()).filter(|n| !n.is_empty() && k.brokers.is_empty());
        self.conn.update(cx, |c, cx| c.select(named, cx));
        form::set_text(&self.brokers, &k.brokers, window, cx);
        self.client_id = k.client_id.clone();
        self.sasl = Sasl::ALL
            .iter()
            .position(|m| *m == Sasl::from_key(&k.sasl_mechanism))
            .unwrap_or(0);
        form::set_text(&self.username, &k.sasl_username, window, cx);
        form::set_text(&self.secret, &k.sasl_password, window, cx);
        self.tls = k.tls;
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
        k.connection = self.conn.read(cx).selected().unwrap_or_default().to_owned();
        if !k.connection.is_empty() && k.profile == k.connection {
            k.profile.clear();
        }
        k.brokers = form::text(&self.brokers, cx).trim().to_owned();
        k.client_id = self.client_id.clone();
        k.sasl_mechanism = Sasl::ALL[self.sasl].key().to_owned();
        k.sasl_username = form::text(&self.username, cx).trim().to_owned();
        k.sasl_password = form::text(&self.secret, cx);
        k.tls = self.tls;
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
