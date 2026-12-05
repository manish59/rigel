//! Offline demo collection (backed by the in-process demo server) used by
//! `--demo` and `--bench`, and for screenshots.

use std::path::PathBuf;

use rigel_model::{
    Auth, Body, Collection, CollectionMeta, Environment, Folder, Item, KeyValue, Request,
    RequestItem, Scripts, Variable,
};

fn req(name: &str, seq: u32, method: &str, url: &str, body: Option<&str>) -> Item {
    let mut r = Request::new(name, method, url);
    r.seq = seq;
    if let Some(b) = body {
        r.body = Body::Json { text: b.into() };
        r.headers.push(KeyValue::new("Accept", "application/json"));
    }
    Item::Request(RequestItem {
        path: String::new(),
        request: r,
    })
}

fn list_users(url: &str) -> Item {
    let mut it = req("List users", 1, "GET", url, None);
    if let Item::Request(r) = &mut it {
        r.request.params = vec![KeyValue::new("page", "1"), KeyValue::new("per_page", "25")];
    }
    it
}

fn folder(name: &str, seq: u32, items: Vec<Item>) -> Item {
    Item::Folder(Folder {
        name: name.into(),
        seq,
        path: String::new(),
        auth: Auth::Inherit,
        scripts: Scripts::default(),
        items,
    })
}

/// Build the demo collection pointing at `127.0.0.1:port`.
pub fn collection(port: u16) -> Collection {
    let u = |p: &str| format!("{{{{base_url}}}}{p}");
    let users = folder(
        "Users",
        1,
        vec![
            list_users(&u("/users")),
            req("Get user", 2, "GET", &u("/users/7"), None),
            req(
                "Create user",
                3,
                "POST",
                &u("/users"),
                Some("{\"name\":\"Grace Hopper\",\"role\":\"admin\"}"),
            ),
            req(
                "Update user",
                4,
                "PUT",
                &u("/users/7"),
                Some("{\"role\":\"member\"}"),
            ),
            req(
                "Patch user",
                5,
                "PATCH",
                &u("/users/7"),
                Some("{\"active\":false}"),
            ),
            req("Delete user", 6, "DELETE", &u("/users/7"), None),
        ],
    );
    let auth = folder(
        "Auth",
        2,
        vec![
            req(
                "Log in",
                1,
                "POST",
                &u("/auth/login"),
                Some("{\"email\":\"ada@example.com\",\"password\":\"hunter2\"}"),
            ),
            req("Current user", 2, "GET", &u("/auth/me"), None),
        ],
    );
    let perf = folder(
        "Large payloads",
        3,
        vec![
            req("5 MB document", 1, "GET", &u("/big?mb=5"), None),
            req("25 MB document", 2, "GET", &u("/big?mb=25"), None),
            req("Health check", 3, "GET", &u("/health"), None),
        ],
    );
    let meta = CollectionMeta {
        network: Default::default(),
        git: Default::default(),
        name: "Rigel Demo API".into(),
        format: rigel_model::FORMAT_VERSION,
        description: None,
        // Variables live in environments only (ADR 0030).
        variables: Vec::new(),
        auth: Auth::None,
        scripts: Scripts::default(),
    };
    let base = format!("http://127.0.0.1:{port}");
    let var = |k: &str, v: &str, secret: bool| Variable {
        description: Default::default(),
        key: k.into(),
        value: v.into(),
        secret,
        enabled: true,
        ..Default::default()
    };
    Collection {
        root: Folder {
            name: meta.name.clone(),
            seq: 0,
            path: String::new(),
            auth: Auth::None,
            scripts: Scripts::default(),
            items: vec![users, auth, perf],
        },
        meta,
        environments: vec![
            Environment {
                color: Default::default(),
                name: "local".into(),
                variables: vec![
                    var("base_url", &base, false),
                    var("region", "eu-west-1", false),
                    var("api_token", "demo-secret-token", true),
                ],
            },
            Environment {
                color: Default::default(),
                name: "staging".into(),
                variables: vec![
                    var("base_url", &base, false),
                    var("region", "us-east-2", false),
                ],
            },
        ],
    }
}

/// The demo collection plus a 3-level nested tree with 80-character names
/// (`--demo-deep`), for auditing indentation, truncation and tab overflow.
pub fn deep_collection(port: u16) -> Collection {
    let mut c = collection(port);
    let u = |p: &str| format!("{{{{base_url}}}}{p}");
    let long = "Retrieve the full billing history for a customer including refunds and credits";
    let leaf = |seq: u32, m: &str, n: &str| req(n, seq, m, &u("/health"), None);
    let billing = folder(
        "Billing and invoicing, customer facing endpoints (EU region, v2)",
        1,
        vec![
            leaf(1, "GET", long),
            leaf(2, "POST", "Create an invoice"),
            leaf(
                3,
                "DELETE",
                "Void an invoice that was issued in error and notify the customer",
            ),
        ],
    );
    let services = folder(
        "Internal services",
        1,
        vec![billing, leaf(4, "GET", "List services")],
    );
    let platform = folder(
        "Platform engineering and reliability tooling for the payments organisation",
        4,
        vec![services, leaf(5, "PUT", "Rotate keys")],
    );
    c.root.items.push(platform);
    c
}

/// Save the demo collection at `dir` as a project of its own (`local` selected), the way
/// `--demo` writes it (tests).
#[cfg(test)]
pub fn save_at(dir: &std::path::Path, port: u16) {
    let c = collection(port);
    rigel_model::fs::save_collection(dir, &c).unwrap();
    rigel_model::project::create_project(dir, &c.meta.name).unwrap();
}

/// Write the demo collection into a fresh temp dir and return it; `deep` adds
/// the nested long-name fixture.
pub fn write_with(port: u16, deep: bool) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("rigel-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let c = if deep {
        deep_collection(port)
    } else {
        collection(port)
    };
    rigel_model::fs::save_collection(&dir, &c).map_err(|e| e.to_string())?;
    // The demo is a project of its own: `local` selected (ADR 0030).
    rigel_model::project::create_project(&dir, &c.meta.name).map_err(|e| e.to_string())?;
    crate::panels::spec::demo::write(&dir);
    write_protocol_items(&dir);
    Ok(dir)
}

/// Saved protocol items for the demo collection: one per kind, so every kind
/// can be opened as a tab. The database item targets a seeded SQLite file.
fn write_protocol_items(dir: &std::path::Path) {
    use rigel_model::{DbSpec, GrpcSpec, KafkaSpec, MessageSpec, PublishSpec, RequestKind};
    let db_file = dir.join("demo.sqlite");
    let _ = std::fs::create_dir_all(dir.join("databases"));
    let _ = std::fs::write(
        dir.join("databases/demo.toml"),
        format!("kind = \"sqlite\"\ndatabase = '{}'\n", db_file.display()),
    );
    seed_demo_db(dir, &db_file);
    let mut items = Vec::new();
    let mut ws =
        crate::panels::protocols::bind::starter("Price stream", RequestKind::Websocket, None);
    ws.url = "wss://stream.example.com/prices".into();
    if let Some(w) = &mut ws.websocket {
        w.url = ws.url.clone();
    }
    items.push(ws);
    let mut sse = crate::panels::protocols::bind::starter("Order events", RequestKind::Sse, None);
    sse.url = "{{base_url}}/events".into();
    items.push(sse);
    let mut grpc = crate::panels::protocols::bind::starter("Place order", RequestKind::Grpc, None);
    grpc.grpc = Some(GrpcSpec {
        target: "localhost:50051".into(),
        reflection: true,
        service: "shop.Orders".into(),
        method: "Place".into(),
        message: "{\n  \"sku\": \"A-1042\",\n  \"qty\": 2\n}".into(),
        ..Default::default()
    });
    items.push(grpc);
    let mut kafka =
        crate::panels::protocols::bind::starter("Publish order", RequestKind::Kafka, None);
    kafka.kafka = Some(KafkaSpec {
        topic: "orders".into(),
        key: "order-1042".into(),
        value: "{\n  \"order\": 1042,\n  \"status\": \"paid\"\n}".into(),
        ..Default::default()
    });
    items.push(kafka);
    let mut msg =
        crate::panels::protocols::bind::starter("Session cache", RequestKind::Message, None);
    msg.message = Some(MessageSpec {
        source: "redis:session:events".into(),
        publish: Some(PublishSpec {
            value: "{\"user\":\"ada\",\"event\":\"login\"}".into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    items.push(msg);
    let mut db = crate::panels::protocols::bind::starter("Active users", RequestKind::Db, None);
    db.db = Some(DbSpec {
        connection: "demo".into(),
        sql: "SELECT id, email, plan FROM users ORDER BY id".into(),
        params: Vec::new(),
    });
    items.push(db);
    for (i, mut r) in items.into_iter().enumerate() {
        r.seq = 900 + i as u32;
        let file = r.name.to_lowercase().replace(' ', "-");
        let _ = rigel_model::fs::save_request(&dir.join(format!("{file}.req.toml")), &r);
    }
}

/// A tiny SQLite file for the demo database item.
fn seed_demo_db(dir: &std::path::Path, db_file: &std::path::Path) {
    let ctx = crate::panels::database::conn::DbContext {
        root: dir.to_path_buf(),
        // The demo's own throwaway collection.
        trusted: true,
        ..Default::default()
    };
    let Ok(cfg) = rigel_db::ConnectionConfig::from_toml(&format!(
        "kind = \"sqlite\"\ndatabase = '{}'\n",
        db_file.display()
    )) else {
        return;
    };
    let _ = crate::exec::runtime().block_on(async {
        let db = crate::panels::database::conn::open(
            &ctx,
            &cfg,
            true,
            false,
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .await
        .ok()?;
        db.execute(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL, plan TEXT)",
            &[],
        )
        .await
        .ok()?;
        db.execute(
            "INSERT INTO users VALUES (1,'ada@example.com','pro'),(2,'grace@example.com','team'),(3,'linus@example.com','free'),(4,'margaret@example.com','pro')",
            &[],
        )
        .await
        .ok()?;
        db.close().await.ok()
    });
}
