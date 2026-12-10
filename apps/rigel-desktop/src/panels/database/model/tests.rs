use super::*;
use rigel_db::core::{SchemaNode, TableInfo, TableKind};

fn col(name: &str, ty: &str, pk: bool) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        data_type: ty.into(),
        nullable: !pk,
        primary_key: pk,
        default: None,
    }
}

fn schema() -> SchemaInfo {
    SchemaInfo {
        databases: vec!["main".into()],
        schemas: vec![SchemaNode {
            name: "main".into(),
            tables: vec![
                TableInfo {
                    name: "users".into(),
                    kind: TableKind::Table,
                    columns: vec![
                        col("id", "INTEGER", true),
                        col("email", "TEXT", false),
                        col("name", "TEXT", false),
                    ],
                    indexes: vec![],
                },
                TableInfo {
                    name: "orders".into(),
                    kind: TableKind::Table,
                    columns: vec![col("id", "INTEGER", true), col("user_id", "INTEGER", false)],
                    indexes: vec![],
                },
            ],
        }],
    }
}

fn gcol(name: &str) -> Column {
    Column {
        name: name.into(),
        type_name: "T".into(),
    }
}

#[test]
fn splitter_respects_quotes_comments_and_dollars() {
    let sql = "select 'a;b'; -- c;d\nselect \"x;y\";/* ; */ select $$ ; $$; select 1";
    let v: Vec<String> = split_statements(sql).into_iter().map(|s| s.text).collect();
    assert_eq!(v.len(), 4, "{v:?}");
    assert!(v[0].contains("'a;b'"));
    assert!(v[2].contains("$$ ; $$"));
    assert_eq!(v[3], "select 1");
    assert!(split_statements("  ;; -- only a comment\n").is_empty());
}

#[test]
fn statement_at_caret() {
    let sql = "select 1;\nselect 2;\nselect 3";
    let st = split_statements(sql);
    assert_eq!(statement_at(&st, 3).unwrap().text, "select 1");
    assert_eq!(statement_at(&st, 14).unwrap().text, "select 2");
    let st = split_statements("select 1;\n  ");
    assert_eq!(statement_at(&st, 11).unwrap().text, "select 1");
}

#[test]
fn write_guard_decisions() {
    let r = |s: &str| vec![s.to_owned()];
    assert_eq!(
        guard(&r("SELECT 1"), "sqlite", false, true, false),
        Guard::Run
    );
    assert!(matches!(
        guard(&r("DELETE FROM t"), "sqlite", false, false, false),
        Guard::Refused(_)
    ));
    // A write hidden after a read in a script is still caught.
    assert!(matches!(
        guard(
            &["SELECT 1".into(), "DROP TABLE t".into()],
            "postgres",
            false,
            false,
            false
        ),
        Guard::Refused(_)
    ));
    assert_eq!(
        guard(&r("UPDATE t SET a=1"), "mysql", true, false, false),
        Guard::Run
    );
    assert!(matches!(
        guard(&r("UPDATE t SET a=1"), "mysql", true, true, false),
        Guard::NeedsConfirm { .. }
    ));
    assert_eq!(
        guard(&r("UPDATE t SET a=1"), "mysql", true, true, true),
        Guard::Run
    );
    // Reads never need confirmation, even in production.
    assert_eq!(
        guard(&r("SELECT * FROM t"), "mysql", false, true, false),
        Guard::Run
    );
    assert!(confirm_matches(" prod-db ", "prod-db"));
    assert!(!confirm_matches("prod", "prod-db"));
    assert!(!confirm_matches("", ""));
}

#[test]
fn completion_candidates() {
    let s = schema();
    let t = "SELECT em FROM users";
    let c = candidates(t, 9, Some(&s), 10);
    assert_eq!(c[0].label, "email");
    assert_eq!(c[0].kind, CompKind::Column);

    let t = "SELECT * FROM us";
    let c = candidates(t, t.len(), Some(&s), 10);
    assert_eq!(c[0].label, "users");
    assert_eq!(c[0].kind, CompKind::Table);

    let t = "select u. from users u";
    let c = candidates(t, 9, Some(&s), 10);
    let names: Vec<_> = c.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(names, ["id", "email", "name"]);

    let t = "select u.na from users as u";
    let c = candidates(t, 11, Some(&s), 10);
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].label, "name");

    let c = candidates("sel", 3, None, 10);
    assert_eq!(c[0].label, "SELECT");
    assert!(candidates("", 0, Some(&s), 10).is_empty());
    assert!(
        candidates("users", 5, Some(&s), 10)
            .iter()
            .all(|c| c.label != "users")
    );
}

#[test]
fn referenced_tables_with_aliases() {
    let r = referenced_tables("select * from main.users u join orders as o on o.user_id = u.id");
    assert_eq!(
        r,
        vec![("u".into(), "users".into()), ("o".into(), "orders".into())]
    );
    let r = referenced_tables("select * from users where id = 1");
    assert_eq!(r, vec![("users".into(), "users".into())]);
}

#[test]
fn grid_paging_extend_and_exports() {
    let mut g = Grid::begin(vec![gcol("id"), gcol("note")]);
    let mk = |a: i64, b: i64| -> Vec<Vec<DbValue>> {
        (a..b)
            .map(|i| {
                vec![
                    DbValue::Int(i),
                    if i % 2 == 0 {
                        DbValue::Null
                    } else {
                        DbValue::Text(format!("a,\"b\"\n{i}"))
                    },
                ]
            })
            .collect()
    };
    g.push_batch(mk(0, 4));
    g.truncated = true;
    assert_eq!(g.rows.len(), 4);
    // "Load more": the server resends rows 0..8; the first four are dropped.
    g.begin_extend();
    assert!(!g.truncated);
    g.push_batch(mk(0, 3));
    g.push_batch(mk(3, 8));
    assert_eq!(g.rows.len(), 8);
    assert_eq!(g.rows[7][0], DbValue::Int(7));

    let csv = g.to_csv();
    assert!(
        csv.starts_with("id,note\r\n0,\r\n1,\"a,\"\"b\"\"\n1\"\r\n"),
        "{csv}"
    );
    let json: serde_json::Value = serde_json::from_str(&g.to_json()).unwrap();
    assert_eq!(json.as_array().unwrap().len(), 8);
    assert!(json[0]["note"].is_null());
    assert_eq!(g.cell_text(0, 1).as_deref(), Some(""));
    assert_eq!(g.row_text(1).unwrap(), "1\ta,\"b\" 1");
    assert!(g.row_as_json(1).unwrap().contains("\"id\": 1"));
}

#[test]
fn grid_handles_100k_rows_quickly() {
    let mut g = Grid::begin(vec![gcol("n"), gcol("s")]);
    let t = std::time::Instant::now();
    for chunk in 0..100 {
        let rows = (0..1000)
            .map(|i| {
                vec![
                    DbValue::Int(chunk * 1000 + i),
                    DbValue::Text("x".repeat(20)),
                ]
            })
            .collect();
        g.push_batch(rows);
    }
    assert_eq!(g.rows.len(), 100_000);
    assert!(g.cell_label(99_999, 0).is_some());
    assert!(g.to_csv().len() > 100_000);
    assert!(t.elapsed().as_secs() < 5);
}

#[test]
fn grid_resize_is_clamped() {
    let mut g = Grid::begin(vec![gcol("a")]);
    g.set_width(0, 3.0);
    assert_eq!(g.widths[0], MIN_COL);
    g.set_width(0, 5000.0);
    assert_eq!(g.widths[0], 1200.0);
    g.set_width(9, 10.0);
}

#[test]
fn tree_is_lazy() {
    let conns = vec![
        ("app".to_owned(), "sqlite".to_owned()),
        ("b".into(), "mysql".into()),
    ];
    let mut states = HashMap::new();
    let mut open: HashSet<String> = HashSet::new();
    assert_eq!(flatten(&conns, &open, &states).len(), 2);

    open.insert(conn_key("app"));
    let rows = flatten(&conns, &open, &states);
    assert_eq!(rows[1].label, "Loading…");

    states.insert("app".into(), SchemaState::Ready(schema()));
    let rows = flatten(&conns, &open, &states);
    assert_eq!(rows[1].kind, RowKind::Schema);
    assert_eq!(rows.len(), 3, "tables hidden until the schema is open");

    open.insert(schema_key("app", "main"));
    let rows = flatten(&conns, &open, &states);
    assert_eq!(rows.iter().filter(|r| r.kind == RowKind::Table).count(), 2);
    assert!(rows.iter().all(|r| r.kind != RowKind::Column));

    open.insert(table_key("app", "main", "users"));
    let rows = flatten(&conns, &open, &states);
    let cols: Vec<_> = rows.iter().filter(|r| r.kind == RowKind::Column).collect();
    assert_eq!(cols.len(), 3);
    assert!(cols[0].detail.contains("PK"));

    states.insert("b".into(), SchemaState::Failed("boom".into()));
    open.insert(conn_key("b"));
    assert!(
        flatten(&conns, &open, &states)
            .iter()
            .any(|r| r.label == "boom")
    );
}

fn pg_form() -> Form {
    Form {
        kind: "postgres".into(),
        name: "app".into(),
        host: "{{db_host}}".into(),
        port: "5432".into(),
        database: "shop".into(),
        user: "tester".into(),
        ..Form::default()
    }
}

#[test]
fn form_fields_follow_the_kind() {
    use Field::*;
    for k in ["postgres", "mysql", "mssql"] {
        assert_eq!(
            fields_for(k, false),
            vec![Name, Host, Port, Database, User, Password],
            "{k}"
        );
        // SQL kinds have no URL mode.
        assert_eq!(fields_for(k, true), fields_for(k, false), "{k}");
    }
    assert_eq!(fields_for("sqlite", false), vec![Name, File]);
    assert_eq!(
        fields_for("dynamodb", false),
        vec![Name, Region, Endpoint, Profile]
    );
    for k in ["mongodb", "redis"] {
        assert!(offers_url(k));
        assert_eq!(fields_for(k, true), vec![Name, Url, Database], "{k}");
        assert!(fields_for(k, false).contains(&Host), "{k}");
    }
    assert_eq!(field_label("redis", Database, false), "DB index");
    assert_eq!(field_label("postgres", Password, false), "Password");
    assert_eq!(field_label("postgres", Password, true), "Password variable");
    assert_eq!(default_port("mysql"), Some(3306));
    assert_eq!(default_port("sqlite"), None);
    // Hints read as examples, so an empty form never looks filled in.
    for (k, _, _) in KINDS {
        for f in fields_for(k, false).into_iter().chain(fields_for(k, true)) {
            let h = field_hint(k, f, false);
            assert!(
                h.starts_with("e.g.") || h.starts_with("optional") || h.starts_with("saved"),
                "{k} {f:?}: {h}"
            );
        }
    }
}

#[test]
fn typed_password_becomes_a_reference() {
    let mut f = pg_form();
    f.password = "hunter2 with space".into();
    let b = build_config(&f).unwrap();
    assert_eq!(b.name, "app");
    assert_eq!(b.config.password_var.as_deref(), Some("DB_APP_PASSWORD"));
    // BUG-021: a plain user name stays in the file; only the password is a secret.
    assert_eq!(b.config.user.as_deref(), Some("tester"));
    assert!(b.config.user_var.is_none());
    assert_eq!(
        b.secrets,
        vec![(
            "DB_APP_PASSWORD".to_owned(),
            "hunter2 with space".to_owned()
        )]
    );
    let toml = b.config.to_toml().unwrap();
    assert!(
        toml.contains("user = \"tester\"") && !toml.contains("user_var"),
        "{toml}"
    );
    assert!(
        toml.contains("password_var = \"DB_APP_PASSWORD\""),
        "{toml}"
    );
    assert!(!toml.contains("hunter2"), "{toml}");
    assert!(!format!("{b:?}").contains("hunter2"));
    assert!(!format!("{f:?}").contains("hunter2"));
    assert!(!b.config.allow_writes, "new connections are read-only");
    // No password typed: no reference, nothing for the keychain.
    f.password.clear();
    f.user.clear();
    let b = build_config(&f).unwrap();
    assert!(b.config.password_var.is_none() && b.secrets.is_empty());
    assert!(b.config.user_var.is_none());
}

#[test]
fn existing_secret_variable_is_a_name_only() {
    let mut f = pg_form();
    f.existing_secret = true;
    f.password = "PG_PASSWORD".into();
    let b = build_config(&f).unwrap();
    assert_eq!(b.config.password_var.as_deref(), Some("PG_PASSWORD"));
    // Only the typed user name goes to the keychain.
    assert!(
        b.secrets.iter().all(|(n, _)| n == "DB_APP_USER"),
        "{:?}",
        b.secrets.len()
    );
    for bad in ["hunter2!", "p@ss word", "a=b", "s3cr3t/x"] {
        f.password = bad.into();
        let e = build_config(&f).unwrap_err();
        assert_eq!(e.field, Some(Field::Password));
        assert!(e.msg.contains("NAME of a secret"), "{bad}");
    }
}

#[test]
fn form_validation_points_at_the_field() {
    let mut f = pg_form();
    f.port = "abc".into();
    assert_eq!(build_config(&f).unwrap_err().field, Some(Field::Port));
    f.port = "70000".into();
    assert_eq!(build_config(&f).unwrap_err().field, Some(Field::Port));
    f.port = "{{port}}".into();
    assert!(build_config(&f).is_ok());
    f.port.clear();
    assert!(build_config(&f).unwrap().config.port.is_none());
    f.host = "  ".into();
    assert_eq!(build_config(&f).unwrap_err().field, Some(Field::Host));
    f.host = "localhost".into();
    for bad in ["", "../x", "a/b", ".hidden"] {
        f.name = bad.into();
        assert_eq!(
            build_config(&f).unwrap_err().field,
            Some(Field::Name),
            "{bad}"
        );
    }

    let lite = Form {
        kind: "sqlite".into(),
        name: "l".into(),
        host: "ignored".into(),
        ..Form::default()
    };
    assert_eq!(build_config(&lite).unwrap_err().field, Some(Field::File));
    let lite = Form {
        file: "/tmp/app.sqlite".into(),
        ..lite
    };
    let b = build_config(&lite).unwrap();
    assert_eq!(b.config.database.as_deref(), Some("/tmp/app.sqlite"));
    assert!(b.config.host.is_none(), "fields of other kinds are ignored");

    let mut redis = Form {
        kind: "redis".into(),
        name: "cache".into(),
        host: "localhost".into(),
        port: "6379".into(),
        database: "x".into(),
        ..Form::default()
    };
    assert_eq!(
        build_config(&redis).unwrap_err().field,
        Some(Field::Database)
    );
    redis.database = "2".into();
    assert_eq!(
        build_config(&redis).unwrap().config.database.as_deref(),
        Some("2")
    );
    redis.use_url = true;
    assert_eq!(build_config(&redis).unwrap_err().field, Some(Field::Url));
    redis.url = "redis://:s3cret@cache:6379".into();
    let b = build_config(&redis).unwrap();
    assert_eq!(b.config.url_var.as_deref(), Some("DB_CACHE_URL"));
    assert!(b.config.host.is_none());
    assert!(!b.config.to_toml().unwrap().contains("s3cret"));

    let mut dyn_ = Form {
        kind: "dynamodb".into(),
        name: "tables".into(),
        ..Form::default()
    };
    assert_eq!(build_config(&dyn_).unwrap_err().field, Some(Field::Region));
    dyn_.region = "us-east-1".into();
    dyn_.endpoint = "localhost:8000".into();
    assert_eq!(
        build_config(&dyn_).unwrap_err().field,
        Some(Field::Endpoint)
    );
    dyn_.endpoint = "http://localhost:8000".into();
    dyn_.profile = "dev".into();
    let c = build_config(&dyn_).unwrap().config;
    assert_eq!(
        c.options.get("region").map(String::as_str),
        Some("us-east-1")
    );
    assert_eq!(
        c.options.get("endpoint").map(String::as_str),
        Some("http://localhost:8000")
    );
    assert_eq!(c.options.get("profile").map(String::as_str), Some("dev"));
}

#[test]
fn secret_names_are_valid_and_bounded() {
    assert_eq!(
        secret_var_name("orders-db", "PASSWORD"),
        "DB_ORDERS_DB_PASSWORD"
    );
    let long = secret_var_name(&"x".repeat(200), "PASSWORD");
    assert!(long.len() <= 64 && valid_secret_name(&long), "{long}");
    assert!(valid_secret_name(&secret_var_name("my db (prod)", "URL")));
}

#[test]
fn starters_and_friendly_errors() {
    assert!(starter_query("sqlite", None).contains("sqlite_master"));
    assert!(starter_query("postgres", None).contains("information_schema"));
    assert!(starter_query("redis", None).contains("\"scan\""));
    // Per engine: MongoDB finds, DynamoDB scans; a placeholder target without a schema.
    let m = starter_query("mongodb", None);
    assert!(
        m.contains("\"find\"") && m.contains("your_collection"),
        "{m}"
    );
    let d = starter_query("dynamodb", None);
    assert!(d.contains("\"scan\"") && d.contains("your_table"), "{d}");
    let s = schema();
    assert!(starter_query("mongodb", Some(&s)).contains("\"find\""));
    for (raw, want) in [
        (
            "error connecting: Connection refused (os error 61)",
            "Cannot reach",
        ),
        (
            "password authentication failed for user \"x\"",
            "user name or password",
        ),
        (
            "error returned from database: (code: 14) unable to open database file",
            "SQLite file",
        ),
        (
            "failed to lookup address information: nodename nor servname provided",
            "Unknown host",
        ),
    ] {
        let kind = if raw.contains("code: 14") {
            "sqlite"
        } else {
            "postgres"
        };
        let m = friendly_error(kind, raw);
        assert!(m.contains(want) && m.contains(raw), "{m}");
    }
    assert_eq!(friendly_error("postgres", "weird"), "weird");
}

#[test]
fn sqlite_paths_are_taken_from_the_root() {
    // Absolute on every OS (a bare "/coll" has no drive letter on Windows).
    let base = std::env::temp_dir();
    let root = base.join("coll");
    let root = root.as_path();
    assert_eq!(
        std::path::PathBuf::from(sqlite_path(root, "data/app.db")),
        root.join("data").join("app.db")
    );
    let abs = base.join("abs").join("app.db");
    let abs = abs.to_string_lossy();
    assert_eq!(sqlite_path(root, &abs), abs);
    assert_eq!(sqlite_path(root, "{{db_file}}"), "{{db_file}}");
    assert_eq!(sqlite_path(root, ":memory:"), ":memory:");
}

#[test]
fn snippets_and_identifiers() {
    let s = test_snippet("app", "SELECT * FROM users WHERE name = 'a\"b';");
    assert!(
        s.starts_with(
            "const rows = await pm.db.query(\"app\", \"SELECT * FROM users WHERE name = 'a\\\"b'\", []);"
        ),
        "{s}"
    );
    assert!(s.contains("pm.expect(rows.length)"));
    assert_eq!(quote_ident("postgres", "Users"), "\"Users\"");
    assert_eq!(quote_ident("mysql", "my table"), "`my table`");
    assert_eq!(quote_ident("mssql", "t"), "t");
    assert_eq!(
        preview_sql("sqlite", "main", "users"),
        "SELECT * FROM users LIMIT 100"
    );
    assert_eq!(
        preview_sql("postgres", "public", "Users"),
        "SELECT * FROM public.\"Users\" LIMIT 100"
    );
    assert!(preview_sql("mssql", "dbo", "t").starts_with("SELECT TOP 100"));
    assert!(preview_sql("mongodb", "", "users").contains("\"find\""));
}

#[test]
fn history_dedupes_and_caps() {
    let mut h = Vec::new();
    let e = |s: &str| HistoryEntry {
        sql: s.into(),
        ok: true,
        ms: 1,
    };
    push_history(&mut h, e("a"));
    push_history(&mut h, e("b"));
    push_history(&mut h, e("a"));
    assert_eq!(
        h.iter().map(|x| x.sql.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    for i in 0..300 {
        push_history(&mut h, e(&format!("q{i}")));
    }
    assert_eq!(h.len(), HISTORY_CAP);
    assert_eq!(h[0].sql, "q299");
}

#[test]
fn variable_references_are_found() {
    assert_eq!(slug("--"), "db");
    assert_eq!(whole_ref(" {{ db_host }} "), Some("db_host"));
    assert_eq!(whole_ref("{{a}}:{{b}}"), None);
    let mut c = ConnectionConfig::new("postgres");
    c.host = Some("{{h}}".into());
    c.port = Some(PortValue::Text("{{p}}".into()));
    c.options.insert("x".into(), "{{$guid}}-{{h}}".into());
    assert_eq!(config_vars(&c), vec!["h", "p"]);
}

fn vals(v: &[(Field, &str)]) -> HashMap<Field, String> {
    v.iter().map(|(f, x)| (*f, (*x).to_owned())).collect()
}

/// An environment tab's user is a plain `user` in that environment's section: it never
/// adds a top-level `user_var`, so other environments keep the Default user (BUG-021).
#[test]
fn an_environment_user_overlays_only_that_environment() {
    let f = Form {
        kind: "postgres".into(),
        name: "orders".into(),
        host: "db.local".into(),
        user: "app".into(),
        ..Form::default()
    };
    let sections = vec![
        ("dev".to_owned(), HashMap::new()),
        (
            "prod".to_owned(),
            vals(&[(Field::Host, "db.prod"), (Field::User, "p")]),
        ),
    ];
    let b = build_with_sections(&f, &sections).unwrap();
    assert!(b.config.user_var.is_none(), "no top-level user_var");
    assert_eq!(b.config.user.as_deref(), Some("app"));
    assert_eq!(b.config.env["prod"]["user"].as_str(), Some("p"));
    assert!(!b.config.env["dev"].contains_key("user"));
    assert!(b.secrets.is_empty());
    let user_in = |env: &str| b.config.for_env(Some(env)).unwrap().user;
    assert_eq!(user_in("dev").as_deref(), Some("app"));
    assert_eq!(user_in("prod").as_deref(), Some("p"));
    // And the tab shows it again.
    assert_eq!(section_values(&b.config, "prod")[&Field::User], "p");
}

/// ADR 0027: Default values plus only what each environment overrides; credentials typed
/// on an environment tab go to that environment's keychain entry.
#[test]
fn sections_hold_only_what_differs() {
    let f = Form {
        kind: "postgres".into(),
        name: "orders".into(),
        host: String::new(), // Default has no host: each environment sets one
        port: "5432".into(),
        database: "orders".into(),
        user: "app".into(),
        password: "default-pw".into(),
        ..Form::default()
    };
    // No sections: exactly the old rules (a host is required).
    let e = build_with_sections(&f, &[]).unwrap_err();
    assert_eq!(e.field, Some(Field::Host));
    let sections = vec![
        ("dev".to_owned(), vals(&[(Field::Host, "localhost")])),
        (
            "prod".to_owned(),
            vals(&[
                (Field::Host, "prod-db.internal"),
                (Field::Port, "6432"),
                (Field::Password, "prod-pw"),
                // Same as Default: not written.
                (Field::Database, "orders"),
            ]),
        ),
        ("staging".to_owned(), HashMap::new()),
    ];
    let b = build_with_sections(&f, &sections).unwrap();
    let c = &b.config;
    assert!(c.host.is_none());
    assert_eq!(c.port, Some(PortValue::Num(5432)));
    assert_eq!(c.password_var.as_deref(), Some("DB_ORDERS_PASSWORD"));
    assert_eq!(c.env["dev"]["host"].as_str(), Some("localhost"));
    assert_eq!(c.env["dev"].len(), 1);
    assert_eq!(c.env["prod"]["host"].as_str(), Some("prod-db.internal"));
    assert_eq!(c.env["prod"]["port"].as_integer(), Some(6432));
    assert!(!c.env["prod"].contains_key("database"));
    assert!(c.env["staging"].is_empty());
    assert_eq!(
        b.secrets,
        vec![
            (None, "DB_ORDERS_PASSWORD".into(), "default-pw".into()),
            (
                Some("prod".into()),
                "DB_ORDERS_PASSWORD".into(),
                "prod-pw".into()
            ),
        ]
    );
    let text = c.to_toml().unwrap();
    assert!(
        !text.contains("prod-pw") && !text.contains("default-pw"),
        "{text}"
    );
    assert!(!format!("{b:?}").contains("prod-pw"));
    // The file round-trips and resolves per environment.
    let back = ConnectionConfig::from_toml(&text).unwrap();
    assert_eq!(&back, c);
    assert!(back.available_in(Some("dev")) && back.available_in(Some("prod")));
    assert!(!back.available_in(Some("staging")), "no host in staging");
    // An environment's own values are validated and named.
    let bad = vec![("prod".to_owned(), vals(&[(Field::Port, "http")]))];
    let e = build_with_sections(&f, &bad).unwrap_err();
    assert_eq!(e.field, Some(Field::Port));
    assert!(e.msg.starts_with("prod: "), "{}", e.msg);
    // Prefill reads a section back as form values.
    let v = section_values(c, "PROD");
    assert_eq!(v[&Field::Host], "prod-db.internal");
    assert_eq!(v[&Field::Port], "6432");
}

#[test]
fn missing_variable_names_the_environment() {
    let m = missing_var_message("pg_db_host", Some("staging"));
    assert!(m.contains("{{pg_db_host}}") && m.contains("staging"), "{m}");
    assert!(missing_var_message("x", None).contains("no environment is selected"));
}
