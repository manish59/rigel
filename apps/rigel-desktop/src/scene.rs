//! `--scene=<name>`: drive the app into a known state for screenshots
//! (`welcome`, `welcome-new` (the New collection dialog), `welcome-created` (a
//! new empty collection, written under the temp directory), `welcome-scratch`
//! (Just start), `request`,
//! `palette`). Not used in normal runs.

use std::time::Duration;

use gpui::{AsyncWindowContext, WeakEntity};

use crate::app::AppView;
use crate::exec::runtime;

async fn sleep(ms: u64) {
    let _ = runtime()
        .spawn(async move { tokio::time::sleep(Duration::from_millis(ms)).await })
        .await;
}

/// Run a scene.
pub async fn run(view: WeakEntity<AppView>, scene: String, cx: &mut AsyncWindowContext) {
    if scene == "welcome" {
        return;
    }
    if scene == "welcome-scratch" {
        sleep(300).await;
        let _ = view.update_in(cx, |this, window, cx| this.just_start(window, cx));
        return;
    }
    if let Some(step) = scene.strip_prefix("welcome-") {
        sleep(300).await;
        let parent = std::env::temp_dir().join(format!("rigel-scene-{}", std::process::id()));
        let _ = view.update_in(cx, |this, window, cx| {
            this.open_new_collection(window, cx);
            if let Some(d) = this.welcome.new_collection.as_mut() {
                d.parent = parent;
            }
            if step == "created" {
                this.create_new_collection(window, cx);
            }
        });
        return;
    }
    loop {
        let ready = view.update(cx, |this, _| this.ws.is_some()).unwrap_or(true);
        if ready {
            break;
        }
        sleep(30).await;
    }
    let _ = view.update_in(cx, |this, window, cx| {
        this.set_env(Some(0), cx);
        this.open_request("users/list-users.req.toml", window, cx);
        this.open_request("users/create-user.req.toml", window, cx);
        this.open_request("users/list-users.req.toml", window, cx);
        this.send(window, cx);
    });
    sleep(1200).await;
    if scene == "palette" {
        let _ = view.update_in(cx, |this, window, cx| this.open_palette(window, cx));
    }
}
