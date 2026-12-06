//! Per-environment values for messaging, storage and observability connections (ADR 0027):
//! the shared editor's tabs build `[env.<name>]` sections, secrets go to the keychain per
//! environment, edits keep what the form does not show, a connection not set up for the
//! active environment says so (never falls back), and production stays read-only.

use std::path::Path;
use std::sync::Arc;

use gpui::{Modifiers, VisualTestContext};
use rigel_model::connection::Family;
use rigel_secrets::{MemoryStore, SecretKey, SecretStore};

use super::conn_panel::ConnPanel;
use super::connections::{self, Draft, EnvDraft, Fld, OpenError, Scope};
use super::tests::{open_view, wait_for};

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// Make `root` a project with environments `dev` and `prod` (ADR 0030).
fn envs(root: &Path) {
    crate::test_project::make_bare(root);
    write(root, "environments/dev.toml", "name = \"dev\"\n");
    write(
        root,
        "environments/prod.toml",
        "name = \"prod\"\ncolor = \"red\"\n",
    );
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

fn click(cx: &mut VisualTestContext, sel: &'static str) {
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
    let b = cx
        .debug_bounds(sel)
        .unwrap_or_else(|| panic!("no element {sel}"));
    cx.simulate_click(b.center(), Modifiers::default());
    cx.run_until_parked();
}

fn shown(cx: &mut VisualTestContext, sel: &'static str) -> bool {
    cx.update(|w, _| w.refresh());
    cx.run_until_parked();
    cx.debug_bounds(sel).is_some()
}

fn read(root: &Path, rel: &str) -> toml::Table {
    std::fs::read_to_string(root.join(rel))
        .unwrap()
        .parse()
        .unwrap()
}

// ------------------------------------------------------------------ pure logic

#[test]
fn sections_hold_only_what_differs_and_secrets_go_per_environment() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    let d = Draft {
        kind: "amqp".into(),
        name: "orders".into(),
        addr: "amqp://app@localhost:5672".into(),
        password: "devpw".into(),
        extra: "/".into(),
        sections: vec![
            EnvDraft {
                env: "prod".into(),
                addr: "amqps://app@mq.prod:5671".into(),
                password: "prodpw".into(),
                ..Default::default()
            },
            EnvDraft {
                env: "staging".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let (t, secrets) = connections::build_all(Family::Messaging, &d).unwrap();
    assert_eq!(t["url"].as_str(), Some("amqp://app@localhost:5672"));
    let prod = rigel_model::connection::env_section(&t, "prod").unwrap();
    // Only the address differs: the password is named the same, its value is per env.
    assert_eq!(prod.len(), 1, "{prod:?}");
    assert_eq!(prod["url"].as_str(), Some("amqps://app@mq.prod:5671"));
    assert!(
        rigel_model::connection::env_section(&t, "staging")
            .unwrap()
            .is_empty()
    );
    assert!(secrets.contains(&(None, "ORDERS_PASSWORD".into(), "devpw".into())));
    assert!(secrets.contains(&(
        Some("prod".into()),
        "ORDERS_PASSWORD".into(),
        "prodpw".into()
    )));
    // Staging inherits Default's typed password, stored for staging.
    assert!(secrets.contains(&(
        Some("staging".into()),
        "ORDERS_PASSWORD".into(),
        "devpw".into()
    )));
    // No credential in the file.
    let text = toml::to_string(&t).unwrap();
    assert!(!text.contains("devpw") && !text.contains("prodpw"));

    // Saved: the keychain holds each environment's own value.
    let store = MemoryStore::new();
    connections::save(r, Family::Messaging, &d, Some("dev"), &store).unwrap();
    let scope_key = connections::secret_scope(r);
    let get = |env: &str| {
        store
            .get(&SecretKey::new(&scope_key, Some(env), "ORDERS_PASSWORD"))
            .unwrap()
    };
    assert_eq!(get("dev").as_deref(), Some("devpw"));
    assert_eq!(get("prod").as_deref(), Some("prodpw"));
    // Resolving uses the active environment's values, never another's.
    let dev = connections::resolve(
        &scope(r, "dev", false),
        &store,
        Family::Messaging,
        "orders",
        "amqp",
    )
    .unwrap();
    assert_eq!(dev.table["url"].as_str(), Some("amqp://app@localhost:5672"));
    assert_eq!(dev.table["password"].as_str(), Some("devpw"));
    let prod = connections::resolve(
        &scope(r, "prod", true),
        &store,
        Family::Messaging,
        "orders",
        "amqp",
    )
    .unwrap();
    assert_eq!(prod.table["url"].as_str(), Some("amqps://app@mq.prod:5671"));
    assert_eq!(prod.table["password"].as_str(), Some("prodpw"));
    // Production is read-only unless its own section allows writes.
    assert_eq!(prod.table["allow_writes"].as_bool(), Some(false));
}

#[test]
fn an_environment_without_an_address_is_not_set_up_and_never_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    write(
        r,
        "connections/messaging/orders.toml",
        "kind = \"amqp\"\n[env.dev]\nurl = \"amqp://dev-mq\"\n[env.prod]\n",
    );
    let store = MemoryStore::new();
    let e = connections::resolve(
        &scope(r, "prod", true),
        &store,
        Family::Messaging,
        "orders",
        "amqp",
    )
    .unwrap_err();
    // Named with its environment, never resolved from another one.
    assert!(
        matches!(&e, OpenError::Other(m) if m.contains("`orders` isn't set up for prod")),
        "{e}"
    );
    let e = connections::resolve(
        &scope(r, "qa", false),
        &store,
        Family::Messaging,
        "orders",
        "amqp",
    )
    .unwrap_err();
    assert!(e.to_string().contains("isn't set up for qa"), "{e}");
    let ok = connections::resolve(
        &scope(r, "dev", false),
        &store,
        Family::Messaging,
        "orders",
        "amqp",
    )
    .unwrap();
    assert_eq!(ok.table["url"].as_str(), Some("amqp://dev-mq"));
    // The picker leaves it out in prod and counts it.
    let (shown, hidden) = connections::picker(r, Family::Messaging, &["amqp"], Some("prod"));
    assert!(shown.is_empty());
    assert_eq!(hidden, 1);
}

#[test]
fn production_section_may_allow_writes_for_storage() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    write(
        r,
        "connections/storage/files.toml",
        "kind = \"minio\"\nendpoint = \"http://localhost:9000\"\nallow_writes = true\n\
         [env.prod]\nendpoint = \"https://s3.prod\"\n\
         [env.live]\nendpoint = \"https://s3.live\"\nallow_writes = true\n",
    );
    let store = MemoryStore::new();
    let res = |env: &str, prod: bool| {
        connections::resolve(
            &scope(r, env, prod),
            &store,
            Family::Storage,
            "files",
            "minio",
        )
        .unwrap()
        .table
    };
    assert_eq!(res("dev", false)["allow_writes"].as_bool(), Some(true));
    assert_eq!(res("prod", true)["allow_writes"].as_bool(), Some(false));
    assert_eq!(res("live", true)["allow_writes"].as_bool(), Some(true));
}

#[test]
fn editing_keeps_what_the_form_does_not_show() {
    let original: toml::Table = "kind = \"amqp\"\nurl = \"amqp://app@localhost\"\n\
        password_var = \"ORDERS_PASSWORD\"\ninsecure = true\nprefetch = 5\n\
        [env.prod]\nurl = \"amqps://mq.prod\"\npassword_var = \"ORDERS_PROD_PASSWORD\"\n"
        .parse()
        .unwrap();
    let d = Draft {
        kind: "amqp".into(),
        name: "orders".into(),
        addr: "amqp://app@localhost:5673".into(),
        sections: vec![EnvDraft {
            env: "prod".into(),
            addr: "amqps://mq.prod".into(),
            ..Default::default()
        }],
        original: Some(original),
        ..Default::default()
    };
    let (t, secrets) = connections::build_all(Family::Messaging, &d).unwrap();
    assert!(secrets.is_empty(), "nothing typed, nothing stored");
    assert_eq!(t["url"].as_str(), Some("amqp://app@localhost:5673"));
    assert_eq!(t["password_var"].as_str(), Some("ORDERS_PASSWORD"));
    assert_eq!(t["insecure"].as_bool(), Some(true));
    assert_eq!(t["prefetch"].as_integer(), Some(5));
    let prod = rigel_model::connection::env_section(&t, "prod").unwrap();
    assert_eq!(prod["url"].as_str(), Some("amqps://mq.prod"));
    assert_eq!(prod["password_var"].as_str(), Some("ORDERS_PROD_PASSWORD"));
}

#[test]
fn declare_queue_is_opt_in() {
    let mut d = Draft {
        kind: "amqp".into(),
        name: "orders".into(),
        addr: "amqp://localhost".into(),
        ..Default::default()
    };
    let (t, _) = connections::build(Family::Messaging, &d).unwrap();
    assert!(t.get("declare").is_none());
    d.declare = true;
    let (t, _) = connections::build(Family::Messaging, &d).unwrap();
    assert_eq!(t["declare"].as_bool(), Some(true));
    // The messaging form picks it up from the connection.
    let mut f = super::messaging::model::Form::new(super::messaging::model::Source::Amqp);
    f.apply_connection(&t).unwrap();
    assert!(f.declare);
    use super::messaging::session::{declare_if_missing, queue_missing};
    assert!(queue_missing("NOT_FOUND - no queue 'orders' in vhost '/'"));
    assert!(!queue_missing("ACCESS_REFUSED - Login was refused"));
    assert!(declare_if_missing().auto_delete);
}

#[test]
fn form_fields_read_back_from_each_kind() {
    for (kind, family, addr) in [
        ("amqp", Family::Messaging, "amqp://h:5672"),
        ("redis", Family::Messaging, "redis://h:6379"),
        ("mqtt", Family::Messaging, "h:1883"),
        ("nats", Family::Messaging, "h:4222, h2:4222"),
        ("kafka", Family::Messaging, "h:9092"),
        ("minio", Family::Storage, "http://h:9000"),
        ("loki", Family::Observability, "http://h:3100"),
    ] {
        let d = Draft {
            kind: kind.into(),
            name: "x".into(),
            addr: addr.into(),
            ..Default::default()
        };
        let (t, _) = connections::build(family, &d).unwrap();
        assert_eq!(connections::fields_of(kind, &t)[0], addr, "{kind}");
    }
}

// ------------------------------------------------------------------ the editor

#[gpui::test]
fn editor_tabs_save_sections_and_test_uses_the_shown_tab(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().to_path_buf();
    envs(&r);
    let store: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let (panel, vcx) = open_view(cx, |w, cx| {
        ConnPanel::new(Family::Messaging, vec!["amqp"], w, cx)
    });
    let (s2, r2) = (store.clone(), r.clone());
    panel.update(vcx, |p, cx| {
        p.set_store(s2);
        p.set_scope(scope(&r2, "dev", false), cx);
    });
    click(vcx, "conn-new");
    assert!(panel.read_with(vcx, |p, _| p.form_open()));
    // Default | dev | prod | + environment, prod in the production colour.
    for sel in [
        "conn-env-tab-default",
        "conn-env-tab-dev",
        "conn-env-tab-prod",
        "conn-env-tab-add",
    ] {
        assert!(shown(vcx, sel), "{sel}");
    }
    let set = |vcx: &mut VisualTestContext, k: Fld, v: &str| {
        let input = panel.read_with(vcx, |p, _| p.form_input(k)).unwrap();
        let v = v.to_owned();
        vcx.update(|w, cx| super::form::set_text(&input, &v, w, cx));
    };
    let (name, _) = panel.read_with(vcx, |p, _| p.form_name_inputs()).unwrap();
    vcx.update(|w, cx| super::form::set_text(&name, "orders", w, cx));
    set(vcx, Fld::Addr, "amqp://app@localhost:5672");
    set(vcx, Fld::Password, "devpw");
    // Declare queue if missing: off until switched on.
    click(vcx, "conn-form-declare");
    // The prod tab: inherited values are empty inputs, Name and Kind are hidden.
    click(vcx, "conn-env-tab-prod");
    assert_eq!(
        panel.read_with(vcx, |p, _| p.form_tab_shown()),
        Some(Some("prod".into()))
    );
    assert!(shown(vcx, "conn-env-note"));
    let addr = panel
        .read_with(vcx, |p, _| p.form_input(Fld::Addr))
        .unwrap();
    assert_eq!(addr.read_with(vcx, |i, _| i.value().to_string()), "");
    assert!(!shown(vcx, "conn-reset-Addr"));
    set(vcx, Fld::Addr, "amqps://app@mq.prod:5671");
    assert!(
        shown(vcx, "conn-reset-Addr"),
        "an override is bold with Reset"
    );
    // Reset to default, then override again.
    click(vcx, "conn-reset-Addr");
    assert_eq!(addr.read_with(vcx, |i, _| i.value().to_string()), "");
    set(vcx, Fld::Addr, "amqps://app@mq.prod:5671");
    set(vcx, Fld::Password, "prodpw");
    // + environment: name it, its tab opens.
    click(vcx, "conn-env-tab-add");
    let (_, new_env) = panel.read_with(vcx, |p, _| p.form_name_inputs()).unwrap();
    let new_env = new_env.expect("name input");
    vcx.update(|w, cx| super::form::set_text(&new_env, "staging", w, cx));
    click(vcx, "conn-new-env-add");
    assert_eq!(
        panel.read_with(vcx, |p, _| p.form_tab_shown()),
        Some(Some("staging".into()))
    );
    click(vcx, "conn-form-save");
    wait_for(vcx, "saved", |vcx| {
        !panel.read_with(vcx, |p, _| p.form_open())
    });
    let t = read(&r, "connections/messaging/orders.toml");
    assert_eq!(t["url"].as_str(), Some("amqp://app@localhost:5672"));
    assert_eq!(t["declare"].as_bool(), Some(true));
    assert!(t.get("environments").is_none(), "new files use sections");
    let prod = rigel_model::connection::env_section(&t, "prod").unwrap();
    assert_eq!(prod["url"].as_str(), Some("amqps://app@mq.prod:5671"));
    assert!(rigel_model::connection::env_section(&t, "staging").is_some());
    let key = connections::secret_scope(&r);
    assert_eq!(
        store
            .get(&SecretKey::new(&key, Some("prod"), "ORDERS_PASSWORD"))
            .unwrap()
            .as_deref(),
        Some("prodpw")
    );
    assert_eq!(
        store
            .get(&SecretKey::new(&key, Some("dev"), "ORDERS_PASSWORD"))
            .unwrap()
            .as_deref(),
        Some("devpw")
    );
}

#[gpui::test]
fn not_set_up_offers_add_values_and_pick_another(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().to_path_buf();
    envs(&r);
    write(
        &r,
        "connections/messaging/orders.toml",
        "kind = \"amqp\"\n[env.dev]\nurl = \"amqp://dev-mq\"\n",
    );
    let store: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let (panel, vcx) = open_view(cx, |w, cx| {
        ConnPanel::new(Family::Messaging, vec!["amqp"], w, cx)
    });
    let (s2, r2) = (store.clone(), r.clone());
    panel.update(vcx, |p, cx| {
        p.set_store(s2);
        p.set_scope(scope(&r2, "prod", true), cx);
        p.select(Some("orders".into()), cx);
    });
    assert!(shown(vcx, "conn-missing"));
    let e = panel
        .read_with(vcx, |p, _| p.resolve("amqp"))
        .unwrap()
        .unwrap_err();
    assert!(
        e.to_string().contains("`orders` isn't set up for prod"),
        "{e}"
    );
    // Pick another connection clears the choice.
    click(vcx, "conn-pick-other");
    assert_eq!(
        panel.read_with(vcx, |p, _| p.selected().map(str::to_owned)),
        None
    );
    // Add prod values: the editor opens on the prod tab of `orders`.
    panel.update(vcx, |p, cx| p.select(Some("orders".into()), cx));
    click(vcx, "conn-add-env-values");
    assert_eq!(
        panel.read_with(vcx, |p, _| p.form_tab_shown()),
        Some(Some("prod".into()))
    );
    let addr = panel
        .read_with(vcx, |p, _| p.form_input(Fld::Addr))
        .unwrap();
    vcx.update(|w, cx| super::form::set_text(&addr, "amqps://mq.prod:5671", w, cx));
    click(vcx, "conn-form-save");
    wait_for(vcx, "saved", |vcx| {
        !panel.read_with(vcx, |p, _| p.form_open())
    });
    let t = read(&r, "connections/messaging/orders.toml");
    // dev's values are untouched; prod has its own now.
    assert_eq!(
        rigel_model::connection::env_section(&t, "dev").unwrap()["url"].as_str(),
        Some("amqp://dev-mq")
    );
    assert_eq!(
        rigel_model::connection::env_section(&t, "prod").unwrap()["url"].as_str(),
        Some("amqps://mq.prod:5671")
    );
    assert!(t.get("url").is_none(), "Default stays empty");
    panel.update(vcx, |p, cx| p.reload(cx));
    assert!(
        panel.read_with(vcx, |p, _| p.resolve("amqp").is_some_and(|r| r.is_ok())),
        "prod resolves now"
    );
}

#[gpui::test]
fn production_console_writes_ask_for_the_environment_name(cx: &mut gpui::TestAppContext) {
    use super::messaging::MessagingView;
    use super::messaging::model::Source;
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().to_path_buf();
    let (view, vcx) = open_view(cx, |w, cx| MessagingView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_source(Source::Redis, w, cx);
        v.set_addr("redis://127.0.0.1:1", w, cx);
        v.set_scope(scope(&r, "prod", true), cx);
        v.set_allow_writes(true);
        v.set_console("SET k v", w, cx);
        v.run_console(cx);
    });
    vcx.run_until_parked();
    // Allow writes is not enough in production: the write waits for "prod" typed.
    let (status, confirming) = view.read_with(vcx, |v, _| v.status_and_confirming());
    assert!(confirming, "{status:?}");
    assert!(
        status
            .unwrap_or_default()
            .contains("type prod below to run this write")
    );
    // A wrong name keeps waiting.
    view.update_in(vcx, |v, w, cx| v.type_confirmation("production", w, cx));
    assert!(view.read_with(vcx, |v, _| v.status_and_confirming().1));
}

#[gpui::test]
fn storage_connections_use_the_same_editor(cx: &mut gpui::TestAppContext) {
    use crate::panels::coll_settings::integrations::IntegrationsView;
    use rigel_integrations::config::FileKind;
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().to_path_buf();
    envs(&r);
    write(
        &r,
        "connections/storage/files.toml",
        &rigel_integrations::config::template(FileKind::Storage).replace(
            "kind = \"minio\"                       # s3 | minio | r2 | gcs",
            "kind = \"minio\"\nbucket = \"uploads\"",
        ),
    );
    let r2 = r.clone();
    let (view, vcx) = open_view(cx, move |w, cx| IntegrationsView::new(r2, w, cx));
    click(vcx, "int-edit-form");
    let (storage, _) = view.read_with(vcx, |v, _| v.forms());
    assert_eq!(
        storage.read_with(vcx, |p, _| p.form_tab_shown()),
        Some(None),
        "opens on Default"
    );
    let addr = storage
        .read_with(vcx, |p, _| p.form_input(Fld::Addr))
        .unwrap();
    assert_eq!(
        addr.read_with(vcx, |i, _| i.value().to_string()),
        "http://localhost:9000"
    );
    click(vcx, "conn-env-tab-prod");
    vcx.update(|w, cx| super::form::set_text(&addr, "https://s3.prod.example", w, cx));
    click(vcx, "conn-form-save");
    wait_for(vcx, "saved", |vcx| {
        !storage.read_with(vcx, |p, _| p.form_open())
    });
    let t = read(&r, "connections/storage/files.toml");
    assert_eq!(t["endpoint"].as_str(), Some("http://localhost:9000"));
    assert_eq!(
        rigel_model::connection::env_section(&t, "prod").unwrap()["endpoint"].as_str(),
        Some("https://s3.prod.example")
    );
    // What the form does not show is kept: the bucket, the named secret, the variable key.
    assert_eq!(t["bucket"].as_str(), Some("uploads"));
    assert_eq!(t["secret_key_var"].as_str(), Some("MINIO_SECRET"));
    assert_eq!(t["access_key"].as_str(), Some("{{MINIO_USER}}"));
}
