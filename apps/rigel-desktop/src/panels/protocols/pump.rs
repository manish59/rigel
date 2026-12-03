//! Moves events from a background session into a view in small batches, so a
//! fast stream never makes the UI redraw per message.

use std::time::Duration;

use gpui::{Context, WeakEntity};
use tokio::sync::mpsc::UnboundedReceiver;

/// Batch window between UI updates.
const WINDOW: Duration = Duration::from_millis(30);
/// Most events handed to the view at once.
const BATCH: usize = 1000;

/// Forward `rx` into `apply` until the channel closes, the view is gone, or
/// `apply` returns false (a stale session). The receiver must carry a
/// `Send` payload; batching happens on the foreground executor.
pub fn pump<V: 'static, T: Send + 'static>(
    cx: &mut Context<V>,
    mut rx: UnboundedReceiver<T>,
    apply: fn(&mut V, Vec<T>, &mut Context<V>) -> bool,
) {
    cx.spawn(async move |this: WeakEntity<V>, cx| {
        while let Some(first) = rx.recv().await {
            let mut batch = vec![first];
            while batch.len() < BATCH {
                match rx.try_recv() {
                    Ok(e) => batch.push(e),
                    Err(_) => break,
                }
            }
            match this.update(cx, |v, cx| apply(v, batch, cx)) {
                Ok(true) => {}
                _ => break,
            }
            cx.background_executor().timer(WINDOW).await;
        }
    })
    .detach();
}
