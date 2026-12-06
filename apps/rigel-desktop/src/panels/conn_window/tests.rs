//! The Connections window's list and tests, against temp collections only.

use std::path::{Path, PathBuf};

use rigel_model::connection::{Availability, Family};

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
fn grid_lists_every_family_with_a_cell_per_environment() {
    let a = collection(
        "Shop API",
        &[
            (
                "connections/databases/orders.toml",
                "kind = \"postgres\"\ndatabase = \"orders\"\nuser_var = \"ORDERS_USER\"\n\
                 password_var = \"ORDERS_PASSWORD\"\n\n[env.dev]\nhost = \"db.local\"\n\n\
                 [env.prod]\nhost = \"prod-db\"\nport = 6432\n",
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
                "kind = \"kafka\"\nbrokers = \"b1:9092,b2:9092\"\n\n[env.prod]\nbrokers = \"p1:9092\"\n",
            ),
            (
                "connections/messaging/cache.toml",
                "kind = \"redis\"\nurl = \"redis://app:{{pw}}@cache.local:6380/0\"\n",
            ),
            ("environments/dev.toml", "name = \"dev\"\n"),
            (
                "environments/prod.toml",
                "name = \"prod\"\ncolor = \"red\"\n",
            ),
            ("environments/staging.toml", "name = \"staging\"\n"),
        ],
    );
    let g = list::load(&a, true, Some("prod"));
    assert_eq!(g.name, "Shop API");
    let envs: Vec<(Option<&str>, bool)> = g
        .envs
        .iter()
        .map(|e| (e.name.as_deref(), e.production))
        .collect();
    assert_eq!(
        envs,
        [
            (Some("prod"), true),
            (Some("dev"), false),
            (Some("staging"), false)
        ],
        "the active environment first"
    );
    let rows: Vec<(&str, &str, &str)> = g
        .rows
        .iter()
        .map(|r| (r.name.as_str(), r.kind.as_str(), r.endpoint.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            ("broken", "", ""),
            ("orders", "postgres", ""),
            ("tagged", "sqlite", ":memory:"),
            ("cache", "redis", "cache.local:6380"),
            ("events", "kafka", "b1:9092, b2:9092"),
        ]
    );
    assert!(g.rows[0].problem.is_some());
    let avail = |ri: usize| -> Vec<Availability> {
        g.rows[ri].cells.iter().map(|c| c.availability).collect()
    };
    use Availability::*;
    assert_eq!(
        avail(1),
        [Ready, Ready, NotSetUp],
        "orders: no host in staging"
    );
    assert_eq!(avail(2), [Ready, NotListed, NotListed], "legacy tag");
    assert_eq!(avail(3), [Ready, Ready, Ready]);
    assert_eq!(g.rows[1].cells[0].endpoint, "prod-db:6432");
    assert_eq!(g.rows[1].cells[1].endpoint, "db.local:5432");
    assert_eq!(g.rows[4].cells[0].endpoint, "p1:9092");
    assert_eq!(g.rows[4].cells[1].endpoint, "", "same as Default");
    assert_eq!(g.rows[3].folder, Folder::Service(Family::Messaging));
    // Nothing that names a credential reaches the grid.
    let all = format!("{g:?}");
    assert!(!all.contains("app:") && !all.contains("{{pw}}"), "{all}");
    // No environments: one column.
    let b = collection(
        "Billing",
        &[(
            "connections/storage/uploads.toml",
            "kind = \"minio\"\nendpoint = \"http://localhost:9000\"\n",
        )],
    );
    let g = list::load(&b, false, None);
    assert_eq!(g.envs.len(), 1);
    assert!(g.envs[0].name.is_none() && !g.trusted);
    assert_eq!(g.rows[0].endpoint, "localhost:9000");
    assert_eq!(g.rows[0].cells[0].availability, Ready);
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
