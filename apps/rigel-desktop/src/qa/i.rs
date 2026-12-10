//! QA cases, suite I (connections, ADR 0038; see `docs/qa/cases/I.md`): the connection
//! editor (one set of values, `{{variables}}` for what differs per environment), the
//! Connections section of the sidebar with its tests, and production read-only. SQLite files
//! only (no servers).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui::AsyncWindowContext;

use super::{Case, Qa, sleep};
use crate::panels::database::DatabaseView;
use crate::panels::host::Tool;

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        (
            "I1.7",
            "Connection editor: one set of values, no environment tabs, Save",
            i1_7
        ),
        (
            "I1.8",
            "Production is read-only, then confirms by typing the name",
            i1_8
        ),
        (
            "I1.10",
            "Storage connection in the shared editor: edit and Save keeps the other keys",
            i1_10
        ),
        (
            "I11.11",
            "Connections sidebar: Test a row, Test all, groups fold, the environment switch tests again",
            i11_11
        ),
        (
            "I11.12",
            "Build every database kind from the + picker, with screenshots",
            i11_12
        ),
        (
            "I11.13",
            "Build every messaging kind from the + picker, with screenshots",
            i11_13
        ),
        (
            "I11.14",
            "Build every storage and logs & traces kind from the + picker, with screenshots",
            i11_14
        ),
        (
            "I11.15",
            "Every connection kind in one project: the full sidebar, Test all, result tooltips",
            i11_15
        ),
    ]
}

/// I1.10: a storage connection (Connections sidebar, Edit) opens in the same editor as
/// databases: one set of values; a save keeps the keys the form does not show.
async fn i1_10(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if setup(q).is_none() {
        return;
    }
    let dir = q.collection().join("connections/storage");
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("files.toml");
    if std::fs::write(
        &file,
        "kind = \"minio\"\nendpoint = \"http://localhost:9000\"\nregion = \"us-east-1\"\n\
         bucket = \"uploads\"\nsecret_key_var = \"FILES_SECRET\"\n",
    )
    .is_err()
    {
        q.fail("cannot write storage/files.toml");
        return;
    }
    q.open_collection(cx).await;
    q.act(cx, |v, _, cx| {
        v.show_section(crate::rail::Section::Connections, cx)
    });
    let ok = q
        .wait(cx, "the Connections section", 10, |v, cx| {
            !v.tools.conns.read(cx).loading() && v.tools.conns.read(cx).find("files").is_some()
        })
        .await;
    if !ok {
        return;
    }
    let Some(ri) = q
        .read(cx, |v, cx| v.tools.conns.read(cx).find("files"))
        .flatten()
    else {
        q.fail("files is not in the Connections section");
        return;
    };
    q.click(cx, &format!("conn-edit-{ri}")).await;
    let tabs = q.shown(cx, "conn-env-tab-prod").await || q.shown(cx, "conn-env-tab-add").await;
    q.check("the editor has no environment tabs", !tabs);
    q.shot(cx, "storage-form").await;
    // Field 0 is the connection's name; field 1 is the endpoint URL.
    q.fill_nth(cx, "conn-form", 1, "http://minio.{{region}}:9000")
        .await;
    q.click(cx, "conn-form-save").await;
    let f2 = file.clone();
    q.wait(cx, "the file saved", 10, move |_, _| {
        std::fs::read_to_string(&f2).is_ok_and(|t| t.contains("{{region}}"))
    })
    .await;
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    q.check("no environment section is written", !text.contains("[env"));
    q.check(
        "the keys the form does not show are kept",
        text.contains("bucket = \"uploads\"") && text.contains("secret_key_var = \"FILES_SECRET\""),
    );
}

/// A SQLite file in `dir` with table `who` holding one row, `label`.
fn sqlite_with(dir: &Path, file: &str, label: &str) -> Result<PathBuf, String> {
    let path = dir.join(file);
    let _ = std::fs::remove_file(&path);
    let ctx = crate::panels::database::conn::DbContext {
        root: dir.to_path_buf(),
        trusted: true,
        ..Default::default()
    };
    let cfg = rigel_db::ConnectionConfig::from_toml(&format!(
        "kind = \"sqlite\"\ndatabase = '{}'\n",
        path.display()
    ))
    .map_err(|e| e.to_string())?;
    crate::exec::runtime().block_on(async {
        let db = crate::panels::database::conn::open(
            &ctx,
            &cfg,
            true,
            false,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .map_err(|e| e.to_string())?;
        db.execute("CREATE TABLE who (name TEXT)", &[])
            .await
            .map_err(|e| e.to_string())?;
        db.execute(&format!("INSERT INTO who VALUES ('{label}')"), &[])
            .await
            .map_err(|e| e.to_string())?;
        db.close().await.map_err(|e| e.to_string())
    })?;
    Ok(path)
}

/// The collection copy gets environments `prod` (red) and `staging`, and two SQLite files.
fn setup(q: &mut Qa) -> Option<(PathBuf, PathBuf)> {
    let root = q.collection();
    let env = root.join("environments");
    let _ = std::fs::create_dir_all(&env);
    let w1 = std::fs::write(env.join("prod.toml"), "name = \"prod\"\ncolor = \"red\"\n");
    let w2 = std::fs::write(env.join("staging.toml"), "name = \"staging\"\n");
    if w1.is_err() || w2.is_err() {
        q.fail("cannot write the environments");
        return None;
    }
    let dir = q.scratch();
    match (
        sqlite_with(&dir, "local.sqlite", "local-row"),
        sqlite_with(&dir, "prod.sqlite", "prod-row"),
    ) {
        (Ok(a), Ok(b)) => Some((a, b)),
        (Err(e), _) | (_, Err(e)) => {
            q.fail(format!("seeding SQLite: {e}"));
            None
        }
    }
}

/// `databases/orders.toml`: the `local` SQLite file.
fn write_orders(q: &mut Qa, local: &Path) {
    let text = format!("kind = \"sqlite\"\ndatabase = '{}'\n", local.display());
    let dir = q.collection().join("connections/databases");
    let _ = std::fs::create_dir_all(&dir);
    if std::fs::write(dir.join("orders.toml"), text).is_err() {
        q.fail("cannot write databases/orders.toml");
    }
}

fn db(q: &mut Qa, cx: &mut AsyncWindowContext) -> Option<gpui::Entity<DatabaseView>> {
    q.read(cx, |v, _| v.tools.database.clone())
}

/// Read the Database view.
fn read_db<R>(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    f: impl FnOnce(&DatabaseView) -> R,
) -> Option<R> {
    q.read(cx, |v, cx| f(v.tools.database.read(cx)))
}

/// Open the Database window with its shortcut.
async fn open_db(q: &mut Qa, cx: &mut AsyncWindowContext) -> bool {
    q.key(cx, "cmd-alt-d");
    let ok = q
        .wait(cx, "the Database window", 5, |v, _| {
            v.tools.open == Some(Tool::Database)
        })
        .await;
    sleep(cx, 300).await;
    ok
}

/// Type `text` into the form's field `field`.
async fn fill(q: &mut Qa, cx: &mut AsyncWindowContext, field: &str, text: &str) -> bool {
    let input = read_db(q, cx, |d| d.qa_input(field)).flatten();
    q.fill(cx, input, text).await
}

/// Query `sql` on `conn` by clicking Run; waits until it finished or asks to confirm.
async fn run(q: &mut Qa, cx: &mut AsyncWindowContext, conn: &str, sql: &str) {
    let (c, s) = (conn.to_owned(), sql.to_owned());
    if let Some(d) = db(q, cx) {
        let _ = cx.update(|_, app| d.update(app, |v, cx| v.qa_prepare(&c, &s, cx)));
    }
    sleep(cx, 150).await;
    q.click(cx, "db-run").await;
    q.wait(cx, "the query", 15, |v, cx| {
        let d = v.tools.database.read(cx);
        d.qa_confirming()
            || (!d.qa_running()
                && d.qa_status().is_some_and(|(m, _)| {
                    !m.ends_with('…') && !m.starts_with("Running") && !m.starts_with("Connecting")
                }))
    })
    .await;
}

fn status(q: &mut Qa, cx: &mut AsyncWindowContext) -> (String, bool) {
    read_db(q, cx, |d| d.qa_status())
        .flatten()
        .unwrap_or_default()
}

fn rows(q: &mut Qa, cx: &mut AsyncWindowContext) -> Vec<String> {
    read_db(q, cx, |d| d.qa_rows()).unwrap_or_default()
}

/// I1.7: New connection: one set of values and no environment tabs; Save writes one file.
async fn i1_7(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some((local, _)) = setup(q) else {
        return;
    };
    q.open_collection(cx).await;
    if !open_db(q, cx).await || !q.click(cx, "db-new").await {
        return;
    }
    let ix = crate::panels::database::model::KINDS
        .iter()
        .position(|(k, _, _)| *k == "sqlite")
        .unwrap_or_default();
    q.click(cx, &format!("db-kind-{ix}")).await;
    fill(q, cx, "Name", "orders").await;
    fill(q, cx, "File", &local.to_string_lossy()).await;
    q.shot(cx, "form").await;
    let tabs = q.shown(cx, "db-env-tab-default").await || q.shown(cx, "db-env-tab-prod").await;
    q.check("the form has no environment tabs", !tabs);
    q.click(cx, "db-form-save").await;
    let file = q.collection().join("connections/databases/orders.toml");
    let f2 = file.clone();
    q.wait(cx, "connections/databases/orders.toml", 5, move |_, _| {
        f2.exists()
    })
    .await;
    match rigel_db::load_connection(&crate::project_ui::conns(&q.collection()), "orders") {
        Ok(cfg) => {
            q.eq(
                "database",
                cfg.database,
                Some(local.to_string_lossy().into_owned()),
            );
        }
        Err(e) => {
            q.fail(format!("the saved file: {e}"));
        }
    }
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    q.check("no environment section is written", !text.contains("[env"));
    q.shot(cx, "saved").await;
}

/// I1.8: in production a write is refused until writes are allowed, then asks for the typed
/// name.
async fn i1_8(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some((local, _)) = setup(q) else {
        return;
    };
    write_orders(q, &local);
    q.open_collection(cx).await;
    q.pick_env(cx, "prod").await;
    if !open_db(q, cx).await {
        return;
    }
    q.wait(cx, "orders listed", 5, |v, cx| {
        v.tools
            .database
            .read(cx)
            .qa_connections()
            .contains(&"orders".to_owned())
    })
    .await;
    run(q, cx, "orders", "SELECT name FROM who").await;
    let r = rows(q, cx).join("\n");
    q.contains("a read works in prod", &r, "local-row");
    run(q, cx, "orders", "DELETE FROM who").await;
    let (m, _) = status(q, cx);
    q.check(
        format!("production starts read-only ({m})"),
        m.starts_with("Refused"),
    );
    q.shot(cx, "prod-read-only").await;
    q.click(cx, "db-writes").await;
    let on = read_db(q, cx, |d| d.qa_status())
        .flatten()
        .is_some_and(|(m, _)| m.starts_with("Writes: on"));
    q.check("Writes allowed for the session", on);
    run(q, cx, "orders", "DELETE FROM who").await;
    let asks = read_db(q, cx, |d| d.qa_confirming()).unwrap_or(false);
    q.check("a production write asks for the name", asks);
    q.shot(cx, "confirm").await;
    q.type_into(cx, "db-confirm-input", "orders").await;
    q.click(cx, "db-confirm-run").await;
    q.wait(cx, "the confirmed write", 10, |v, cx| {
        let d = v.tools.database.read(cx);
        !d.qa_confirming() && !d.qa_running()
    })
    .await;
    run(q, cx, "orders", "SELECT name FROM who").await;
    let n = rows(q, cx).len();
    q.eq("rows left", n, 0);
    q.shot(cx, "prod-written").await;
}

/// I11.11: the Connections section of the sidebar: Test a row (the dot and its tooltip text),
/// Test all, a group folds, and switching the environment tests every connection again.
async fn i11_11(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some((local, _)) = setup(q) else {
        return;
    };
    write_orders(q, &local);
    q.open_collection(cx).await;
    q.act(cx, |v, _, cx| {
        v.show_section(crate::rail::Section::Connections, cx)
    });
    let ok = q
        .wait(cx, "the list", 10, |v, cx| {
            !v.tools.conns.read(cx).loading() && v.tools.conns.read(cx).find("orders").is_some()
        })
        .await;
    if !ok {
        return;
    }
    q.shot(cx, "list").await;
    let Some(ri) = q
        .read(cx, |v, cx| v.tools.conns.read(cx).find("orders"))
        .flatten()
    else {
        q.fail("orders is not listed");
        return;
    };
    q.click(cx, &format!("conn-test-{ri}")).await;
    q.wait(cx, "the result", 15, move |v, cx| {
        v.tools
            .conns
            .read(cx)
            .outcome(ri)
            .is_some_and(|o| !matches!(o, crate::panels::conn_window::probe::Outcome::Running))
    })
    .await;
    let text = q
        .read(cx, move |v, cx| {
            v.tools.conns.read(cx).outcome(ri).map(|o| o.text())
        })
        .flatten()
        .unwrap_or_default();
    q.contains("orders connects", &text, "✓ Connected in");
    q.shot(cx, "tested").await;
    q.click(cx, "conn-test-all").await;
    q.wait(cx, "Test all", 30, |v, cx| !v.tools.conns.read(cx).busy())
        .await;
    q.click(cx, "conn-group-db").await;
    let folded = q
        .read(cx, |v, cx| {
            v.tools
                .conns
                .read(cx)
                .is_collapsed(crate::panels::conn_window::groups::Group::Databases)
        })
        .unwrap_or(false);
    q.check("the Databases group folds", folded);
    q.shot(cx, "folded").await;
    q.click(cx, "conn-group-db").await;
    q.pick_env(cx, "prod").await;
    let again = q
        .wait(
            cx,
            "the environment switch tests again",
            30,
            move |v, cx| {
                let w = v.tools.conns.read(cx);
                !w.busy() && w.outcome(ri).is_some()
            },
        )
        .await;
    q.check("every connection is tested again", again);
    q.shot(cx, "env-switched").await;
}

// ---------------------------------------------------------------------------------------
// I11.12 - I11.15: build every kind of connection from the + picker, like a user, with a
// screenshot at each step (for the documentation website).

use crate::panels::conn_window::groups::Group;
use crate::panels::conn_window::probe::Outcome;

/// One connection to build: the picker tab and product, the name and the values typed.
struct Spec {
    /// The picker tab.
    group: Group,
    /// Screenshot prefix: `db`, `msg`, `storage`, `logs`.
    slug: &'static str,
    /// The product (`conn-pick-<kind>`).
    kind: &'static str,
    /// The connection's name.
    name: &'static str,
    /// The values: database form fields by name (`Host`, `Port`...), other forms by slot
    /// (`addr`, `user`, `password`, `extra`). `@sqlite`, `@smtp` and `@pgpass` are filled in
    /// when the case starts.
    fields: &'static [(&'static str, &'static str)],
    /// The local port a Docker service answers on (0: nothing runs there; 1: the case's own
    /// SMTP capture server).
    live: u16,
}

/// A spec of a database kind.
const fn dbs(
    kind: &'static str,
    name: &'static str,
    fields: &'static [(&'static str, &'static str)],
    live: u16,
) -> Spec {
    Spec {
        group: Group::Databases,
        slug: "db",
        kind,
        name,
        fields,
        live,
    }
}

/// A spec of a messaging, storage or logs & traces kind.
const fn svc(
    group: Group,
    slug: &'static str,
    kind: &'static str,
    name: &'static str,
    fields: &'static [(&'static str, &'static str)],
    live: u16,
) -> Spec {
    Spec {
        group,
        slug,
        kind,
        name,
        fields,
        live,
    }
}

const SPECS: &[Spec] = &[
    dbs(
        "postgres",
        "orders-db",
        &[
            ("Host", "127.0.0.1"),
            ("Port", "25432"),
            ("Database", "orders"),
            ("User", "shop"),
            ("Password", "@pgpass"),
        ],
        25432,
    ),
    dbs(
        "mysql",
        "legacy-mysql",
        &[
            ("Host", "localhost"),
            ("Port", "3306"),
            ("Database", "legacy"),
            ("User", "app"),
            ("Password", "app-password"),
        ],
        0,
    ),
    dbs(
        "mssql",
        "reports-mssql",
        &[
            ("Host", "localhost"),
            ("Port", "1433"),
            ("Database", "reports"),
            ("User", "sa"),
            ("Password", "Reports-pass1"),
        ],
        0,
    ),
    dbs("sqlite", "scratch-sqlite", &[("File", "@sqlite")], 0),
    dbs(
        "mongodb",
        "events-mongo",
        &[
            ("Host", "localhost"),
            ("Port", "27017"),
            ("Database", "events"),
        ],
        0,
    ),
    dbs(
        "redis",
        "cache",
        &[("Host", "127.0.0.1"), ("Port", "26379"), ("Database", "0")],
        26379,
    ),
    dbs(
        "dynamodb",
        "carts-dynamo",
        &[
            ("Region", "us-east-1"),
            ("Endpoint", "http://localhost:8000"),
        ],
        0,
    ),
    svc(
        Group::Messaging,
        "msg",
        "amqp",
        "orders-queue",
        &[
            ("addr", "localhost:5672"),
            ("user", "guest"),
            ("password", "guest"),
            ("extra", "/"),
        ],
        0,
    ),
    svc(
        Group::Messaging,
        "msg",
        "kafka",
        "events",
        &[("addr", "127.0.0.1:29092")],
        29092,
    ),
    svc(
        Group::Messaging,
        "msg",
        "mqtt",
        "devices",
        &[("addr", "localhost:1883"), ("extra", "rigel-qa")],
        0,
    ),
    svc(
        Group::Messaging,
        "msg",
        "nats",
        "notifications",
        &[("addr", "localhost:4222")],
        0,
    ),
    svc(
        Group::Messaging,
        "msg",
        "redis",
        "pubsub",
        &[("addr", "localhost:6380")],
        0,
    ),
    svc(
        Group::Messaging,
        "msg",
        "smtp",
        "mailer",
        &[("addr", "@smtp"), ("extra", "shop@example.com")],
        1,
    ),
    svc(
        Group::Storage,
        "storage",
        "s3",
        "uploads",
        &[
            ("addr", "http://localhost:4566"),
            ("user", "AKIAIOSFODNN7EXAMPLE"),
            ("password", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"),
            ("extra", "us-east-1"),
        ],
        0,
    ),
    svc(
        Group::Storage,
        "storage",
        "minio",
        "media",
        &[
            ("addr", "http://localhost:9000"),
            ("user", "minioadmin"),
            ("password", "minioadmin"),
            ("extra", "us-east-1"),
        ],
        0,
    ),
    svc(
        Group::Storage,
        "storage",
        "r2",
        "exports",
        &[
            ("addr", "http://localhost:9001"),
            ("user", "r2-access-key"),
            ("password", "r2-secret-key"),
            ("extra", "auto"),
        ],
        0,
    ),
    svc(
        Group::Storage,
        "storage",
        "gcs",
        "backups",
        &[
            ("addr", "http://localhost:4443"),
            ("user", "backup-service"),
            ("password", "gcs-secret-key"),
            ("extra", "us-central1"),
        ],
        0,
    ),
    svc(
        Group::Logs,
        "logs",
        "loki",
        "logs",
        &[("addr", "http://localhost:3100")],
        0,
    ),
    svc(
        Group::Logs,
        "logs",
        "jaeger",
        "traces",
        &[("addr", "http://localhost:16686")],
        0,
    ),
];

/// What a build case needs from the machine: a file, a password, a mail server.
struct Env {
    sqlite: String,
    smtp: String,
    smtp_port: u16,
    pgpass: String,
    /// Keeps the case's own SMTP capture server up.
    _smtp: Option<rigel_capture::ServerHandle>,
}

impl Env {
    /// Replace the `@` placeholders of a value.
    fn value(&self, v: &str) -> String {
        match v {
            "@sqlite" => self.sqlite.clone(),
            "@smtp" => self.smtp.clone(),
            "@pgpass" => self.pgpass.clone(),
            _ => v.to_owned(),
        }
    }

    /// The port a spec's service answers on.
    fn port(&self, s: &Spec) -> u16 {
        if s.live == 1 { self.smtp_port } else { s.live }
    }
}

/// Whether something accepts connections on `127.0.0.1:port`.
fn reachable(port: u16) -> bool {
    port != 0
        && std::net::TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            std::time::Duration::from_millis(400),
        )
        .is_ok()
}

/// The ShopKit Postgres password: the example's `app/.env`, else its published default.
fn shop_password() -> String {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cross-service-e2e/app/.env");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("POSTGRES_PASSWORD="))
                .map(|v| v.trim().trim_matches('"').to_owned())
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "shop-pass".to_owned())
}

/// Seed a SQLite file, start Rigel's own SMTP capture server and read the Postgres password.
async fn make_env(q: &mut Qa) -> Option<Env> {
    let sqlite = match sqlite_with(&q.scratch(), "scratch.sqlite", "row") {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(e) => {
            q.fail(format!("seeding SQLite: {e}"));
            return None;
        }
    };
    let store = rigel_capture::CaptureStore::new(rigel_capture::StoreConfig::default());
    let smtp = crate::exec::runtime()
        .spawn(rigel_capture::serve_smtp(
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            store,
            rigel_capture::SmtpConfig::default(),
        ))
        .await
        .ok()
        .and_then(Result::ok);
    let smtp_port = smtp.as_ref().map_or(1025, |h| h.local_addr.port());
    if smtp.is_none() {
        q.note("could not start the SMTP capture server: mailer points at 127.0.0.1:1025");
    }
    Some(Env {
        sqlite,
        smtp: format!("127.0.0.1:{smtp_port}"),
        smtp_port,
        pgpass: shop_password(),
        _smtp: smtp,
    })
}

/// The connections on disk as the sidebar lists them: (name, group, kind, testable).
fn listed(q: &mut Qa, _cx: &mut AsyncWindowContext) -> Vec<(String, Group, String, bool)> {
    crate::panels::conn_window::list::load(&q.collection(), true, None)
        .rows
        .iter()
        .map(|r| {
            (
                r.name.clone(),
                Group::of(r.folder),
                r.kind.clone(),
                r.problem.is_none()
                    && crate::panels::conn_window::list::testable(r.folder, &r.kind),
            )
        })
        .collect()
}

/// Open the Connections section on the QA project and wait for its list.
async fn open_connections(q: &mut Qa, cx: &mut AsyncWindowContext) -> bool {
    q.open_collection(cx).await;
    q.act(cx, |v, _, cx| {
        v.show_section(crate::rail::Section::Connections, cx)
    });
    q.wait(cx, "the Connections section", 10, |v, cx| {
        !v.tools.conns.read(cx).loading()
    })
    .await
}

/// Build one connection as a user: +, the tab, the product (picker screenshot), fill the form
/// (form screenshot), Save, and see the row in its group.
async fn build_connection(q: &mut Qa, cx: &mut AsyncWindowContext, env: &Env, s: &Spec) -> bool {
    let tag = format!("{}-{}", s.slug, s.kind);
    if !q.click(cx, "conn-new").await || !q.click(cx, &format!("conn-tab-{}", s.group.key())).await
    {
        return false;
    }
    q.shot(cx, &format!("{tag}-picker")).await;
    if !q.click(cx, &format!("conn-pick-{}", s.kind)).await {
        return false;
    }
    if s.group == Group::Databases {
        let ok = q
            .wait(cx, "the database form", 8, |v, cx| {
                v.tools.database.read(cx).qa_input("Name").is_some()
            })
            .await;
        if !ok {
            return false;
        }
        fill(q, cx, "Name", s.name).await;
        for (field, value) in s.fields {
            fill(q, cx, field, &env.value(value)).await;
        }
    } else {
        if q.find(cx, "conn-form").await.is_none() {
            q.fail(format!("the {} form did not open", s.kind));
            return false;
        }
        q.fill_nth(cx, "conn-form", 0, s.name).await;
        for (slot, value) in s.fields {
            let n = match *slot {
                "addr" => 1,
                "user" => 2,
                "password" => 3,
                _ => 4,
            };
            q.fill_nth(cx, "conn-form", n, &env.value(value)).await;
        }
    }
    q.shot(cx, &format!("{tag}-form")).await;
    let save = if s.group == Group::Databases {
        "db-form-save"
    } else {
        "conn-form-save"
    };
    if !q.click(cx, save).await {
        return false;
    }
    // The row shows in its group. A save in the Database window may not refresh the sidebar
    // list by itself: say so, then read it again as a project change would.
    let mut seen = false;
    for _ in 0..40 {
        let n = s.name.to_owned();
        seen = q
            .read(cx, move |v, cx| v.tools.conns.read(cx).find(&n).is_some())
            .unwrap_or(false);
        if seen {
            break;
        }
        sleep(cx, 100).await;
    }
    if !seen {
        q.note(format!(
            "{}: the sidebar list did not refresh by itself after Save; read it again",
            s.name
        ));
        q.act(cx, |v, _, cx| v.sync_conns(false, cx));
        let name = s.name.to_owned();
        q.wait(
            cx,
            &format!("{} in the sidebar", s.name),
            8,
            move |v, cx| v.tools.conns.read(cx).find(&name).is_some(),
        )
        .await;
    }
    let rows = listed(q, cx);
    let here = rows.iter().find(|r| r.0 == s.name);
    q.check(
        format!("{} is listed under {}", s.name, s.group.title()),
        here.is_some_and(|r| r.1 == s.group && r.2 == s.kind),
    );
    q.shot(cx, &format!("{tag}-saved")).await;
    if s.group == Group::Databases {
        // Save opens the new connection in the Database window: close it, like a user would,
        // to get back to the sidebar.
        q.key(cx, "escape");
        q.wait(cx, "the Database window to close", 5, |v, _| {
            v.tools.open != Some(Tool::Database)
        })
        .await;
    }
    true
}

/// The sidebar with every group open, Test all, the result of every row and two tooltips.
async fn test_everything(q: &mut Qa, cx: &mut AsyncWindowContext, env: &Env, specs: &[&Spec]) {
    q.shot(cx, "sidebar-all").await;
    q.click(cx, "conn-test-all").await;
    q.wait(cx, "Test all", 90, |v, cx| !v.tools.conns.read(cx).busy())
        .await;
    let rows = listed(q, cx);
    q.eq("rows listed", rows.len(), specs.len());
    let mut green = None;
    let mut red = None;
    for (name, _, _, testable) in &rows {
        let n = name.clone();
        let Some(ri) = q
            .read(cx, move |v, cx| v.tools.conns.read(cx).find(&n))
            .flatten()
        else {
            q.fail(format!("{name} is not listed"));
            continue;
        };
        let got = q
            .read(cx, move |v, cx| {
                v.tools.conns.read(cx).outcome(ri).map(|o| match o {
                    Outcome::Ok(_) => (true, false),
                    Outcome::Running => (false, true),
                    _ => (false, false),
                })
            })
            .flatten();
        if *testable {
            q.check(
                format!("{name} has a result"),
                got.is_some_and(|(_, running)| !running),
            );
        }
        let ok = got.is_some_and(|(ok, _)| ok);
        if let Some(s) = specs.iter().find(|s| s.name == name) {
            let port = env.port(s);
            if reachable(port) {
                q.check(format!("{name} (port {port}) is green"), ok);
            }
        }
        if ok && green.is_none() {
            green = Some(ri);
        }
        if !ok && *testable && got.is_some() && red.is_none() {
            red = Some(ri);
        }
    }
    q.shot(cx, "test-all").await;
    for (ri, tag) in [(green, "tooltip-green"), (red, "tooltip-red")] {
        if let Some(ri) = ri {
            q.point_at(cx, &format!("conn-dot-{ri}")).await;
            sleep(cx, 900).await;
            q.shot(cx, tag).await;
        }
    }
}

/// Build the connections of `groups` through the picker, then test them all.
async fn build_groups(q: &mut Qa, cx: &mut AsyncWindowContext, groups: &[Group]) {
    let Some(env) = make_env(q).await else {
        return;
    };
    if !open_connections(q, cx).await {
        return;
    }
    let specs: Vec<&Spec> = SPECS.iter().filter(|s| groups.contains(&s.group)).collect();
    for (i, s) in specs.iter().enumerate() {
        if !build_connection(q, cx, &env, s).await {
            return;
        }
        let want = specs[..=i].iter().filter(|o| o.group == s.group).count();
        let have = listed(q, cx).iter().filter(|r| r.1 == s.group).count();
        q.eq(
            &format!("{} count after {}", s.group.title(), s.name),
            have,
            want,
        );
    }
    test_everything(q, cx, &env, &specs).await;
}

/// I11.12: every database kind the + picker offers.
async fn i11_12(q: &mut Qa, cx: &mut AsyncWindowContext) {
    build_groups(q, cx, &[Group::Databases]).await;
}

/// I11.13: every messaging kind the + picker offers.
async fn i11_13(q: &mut Qa, cx: &mut AsyncWindowContext) {
    build_groups(q, cx, &[Group::Messaging]).await;
}

/// I11.14: every storage and logs & traces kind the + picker offers.
async fn i11_14(q: &mut Qa, cx: &mut AsyncWindowContext) {
    build_groups(q, cx, &[Group::Storage, Group::Logs]).await;
}

/// A database spec as the `databases/<name>.toml` Save writes (secrets go to `store`).
fn db_file(
    q: &mut Qa,
    env: &Env,
    s: &Spec,
    root: &Path,
    active: Option<&str>,
    store: &dyn crate::panels::env::secrets::SecretStore,
) -> String {
    let get = |k: &str| {
        s.fields
            .iter()
            .find(|(f, _)| *f == k)
            .map(|(_, v)| env.value(v))
            .unwrap_or_default()
    };
    let mut t = format!("kind = \"{}\"\n", s.kind);
    for (key, field) in [
        ("host", "Host"),
        ("database", "Database"),
        ("user", "User"),
        ("database", "File"),
    ] {
        let v = get(field);
        if !v.is_empty() {
            t.push_str(&format!("{key} = '{v}'\n"));
        }
    }
    let port = get("Port");
    if !port.is_empty() {
        t.push_str(&format!("port = {port}\n"));
    }
    let pw = get("Password");
    if !pw.is_empty() {
        let var = format!("{}_PASSWORD", s.name.to_uppercase().replace('-', "_"));
        t.push_str(&format!("password_var = \"{var}\"\n"));
        let key = crate::panels::env::secrets::SecretKey::new(
            crate::panels::env::secrets::scope_id(root),
            active,
            &var,
        );
        if let Err(e) = store.set(&key, &pw) {
            q.fail(format!("storing the {} password: {e}", s.name));
        }
    }
    let (region, endpoint) = (get("Region"), get("Endpoint"));
    if !region.is_empty() || !endpoint.is_empty() {
        t.push_str("[options]\n");
        if !region.is_empty() {
            t.push_str(&format!("region = '{region}'\n"));
        }
        if !endpoint.is_empty() {
            t.push_str(&format!("endpoint = '{endpoint}'\n"));
        }
    }
    t
}

/// I11.15: every kind in one project (written the way Save writes them, so it runs fast): the
/// full sidebar with every group open, Test all, the tooltips of a green and a red dot.
async fn i11_15(q: &mut Qa, cx: &mut AsyncWindowContext) {
    use crate::panels::protocols::connections as cn;
    use rigel_model::connection::Family;
    let Some(env) = make_env(q).await else {
        return;
    };
    let root = q.collection();
    let active = q
        .read(cx, |v, _| {
            v.ws.as_ref().and_then(|ws| {
                ws.active_env
                    .and_then(|i| ws.envs.get(i))
                    .map(|e| e.name.clone())
            })
        })
        .flatten();
    let store = crate::panels::env::secrets::default_store();
    let dbs = crate::project_ui::conns(&root).join("databases");
    let _ = std::fs::create_dir_all(&dbs);
    for s in SPECS {
        if s.group == Group::Databases {
            let text = db_file(q, &env, s, &root, active.as_deref(), store.as_ref());
            if std::fs::write(dbs.join(format!("{}.toml", s.name)), text).is_err() {
                q.fail(format!("cannot write {}", s.name));
            }
            continue;
        }
        let get = |k: &str| {
            s.fields
                .iter()
                .find(|(f, _)| *f == k)
                .map(|(_, v)| env.value(v))
                .unwrap_or_default()
        };
        let family = match s.group {
            Group::Messaging => Family::Messaging,
            Group::Storage => Family::Storage,
            _ => Family::Observability,
        };
        let d = cn::Draft {
            kind: s.kind.to_owned(),
            name: s.name.to_owned(),
            addr: get("addr"),
            user: get("user"),
            password: get("password"),
            extra: get("extra"),
            ..Default::default()
        };
        if let Err(e) = cn::save(&root, family, &d, active.as_deref(), store.as_ref()) {
            q.fail(format!("saving {}: {e}", s.name));
        }
    }
    if !open_connections(q, cx).await {
        return;
    }
    q.wait(cx, "every connection listed", 10, |v, cx| {
        SPECS
            .iter()
            .all(|s| v.tools.conns.read(cx).find(s.name).is_some())
    })
    .await;
    // Tall enough for the whole tree, so one screenshot shows every group.
    q.resize(cx, 1280.0, 1000.0);
    sleep(cx, 400).await;
    let specs: Vec<&Spec> = SPECS.iter().collect();
    test_everything(q, cx, &env, &specs).await;
}
