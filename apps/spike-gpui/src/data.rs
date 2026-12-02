//! Collection loading (disk, with an in-memory fallback) and request execution.

use std::path::Path;
use std::sync::Arc;

use rigel_engine::HttpClient;
use rigel_engine::http::{prepare, script_view};
use rigel_model::{
    Auth, Body, Collection, CollectionMeta, Folder, Item, KeyValue, Request, RequestItem, Scripts,
    Variable,
};
use rigel_script::VariableScopes;

use crate::json::Doc;

/// A finished response, ready to display.
pub struct Resp {
    pub status: u16,
    pub status_text: String,
    pub size: u64,
    pub time_ms: u64,
    pub doc: Arc<Doc>,
    pub headers: Vec<(String, String)>,
}

/// Load `examples/spike-collection` if present, else build a small one.
pub fn load_collection(port: u16) -> Collection {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/spike-collection");
    if dir.is_dir() {
        if let Ok(c) = rigel_model::fs::load_collection(&dir) {
            return c;
        }
    }
    sample_collection(port)
}

fn req(name: &str, seq: u32, method: &str, url: &str, body: Option<&str>) -> Item {
    let mut r = Request::new(name, method, url);
    r.seq = seq;
    r.auth = Auth::None;
    if let Some(b) = body {
        r.body = Body::Json { text: b.into() };
        r.headers.push(KeyValue::new("Accept", "application/json"));
    }
    Item::Request(RequestItem {
        path: format!("{}.req.toml", name.to_lowercase().replace(' ', "-")),
        request: r,
    })
}

fn folder(name: &str, seq: u32, items: Vec<Item>) -> Item {
    Item::Folder(Folder {
        name: name.into(),
        seq,
        path: name.to_lowercase(),
        auth: Auth::Inherit,
        scripts: Scripts::default(),
        items,
    })
}

fn sample_collection(port: u16) -> Collection {
    let u = |p: &str| format!("{{{{base_url}}}}{p}");
    let users = folder(
        "Users",
        1,
        vec![
            req("List users", 1, "GET", &u("/users"), None),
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
        git: Default::default(),
        name: "Rigel Demo API".into(),
        format: rigel_model::FORMAT_VERSION,
        description: None,
        variables: vec![Variable {
            key: "base_url".into(),
            value: format!("http://127.0.0.1:{port}"),
            secret: false,
            enabled: true, ..Default::default()
        }],
        auth: Auth::None,
        scripts: Scripts::default(),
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
        environments: vec![],
    }
}

/// Prepare and send one request through rigel-engine, then pretty-print and
/// index the body on a blocking thread. Runs on the tokio runtime.
pub async fn execute(
    client: HttpClient,
    request: Request,
    vars: VariableScopes,
    build_doc: bool,
) -> Result<Resp, String> {
    let view = script_view(&request);
    let auth = if request.auth.is_inherit() {
        Auth::None
    } else {
        request.auth.clone()
    };
    let prepared =
        prepare(&request, &view, &auth, &vars, Path::new(".")).map_err(|e| e.to_string())?;
    let resp = client
        .send(&prepared, &request.settings)
        .await
        .map_err(|e| e.to_string())?;
    let looks_json = resp
        .header("content-type")
        .is_some_and(|c| c.contains("json"));
    let headers = resp
        .headers
        .iter()
        .map(|h| (h.key.clone(), h.value.clone()))
        .collect();
    let size = resp.body.len() as u64;
    let doc = if build_doc {
        let body = resp.body.to_vec();
        tokio::task::spawn_blocking(move || Doc::build(body, looks_json))
            .await
            .map_err(|e| e.to_string())?
    } else {
        Doc::build(Vec::new(), false)
    };
    Ok(Resp {
        status: resp.status,
        status_text: resp.status_text.clone(),
        size,
        time_ms: resp.timing.total_ms,
        doc,
        headers,
    })
}
