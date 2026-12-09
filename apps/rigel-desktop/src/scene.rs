//! `--scene=<name>`: drive the app into a known state for screenshots
//! (`welcome`, `welcome-new` (the New collection dialog), `welcome-created` (a
//! new empty collection, written under the temp directory), `welcome-scratch`
//! (Just start), `request`,
//! `palette`, `rail-<section>` (the navigation rail), `connections-list` / `connections-signin` / `connections-form` (named messaging
//! connections on a message item), `conn-window` (the Connections window after Test all)).
//! Not used in normal runs.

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
    if let Some(step) = scene.strip_prefix("coll-tabs") {
        coll_tabs(&view, step, cx).await;
        return;
    }
    if scene == "conn-window" {
        conn_window(&view, cx).await;
        return;
    }
    if let Some(step) = scene.strip_prefix("connections-") {
        connections(&view, step, cx).await;
        return;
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
    if let Some(field) = scene.strip_prefix("autocomplete-") {
        autocomplete(&view, field, cx).await;
    }
    if let Some(step) = scene.strip_prefix("rail-") {
        rail(&view, step, cx).await;
    }
}

/// `rail-<collections|environments|connections|history|more|collapsed|project-menu>`:
/// the navigation rail (ADR 0032) on that section, the More menu open, the sidebar
/// collapsed, or the title bar's project menu open.
async fn rail(view: &WeakEntity<AppView>, step: &str, cx: &mut AsyncWindowContext) {
    use crate::rail::Section;
    let _ = view.update_in(cx, |this, _, cx| {
        match step {
            "environments" => this.show_section(Section::Environments, cx),
            "connections" => this.show_section(Section::Connections, cx),
            "history" => this.show_section(Section::History, cx),
            "more" => this.nav.more_open = true,
            "collapsed" => this.sidebar_open = false,
            "project-menu" => this.colls.menu_open = true,
            _ => this.show_section(Section::Collections, cx),
        }
        cx.notify();
    });
}

/// `autocomplete-<url|header|body|dynamic>`: the `{{` popup in that field.
/// Named messaging connections on the demo's Redis item: the filtered list, the sign-in
/// prompt, or the New connection form (filled, not saved; nothing touches the keychain).
/// `coll-tabs` / `coll-tabs-menu`: several open collections. Opens the folders listed in
/// `RIGEL_SCENE_COLLS` (platform path list) after the demo collection, then shows the demo
/// again; `-menu` opens the title bar's project menu (ADR 0032).
async fn coll_tabs(view: &WeakEntity<AppView>, step: &str, cx: &mut AsyncWindowContext) {
    let dirs: Vec<std::path::PathBuf> = std::env::var_os("RIGEL_SCENE_COLLS")
        .map(|v| {
            std::env::split_paths(&v)
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default();
    for d in dirs {
        let _ = view.update_in(cx, |this, window, cx| this.open_workspace(d, window, cx));
        loop {
            sleep(60).await;
            let busy = view
                .update(cx, |this, _| this.opening.is_some())
                .unwrap_or(false);
            if !busy {
                break;
            }
        }
    }
    let _ = view.update_in(cx, |this, window, cx| {
        this.switch_collection(0, window, cx);
    });
    sleep(500).await;
    let _ = view.update_in(cx, |this, window, cx| {
        this.open_request("users/list-users.req.toml", window, cx);
        if step == "-menu" {
            this.colls.menu_open = true;
            cx.notify();
        }
    });
}

/// The Connections window: the demo collection (SQLite, a database on a closed port, a Redis
/// waiting for sign-in) and a second, untrusted collection under the temp directory; Test all
/// pressed. Everything is local; nothing touches the keychain.
async fn conn_window(view: &WeakEntity<AppView>, cx: &mut AsyncWindowContext) {
    let Ok(Some(root)) = view.update(cx, |this, _| this.ws.as_ref().map(|w| w.root.clone())) else {
        return;
    };
    let write = |dir: &std::path::Path, rel: &str, text: &str| {
        let p = dir.join(rel);
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, text);
    };
    write(
        &root,
        "connections/databases/orders.toml",
        "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = 9\ndatabase = \"orders\"\nuser = \"app\"\n",
    );
    write(
        &root,
        "connections/messaging/session-redis.toml",
        "kind = \"redis\"\nenvironments = [\"local\"]\nurl = \"redis://127.0.0.1:6379\"\npassword_var = \"SESSION_REDIS_PASSWORD\"\n",
    );
    let other = std::env::temp_dir()
        .join(format!("rigel-scene-{}", std::process::id()))
        .join("billing");
    write(&other, "rigel.toml", "name = \"Billing API\"\n");
    write(&other, "rigel-project.toml", "name = \"Billing API\"\n");
    write(
        &other,
        "connections/databases/ledger.toml",
        "kind = \"mysql\"\nhost = \"ledger.internal\"\ndatabase = \"ledger\"\nuser_var = \"LEDGER_USER\"\npassword_var = \"LEDGER_PASSWORD\"\nenvironments = [\"staging\"]\n",
    );
    write(
        &other,
        "connections/storage/invoices.toml",
        "kind = \"minio\"\nendpoint = \"http://127.0.0.1:9000\"\nregion = \"us-east-1\"\n",
    );
    let _ = view.update_in(cx, |this, window, cx| {
        this.set_env(Some(0), cx);
        this.settings.recent = vec![other];
        this.toggle_tool(crate::panels::host::Tool::Connections, window, cx);
    });
    sleep(600).await;
    let _ = view.update(cx, |this, cx| {
        this.tools.conns.update(cx, |w, cx| w.test_all(cx));
    });
}

async fn connections(view: &WeakEntity<AppView>, step: &str, cx: &mut AsyncWindowContext) {
    use crate::panels::protocols::connections::Draft;
    use crate::panels::protocols::tab::ProtoView;
    let Ok(Some(root)) = view.update(cx, |this, _| this.ws.as_ref().map(|w| w.root.clone())) else {
        return;
    };
    let files = [
        (
            "session-redis",
            "kind = \"redis\"\nenvironments = [\"local\"]\nurl = \"redis://127.0.0.1:6379\"\n",
        ),
        (
            "session-redis-auth",
            "kind = \"redis\"\nenvironments = [\"local\"]\nurl = \"redis://app@cache.internal:6379\"\npassword_var = \"SESSION_REDIS_AUTH_PASSWORD\"\n",
        ),
        (
            "session-redis-staging",
            "kind = \"redis\"\nenvironments = [\"staging\"]\nurl = \"rediss://cache.staging.example:6380\"\npassword_var = \"SESSION_REDIS_STAGING_PASSWORD\"\n",
        ),
        (
            "orders-rabbit",
            "kind = \"amqp\"\nurl = \"amqp://app@127.0.0.1:5672\"\npassword_var = \"ORDERS_RABBIT_PASSWORD\"\n",
        ),
    ];
    let dir = crate::project_ui::conns(&root).join("connections/messaging");
    let _ = std::fs::create_dir_all(&dir);
    for (name, text) in files {
        let _ = std::fs::write(dir.join(format!("{name}.toml")), text);
    }
    let Some(req) = find_file(&root, "session-cache.req.toml") else {
        return;
    };
    let rel = req
        .strip_prefix(&root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let _ = view.update_in(cx, |this, window, cx| {
        this.set_env(Some(0), cx);
        this.open_request(&rel, window, cx);
    });
    sleep(400).await;
    let step = step.to_owned();
    let _ = view.update_in(cx, |this, window, cx| {
        let Some(pr) = this.active_proto() else {
            return;
        };
        let v = pr.view.clone();
        if let Some(ix) = v.subtabs(cx).iter().position(|t| t.id == "connection") {
            this.set_proto_sub(ix, cx);
        }
        let ProtoView::Messaging(m) = &v else {
            return;
        };
        let conn = m.read(cx).conn.clone();
        conn.update(cx, |c, cx| {
            c.reload(cx);
            match step.as_str() {
                "signin" => c.select(Some("session-redis-auth".into()), cx),
                "form" => {
                    c.open_form("redis", window, cx);
                    c.fill_form(
                        &Draft {
                            kind: "redis".into(),
                            name: "session-redis-auth".into(),
                            addr: "redis://app@cache.internal:6379".into(),
                            password: "not-a-real-password".into(),
                            environments: vec!["local".into()],
                            ..Default::default()
                        },
                        window,
                        cx,
                    );
                }
                _ => c.select(Some("session-redis".into()), cx),
            }
        });
    });
}

fn find_file(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = find_file(&p, name) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n == name) {
            return Some(p);
        }
    }
    None
}

async fn autocomplete(view: &WeakEntity<AppView>, field: &str, cx: &mut AsyncWindowContext) {
    use rigel_model::{Body, KeyValue};
    let needle = match field {
        "url" => "{{/users",
        "dynamic" => "{{$rand",
        "header" => "{{api",
        "body" => "{{re",
        _ => return,
    };
    let _ = view.update_in(cx, |this, window, cx| {
        let Some(draft) = this.active_live().map(|l| l.draft.clone()) else {
            return;
        };
        match field {
            "url" | "dynamic" => {
                let text = if field == "url" {
                    "{{/users"
                } else {
                    "{{base_url}}/users?ref={{$rand"
                };
                let url = this.url_input.clone();
                url.update(cx, |s, cx| s.set_value(text, window, cx));
            }
            "header" => {
                draft.update(cx, |d, _| {
                    d.request
                        .headers
                        .push(KeyValue::new("Authorization", "Bearer {{api"));
                });
                this.set_panel(2, window, cx);
            }
            _ => {
                draft.update(cx, |d, _| {
                    d.request.body = Body::Json {
                        text: "{\n  \"name\": \"Ada\",\n  \"region\": \"{{re\"\n}".into(),
                    };
                });
                this.set_panel(3, window, cx);
            }
        }
    });
    sleep(500).await;
    // Outside the AppView update: opening reads the app's variables.
    let Ok(vc) = view.update(cx, |this, _| this.var_complete.clone()) else {
        return;
    };
    let caret = if field == "url" { 2 } else { needle.len() };
    let _ = cx.update(|window, cx| {
        vc.update(cx, |vc, cx| vc.demo_open(needle, caret, window, cx));
    });
}
