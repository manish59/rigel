//! ADR 0048 end to end: `rigel run` starts a folder's fixture mock fresh for every run, and
//! `rigel prove` takes `--folder` like `rigel run` (the positional path still works).
//! Loopback only.

use std::path::Path;
use std::process::{Command, Output};

fn rigel(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rigel"))
        .current_dir(dir)
        .args(args)
        .env("RIGEL_TRUST", "1")
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn write(root: &Path, rel: &str, t: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, t).unwrap();
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Project with a mock (`mocks/api`) and a collection whose `flow` folder throttles once.
fn project(root: &Path, port: u16) {
    write(
        root,
        "rigel-project.toml",
        "name = \"P\"\nenvironment = \"local\"\n",
    );
    write(
        root,
        "environments/local.toml",
        &format!(
            "name = \"local\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"http://127.0.0.1:{port}\"\n"
        ),
    );
    write(root, "mocks/api/rigel.toml", "name = \"Mock\"\n");
    write(
        root,
        "mocks/api/items.req.toml",
        "name = \"Items\"\nmethod = \"GET\"\nurl = \"{{base_url}}/items\"\n\n[[examples]]\nname = \"ok\"\nstatus = 200\nbody = '{\"items\": [1]}'\n",
    );
    let c = "collections/tests";
    write(root, &format!("{c}/rigel.toml"), "name = \"tests\"\n");
    write(
        root,
        &format!("{c}/flow/folder.toml"),
        &format!(
            "name = \"Flow\"\n\n[[fixtures]]\nkind = \"mock\"\nsource = \"mocks/api\"\nport = {port}\nfaults = [\"GET /items=status:429@1\"]\n"
        ),
    );
    write(
        root,
        &format!("{c}/flow/01-throttled.req.toml"),
        "name = \"Throttled\"\nseq = 1\nmethod = \"GET\"\nurl = \"{{base_url}}/items\"\n\n\
         [scripts.tests]\ncode = \"pm.test('429 first', () => pm.response.to.have.status(429));\"\n",
    );
    write(
        root,
        &format!("{c}/flow/02-ok.req.toml"),
        "name = \"Then ok\"\nseq = 2\nmethod = \"GET\"\nurl = \"{{base_url}}/items\"\n\n\
         [scripts.tests]\ncode = \"pm.test('200 after', () => pm.response.to.have.status(200));\"\n",
    );
}

#[test]
fn run_starts_fixtures_fresh_and_prove_takes_folder() {
    let d = tempfile::tempdir().unwrap();
    let port = free_port();
    project(d.path(), port);
    let coll = d.path().join("collections/tests");
    let coll = coll.to_str().unwrap();
    for _ in 0..2 {
        let o = rigel(d.path(), &["run", coll, "--folder", "flow", "-e", "local"]);
        assert!(o.status.success(), "{}", text(&o));
        assert!(text(&o).contains("fixture mock mocks/api"), "{}", text(&o));
    }
    std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();

    // `--folder` scopes prove like run; an unknown folder fails with the same message.
    let o = rigel(
        d.path(),
        &["prove", coll, "--folder", "flow", "-e", "local"],
    );
    let t = text(&o);
    assert!(t.contains("proving flow"), "{t}");
    let o = rigel(
        d.path(),
        &["prove", coll, "--folder", "nope", "-e", "local"],
    );
    assert!(
        !o.status.success() && text(&o).contains("matches no folder"),
        "{}",
        text(&o)
    );
    // The positional path still works, and from inside the collection `--folder` alone.
    let flow = d.path().join("collections/tests/flow");
    let o = rigel(d.path(), &["prove", flow.to_str().unwrap(), "-e", "local"]);
    assert!(text(&o).contains("proving flow"), "{}", text(&o));
    let o = rigel(
        &d.path().join("collections/tests"),
        &["prove", "--folder", "Flow", "-e", "local"],
    );
    assert!(text(&o).contains("proving flow"), "{}", text(&o));
}
