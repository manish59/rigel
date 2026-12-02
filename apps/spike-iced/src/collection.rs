//! Loading the demo collection (from disk when available, else in-memory).

use std::path::Path;

use rigel_model::{
    Auth, Body, Collection, CollectionMeta, Folder, Item, KeyValue, Request, RequestItem, Scripts,
    Variable, fs,
};

/// Load `../../examples/spike-collection` if it exists, else build one that targets the local server.
pub fn load(port: u16) -> Collection {
    let dir = Path::new("../../examples/spike-collection");
    if dir.exists()
        && let Ok(c) = fs::load_collection(dir)
    {
        return c;
    }
    demo(port)
}

fn req(name: &str, seq: u32, method: &str, url: &str, path: &str, body: Option<&str>) -> Item {
    let mut r = Request::new(name, method, url);
    r.seq = seq;
    if let Some(b) = body {
        r.body = Body::Json { text: b.to_owned() };
        r.headers
            .push(KeyValue::new("Content-Type", "application/json"));
    }
    Item::Request(RequestItem {
        path: path.to_owned(),
        request: r,
    })
}

fn folder(name: &str, seq: u32, path: &str, items: Vec<Item>) -> Item {
    Item::Folder(Folder {
        name: name.to_owned(),
        seq,
        path: path.to_owned(),
        auth: Auth::Inherit,
        scripts: Scripts::default(),
        items,
    })
}

fn demo(port: u16) -> Collection {
    let b = "{{base}}";
    let users = folder(
        "Users",
        0,
        "users",
        vec![
            req(
                "List users",
                0,
                "GET",
                &format!("{b}/users"),
                "users/list.req.toml",
                None,
            ),
            req(
                "Get user",
                1,
                "GET",
                &format!("{b}/users/1"),
                "users/get.req.toml",
                None,
            ),
            req(
                "Create user",
                2,
                "POST",
                &format!("{b}/echo"),
                "users/create.req.toml",
                Some("{\"name\":\"Ada Lovelace\",\"email\":\"ada@example.com\"}"),
            ),
            req(
                "Update user",
                3,
                "PUT",
                &format!("{b}/echo"),
                "users/update.req.toml",
                Some("{\"name\":\"Ada\"}"),
            ),
            req(
                "Delete user",
                4,
                "DELETE",
                &format!("{b}/echo"),
                "users/delete.req.toml",
                None,
            ),
        ],
    );
    let auth = folder(
        "Auth",
        1,
        "auth",
        vec![
            req(
                "Login",
                0,
                "POST",
                &format!("{b}/token"),
                "auth/login.req.toml",
                Some("{\"user\":\"demo\"}"),
            ),
            req(
                "Refresh token",
                1,
                "POST",
                &format!("{b}/token"),
                "auth/refresh.req.toml",
                None,
            ),
        ],
    );
    let perf = folder(
        "Performance",
        2,
        "perf",
        vec![
            req(
                "Large JSON (5 MB)",
                0,
                "GET",
                &format!("{b}/large?mb=5"),
                "perf/large5.req.toml",
                None,
            ),
            req(
                "Large JSON (50 MB)",
                1,
                "GET",
                &format!("{b}/large?mb=50"),
                "perf/large50.req.toml",
                None,
            ),
            req(
                "Slow endpoint",
                2,
                "GET",
                &format!("{b}/slow"),
                "perf/slow.req.toml",
                None,
            ),
        ],
    );
    let root = Folder {
        name: "Demo API".into(),
        seq: 0,
        path: String::new(),
        auth: Auth::Inherit,
        scripts: Scripts::default(),
        items: vec![users, auth, perf],
    };
    Collection {
        meta: CollectionMeta {
            git: Default::default(),
            name: "Demo API".into(),
            format: rigel_model::FORMAT_VERSION,
            description: None,
            variables: vec![Variable {
                key: "base".into(),
                value: format!("http://127.0.0.1:{port}"),
                secret: false,
                enabled: true, ..Default::default()
            }],
            auth: Auth::Inherit,
            scripts: Scripts::default(),
        },
        root,
        environments: vec![],
    }
}
