//! The Connections window's list and tests, against temp collections only.

use std::path::{Path, PathBuf};

use rigel_model::connection::Family;

use super::list::{self, Folder};
use super::probe::{self, Outcome, Target};

fn collection(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = tempfile::tempdir().unwrap().keep();
    std::fs::write(dir.join("rigel.toml"), format!("name = \"{name}\"\n")).unwrap();
    std::fs::write(dir.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
    for (rel, text) in files {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    dir
}

fn target(root: &Path, folder: Folder, name: &str, kind: &str, trusted: bool) -> Target {
    Target {
        root: root.to_path_buf(),
        folder,
        name: name.into(),
        kind: kind.into(),
        env: None,
        trusted,
        scopes: None,
        run_values: Default::default(),
    }
}

#[test]
fn list_has_every_family_one_row_each() {
    let a = collection(
        "Shop API",
        &[
            (
                "connections/databases/orders.toml",
                "kind = \"postgres\"\nhost = \"{{db_host}}\"\ndatabase = \"orders\"\n\
                 user_var = \"ORDERS_USER\"\npassword_var = \"ORDERS_PASSWORD\"\n",
            ),
            (
                "connections/databases/tagged.toml",
                "kind = \"sqlite\"\ndatabase = \":memory:\"\nenvironments = [\"prod\"]\n",
            ),
            (
                "connections/databases/broken.toml",
                "kind = \"postgres\"\nnot toml at all [",
            ),
            (
                "connections/messaging/events.toml",
                "kind = \"kafka\"\nbrokers = \"b1:9092,b2:9092\"\n",
            ),
            (
                "connections/messaging/cache.toml",
                "kind = \"redis\"\nurl = \"redis://app:{{pw}}@cache.local:6380/0\"\n",
            ),
            (
                "connections/storage/old.toml",
                "kind = \"minio\"\nendpoint = \"http://a:9000\"\n\n[env.prod]\nendpoint = \"http://b:9000\"\n",
            ),
        ],
    );
    let g = list::load(&a, true, None);
    let rows: Vec<(&str, &str, &str)> = g
        .rows
        .iter()
        .map(|r| (r.name.as_str(), r.kind.as_str(), r.endpoint.as_str()))
        .collect();
    assert_eq!(
        rows[..5],
        [
            ("broken", "", ""),
            ("orders", "postgres", "{{db_host}}:5432"),
            ("tagged", "sqlite", ":memory:"),
            ("cache", "redis", "cache.local:6380"),
            ("events", "kafka", "b1:9092, b2:9092"),
        ]
    );
    assert!(g.rows[0].problem.is_some());
    // A file with the removed `[env.<name>]` sections is listed with the reason, not hidden.
    let old = g.rows.iter().find(|r| r.name == "old").unwrap();
    assert!(
        old.problem
            .as_deref()
            .is_some_and(|p| p.contains("no longer supported")),
        "{:?}",
        old.problem
    );
    assert_eq!(g.rows[4].folder, Folder::Service(Family::Messaging));
    // Nothing that names a credential reaches the list.
    let all = format!("{g:?}");
    assert!(!all.contains("app:") && !all.contains("{{pw}}"), "{all}");
    assert!(g.trusted);
    let b = collection(
        "Billing",
        &[(
            "connections/storage/uploads.toml",
            "kind = \"minio\"\nendpoint = \"http://localhost:9000\"\n",
        )],
    );
    let g = list::load(&b, false, None);
    assert!(!g.trusted);
    assert_eq!(g.rows[0].endpoint, "localhost:9000");
}

#[test]
fn endpoints_never_show_credentials() {
    assert_eq!(list::authority("amqp://user:secret@mq:5672/vh"), "mq:5672");
    assert_eq!(list::authority("redis://:pw@h:6379"), "h:6379");
    assert_eq!(list::authority("h:1"), "h:1");
    let t: toml::Table = "kind = \"nats\"\nservers = [\"nats://u:p@n1:4222\", \"n2:4222\"]\n"
        .parse()
        .unwrap();
    assert_eq!(list::service_endpoint(&t), "n1:4222, n2:4222");
    let t: toml::Table = "kind = \"mqtt\"\nhost = \"broker\"\nport = 1883\n"
        .parse()
        .unwrap();
    assert_eq!(list::service_endpoint(&t), "broker:1883");
    assert_eq!(
        probe::mask(
            "auth failed for amqp://app:hunter22@mq with hunter22",
            &["hunter22".into()]
        ),
        "auth failed for amqp://app:***@mq with ***"
    );
}

#[test]
fn testability_rules() {
    assert!(list::testable(Folder::Databases, "postgres"));
    assert!(list::testable(Folder::Service(Family::Messaging), "kafka"));
    assert!(!list::testable(Folder::Service(Family::Messaging), "sqs"));
    assert!(!list::testable(
        Folder::Service(Family::Observability),
        "tempo"
    ));
    assert_eq!(list::kind_label("postgres"), "PostgreSQL");
    assert_eq!(list::kind_label("servicebus"), "Service Bus");
}

#[test]
fn tests_connect_fail_ask_to_sign_in_or_refuse() {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let root = collection(
        "Probe",
        &[
            (
                "connections/databases/mem.toml",
                "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
            ),
            (
                "connections/databases/down.toml",
                &format!(
                    "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = {port}\ndatabase = \"x\"\nuser = \"app\"\n"
                ),
            ),
            (
                "connections/databases/locked.toml",
                "kind = \"postgres\"\nhost = \"127.0.0.1\"\nuser_var = \"LOCKED_USER\"\npassword_var = \"LOCKED_PASSWORD\"\n",
            ),
            (
                "connections/messaging/queue.toml",
                "kind = \"sqs\"\nregion = \"us-east-1\"\n",
            ),
            (
                "connections/messaging/cache.toml",
                &format!(
                    "kind = \"redis\"\nurl = \"redis://127.0.0.1:{port}\"\npassword_var = \"CACHE_PASSWORD\"\n"
                ),
            ),
        ],
    );
    let rt = crate::exec::runtime();
    let run = |t| rt.block_on(probe::run(t));
    let ok = run(target(&root, Folder::Databases, "mem", "sqlite", true));
    assert!(
        matches!(&ok, Outcome::Ok(m) if m.starts_with("Connected in ")),
        "{ok:?}"
    );
    let down = run(target(&root, Folder::Databases, "down", "postgres", true));
    assert!(
        matches!(&down, Outcome::Failed(e) if e.contains("Cannot reach the server")),
        "{down:?}"
    );
    assert_eq!(
        run(target(&root, Folder::Databases, "locked", "postgres", true)),
        Outcome::SignIn(vec!["LOCKED_USER".into(), "LOCKED_PASSWORD".into()])
    );
    assert_eq!(
        run(target(
            &root,
            Folder::Service(Family::Messaging),
            "cache",
            "redis",
            true
        )),
        Outcome::SignIn(vec!["CACHE_PASSWORD".into()])
    );
    assert_eq!(
        run(target(&root, Folder::Databases, "mem", "sqlite", false)),
        Outcome::Restricted
    );
    assert_eq!(
        run(target(
            &root,
            Folder::Service(Family::Messaging),
            "queue",
            "sqs",
            true
        )),
        Outcome::NotAvailable
    );
}

#[test]
fn secret_variables_a_connection_uses_are_found() {
    let t: toml::Table = "kind = \"redis\"\nurl = \"redis://:{{cache_pw}}@{{cache_host}}:6379\"\n"
        .parse()
        .unwrap();
    assert_eq!(probe::table_refs(&t), ["cache_pw", "cache_host"]);
}

#[test]
fn a_connection_not_offered_in_the_environment_is_not_tested() {
    let a = collection(
        "T",
        &[(
            "connections/databases/only-prod.toml",
            "kind = \"sqlite\"\ndatabase = \":memory:\"\nenvironments = [\"prod\"]\n",
        )],
    );
    let dev = list::load(&a, true, Some("dev"));
    assert!(!dev.rows[0].offered);
    let prod = list::load(&a, true, Some("prod"));
    assert!(prod.rows[0].offered);
}
