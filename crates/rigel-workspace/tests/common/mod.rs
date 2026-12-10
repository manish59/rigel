#![allow(dead_code)]

use std::path::Path;
use std::time::{Duration, SystemTime};

use rigel_model::fs::save_collection;
use rigel_model::{
    Auth, Body, Collection, CollectionMeta, Environment, Folder, Item, KeyValue, Request,
    RequestItem, Script, ScriptLang, Scripts, Variable,
};

pub fn realistic_request(folder: usize, n: usize) -> Request {
    let mut r = Request::new(
        format!("Request {n:04}"),
        ["GET", "POST", "PUT", "DELETE"][n % 4],
        format!("{{{{base_url}}}}/v1/resource{folder}/items/{n}"),
    );
    r.params = vec![KeyValue::new("page", "1"), KeyValue::new("limit", "50")];
    r.headers = vec![
        KeyValue::new("Accept", "application/json"),
        KeyValue::new("X-Request-Id", "{{$guid}}"),
        KeyValue::new("X-Tenant", "{{tenant}}"),
    ];
    let items: Vec<String> = (0..12)
        .map(|i| {
            format!(
                "{{\"id\": {i}, \"name\": \"item-{folder}-{n}-{i}\", \"tags\": [\"a\", \"b\"]}}"
            )
        })
        .collect();
    r.body = Body::Json {
        text: format!(
            "{{\n  \"items\": [\n    {}\n  ]\n}}\n",
            items.join(",\n    ")
        ),
    };
    r.auth = Auth::Bearer {
        token: "{{token}}".into(),
    };
    r.scripts = Scripts {
        pre_request: Some(Script {
            lang: ScriptLang::Js,
            code: "pm.variables.set('ts', Date.now());\n".into(),
        }),
        tests: Some(Script {
            lang: ScriptLang::Js,
            code: "pm.test('ok', () => pm.response.to.have.status(200));\npm.test('json', () => pm.response.to.be.json);\n".into(),
        }),
        ..Default::default()
    };
    r.docs = Some("Documentation for this endpoint.\n".repeat(3));
    r
}

pub fn generated_collection(folders: usize, per_folder: usize) -> Collection {
    let items = (0..folders)
        .map(|f| {
            Item::Folder(Folder {
                name: format!("Folder {f:03}"),
                seq: 0,
                path: String::new(),
                auth: Auth::Inherit,
                scripts: Scripts::default(),
                items: (0..per_folder)
                    .map(|n| {
                        Item::Request(RequestItem {
                            path: String::new(),
                            request: realistic_request(f, n),
                        })
                    })
                    .collect(),
            })
        })
        .collect();
    Collection {
        meta: CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "Big API".into(),
            format: 1,
            description: None,
            auth: Auth::Inherit,
            scripts: Scripts::default(),
        },
        root: Folder {
            name: "Big API".into(),
            seq: 0,
            path: String::new(),
            auth: Auth::Inherit,
            scripts: Scripts::default(),
            items,
        },
        environments: vec![Environment {
            color: Default::default(),
            name: "dev".into(),
            variables: vec![Variable {
                description: Default::default(),
                key: "base_url".into(),
                value: "http://localhost".into(),
                secret: false,
                enabled: true,
                ..Default::default()
            }],
            hosts: Default::default(),
        }],
    }
}

/// Write a generated workspace to `root`.
pub fn generate(root: &Path, folders: usize, per_folder: usize) {
    // A collection lives in a project (ADR 0030): here its own.
    rigel_model::project::save_project(
        root,
        &rigel_model::project::ProjectMeta {
            name: "Generated".into(),
            ..Default::default()
        },
    )
    .unwrap();
    save_collection(root, &generated_collection(folders, per_folder)).unwrap();
}

/// Push a file's mtime into the future so it differs from any earlier stamp.
pub fn bump_mtime(path: &Path, secs: u64) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() + Duration::from_secs(secs))
        .unwrap();
}
