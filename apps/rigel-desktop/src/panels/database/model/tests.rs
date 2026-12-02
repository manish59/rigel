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

#[test]
fn form_builds_references_only() {
    let mut f = Form {
        kind: "postgres".into(),
        name: "app".into(),
        host: "{{db_host}}".into(),
        port: "5432".into(),
        database: "shop".into(),
        user: "tester".into(),
        password_var: "DB_PASSWORD".into(),
        ..Form::default()
    };
    let (name, cfg) = build_config(&f).unwrap();
    assert_eq!(name, "app");
    let toml = cfg.to_toml().unwrap();
    assert!(toml.contains("password_var = \"DB_PASSWORD\""));
    assert!(!cfg.allow_writes, "new connections are read-only");

    for bad in ["hunter2!", "p@ss word", "a=b", "s3cr3t/x"] {
        f.password_var = bad.into();
        assert!(
            build_config(&f).unwrap_err().contains("NAME of a secret"),
            "{bad}"
        );
    }
    f.password_var.clear();
    assert!(build_config(&f).is_ok());
    f.port = "abc".into();
    assert!(build_config(&f).is_err());
    f.port = "{{port}}".into();
    assert!(build_config(&f).is_ok());
    f.host.clear();
    assert!(build_config(&f).is_err());
    f.url_var = "DB_URL".into();
    assert!(build_config(&f).is_ok());
    f.name = "../x".into();
    assert!(build_config(&f).is_err());

    let lite = Form {
        kind: "sqlite".into(),
        name: "l".into(),
        ..Form::default()
    };
    assert!(build_config(&lite).is_err());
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
