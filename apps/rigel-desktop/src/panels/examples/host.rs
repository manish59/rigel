//! `AppView` glue: the "Save response as example" command.

use gpui::Context;

use super::logic;
use crate::app::AppView;

impl AppView {
    /// Save the active tab's last response as an example on its request
    /// (kept in the draft; Save writes it to the request's file).
    pub fn save_response_as_example(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.active_live() else {
            self.toast("Open a request first", cx);
            return;
        };
        let Some(resp) = live.resp.read(cx).response() else {
            self.toast("Send the request first, then save its response", cx);
            return;
        };
        let draft = live.draft.clone();
        let saved = draft.update(cx, |d, cx| {
            let name = logic::unique_name(&d.request.examples, resp.status);
            let ex = logic::example_from_response(&d.request, &resp, name.clone());
            d.request.examples.push(ex);
            d.dirty = true;
            cx.emit(crate::model::DraftEvent::Edited);
            cx.notify();
            name
        });
        self.toast(format!("Saved example \"{saved}\" (Save to keep it)"), cx);
    }
}
