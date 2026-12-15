//! `rigel validate`: file:line problems with hints, exit code by errors, `--json`, and the
//! AGENTS.md notes `rigel new` writes.

use std::path::Path;
use std::process::{Command, Output};

fn rigel(args: &[&str]) -> Output {
    rigel_isolated().args(args).output().unwrap()
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn good(root: &Path) {
    write(
        root,
        "rigel-project.toml",
        "name = \"Shop\"\nid = \"abc\"\nenvironment = \"local\"\n",
    );
    write(
        root,
        "environments/local.toml",
        "name = \"local\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"http://localhost\"\n",
    );
    write(
        root,
        "connections/databases/app.toml",
        "kind = \"sqlite\"\ndatabase = \"./app.db\"\n",
    );
    write(root, "collections/orders/rigel.toml", "name = \"Orders\"\n");
    write(
        root,
        "collections/orders/01-create.req.toml",
        "name = \"Create\"\nmethod = \"POST\"\nurl = \"{{base_url}}/orders\"\n\n[scripts.tests]\nlang = \"python\"\ncode = '''\npm.environment.set(\"order_id\", pm.response.json()[\"id\"])\n'''\n",
    );
    write(
        root,
        "collections/orders/02-row.req.toml",
        "name = \"Row\"\nkind = \"db\"\n\n[db]\nconnection = \"app\"\nsql = \"SELECT * FROM orders WHERE id = ?\"\nparams = [\"{{order_id}}\"]\n",
    );
}

#[test]
fn good_project_passes() {
    let d = tempfile::tempdir().unwrap();
    good(d.path());
    let dir = d.path().to_str().unwrap();
    let o = rigel(&["validate", dir]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("no problems"), "{out}");

    let o = rigel(&["--json", "validate", dir]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ok"], true, "{v}");
}

#[test]
fn bad_project_fails_with_file_line_and_hint() {
    let d = tempfile::tempdir().unwrap();
    good(d.path());
    let secret = format!("sk_live_{}", "Zq8xW2rT5yU7iO9pA1sD3fG4");
    write(
        d.path(),
        "collections/orders/03-bad.req.toml",
        &format!(
            "name = \"Bad\"\nkind = \"db\"\n\n[db]\nconnection = \"missing\"\nsql = \"SELECT * FROM t WHERE id = {{{{order_id}}}}\"\nquery = \"x\"\n\n[scripts.tests]\nlang = \"ruby\"\ncode = \"x\"\n\n[auth]\ntype = \"bearer\"\ntoken = \"{secret}\"\n"
        ),
    );
    let dir = d.path().to_str().unwrap();
    let o = rigel(&["validate", dir]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let out = String::from_utf8_lossy(&o.stdout);
    for want in [
        "collections/orders/03-bad.req.toml:5: error[missing-connection]",
        "collections/orders/03-bad.req.toml:6: error[sql-variable]",
        "collections/orders/03-bad.req.toml:7: error[unknown-key]",
        "error[script-lang]",
        "error[secret]",
        "hint:",
    ] {
        assert!(out.contains(want), "missing `{want}` in:\n{out}");
    }
    assert!(!out.contains(&secret), "{out}");

    let o = rigel(&["validate", "--json", dir]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(!text.contains(&secret), "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["ok"], false);
    assert!(
        v.to_string().contains("\"code\":\"params-count\"")
            || v.to_string().contains("sql-variable"),
        "{v}"
    );

    // Not a project at all.
    let e = tempfile::tempdir().unwrap();
    let o = rigel(&["validate", e.path().to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
}

#[test]
fn new_projects_get_agents_notes_that_validate() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("shop");
    let o = rigel(&["new", "project", dir.to_str().unwrap()]);
    assert!(o.status.success(), "{o:?}");
    let notes = std::fs::read_to_string(dir.join("AGENTS.md")).unwrap();
    assert!(notes.contains("rigel validate"), "{notes}");
    let o = rigel(&["validate", dir.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
}

/// `rigel` with config, data and cache directories of this test process only, so tests never
/// write to the developer's trust store, history or vault (RIGEL-AUDIT-053).
fn rigel_isolated() -> Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"));
    c
}
