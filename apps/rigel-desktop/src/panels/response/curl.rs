//! "Copy as cURL": render the active request (variables resolved, inherited
//! auth applied) as a `curl` command and put it on the clipboard.

use gpui::{ClipboardItem, Context};
use rigel_codegen::Indent;

use crate::app::AppView;
use crate::exec::{self, runtime};
use crate::panels::codegen::logic;

impl AppView {
    /// Copy the active request as a cURL command (generated off the UI thread).
    pub fn copy_active_as_curl(&mut self, cx: &mut Context<Self>) {
        let (Some(live), Some(ws)) = (self.active_live(), self.ws.as_ref()) else {
            return;
        };
        let request = live.draft.read(cx).request.clone();
        let src = self.tabs.get(self.active).and_then(|t| t.src.clone());
        let root = ws.root.clone();
        let mut vars = self.scopes();
        let job = runtime().spawn(async move {
            let r2 = root.clone();
            let ctx = tokio::task::spawn_blocking(move || exec::read_context(&r2, src.as_deref()))
                .await
                .map_err(|e| e.to_string())?;
            for v in ctx.variables.iter().filter(|v| v.enabled) {
                vars.collection
                    .entry(v.key.clone())
                    .or_insert_with(|| v.value.clone());
            }
            logic::snippet(
                &request,
                &ctx.auth,
                &vars,
                &root,
                logic::default_target(),
                &logic::options(Indent::Spaces(2)),
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| match res {
                Ok(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    this.toast("Copied as cURL", cx);
                }
                Err(e) => this.toast(format!("Copy as cURL failed: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }
}
