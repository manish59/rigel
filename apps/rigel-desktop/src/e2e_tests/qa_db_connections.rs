//! QA suite I1 (docs/qa/cases/I.md): saved database connections managed by clicks — New
//! (form, every field typed), Save (file without the password, password in the keychain),
//! Edit, Duplicate, Delete from the right-click menu, Copy from another collection.
//! Local only: the keychain is the in-memory store of test builds; nothing connects.

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::qa_ui::{click, closed_port, palette, right_click, shown, type_into, visible};
use super::{Collection, open_app, wait_until};
use crate::app::AppView;
use crate::panels::database::DatabaseView;
use crate::panels::database::model::{KINDS, secret_var_name};

fn kind_chip(kind: &str) -> String {
    let ix = KINDS.iter().position(|(k, _, _)| *k == kind).unwrap();
    format!("db-kind-{ix}")
}

fn open_db<'a>(
    cx: &'a mut TestAppContext,
    c: &Collection,
    recent: Vec<std::path::PathBuf>,
) -> (
    Entity<AppView>,
    Entity<DatabaseView>,
    &'a mut VisualTestContext,
) {
    let (app, vcx) = open_app(cx, &c.dir);
    app.update(vcx, |v, _| v.settings.recent = recent.clone());
    vcx.update(|_, cx| DatabaseView::e2e_set_recent(cx, &recent));
    palette(&app, vcx, "Database: manage connections");
    let db = app.read_with(vcx, |v, _| v.tools.database.clone());
    vcx.run_until_parked();
    (app, db, vcx)
}

fn listed(db: &Entity<DatabaseView>, vcx: &mut VisualTestContext, name: &str) -> bool {
    db.read_with(vcx, |v, _| v.e2e_tree().iter().any(|l| l == name))
}

fn secret(dir: &std::path::Path, env: Option<&str>, n: &str) -> Option<String> {
    let key =
        rigel_secrets::SecretKey::new(crate::panels::database::conn::secret_scope(dir), env, n);
    crate::panels::env::secrets::default_store()
        .get(&key)
        .unwrap()
}

/// I1.1 New → PostgreSQL form → Save writes `databases/<name>.toml` with no password in it
/// and the password in the keychain. I1.2 Edit keeps the password and changes the host.
/// I1.3 Duplicate makes `<name>-copy`. I1.4 Delete asks, then removes the file.
#[gpui::test]
async fn qa_i1_new_edit_duplicate_delete(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.file("rigel.toml", "name = \"Shop\"\nformat = 1\n");
    crate::trust::WorkspaceTrust::trust_created(&c.dir);
    let (_app, db, vcx) = open_db(cx, &c, Vec::new());

    // New.
    click(vcx, "db-new");
    visible(vcx, "db-form-save");
    click(vcx, &kind_chip("postgres"));
    let port = closed_port().to_string();
    for (f, v) in [
        ("Name", "orders-db"),
        ("Host", "127.0.0.1"),
        ("Port", port.as_str()),
        ("Database", "orders"),
        ("User", "app"),
        ("Password", "s3cret-pw-qa"),
    ] {
        type_into(vcx, &format!("db-field-{f}"), v);
    }
    click(vcx, "db-form-save");
    let file = c.dir.join("connections/databases/orders-db.toml");
    wait_until(vcx, "the saved file", |_| file.exists());
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("kind = \"postgres\""), "{text}");
    assert!(text.contains("orders"), "{text}");
    assert!(
        !text.contains("s3cret-pw-qa"),
        "the password is on disk: {text}"
    );
    let var = secret_var_name("orders-db", "PASSWORD");
    assert_eq!(
        secret(&c.dir, None, &var).as_deref(),
        Some("s3cret-pw-qa"),
        "the password is in the keychain"
    );
    wait_until(vcx, "the tree lists it", |c| listed(&db, c, "orders-db"));

    // Edit: change the host, leave the password empty (keeps the saved one).
    right_click(vcx, "db-tree-orders-db");
    visible(vcx, "db-conn-menu-0");
    click(vcx, "db-conn-menu-0");
    wait_until(vcx, "the edit form", |c| shown(c, "db-form-save"));
    type_into(vcx, "db-field-Host", "localhost");
    click(vcx, "db-form-save");
    wait_until(vcx, "the edited file", |_| {
        std::fs::read_to_string(&file).is_ok_and(|t| t.contains("localhost"))
    });
    assert_eq!(
        secret(&c.dir, None, &var).as_deref(),
        Some("s3cret-pw-qa"),
        "Edit keeps the saved password"
    );

    // Duplicate.
    wait_until(vcx, "the tree", |c| shown(c, "db-tree-orders-db"));
    right_click(vcx, "db-tree-orders-db");
    click(vcx, "db-conn-menu-1");
    let copy = c.dir.join("connections/databases/orders-db-copy.toml");
    wait_until(vcx, "the copy", |c| {
        copy.exists() && listed(&db, c, "orders-db-copy")
    });

    // Delete the copy: a dialog asks first.
    right_click(vcx, "db-tree-orders-db-copy");
    click(vcx, "db-conn-menu-2");
    wait_until(vcx, "the delete dialog", |c| shown(c, "db-dialog-ok"));
    assert!(copy.exists(), "Delete asks before removing");
    click(vcx, "db-dialog-ok");
    wait_until(vcx, "the copy gone", |c| {
        !copy.exists() && !listed(&db, c, "orders-db-copy")
    });
    assert!(file.exists(), "the original stays");
}

/// I1.5 Save with an empty name is refused with a field error; nothing is written.
#[gpui::test]
async fn qa_i1_save_without_name_fails_correctly(cx: &mut TestAppContext) {
    let c = Collection::new();
    crate::trust::WorkspaceTrust::trust_created(&c.dir);
    let (_app, db, vcx) = open_db(cx, &c, Vec::new());
    click(vcx, "db-new");
    click(vcx, &kind_chip("mysql"));
    type_into(vcx, "db-field-Name", "");
    type_into(vcx, "db-field-Host", "127.0.0.1");
    click(vcx, "db-form-save");
    vcx.run_until_parked();
    assert!(
        db.read_with(vcx, |v, _| v.e2e_form_error()).is_some(),
        "an empty name shows a field error"
    );
    assert!(
        !c.dir.join("connections/databases").exists() || {
            std::fs::read_dir(c.dir.join("connections/databases"))
                .unwrap()
                .count()
                == 0
        }
    );
}

/// I1.6 Copy from another collection: the picker lists the recent collection's
/// connections; picking one fills the form (no credentials); Save writes it here.
#[gpui::test]
async fn qa_i1_copy_from_another_collection(cx: &mut TestAppContext) {
    let other = Collection::new();
    other.file("rigel.toml", "name = \"Billing\"\nformat = 1\n");
    other.file(
        "connections/databases/ledger.toml",
        "kind = \"mysql\"\nhost = \"db.billing.local\"\nport = 3307\ndatabase = \"ledger\"\nuser = \"svc\"\n",
    );
    let c = Collection::new();
    crate::trust::WorkspaceTrust::trust_created(&c.dir);
    let (_app, db, vcx) = open_db(cx, &c, vec![other.dir.clone()]);
    click(vcx, "db-new");
    click(vcx, "db-copy-from");
    wait_until(vcx, "the picker", |c| shown(c, "db-copy-item-0"));
    click(vcx, "db-copy-item-0");
    wait_until(vcx, "the copied form", |c| {
        db.read_with(c, |v, cx| v.e2e_form_field("Host", cx)) == "db.billing.local"
    });
    click(vcx, "db-form-save");
    let file = c.dir.join("connections/databases/ledger.toml");
    wait_until(vcx, "the copy saved here", |_| file.exists());
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(
        text.contains("db.billing.local") && text.contains("3307"),
        "{text}"
    );
}
