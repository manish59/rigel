//! Named service connections through `rigel run`: environment tags, the production publish
//! guard and credential warnings. Brokers point at 127.0.0.1:1, so nothing leaves the
//! machine; every check here happens before a connection is opened.

use std::path::Path;
use std::process::Command;

/// Write `rel` under `root`. `rigel.toml` also makes `root` a project (ADR 0030), and a
/// connection file (`messaging/...`, `databases/...`) goes to the project's `connections/`.
fn write(root: &Path, rel: &str, text: &str) {
    let rel = match rel.split_once('/') {
        Some((family, _)) if rigel_model::project::CONNECTION_FOLDERS.contains(&family) => {
            format!("connections/{rel}")
        }
        _ => rel.to_owned(),
    };
    if rel == "rigel.toml" {
        std::fs::write(root.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
    }
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A collection with `dev` and `production` environments and one AMQP publish item that
/// names the connection `orders-rabbit`.
fn collection(conn: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "rigel.toml", "name = \"Conn\"\nformat = 1\n");
    write(root, "environments/dev.toml", "name = \"dev\"\n");
    write(
        root,
        "environments/production.toml",
        "name = \"production\"\n",
    );
    write(root, "messaging/orders-rabbit.toml", conn);
    write(
        root,
        "publish.req.toml",
        "name = \"publish\"\nkind = \"message\"\n\n[message]\nsource = \"amqp:orders\"\nconnection = \"orders-rabbit\"\n\n[message.publish]\nvalue = \"{}\"\n",
    );
    dir
}

/// Run the collection; stdout and stderr together.
fn run(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .current_dir(dir)
        .args(["run", ".", "--trust", "--no-interactive"])
        .args(args)
        .env("RIGEL_SECRET_ORDERS_RABBIT_PASSWORD", "from-ci")
        .output()
        .unwrap();
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

const TAGGED: &str = "kind = \"amqp\"\nenvironments = [\"dev\"]\nurl = \"amqp://app@127.0.0.1:1\"\npassword_var = \"ORDERS_RABBIT_PASSWORD\"\n";

#[test]
fn a_connection_not_tagged_for_the_environment_fails_clearly() {
    let dir = collection(TAGGED);
    let out = run(dir.path(), &["-e", "production"]);
    assert!(
        out.contains("orders-rabbit")
            && out.contains("not available in environment 'production'")
            && out.contains("(it exists in dev)"),
        "{out}"
    );
}

#[test]
fn production_publish_needs_allow_prod_publish() {
    let untagged = "kind = \"amqp\"\nurl = \"amqp://app@127.0.0.1:1\"\npassword_var = \"ORDERS_RABBIT_PASSWORD\"\n";
    let dir = collection(untagged);
    let out = run(dir.path(), &["-e", "production"]);
    assert!(out.contains("--allow-prod-publish"), "{out}");
    // With the flag the publish goes ahead (and fails to reach port 1).
    let out = run(dir.path(), &["-e", "production", "--allow-prod-publish"]);
    assert!(!out.contains("--allow-prod-publish"), "{out}");
    // dev is not production; the RIGEL_SECRET_ password is found (no sign-in error).
    let out = run(dir.path(), &["-e", "dev"]);
    assert!(
        !out.contains("--allow-prod-publish") && !out.contains("Sign in"),
        "{out}"
    );
}

#[test]
fn a_password_in_the_url_is_a_warning_that_never_prints_it() {
    let dir = collection("kind = \"amqp\"\nurl = \"amqp://app:hunter2-literal@127.0.0.1:1\"\n");
    let out = run(dir.path(), &["-e", "dev"]);
    assert!(
        out.contains("has a password in the URL") && out.contains("password_var"),
        "{out}"
    );
    assert!(!out.contains("hunter2-literal"), "{out}");
}

/// ADR 0027: Default values plus per-environment sections. `dev` has a URL, `production`
/// has none, so the connection is not set up there.
const SECTIONS: &str = "kind = \"amqp\"\npassword_var = \"ORDERS_RABBIT_PASSWORD\"\n\n[env.dev]\nurl = \"amqp://app@127.0.0.1:1\"\n";

#[test]
fn a_connection_without_values_for_the_environment_is_not_set_up() {
    let dir = collection(SECTIONS);
    let out = run(dir.path(), &["-e", "production"]);
    assert!(
        out.contains("connection `orders-rabbit` isn't set up for production"),
        "{out}"
    );
    // dev resolves its section (and then fails to reach port 1, not before).
    let out = run(dir.path(), &["-e", "dev"]);
    assert!(!out.contains("isn't set up"), "{out}");
}

#[test]
fn rigel_db_names_the_connection_and_environment_it_is_not_set_up_for() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "rigel.toml", "name = \"Db\"\nformat = 1\n");
    write(root, "environments/dev.toml", "name = \"dev\"\n");
    write(root, "environments/staging.toml", "name = \"staging\"\n");
    let db = root.join("dev.db");
    std::fs::File::create(&db).unwrap();
    write(
        root,
        "databases/orders.toml",
        &format!(
            "kind = \"sqlite\"\n\n[env.dev]\ndatabase = {:?}\n",
            db.display().to_string()
        ),
    );
    let q = |env: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_rigel"))
            .args(["db", "query", "--trust"])
            .arg(root)
            .args(["orders", "-e", env, "--sql", "SELECT 1 AS one"])
            .output()
            .unwrap();
        (
            out.status.success(),
            format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    };
    let (ok, out) = q("staging");
    assert!(!ok, "{out}");
    assert!(
        out.contains("connection `orders` isn't set up for staging"),
        "{out}"
    );
    let (ok, out) = q("dev");
    assert!(ok, "{out}");
}
