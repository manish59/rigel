//! Connections with Default values and per-environment tabs (ADR 0027): Save writes only
//! what differs under `[env.<name>]`, typed credentials go to that environment's keychain
//! entry, an environment tab shows inherited values greyed and resets overrides, Test uses
//! the shown tab's values, and a legacy `{{variable}}` value still resolves.

use std::path::Path;

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_db::ConnectionConfig;
use rigel_model::{Environment, Variable};
use rigel_secrets::SecretKey;

use super::DatabaseView;
use super::conn::{self, DbContext};
use super::model::Field;
use super::tests_form::{context, open_form, seeded_file, set_field, set_kind, status, walk};
use crate::e2e_tests::{open_view, wait_until};

pub(super) fn write_env(dir: &Path, name: &str, color: Option<&str>, vars: &[(&str, &str)]) {
    let env = Environment {
        name: name.into(),
        color: color.map(str::to_owned),
        variables: vars
            .iter()
            .map(|(k, v)| Variable {
                key: (*k).into(),
                value: (*v).into(),
                ..Variable::default()
            })
            .collect(),
        hosts: Default::default(),
    };
    rigel_model::fs::save_environment(dir, &env).unwrap();
}

fn envs_loaded(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext, n: usize) {
    wait_until(vcx, "environments", |c| {
        view.read_with(c, |v, _| v.form.as_ref().is_some_and(|f| f.envs.len() == n))
    });
}

fn tab(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext, env: Option<&str>) {
    let env = env.map(str::to_owned);
    vcx.update(|w, cx| view.update(cx, |v, cx| v.form_tab(env, w, cx)));
}

fn input_state(
    view: &Entity<DatabaseView>,
    vcx: &mut VisualTestContext,
    f: Field,
) -> (String, String) {
    vcx.update(|_, cx| {
        let fi = view.read(cx).form.as_ref().unwrap();
        (
            fi.inputs[&f].read(cx).value().to_string(),
            super::tab_hint(fi, f),
        )
    })
}

#[gpui::test]
async fn tabs_save_default_values_and_only_what_each_environment_overrides(
    cx: &mut TestAppContext,
) {
    let dir = crate::test_project::bare();
    write_env(dir.path(), "local", None, &[]);
    write_env(dir.path(), "production", Some("red"), &[]);
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    open_form(&view, vcx);
    envs_loaded(&view, vcx, 2);
    set_kind(&view, vcx, "postgres");
    set_field(&view, vcx, Field::Name, "orders");
    set_field(&view, vcx, Field::Host, "");
    set_field(&view, vcx, Field::Database, "orders");
    set_field(&view, vcx, Field::User, "app");
    set_field(&view, vcx, Field::Password, "default-pw");

    tab(&view, vcx, Some("local"));
    // Inherited values show greyed: empty input, the Default value as placeholder.
    assert_eq!(
        input_state(&view, vcx, Field::Port),
        (String::new(), "5432".into())
    );
    set_field(&view, vcx, Field::Host, "localhost");

    tab(&view, vcx, Some("production"));
    assert!(view.read_with(vcx, |v, _| v.form.as_ref().unwrap().tabs.tab_production()));
    set_field(&view, vcx, Field::Host, "prod-db.internal");
    set_field(&view, vcx, Field::Port, "6432");
    set_field(&view, vcx, Field::Password, "prod-pw");
    // Typing then "Reset to default" forgets the override.
    set_field(&view, vcx, Field::Database, "other");
    vcx.update(|w, cx| {
        view.update(cx, |v, cx| {
            v.commit_form(cx);
            v.form_reset(Field::Database, w, cx);
        })
    });
    assert_eq!(input_state(&view, vcx, Field::Database).0, "");

    view.update(vcx, |v, cx| v.form_save(cx));
    let path = dir.path().join("connections/databases/orders.toml");
    wait_until(vcx, "saved", |_| path.exists());
    let cfg = rigel_db::load_connection(&crate::project_ui::conns(dir.path()), "orders").unwrap();
    assert!(cfg.host.is_none(), "Default has no host");
    assert_eq!(cfg.database.as_deref(), Some("orders"));
    assert_eq!(cfg.env["local"]["host"].as_str(), Some("localhost"));
    assert_eq!(
        cfg.env["production"]["host"].as_str(),
        Some("prod-db.internal")
    );
    assert_eq!(cfg.env["production"]["port"].as_integer(), Some(6432));
    assert!(!cfg.env["production"].contains_key("database"));
    assert!(cfg.environments.is_empty(), "no legacy tag");
    let scope = conn::secret_scope(dir.path());
    let store = crate::panels::env::secrets::default_store();
    let get = |env: Option<&str>, n: &str| store.get(&SecretKey::new(&scope, env, n)).unwrap();
    assert_eq!(
        get(None, "DB_ORDERS_PASSWORD").as_deref(),
        Some("default-pw")
    );
    assert_eq!(
        get(Some("production"), "DB_ORDERS_PASSWORD").as_deref(),
        Some("prod-pw")
    );
    for f in walk(dir.path()) {
        let t = String::from_utf8_lossy(&std::fs::read(&f).unwrap()).into_owned();
        assert!(
            !t.contains("prod-pw") && !t.contains("default-pw"),
            "{}",
            f.display()
        );
    }
    // Edit reads the sections back into the tabs.
    vcx.update(|w, cx| {
        view.update(cx, |v, cx| {
            let envs = conn::load_envs(dir.path());
            v.prefill_edit("orders", cfg.clone(), envs, w, cx);
        })
    });
    tab(&view, vcx, Some("production"));
    assert_eq!(
        input_state(&view, vcx, Field::Host).0,
        "prod-db.internal",
        "an override shows as a value"
    );
    assert!(view.read_with(vcx, |v, _| {
        v.form
            .as_ref()
            .unwrap()
            .tabs
            .override_of("production", Field::Host)
            == Some("prod-db.internal")
    }));
}

#[gpui::test]
async fn test_uses_the_shown_tab_and_nothing_is_written(cx: &mut TestAppContext) {
    let dir = crate::test_project::bare();
    let file = seeded_file(dir.path());
    write_env(dir.path(), "local", None, &[]);
    write_env(dir.path(), "staging", None, &[]);
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    open_form(&view, vcx);
    envs_loaded(&view, vcx, 2);
    set_kind(&view, vcx, "sqlite");
    set_field(&view, vcx, Field::Name, "orders");
    set_field(&view, vcx, Field::File, &file.to_string_lossy());
    let missing = dir.path().join("staging.sqlite");
    tab(&view, vcx, Some("staging"));
    set_field(&view, vcx, Field::File, &missing.to_string_lossy());
    view.update(vcx, |v, cx| v.form_test(cx));
    wait_until(vcx, "staging tested", |c| {
        view.read_with(c, |v, _| !v.testing && v.status.is_some())
    });
    let (m, err) = status(&view, vcx);
    assert!(err && m.contains("No file"), "{m}");
    tab(&view, vcx, None);
    view.update(vcx, |v, cx| v.form_test(cx));
    wait_until(vcx, "Default tested", |c| {
        status(&view, c).0.starts_with("Connection works")
    });
    assert!(
        !dir.path()
            .join("connections/databases/orders.toml")
            .exists()
    );
    assert!(!missing.exists());
}

#[gpui::test]
async fn add_environment_tab_creates_the_environment_on_save(cx: &mut TestAppContext) {
    let dir = crate::test_project::bare();
    let file = seeded_file(dir.path());
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    open_form(&view, vcx);
    set_kind(&view, vcx, "sqlite");
    set_field(&view, vcx, Field::Name, "orders");
    set_field(&view, vcx, Field::File, &file.to_string_lossy());
    vcx.update(|w, cx| view.update(cx, |v, cx| v.form_add_env(w, cx)));
    let input = view.read_with(vcx, |v, _| {
        v.form.as_ref().unwrap().new_env.clone().unwrap()
    });
    vcx.update(|w, cx| input.update(cx, |i, cx| i.set_value("qa", w, cx)));
    vcx.update(|w, cx| view.update(cx, |v, cx| v.form_add_env(w, cx)));
    assert_eq!(
        view.read_with(vcx, |v, _| v.form.as_ref().unwrap().tabs.tab.clone()),
        Some("qa".into())
    );
    view.update(vcx, |v, cx| v.form_save(cx));
    let path = dir.path().join("connections/databases/orders.toml");
    wait_until(vcx, "saved", |_| path.exists());
    let cfg = rigel_db::load_connection(&crate::project_ui::conns(dir.path()), "orders").unwrap();
    assert_eq!(cfg.env_sections(), ["qa"]);
    assert!(
        conn::load_envs(dir.path()).iter().any(|e| e.name == "qa"),
        "the environment was created"
    );
}

#[test]
fn missing_value_says_which_variable_in_which_environment() {
    let dir = crate::test_project::bare();
    let mut ctx: DbContext = context(dir.path());
    ctx.env_name = Some("staging".into());
    let cfg =
        ConnectionConfig::from_toml("kind = \"postgres\"\nhost = \"{{pg_db_host}}\"\n").unwrap();
    let e = conn::resolve(&ctx, &cfg, false).unwrap_err().to_string();
    assert!(e.contains("{{pg_db_host}}") && e.contains("staging"), "{e}");
    ctx.scopes
        .environment
        .insert("pg_db_host".into(), "db".into());
    assert_eq!(
        conn::resolve(&ctx, &cfg, false).unwrap().host.as_deref(),
        Some("db")
    );
}

#[test]
fn resolve_follows_the_environment_and_never_falls_back() {
    let dir = crate::test_project::bare();
    let cfg = ConnectionConfig::from_toml(
        "kind = \"postgres\"\nport = 5432\n[env.local]\nhost = \"localhost\"\n\
         [env.production]\nhost = \"prod-db\"\n",
    )
    .unwrap();
    let mut ctx: DbContext = context(dir.path());
    assert_eq!(
        conn::resolve(&ctx, &cfg, false).unwrap().host.as_deref(),
        Some("localhost")
    );
    ctx.env_name = Some("production".into());
    assert_eq!(
        conn::resolve(&ctx, &cfg, false).unwrap().host.as_deref(),
        Some("prod-db")
    );
    ctx.env_name = Some("staging".into());
    let e = conn::resolve(&ctx, &cfg, false).unwrap_err().to_string();
    assert!(e.contains("isn't set up for staging"), "{e}");
}
