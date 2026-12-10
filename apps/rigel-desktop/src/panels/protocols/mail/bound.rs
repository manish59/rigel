//! A saved Email item in the screen.

use gpui::{App, Context, Window};
use rigel_model::Request;

use super::{MailView, headers_to_text};
use crate::panels::protocols::form;
use rigel_app_core::editor::Language;

impl MailView {
    /// Fill the screen from a saved item.
    pub fn load_request(&mut self, req: &Request, window: &mut Window, cx: &mut Context<Self>) {
        let m = req.mail.clone().unwrap_or_default();
        form::set_text(&self.connection, &m.connection, window, cx);
        form::set_text(&self.from, &m.from, window, cx);
        form::set_text(&self.to, &m.to.join(", "), window, cx);
        form::set_text(&self.cc, &m.cc.join(", "), window, cx);
        form::set_text(&self.bcc, &m.bcc.join(", "), window, cx);
        form::set_text(&self.subject, &m.subject, window, cx);
        form::set_text(&self.headers, &headers_to_text(&m.headers), window, cx);
        form::set_text(&self.attachments, &m.attachments.join("\n"), window, cx);
        self.html = m.html;
        let lang = if m.html {
            Language::Html
        } else {
            Language::Text
        };
        self.body.update(cx, |e, cx| {
            e.set_language(lang, cx);
            e.set_text(&m.body, cx);
        });
        cx.notify();
    }

    /// The saved item the screen currently describes (on top of `base`).
    pub fn to_request(&self, base: &Request, cx: &App) -> Request {
        let mut r = base.clone();
        r.mail = Some(self.spec(cx));
        r
    }
}
