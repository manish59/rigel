//! `rigel db` end to end against a SQLite file connection.

use std::path::Path;
use std::process::{Command, Output};

fn rigel(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(args)
        .env("RIGEL_TRUST", "1")
        .env_remove("RIGEL_SECRET_DB_PASSWORD")
        .output()
        .unwrap()
}

fn setup(dir: &Path) -> String {
    std::fs::write(dir.join("rigel.toml"), "name = \"t\"\n").unwrap();
    std::fs::write(dir.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
    std::fs::create_dir_all(dir.join("connections/databases")).unwrap();
    let db = dir.join("app.db");
    std::fs::write(
        dir.join("connections/databases/local.toml"),
        format!("kind = \"sqlite\"\ndatabase = '{}'\n", db.display()),
    )
    .unwrap();
    dir.to_string_lossy().into_owned()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn list_query_schema_and_write_guard() {
    let dir = tempfile::tempdir().unwrap();
    let c = setup(dir.path());

    let o = rigel(&["db", "list", &c]);
    assert!(o.status.success(), "{o:?}");
    assert!(out(&o).contains("local\tsqlite"), "{}", out(&o));

    // The database does not exist yet and a read-only connection never creates files.
    let o = rigel(&["db", "query", &c, "local", "--sql", "SELECT 1"]);
    assert!(!o.status.success());

    // --allow-writes creates and fills it.
    for sql in [
        "CREATE TABLE t (id INTEGER PRIMARY KEY, n TEXT)",
        "INSERT INTO t (n) VALUES ('a'), ('b'), ('c')",
    ] {
        let o = rigel(&["db", "query", &c, "local", "--sql", sql, "--allow-writes"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }

    let o = rigel(&[
        "db",
        "query",
        &c,
        "local",
        "--sql",
        "SELECT id, n FROM t WHERE id > ? ORDER BY id",
        "--param",
        "1",
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out(&o), "id | n\n---+--\n2  | b\n3  | c\n");

    let o = rigel(&[
        "db",
        "query",
        &c,
        "local",
        "--sql",
        "SELECT id, n FROM t ORDER BY id",
        "--format",
        "csv",
        "--max-rows",
        "2",
    ]);
    assert_eq!(out(&o), "id,n\n1,a\n2,b\n");
    assert!(String::from_utf8_lossy(&o.stderr).is_empty() || o.status.success());

    let o = rigel(&[
        "--json",
        "db",
        "query",
        &c,
        "local",
        "--sql",
        "SELECT n FROM t ORDER BY id",
        "--max-rows",
        "2",
    ]);
    let v: serde_json::Value = serde_json::from_str(&out(&o)).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["data"]["rows"][1]["n"], "b");
    assert_eq!(v["data"]["truncated"], true);

    let o = rigel(&["db", "schema", &c, "local"]);
    let s = out(&o);
    assert!(s.contains("table t") && s.contains("id [pk]"), "{s}");

    // writes stay refused without the flag
    let o = rigel(&["db", "query", &c, "local", "--sql", "DELETE FROM t"]);
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("read-only"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn secrets_in_connection_files_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let c = setup(dir.path());
    std::fs::write(
        dir.path().join("connections/databases/bad.toml"),
        "kind = \"postgres\"\npassword = \"hunter2\"\n",
    )
    .unwrap();
    let o = rigel(&["db", "query", &c, "bad", "--sql", "SELECT 1"]);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("never stored"), "{err}");
    assert!(!err.contains("hunter2"), "{err}");
}

#[test]
fn multi_statement_file_runs_one_by_one_and_each_is_guarded() {
    let dir = tempfile::tempdir().unwrap();
    let c = setup(dir.path());
    let file = dir.path().join("seed.sql");
    std::fs::write(
        &file,
        "-- schema + seed\nCREATE TABLE t (id INTEGER PRIMARY KEY, n TEXT);\n\
         INSERT INTO t (n) VALUES ('a;b'), ('c');\n\
         CREATE TRIGGER trg AFTER INSERT ON t BEGIN UPDATE t SET n = upper(n) WHERE id = new.id; END;\n\
         INSERT INTO t (n) VALUES ('d');\n\
         SELECT id, n FROM t ORDER BY id;\n",
    )
    .unwrap();
    let f = file.to_string_lossy().into_owned();

    // Without --allow-writes the guard refuses.
    let o = rigel(&["db", "query", &c, "local", "--file", &f]);
    assert!(!o.status.success());

    let o = rigel(&["db", "query", &c, "local", "--file", &f, "--allow-writes"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let text = out(&o);
    assert!(
        text.contains("a;b") && text.contains("| c") && text.contains("| D"),
        "{text}"
    );

    let o = rigel(&[
        "db",
        "query",
        &c,
        "local",
        "--sql",
        "SELECT count(*) AS n FROM t; SELECT 'x' AS y",
        "--all-results",
        "--format",
        "csv",
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out(&o), "n\n3\ny\nx\n");
}

/// An untrusted collection's connections are not opened (a connection file can name any
/// host, ssh bastion and secret).
#[test]
fn untrusted_collections_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let c = setup(dir.path());
    let o = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(["db", "query", &c, "local", "--sql", "SELECT 1"])
        .env_remove("RIGEL_TRUST")
        .env("RIGEL_TRUST_FILE", dir.path().join("trusted.toml"))
        .output()
        .unwrap();
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("not trusted") && err.contains("--trust"),
        "{err}"
    );
    // `list` only reads names and stays available.
    let o = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(["db", "list", &c])
        .env_remove("RIGEL_TRUST")
        .env("RIGEL_TRUST_FILE", dir.path().join("trusted.toml"))
        .output()
        .unwrap();
    assert!(o.status.success());
}

/// A connection tagged with environments refuses the others, naming itself and where it
/// exists, in `rigel db` and in `rigel run` (db items).
#[test]
fn connection_outside_its_environments_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let c = setup(dir.path());
    std::fs::write(
        dir.path().join("connections/databases/local.toml"),
        "kind = \"sqlite\"\ndatabase = \":memory:\"\nenvironments = [\"dev\", \"staging\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("environments")).unwrap();
    for e in ["dev", "prod"] {
        std::fs::write(
            dir.path().join(format!("environments/{e}.toml")),
            format!("name = \"{e}\"\n"),
        )
        .unwrap();
    }
    let o = rigel(&["db", "query", &c, "local", "-e", "dev", "--sql", "SELECT 1"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let o = rigel(&[
        "db", "query", &c, "local", "-e", "prod", "--sql", "SELECT 1",
    ]);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains(
            "connection `local` is not available in environment 'prod' (it exists in dev, staging)"
        ),
        "{err}"
    );

    std::fs::write(
        dir.path().join("q.req.toml"),
        "name = \"q\"\nkind = \"db\"\n[db]\nconnection = \"local\"\nsql = \"SELECT 1 AS one\"\n",
    )
    .unwrap();
    let o = rigel(&["run", &c, "-e", "dev"]);
    let all = format!("{}{}", out(&o), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success(), "{all}");
    let o = rigel(&["run", &c, "-e", "prod"]);
    let all = format!("{}{}", out(&o), String::from_utf8_lossy(&o.stderr));
    assert!(!o.status.success(), "{all}");
    assert!(
        all.contains("connection `local` is not available in environment 'prod'"),
        "{all}"
    );
}

/// RIGEL-AUDIT-084: a host policy does not refuse every db item at preflight. A db item has
/// no URL; the host it reaches is checked when the connection opens.
#[test]
fn host_policy_checks_db_items_at_connect_not_preflight() {
    let dir = tempfile::tempdir().unwrap();
    let c = setup(dir.path());
    std::fs::write(
        dir.path().join("connections/databases/local.toml"),
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("q.req.toml"),
        "name = \"q\"\nkind = \"db\"\n[db]\nconnection = \"local\"\nsql = \"SELECT 1 AS one\"\n",
    )
    .unwrap();
    let policy = dir.path().join("org-policy.toml");
    std::fs::write(
        &policy,
        "version = 1\n[[rule]]\nid = \"hosts\"\nallow_hosts = [\"api.example.com\"]\n",
    )
    .unwrap();
    let o = rigel(&["run", &c, "--policy", policy.to_str().unwrap()]);
    let all = format!("{}{}", out(&o), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success(), "{all}");
    assert!(!all.contains("could not be determined"), "{all}");

    // The host is still checked when the connection opens.
    std::fs::write(
        dir.path().join("connections/databases/remote.toml"),
        "kind = \"postgres\"\nhost = \"db.blocked.invalid\"\nport = 5432\ndatabase = \"x\"\nuser = \"u\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("q.req.toml"),
        "name = \"q\"\nkind = \"db\"\n[db]\nconnection = \"remote\"\nsql = \"SELECT 1\"\n",
    )
    .unwrap();
    let o = rigel(&["run", &c, "--policy", policy.to_str().unwrap()]);
    let all = format!("{}{}", out(&o), String::from_utf8_lossy(&o.stderr));
    assert!(!o.status.success(), "{all}");
    assert!(
        all.contains("db.blocked.invalid") && all.contains("org/hosts"),
        "{all}"
    );
}
