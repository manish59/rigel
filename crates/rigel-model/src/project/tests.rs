use super::*;
use crate::fs::{COLLECTION_FILE, load_collection, save_collection_meta, save_environment};

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn collection(root: &Path, extra: &str) {
    write(
        &root.join(COLLECTION_FILE),
        &format!(
            "name = \"{}\"\n{extra}",
            root.file_name().unwrap().to_string_lossy()
        ),
    );
}

fn var(key: &str, value: &str) -> Variable {
    Variable {
        key: key.into(),
        value: value.into(),
        ..Default::default()
    }
}

fn env_vars(root: &Path, file: &str) -> Vec<(String, String, bool)> {
    crate::fs::load_environment(&root.join(file))
        .unwrap()
        .variables
        .into_iter()
        .map(|v| (v.key, v.value, v.secret))
        .collect()
}

#[test]
fn find_project_walks_up_within_bounds() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("shop");
    let deep = root.join("collections/orders/a/b");
    std::fs::create_dir_all(&deep).unwrap();
    assert_eq!(find_project(&deep), None);
    write(&root.join(PROJECT_FILE), "name = \"Shop\"\nid = \"abc\"\n");
    assert_eq!(find_project(&deep), Some(root.clone()));
    assert_eq!(find_project(&root), Some(root.clone()));

    // Further than MAX_LEVELS folders: not found.
    let far = root.join("1/2/3/4/5/6/7/8");
    std::fs::create_dir_all(&far).unwrap();
    assert_eq!(
        find_project(&root.join("1/2/3/4/5/6/7")),
        Some(root.clone())
    );
    assert_eq!(find_project(&far), None);

    // A git repository root is the last folder looked at.
    let repo = root.join("collections/repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join("api")).unwrap();
    assert_eq!(find_project(&repo.join("api")), None);
    write(&repo.join(PROJECT_FILE), "name = \"Repo\"\n");
    assert_eq!(find_project(&repo.join("api")), Some(repo.clone()));
}

#[test]
fn no_project_file_means_the_collection_is_its_own_project() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("api");
    collection(&root, "");
    let ctx = context_for(&root);
    assert!(ctx.is_implicit());
    assert_eq!(ctx.project_root, root);
    assert_eq!(ctx.env_dir, root.join("environments"));
    assert_eq!(ctx.connections_root, root);
    assert_eq!(ctx.id, path_scope(&root));
    assert_eq!(ctx.legacy_scope, ctx.id);
    assert!(!ctx.shares_environments());
    assert_eq!(ctx.selected_environment(), None);
    let p = Project::implicit(&root).unwrap();
    assert_eq!(p.meta.id, path_scope(&root));
    assert_eq!(p.meta.name, "api");
    assert_eq!(p.collections, vec![root.clone()]);
}

#[test]
fn two_collections_share_environments_and_connections() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("shop");
    let meta = create_project(&root, "Shop").unwrap();
    assert_eq!(meta.id.len(), 32);
    assert_eq!(meta.environment.as_deref(), Some("local"));
    assert!(root.join("environments/local.toml").is_file());
    let gi = std::fs::read_to_string(root.join(".gitignore")).unwrap();
    assert!(gi.contains(".rigel/") && gi.contains("environments/.local/"));
    write(
        &root.join("environments/staging.toml"),
        "name = \"staging\"\n[[variables]]\nkey = \"base_url\"\nvalue = \"https://staging\"\n",
    );
    write(
        &root.join("connections/databases/orders-db.toml"),
        "kind = \"postgres\"\n",
    );
    let orders = root.join("collections/orders");
    let payments = root.join("collections/payments");
    collection(&orders, "");
    collection(&payments, "");

    for c in [&orders, &payments] {
        let ctx = context_for(c);
        assert!(!ctx.is_implicit());
        assert_eq!(ctx.project_root, root);
        assert_eq!(ctx.env_dir, root.join("environments"));
        assert_eq!(ctx.connections_root, root.join("connections"));
        assert!(
            ctx.connection_dir("databases")
                .join("orders-db.toml")
                .is_file()
        );
        assert_eq!(ctx.id, meta.id);
        assert_eq!(ctx.legacy_scope, path_scope(c));
        assert_eq!(ctx.selected_environment(), Some("local"));
        let loaded = load_collection(c).unwrap();
        let names: Vec<&str> = loaded
            .environments
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, ["local", "staging"]);
    }

    // Saving an environment from one collection is seen by the other.
    let mut staging = load_collection(&orders).unwrap().environments[1].clone();
    staging.variables.push(var("tenant", "acme"));
    save_environment(&orders, &staging).unwrap();
    let other = load_collection(&payments).unwrap();
    assert!(
        other.environments[1]
            .variables
            .iter()
            .any(|v| v.key == "tenant")
    );

    let p = Project::for_collection(&orders).unwrap();
    assert_eq!(p.root, root);
    assert_eq!(p.collections, vec![orders.clone(), payments.clone()]);
    assert_eq!(p.environments.len(), 2);

    set_selected_environment(&root, Some("staging")).unwrap();
    assert_eq!(
        context_for(&payments).selected_environment(),
        Some("staging")
    );
    assert!(create_project(&root, "again").is_err());
}

#[test]
fn a_collection_with_its_own_folders_keeps_them_inside_a_project() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("work");
    let legacy = root.join("legacy");
    collection(&legacy, "");
    write(&legacy.join("environments/dev.toml"), "name = \"dev\"\n");
    write(&legacy.join("databases/app.toml"), "kind = \"sqlite\"\n");
    create_project(&root, "Work").unwrap();
    let ctx = context_for(&legacy);
    assert!(!ctx.is_implicit());
    assert_eq!(ctx.env_dir, legacy.join("environments"));
    assert_eq!(ctx.connections_root, legacy);
    let names: Vec<String> = load_collection(&legacy)
        .unwrap()
        .environments
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, ["dev"]);
}

#[test]
fn a_broken_project_file_is_an_error_when_loading() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("p");
    write(&root.join(PROJECT_FILE), "name = [\n");
    let c = root.join("collections/a");
    collection(&c, "");
    assert!(load_collection(&c).is_err());
    let ctx = context_for(&c);
    assert_eq!(ctx.env_dir, root.join("environments"));
    assert_eq!(ctx.id, path_scope(&root));
}

#[test]
fn personal_overlay_replaces_and_adds_values() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("api");
    collection(&root, "");
    write(
        &root.join("environments/dev.toml"),
        "[[variables]]\nkey = \"user\"\nvalue = \"shared\"\n[[variables]]\nkey = \"pw\"\nvalue = \"\"\nsecret = true\n",
    );
    write(
        &root.join("environments/.local/dev.toml"),
        "[[variables]]\nkey = \"user\"\nvalue = \"me\"\n[[variables]]\nkey = \"pw\"\nvalue = \"mine\"\n[[variables]]\nkey = \"extra\"\nvalue = \"x\"\n",
    );
    let c = load_collection(&root).unwrap();
    assert_eq!(c.environments.len(), 1, "the overlay is not an environment");
    assert_eq!(c.environments[0].variables[0].value, "shared");
    let ctx = context_for(&root);
    let env = ctx.with_overlay(&c.environments[0]).unwrap();
    let got: Vec<(&str, &str, bool)> = env
        .variables
        .iter()
        .map(|v| (v.key.as_str(), v.value.as_str(), v.secret))
        .collect();
    assert_eq!(
        got,
        [
            ("user", "me", false),
            ("pw", "mine", true),
            ("extra", "x", false)
        ]
    );
    // Saving the shared environment never writes the personal values.
    save_environment(&root, &c.environments[0]).unwrap();
    let text = std::fs::read_to_string(root.join("environments/dev.toml")).unwrap();
    assert!(!text.contains("\"me\"") && !text.contains("mine"));
}

const LEGACY: &str = "description = \"Kept\"\n\n# Defaults.\n[[variables]]\nkey = \"base_url\"\nvalue = \"http://localhost\"\n\n[[variables]]\nkey = \"token\"\nvalue = \"\"\nsecret = true\n\n[[variables]]\nkey = \"region\"\nvalue = \"eu\"\n\n[scripts.tests]\ncode = \"pm.test('x', () => {})\"\n";

#[test]
fn migration_moves_variables_environment_wins_and_is_idempotent() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("api");
    collection(&root, LEGACY);
    write(
        &root.join("environments/dev.toml"),
        "name = \"dev\"\n[[variables]]\nkey = \"base_url\"\nvalue = \"http://dev\"\n",
    );
    write(
        &root.join("environments/prod.toml"),
        "name = \"prod\"\ncolor = \"red\"\n",
    );
    let before = std::fs::read_to_string(root.join(COLLECTION_FILE)).unwrap();

    let dry = migrate_collection_variables(&root, true).unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.removed, 3);
    assert_eq!(dry.kept, [("dev".to_owned(), "base_url".to_owned())]);
    assert_eq!(dry.added.len(), 5);
    assert_eq!(dry.secrets.len(), 1);
    assert_eq!(dry.secrets[0].key, "token");
    assert_eq!(dry.secrets[0].environments, ["dev", "prod"]);
    assert_eq!(dry.secrets[0].value, None);
    assert_eq!(
        std::fs::read_to_string(root.join(COLLECTION_FILE)).unwrap(),
        before,
        "a dry run writes nothing"
    );
    assert_eq!(env_vars(&root, "environments/prod.toml"), []);

    let done = migrate_collection_variables(&root, false).unwrap();
    assert_eq!(done.added, dry.added);
    assert_eq!(
        env_vars(&root, "environments/dev.toml"),
        [
            ("base_url".into(), "http://dev".into(), false),
            ("token".into(), String::new(), true),
            ("region".into(), "eu".into(), false),
        ]
    );
    assert_eq!(
        env_vars(&root, "environments/prod.toml"),
        [
            ("base_url".into(), "http://localhost".into(), false),
            ("token".into(), String::new(), true),
            ("region".into(), "eu".into(), false),
        ]
    );
    let text = std::fs::read_to_string(root.join(COLLECTION_FILE)).unwrap();
    assert!(!text.contains("[[variables]]"), "{text}");
    assert!(text.contains("description = \"Kept\""));
    assert!(text.contains("[scripts.tests]"));
    let c = load_collection(&root).unwrap();
    assert!(c.meta.variables.is_empty());
    assert_eq!(c.meta.description.as_deref(), Some("Kept"));
    assert!(c.root.scripts.tests.is_some());
    assert_eq!(c.environments[1].color.as_deref(), Some("red"));

    let again = migrate_collection_variables(&root, false).unwrap();
    assert!(again.is_empty());
    assert!(again.added.is_empty());
}

#[test]
fn migration_without_environments_creates_local_and_reports_literal_secrets() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("api");
    collection(
        &root,
        "[[variables]]\nkey = \"k\"\nvalue = \"v\"\n[[variables]]\nkey = \"pw\"\nvalue = \"hunter2\"\nsecret = true\n",
    );
    let r = migrate_collection_variables(&root, false).unwrap();
    assert_eq!(r.created, ["local"]);
    assert_eq!(r.secrets[0].value.as_deref(), Some("hunter2"));
    assert!(
        !format!("{r:?}").contains("hunter2"),
        "Debug redacts values"
    );
    assert_eq!(
        env_vars(&root, "environments/local.toml"),
        [
            ("k".into(), "v".into(), false),
            ("pw".into(), String::new(), true),
        ]
    );
    assert!(
        !std::fs::read_to_string(root.join("environments/local.toml"))
            .unwrap()
            .contains("hunter2")
    );
}

#[test]
fn migration_in_a_project_fills_the_shared_environments() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("shop");
    create_project(&root, "Shop").unwrap();
    let c = root.join("collections/orders");
    collection(
        &c,
        "[[variables]]\nkey = \"orders_url\"\nvalue = \"http://o\"\n",
    );
    let r = migrate_collection_variables(&c, false).unwrap();
    assert_eq!(r.env_dir, root.join("environments"));
    assert_eq!(
        env_vars(&root, "environments/local.toml"),
        [("orders_url".into(), "http://o".into(), false)]
    );
    assert!(!c.join("environments").exists());
}

#[test]
fn saving_keeps_unmigrated_variables_and_never_adds_new_ones() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("api");
    collection(&root, LEGACY);
    let mut c = load_collection(&root).unwrap();
    c.meta.variables[0].value = "http://edited".into();
    c.meta.variables[1].value = "secret-value".into();
    save_collection_meta(&root, &c.meta).unwrap();
    let back = load_collection(&root).unwrap();
    assert_eq!(back.meta.variables.len(), 3);
    assert_eq!(back.meta.variables[0].value, "http://edited");
    assert_eq!(
        back.meta.variables[1].value, "",
        "secret values are blanked"
    );

    // In a project, a manifest without `[[variables]]` never gets them.
    let other = t.path().join("new");
    collection(&other, "");
    create_project(&other, "New").unwrap();
    let mut meta = load_collection(&other).unwrap().meta;
    meta.variables.push(var("x", "1"));
    save_collection_meta(&other, &meta).unwrap();
    assert!(load_collection(&other).unwrap().meta.variables.is_empty());
}

#[test]
fn saving_a_whole_collection_folds_legacy_variables_into_environments() {
    let t = tempfile::tempdir().unwrap();
    let mut c = crate::fs::tests::empty_collection(
        vec![],
        vec![Environment {
            name: "dev".into(),
            color: None,
            variables: vec![var("base_url", "http://dev")],
        }],
    );
    c.meta.variables = vec![var("base_url", "http://default"), var("tenant", "acme")];
    // Outside a project the beta.1 layout is kept.
    let plain = t.path().join("plain");
    crate::fs::save_collection(&plain, &c).unwrap();
    assert_eq!(load_collection(&plain).unwrap().meta.variables.len(), 2);
    // In a project they go into the environments.
    let root = t.path().join("imported");
    create_project(&root, "Imported").unwrap();
    std::fs::remove_file(root.join("environments/local.toml")).unwrap();
    crate::fs::save_collection(&root, &c).unwrap();
    let text = std::fs::read_to_string(root.join(COLLECTION_FILE)).unwrap();
    assert!(!text.contains("variables"), "{text}");
    assert_eq!(
        env_vars(&root, "environments/dev.toml"),
        [
            ("base_url".into(), "http://dev".into(), false),
            ("tenant".into(), "acme".into(), false),
        ]
    );
}

#[test]
fn saving_a_collection_into_a_project_merges_into_shared_environments() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("shop");
    create_project(&root, "Shop").unwrap();
    write(
        &root.join("environments/local.toml"),
        "name = \"local\"\n[[variables]]\nkey = \"a\"\nvalue = \"project\"\n",
    );
    let mut c = crate::fs::tests::empty_collection(
        vec![],
        vec![Environment {
            name: "local".into(),
            color: None,
            variables: vec![var("a", "imported"), var("b", "new")],
        }],
    );
    c.meta.name = "orders".into();
    let dest = root.join("collections/orders");
    crate::fs::save_collection(&dest, &c).unwrap();
    assert!(!dest.join("environments").exists());
    assert_eq!(
        env_vars(&root, "environments/local.toml"),
        [
            ("a".into(), "project".into(), false),
            ("b".into(), "new".into(), false),
        ]
    );
}

#[test]
fn path_scope_matches_the_old_keychain_scope() {
    // Same FNV-1a as `rigel_secrets::scope_for_root` before projects.
    assert_eq!(path_scope_text("/a", false), "07d66707b49cd92d");
    assert_eq!(
        path_scope_text(r"\\?\c:\Users\me\api\", true),
        path_scope_text(r"C:\Users\me\api", true)
    );
}

#[test]
fn project_meta_round_trips() {
    let t = tempfile::tempdir().unwrap();
    let meta = ProjectMeta {
        name: "Shop".into(),
        id: "abc".into(),
        environment: Some("staging".into()),
        secrets: SecretsCfg {
            patterns: vec!["ACME-[A-Z0-9]{32}".into()],
        },
    };
    save_project(t.path(), &meta).unwrap();
    assert_eq!(load_project(t.path()).unwrap(), meta);
    write(&t.path().join(PROJECT_FILE), "name = \"Bare\"\n");
    let bare = load_project(t.path()).unwrap();
    assert_eq!(bare.id, "");
    assert!(bare.secrets.is_empty());
    // Existing .gitignore lines are kept and not repeated.
    write(&t.path().join(".gitignore"), "target/\n.rigel/");
    write_gitignore(t.path()).unwrap();
    write_gitignore(t.path()).unwrap();
    assert_eq!(
        std::fs::read_to_string(t.path().join(".gitignore")).unwrap(),
        "target/\n.rigel/\nenvironments/.local/\n"
    );
}

#[test]
fn saving_meta_with_variables_on_a_migrated_collection_moves_them_into_environments() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    collection(root, "");
    // Outside a project the beta.1 layout is kept: `[[variables]]` in rigel.toml.
    let mut meta = load_collection(root).unwrap().meta;
    meta.variables = vec![var("kept", "1")];
    save_collection_meta(root, &meta).unwrap();
    assert!(crate::fs::has_legacy_variables(root));
    assert!(!root.join("environments").exists());
    // Migrate, make it a project; from then on variables go into environments.
    migrate_collection_variables(root, false).unwrap();
    create_project(root, "P").unwrap();
    std::fs::remove_file(root.join("environments/local.toml")).unwrap();
    let mut meta = load_collection(root).unwrap().meta;
    let mut secret = var("token", "s3cret");
    secret.secret = true;
    meta.variables = vec![var("base", "http://x"), secret];
    // No environment yet: they become `local`, the secret value blanked.
    save_collection_meta(root, &meta).unwrap();
    assert!(!crate::fs::has_legacy_variables(root));
    assert_eq!(
        env_vars(root, "environments/local.toml"),
        [
            ("base".to_owned(), "http://x".to_owned(), false),
            ("token".to_owned(), String::new(), true)
        ]
    );
    // An environment's own value wins; only missing keys are added.
    save_environment(
        root,
        &Environment {
            name: "dev".into(),
            variables: vec![var("base", "http://dev")],
            ..Default::default()
        },
    )
    .unwrap();
    save_collection_meta(root, &meta).unwrap();
    let dev = env_vars(root, "environments/dev.toml");
    assert_eq!(dev[0], ("base".to_owned(), "http://dev".to_owned(), false));
    assert_eq!(dev.len(), 2);
}
