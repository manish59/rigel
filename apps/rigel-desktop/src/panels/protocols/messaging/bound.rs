//! A saved message item (`kind = "message"`) in the screen.

use gpui::{App, Context, Window};
use rigel_model::Request;

use super::MessagingView;
use crate::panels::protocols::{bind, form};

impl MessagingView {
    /// Fill the screen from a saved item.
    pub fn load_request(&mut self, req: &Request, window: &mut Window, cx: &mut Context<Self>) {
        self.blocked = None;
        let m = req.message.clone().unwrap_or_default();
        let target = m.source.split_once(':').map_or("", |(_, t)| t);
        match bind::source_for_item(&req.name, &m.source) {
            Ok(Some(src)) => self.set_source(src, window, cx),
            Ok(None) => {}
            Err(e) => {
                self.blocked = Some(e.clone());
                self.status = Some(e);
            }
        }
        let named = Some(m.connection_name().to_owned()).filter(|n| !n.is_empty());
        self.conn.update(cx, |c, cx| c.select(named, cx));
        form::set_text(&self.addr, &m.address, window, cx);
        form::set_text(&self.user, &m.user, window, cx);
        form::set_text(&self.secret, &m.secret, window, cx);
        form::set_text(&self.extra, &m.extra, window, cx);
        self.tls = m.tls;
        self.insecure = m.insecure;
        self.insecure_from_file = m.insecure;
        form::set_text(&self.target, target, window, cx);
        // Wait / Subscribe listens where the item publishes by default.
        form::set_text(&self.sub, target, window, cx);
        let p = m.publish.unwrap_or_default();
        self.set_payload(&p.value, window, cx);
        self.format = format_ix(&p.format, &p.value);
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
        m.connection = self.conn.read(cx).selected().unwrap_or_default().to_owned();
        if !m.connection.is_empty() {
            // `connection` names it; an older `profile` naming the same file is redundant.
            if m.profile == m.connection {
                m.profile.clear();
            }
        }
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
            p.format = format_to_save(&p.format, self.format, &p.value);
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

/// Saved names of the Format choices, in `FORMATS` order.
const FORMAT_KEYS: [&str; 3] = ["text", "json", "base64"];

/// The Format choice for a saved item: the stored one, else detected from the payload.
pub(crate) fn format_ix(stored: &str, value: &str) -> usize {
    FORMAT_KEYS
        .iter()
        .position(|k| k.eq_ignore_ascii_case(stored.trim()))
        .unwrap_or_else(|| detect_ix(value))
}

fn detect_ix(value: &str) -> usize {
    match form::language_for(value) {
        rigel_app_core::editor::Language::Json => 1,
        _ => 0,
    }
}

/// The format to write: kept once stored, and written when the choice differs from
/// what detection would give, so an untouched older item stays unchanged.
pub(crate) fn format_to_save(stored: &str, ix: usize, value: &str) -> String {
    let key = FORMAT_KEYS.get(ix).copied().unwrap_or("text");
    if !stored.trim().is_empty() || ix != detect_ix(value) {
        key.to_owned()
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_detects_json_when_none_is_stored() {
        assert_eq!(format_ix("", "{\"a\":1}"), 1);
        assert_eq!(format_ix("", "  [1,2]"), 1);
        assert_eq!(format_ix("", "hello"), 0);
        assert_eq!(format_ix("base64", "{\"a\":1}"), 2);
        assert_eq!(format_ix("TEXT", "{}"), 0);
        assert_eq!(format_ix("bogus", "{}"), 1);
    }

    #[test]
    fn format_is_saved_only_when_chosen() {
        // Untouched old item: detection already gives the same answer.
        assert_eq!(format_to_save("", 1, "{}"), "");
        assert_eq!(format_to_save("", 0, "hi"), "");
        // A choice that differs from detection is written.
        assert_eq!(format_to_save("", 0, "{}"), "text");
        assert_eq!(format_to_save("", 2, "aGk="), "base64");
        // Once stored, it stays stored.
        assert_eq!(format_to_save("json", 1, "{}"), "json");
        // Saving then loading gives the same choice back.
        for (ix, v) in [(0, "{}"), (1, "{}"), (2, "aGk="), (0, "x")] {
            assert_eq!(format_ix(&format_to_save("", ix, v), v), ix);
        }
    }
}
