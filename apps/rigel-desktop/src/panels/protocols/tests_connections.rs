//! Window-level tests of named messaging connections: the picker lists only the tab's kind
//! in the active environment, a missing credential asks to sign in (in-memory keychain),
//! the item saves the connection's name, and production publishing needs the typed name.

use std::path::Path;
use std::sync::Arc;

use rigel_model::connection::Family;
use rigel_secrets::{MemoryStore, SecretStore};

use super::conn_panel::ConnPanel;
use super::connections::{self, Draft, Scope};
use super::messaging::MessagingView;
use super::messaging::demo::nats_server;
use super::model::{ConnState, Dir};
use super::tests::{open_view, wait_for};
use crate::exec::runtime;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn scope(root: &Path, env: &str, production: bool) -> Scope {
    Scope {
        root: Some(root.to_path_buf()),
        env: Some(env.into()),
        production,
        trusted: true,
        scopes: rigel_script::VariableScopes::default(),
    }
}

#[gpui::test]
fn picker_filters_and_asks_to_sign_in(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    write(
        r,
        "connections/messaging/orders.toml",
        "kind = \"amqp\"\nenvironments = [\"dev\"]\nurl = \"amqp://app@mq:5672\"\npassword_var = \"ORDERS_PASSWORD\"\n",
    );
    write(
        r,
        "connections/messaging/billing.toml",
        "kind = \"amqp\"\nenvironments = [\"prod\"]\nurl = \"amqp://mq\"\n",
    );
    write(
        r,
        "connections/messaging/events.toml",
        "kind = \"nats\"\nurl = \"nats://n\"\n",
    );
    let store: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let (panel, vcx) = open_view(cx, |w, cx| {
        ConnPanel::new(Family::Messaging, vec!["amqp"], w, cx)
    });
    let s2 = store.clone();
    panel.update(vcx, |p, cx| {
        p.set_store(s2);
        p.set_scope(scope(r, "dev", false), cx);
    });
    let (names, hidden) = panel.read_with(vcx, |p, _| {
        let (e, h) = p.entries();
        (e.iter().map(|e| e.name.clone()).collect::<Vec<_>>(), h)
    });
    assert_eq!((names, hidden), (vec!["orders".to_owned()], 1));
    panel.update(vcx, |p, cx| p.select(Some("orders".into()), cx));
    let (missing, title) = panel.read_with(vcx, |p, _| (p.missing().to_vec(), p.sign_in_title()));
    assert_eq!(missing, vec!["ORDERS_PASSWORD".to_owned()]);
    assert_eq!(title.as_deref(), Some("Sign in to orders (dev)"));
    // Signing in (what the prompt stores) clears the prompt.
    connections::sign_in(store.as_ref(), r, Some("dev"), "ORDERS_PASSWORD", "pw").unwrap();
    panel.update(vcx, |p, cx| p.reload(cx));
    assert!(panel.read_with(vcx, |p, _| p.sign_in_title().is_none()));
    let resolved = panel
        .read_with(vcx, |p, _| p.resolve("amqp"))
        .unwrap()
        .unwrap();
    assert_eq!(resolved.table["password"].as_str(), Some("pw"));
    // The New connection form defaults its environments to the active one.
    panel.update_in(vcx, |p, w, cx| {
        p.open_form("amqp", w, cx);
        p.fill_form(
            &Draft {
                kind: "amqp".into(),
                name: "audit".into(),
                addr: "amqp://audit@mq:5672".into(),
                password: "s3cret".into(),
                environments: vec!["dev".into()],
                ..Default::default()
            },
            w,
            cx,
        );
    });
    assert!(panel.read_with(vcx, |p, _| p.form_open()));
}

#[gpui::test]
fn named_connection_publishes_and_production_needs_the_typed_name(cx: &mut gpui::TestAppContext) {
    let addr = runtime().block_on(nats_server(0)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    write(
        r,
        "connections/messaging/bus.toml",
        &format!("kind = \"nats\"\nenvironments = [\"prod\"]\nurl = \"nats://{addr}\"\n"),
    );
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    let mut req = rigel_model::Request::of_kind("bus", rigel_model::RequestKind::Message);
    req.message = Some(rigel_model::MessageSpec {
        source: "nats:demo.orders".into(),
        connection: "bus".into(),
        publish: Some(rigel_model::kinds::PublishSpec {
            value: "{\"order\":7}".into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    view.update_in(vcx, |v, w, cx| {
        v.conn
            .update(cx, |c, _| c.set_store(Arc::new(MemoryStore::new())));
        v.set_scope(scope(r, "prod", true), cx);
        v.load_request(&req, w, cx);
    });
    // The item keeps naming the connection, with no address of its own.
    let back = view.read_with(vcx, |v, cx| v.to_request(&req, cx));
    let m = back.message.unwrap();
    assert_eq!((m.connection.as_str(), m.address.as_str()), ("bus", ""));
    view.update(vcx, |v, cx| v.start(cx));
    wait_for(vcx, "subscription", |c| {
        view.read_with(c, |v, _| *v.state() == ConnState::Connected)
    });
    // Production: publishing waits for the environment's name.
    view.update(vcx, |v, cx| v.publish(cx));
    let (status, confirming) = view.read_with(vcx, |v, _| v.status_and_confirming());
    assert!(confirming, "{status:?}");
    view.update_in(vcx, |v, w, cx| v.type_confirmation("staging", w, cx));
    assert!(view.read_with(vcx, |v, _| v.status_and_confirming().1));
    view.update_in(vcx, |v, w, cx| v.type_confirmation("prod", w, cx));
    wait_for(vcx, "the published message", |c| {
        view.read_with(c, |v, cx| {
            v.log_pane().read(cx).log().count(Dir::Received) > 0
        })
    });
    view.update(vcx, |v, cx| v.stop(cx));
}
