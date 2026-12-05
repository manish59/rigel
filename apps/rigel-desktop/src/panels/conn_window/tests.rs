//! The Connections window's list and tests, against temp collections only.

use std::path::{Path, PathBuf};

use rigel_model::connection::Family;

use super::list::{self, Folder};
use super::probe::{self, Outcome, Target};

fn collection(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = tempfile::tempdir().unwrap().keep();
    std::fs::write(dir.join("rigel.toml"), format!("name = \"{name}\"\n")).unwrap();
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
        globals: Default::default(),
    }
}

#[test]
fn groups_list_every_family_and_keep_broken_files_as_rows() {
    let a = collection(
        "Shop API",
        &[
            (
                "databases/orders.toml",
                "kind = \"postgres\"\nhost = \"db.local\"\ndatabase = \"orders\"\nuser_var = \"ORDERS_USER\"\npassword_var = \"ORDERS_PASSWORD\"\nenvironments = [\"dev\"]\n",
            ),
            (
                "databases/broken.toml",
                "kind = \"postgres\"\nnot toml at all [",
            ),
            (
                "messaging/events.toml",
                "kind = \"kafka\"\nbrokers = \"b1:9092,b2:9092\"\n",
            ),
            (
                "messaging/cache.toml",
                "kind = \"redis\"\nurl = \"redis://app:{{pw}}@cache.local:6380/0\"\n",
            ),
        ],
    );
    let b = collection(
        "Billing",
        &[(
            "storage/uploads.toml",
            "kind = \"minio\"\nendpoint = \"http://localhost:9000\"\n",
        )],
    );
    let empty = collection("Empty", &[]);
    let gone = std::env::temp_dir().join("rigel-conn-window-no-such-collection");
    let groups = list::load(
        Some((&a, true)),
        &[a.clone(), b.clone(), empty, gone],
        &|_| false,
    );
    let names: Vec<(&str, bool, bool)> = groups
        .iter()
        .map(|g| (g.name.as_str(), g.current, g.trusted))
        .collect();
    assert_eq!(
        names,
        [("Shop API", true, true), ("Billing", false, false)],
        "current first, then recents with connections; duplicates and empty or missing skipped"
    );
    let rows: Vec<(&str, &str, &str)> = groups[0]
        .rows
        .iter()
        .map(|r| (r.name.as_str(), r.kind.as_str(), r.endpoint.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            ("broken", "", ""),
            ("orders", "postgres", "db.local:5432"),
            ("cache", "redis", "cache.local:6380"),
            ("events", "kafka", "b1:9092, b2:9092"),
        ]
    );
    assert!(groups[0].rows[0].problem.is_some());
    assert_eq!(groups[0].rows[1].environments, ["dev"]);
    assert_eq!(groups[0].rows[2].folder, Folder::Service(Family::Messaging));
    assert_eq!(groups[1].rows[0].endpoint, "localhost:9000");
    // Nothing that names a credential reaches the row.
    let all = format!("{groups:?}");
    assert!(!all.contains("app:") && !all.contains("{{pw}}"), "{all}");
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
fn environment_and_testability_rules() {
    let tags = vec!["dev".to_owned(), "staging".to_owned()];
    assert_eq!(
        list::test_env(&tags, Some("staging")).as_deref(),
        Some("staging")
    );
    assert_eq!(list::test_env(&tags, Some("prod")).as_deref(), Some("dev"));
    assert_eq!(list::test_env(&tags, None).as_deref(), Some("dev"));
    assert_eq!(list::test_env(&[], Some("dev")).as_deref(), Some("dev"));
    assert_eq!(list::test_env(&[], None), None);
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
                "databases/mem.toml",
                "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
            ),
            (
                "databases/down.toml",
                &format!(
                    "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = {port}\ndatabase = \"x\"\nuser = \"app\"\n"
                ),
            ),
            (
                "databases/locked.toml",
                "kind = \"postgres\"\nhost = \"127.0.0.1\"\nuser_var = \"LOCKED_USER\"\npassword_var = \"LOCKED_PASSWORD\"\n",
            ),
            (
                "messaging/queue.toml",
                "kind = \"sqs\"\nregion = \"us-east-1\"\n",
            ),
            (
                "messaging/cache.toml",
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
