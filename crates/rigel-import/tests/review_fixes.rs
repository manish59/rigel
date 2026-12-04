//! Regression tests for review findings in the importers.

#[cfg(unix)]
use std::time::{Duration, Instant};

use rigel_import::Importer;
use rigel_import::insomnia::InsomniaImporter;
use rigel_import::openapi::OpenApiImporter;

fn spec(refpath: &str) -> String {
    format!(
        "openapi: 3.0.0\ninfo: {{title: t, version: '1'}}\nservers: [{{url: 'https://x.example'}}]\npaths:\n  /c:\n    get:\n      parameters:\n        - name: leak\n          in: query\n          examples:\n            a: {{$ref: '{refpath}'}}\n"
    )
}

fn dump(i: &rigel_import::Imported) -> String {
    format!("{:?}", i.collection)
}

#[test]
fn external_ref_outside_spec_dir_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    let specdir = dir.path().join("spec");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&specdir).unwrap();
    std::fs::write(outside.join("x.yaml"), "env:\n  - SECRET_TOKEN_VALUE\n").unwrap();
    for r in [
        "../outside/x.yaml#/env/0".to_string(),
        format!("{}#/env/0", outside.join("x.yaml").display()),
        // A system file that exists on this OS.
        if cfg!(windows) {
            r"C:\Windows\win.ini".to_string()
        } else {
            "/etc/hosts".to_string()
        },
    ] {
        let p = specdir.join("openapi.yaml");
        std::fs::write(&p, spec(&r)).unwrap();
        let imp = OpenApiImporter.import_file(&p).unwrap();
        assert!(!dump(&imp).contains("SECRET_TOKEN_VALUE"), "{r}");
        assert!(
            imp.warnings.iter().any(|w| w.contains("outside")),
            "{r}: {:?}",
            imp.warnings
        );
    }
}

#[cfg(unix)]
#[test]
fn ref_to_device_returns_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("openapi.yaml");
    std::fs::write(&p, spec("/dev/zero")).unwrap();
    let t = Instant::now();
    let _ = OpenApiImporter.import_file(&p).unwrap();
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[test]
fn insomnia_template_edge_cases_do_not_panic() {
    for s in ["{%}", "{{}", "{{}}", "{%%}", "{%", "{{", "x{%}y", "{% }"] {
        let doc = serde_json::json!({
            "_type": "export", "__export_format": 4,
            "resources": [
                {"_id": "wrk_1", "_type": "workspace", "name": "w"},
                {"_id": "req_1", "_type": "request", "parentId": "wrk_1", "name": "r",
                 "method": "POST", "url": format!("http://h/{s}"),
                 "headers": [{"name": s, "value": s}],
                 "body": {"mimeType": "text/plain", "text": s}}
            ]
        });
        let _ = InsomniaImporter.import(&doc.to_string());
    }
}

#[cfg(unix)]
#[test]
fn bruno_symlinks_are_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("coll");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("bruno.json"),
        r#"{"version":"1","name":"c","type":"collection"}"#,
    )
    .unwrap();
    std::os::unix::fs::symlink(".", root.join("loop")).unwrap();
    let outside = dir.path().join("outside.bru");
    std::fs::write(
        &outside,
        "meta {\n  name: Out\n  type: http\n  seq: 1\n}\n\nget {\n  url: http://out\n}\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, root.join("x.bru")).unwrap();
    std::os::unix::fs::symlink("/dev/zero", root.join("z.bru")).unwrap();
    let t = Instant::now();
    let imp = rigel_import::bruno::import_dir(&root).unwrap();
    assert!(t.elapsed() < Duration::from_secs(2));
    assert!(
        imp.collection
            .flatten()
            .iter()
            .all(|(_, r)| r.request.name != "Out")
    );
}
