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
        variables: vec![Variable {
            description: Default::default(),
            key: "base_url".into(),
            value: format!("http://127.0.0.1:{port}"),
            secret: false,
            enabled: true,
        }],
        auth: Auth::None,
        scripts: Scripts::default(),
    };
    let var = |k: &str, v: &str, secret: bool| Variable {
        description: Default::default(),
        key: k.into(),
        value: v.into(),
        secret,
        enabled: true,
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
                    var("region", "eu-west-1", false),
                    var("api_token", "demo-secret-token", true),
                ],
            },
            Environment {
                color: Default::default(),
                name: "staging".into(),
                variables: vec![var("region", "us-east-2", false)],
            },
        ],
    }
}

/// Write the demo collection into a fresh temp dir and return it.
pub fn write(port: u16) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("rigel-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    rigel_model::fs::save_collection(&dir, &collection(port)).map_err(|e| e.to_string())?;
    Ok(dir)
}
