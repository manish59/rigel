use super::*;
use crate::fs::{COLLECTION_FILE, FsError, load_collection, save_environment};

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
fn a_collection_outside_a_project_is_an_error() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("api");
    collection(&root, "");
    write(&root.join("environments/dev.toml"), "name = \"dev\"\n");
    assert!(matches!(
        context_for(&root),
        Err(FsError::NotInProject(p)) if p == root
    ));
    let e = load_collection(&root).unwrap_err().to_string();
    assert!(e.contains("rigel new project"), "{e}");
    assert!(Project::for_collection(&root).is_err());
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
    // Notes for AI agents: written once, a user's own file is kept.
    let agents = std::fs::read_to_string(root.join(AGENTS_FILE)).unwrap();
    assert!(agents.contains("rigel validate") && agents.contains("file-format.md"));
    std::fs::write(root.join(AGENTS_FILE), "mine").unwrap();
    write_agents_notes(&root).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(AGENTS_FILE)).unwrap(),
        "mine"
    );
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
        let ctx = context_for(c).unwrap();
        assert_eq!(ctx.project_root, root);
        assert_eq!(ctx.env_dir, root.join("environments"));
        assert_eq!(ctx.connections_root, root.join("connections"));
        assert!(
            ctx.connection_dir("databases")
                .join("orders-db.toml")
                .is_file()
        );
        assert_eq!(ctx.id, meta.id);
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
        context_for(&payments).unwrap().selected_environment(),
        Some("staging")
    );
    assert!(create_project(&root, "again").is_err());
}

#[test]
fn a_collections_own_folders_are_not_read() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("work");
    let inner = root.join("inner");
    collection(&inner, "");
    write(&inner.join("environments/dev.toml"), "name = \"dev\"\n");
    write(&inner.join("databases/app.toml"), "kind = \"sqlite\"\n");
    create_project(&root, "Work").unwrap();
    let ctx = context_for(&inner).unwrap();
    assert_eq!(ctx.env_dir, root.join("environments"));
    assert_eq!(ctx.connections_root, root.join("connections"));
    let names: Vec<String> = load_collection(&inner)
        .unwrap()
        .environments
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, ["local"]);
}

#[test]
fn a_broken_project_file_is_an_error_when_loading() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("p");
    write(&root.join(PROJECT_FILE), "name = [\n");
    let c = root.join("collections/a");
    collection(&c, "");
    assert!(load_collection(&c).is_err());
    assert!(context_for(&c).is_err());
}

#[test]
fn personal_overlay_replaces_and_adds_values() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("api");
    collection(&root, "");
    write(&root.join(PROJECT_FILE), "name = \"Api\"\nid = \"api\"\n");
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
    let ctx = context_for(&root).unwrap();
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
fn path_scope_is_stable_and_windows_spellings_agree() {
    // FNV-1a 64 of the path text (scope of a project file without an `id`).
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
