//! Connections that differ per environment: the switch, Save (toml, environment files,
//! keychain per environment), "Test in every environment" and the missing-value message.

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

fn write_env(dir: &Path, name: &str, color: Option<&str>, vars: &[(&str, &str)]) {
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
    };
    rigel_model::fs::save_environment(dir, &env).unwrap();
}

fn envs_loaded(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext, n: usize) {
    wait_until(vcx, "environments", |c| {
        view.read_with(c, |v, _| v.form.as_ref().is_some_and(|f| f.envs.len() == n))
    });
}

fn toggle_per_env(view: &Entity<DatabaseView>, vcx: &mut VisualTestContext) {
    vcx.update(|w, cx| view.update(cx, |v, cx| v.toggle_per_env(w, cx)));
}

fn set_env_field(
    view: &Entity<DatabaseView>,
    vcx: &mut VisualTestContext,
    env: &str,
    f: Field,
    text: &str,
) {
    let text = text.to_owned();
    vcx.update(|w, cx| {
        let input = view
            .read(cx)
            .form
            .as_ref()
            .unwrap()
            .env_rows
            .iter()
            .find(|r| r.env == env)
            .unwrap()
            .inputs[&f]
            .clone();
        input.update(cx, |i, cx| i.set_value(text, w, cx));
    });
}

#[gpui::test]
async fn per_env_switch_needs_an_environment(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    open_form(&view, vcx);
    vcx.run_until_parked();
    toggle_per_env(&view, vcx);
    assert!(view.read_with(vcx, |v, _| !v.form.as_ref().unwrap().per_env));
    let (m, _) = status(&view, vcx);
    assert!(m.starts_with("Add an environment first"), "{m}");
}

#[gpui::test]
async fn per_env_save_writes_variables_env_files_and_keychain(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), "dev", None, &[("api", "http://dev")]);
    write_env(dir.path(), "prod", Some("red"), &[]);
    let (view, vcx) = open_view(cx, DatabaseView::new);
    view.update(vcx, |v, cx| v.set_context(context(dir.path()), cx));
    open_form(&view, vcx);
    envs_loaded(&view, vcx, 2);
    set_field(&view, vcx, Field::Name, "pg");
    set_field(&view, vcx, Field::Host, "127.0.0.1");
    toggle_per_env(&view, vcx);
    view.read_with(vcx, |v, cx| {
        let f = v.form.as_ref().unwrap();
        assert!(f.per_env);
        let names: Vec<_> = f
            .env_rows
            .iter()
            .map(|r| (r.env.as_str(), r.production))
            .collect();
        assert_eq!(names, [("dev", false), ("prod", true)]);
        // Prefilled from the shared values.
        assert_eq!(
            f.env_rows[0].inputs[&Field::Host].read(cx).value(),
            "127.0.0.1"
        );
    });
    set_env_field(&view, vcx, "prod", Field::Host, "db.prod.internal");
    set_env_field(&view, vcx, "dev", Field::Port, "1");
    set_env_field(&view, vcx, "dev", Field::Password, "dev-secret-pw");
    set_env_field(&view, vcx, "prod", Field::Password, "prod-secret-pw");
    view.update(vcx, |v, cx| v.form_save(cx));
    wait_until(vcx, "saved", |c| {
        view.read_with(c, |v, _| v.active.as_deref() == Some("pg"))
    });

    let toml = std::fs::read_to_string(dir.path().join("databases/pg.toml")).unwrap();
    let cfg = ConnectionConfig::from_toml(&toml).unwrap();
    assert_eq!(cfg.host.as_deref(), Some("{{pg_db_host}}"), "{toml}");
    assert_eq!(cfg.password_var.as_deref(), Some("DB_PG_PASSWORD"));
    let dev = rigel_model::fs::load_environment(&dir.path().join("environments/dev.toml")).unwrap();
    let get = |e: &Environment, k: &str| {
        e.variables
            .iter()
            .find(|v| v.key == k)
            .map(|v| v.value.clone())
    };
    assert_eq!(get(&dev, "api").as_deref(), Some("http://dev"), "kept");
    assert_eq!(get(&dev, "pg_db_host").as_deref(), Some("127.0.0.1"));
    assert_eq!(get(&dev, "pg_db_port").as_deref(), Some("1"));
    let prod =
        rigel_model::fs::load_environment(&dir.path().join("environments/prod.toml")).unwrap();
    assert_eq!(
        get(&prod, "pg_db_host").as_deref(),
        Some("db.prod.internal")
    );
    assert_eq!(prod.color.as_deref(), Some("red"), "kept");
    for entry in walk(dir.path()) {
        let text = String::from_utf8_lossy(&std::fs::read(&entry).unwrap_or_default()).into_owned();
        assert!(
            !text.contains("secret-pw"),
            "password in {}",
            entry.display()
        );
    }
    // Each environment's password is in the (test) keychain under that environment.
    let store = crate::panels::env::secrets::default_store();
    let scope = conn::secret_scope(dir.path());
    for (env, pw) in [("dev", "dev-secret-pw"), ("prod", "prod-secret-pw")] {
        let got = store
            .get(&SecretKey::new(&scope, Some(env), "DB_PG_PASSWORD"))
            .unwrap();
        assert_eq!(got.as_deref(), Some(pw), "{env}");
    }
}

#[gpui::test]
async fn test_in_every_environment_marks_each_row(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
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
    toggle_per_env(&view, vcx);
    let missing = dir.path().join("staging.sqlite");
    set_env_field(
        &view,
        vcx,
        "staging",
        Field::File,
        &missing.to_string_lossy(),
    );
    view.update(vcx, |v, cx| v.form_test(cx));
    wait_until(vcx, "all rows tested", |c| {
        view.read_with(c, |v, _| {
            v.form
                .as_ref()
                .unwrap()
                .env_rows
                .iter()
                .all(|r| r.test.is_some())
        })
    });
    view.read_with(vcx, |v, _| {
        let rows = &v.form.as_ref().unwrap().env_rows;
        assert!(matches!(&rows[0].test, Some(Ok(m)) if m.starts_with("connected")));
        assert!(matches!(&rows[1].test, Some(Err(m)) if m.contains("No file")));
    });
    let (m, err) = status(&view, vcx);
    assert!(err && m.contains("1 of 2"), "{m}");
    // Nothing was written by testing.
    assert!(!dir.path().join("databases/orders.toml").exists());
    assert!(!missing.exists());
}

#[test]
fn missing_value_says_which_variable_in_which_environment() {
    let dir = tempfile::tempdir().unwrap();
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
