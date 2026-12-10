//! Messaging, storage and observability connections have one set of values (ADR 0038):
//! `{{variables}}` resolve from the active environment, a file with `[env.<name>]` sections
//! is refused with a clear message, and editing keeps what the form does not show.

use std::path::Path;

use rigel_model::connection::Family;
use rigel_secrets::MemoryStore;

use super::connections::{self, Draft, OpenError, Scope};

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn scope(root: &Path, env: &str, vars: &[(&str, &str)]) -> Scope {
    let mut scopes = rigel_script::VariableScopes::default();
    for (k, v) in vars {
        scopes.environment.insert((*k).into(), (*v).into());
    }
    Scope {
        root: Some(root.to_path_buf()),
        env: Some(env.into()),
        production: false,
        trusted: true,
        scopes,
    }
}

#[test]
fn variables_in_a_connection_come_from_the_active_environment() {
    let dir = tempfile::tempdir().unwrap();
    crate::test_project::make_bare(dir.path());
    write(
        dir.path(),
        "connections/storage/files.toml",
        "kind = \"minio\"\nendpoint = \"http://{{files_host}}:9000\"\nbucket = \"{{bucket}}\"\n",
    );
    let store = MemoryStore::default();
    for (env, host) in [("dev", "localhost"), ("staging", "minio.staging")] {
        let s = scope(
            dir.path(),
            env,
            &[("files_host", host), ("bucket", "uploads")],
        );
        let r = connections::resolve(&s, &store, Family::Storage, "files", "minio")
            .unwrap_or_else(|_| panic!("resolves in {env}"));
        assert_eq!(
            r.table["endpoint"].as_str(),
            Some(format!("http://{host}:9000").as_str())
        );
        assert_eq!(r.table["bucket"].as_str(), Some("uploads"));
    }
}

#[test]
fn environment_sections_in_a_file_are_refused_with_the_new_way() {
    let dir = tempfile::tempdir().unwrap();
    crate::test_project::make_bare(dir.path());
    write(
        dir.path(),
        "connections/messaging/events.toml",
        "kind = \"kafka\"\nbrokers = \"b1:9092\"\n\n[env.prod]\nbrokers = \"p1:9092\"\n",
    );
    let store = MemoryStore::default();
    let s = scope(dir.path(), "dev", &[]);
    match connections::resolve(&s, &store, Family::Messaging, "events", "kafka") {
        Err(OpenError::Other(m)) => {
            assert!(m.contains("no longer supported"), "{m}");
            assert!(m.contains("{{"), "names the replacement: {m}");
        }
        _ => panic!("a file with [env.prod] must be refused"),
    }
}

#[test]
fn editing_keeps_what_the_form_does_not_show() {
    let original: toml::Table = "kind = \"amqp\"\nurl = \"amqp://app@localhost\"\n\
        password_var = \"ORDERS_PASSWORD\"\ninsecure = true\nprefetch = 5\n"
        .parse()
        .unwrap();
    let d = Draft {
        kind: "amqp".into(),
        name: "orders".into(),
        addr: "amqp://app@{{mq_host}}:5673".into(),
        original: Some(original),
        ..Default::default()
    };
    let (t, secrets) = connections::build_all(Family::Messaging, &d).unwrap();
    assert!(secrets.is_empty(), "nothing typed, nothing stored");
    assert_eq!(t["url"].as_str(), Some("amqp://app@{{mq_host}}:5673"));
    assert_eq!(t["password_var"].as_str(), Some("ORDERS_PASSWORD"));
    assert_eq!(t["insecure"].as_bool(), Some(true));
    assert_eq!(t["prefetch"].as_integer(), Some(5));
    assert!(t.get("env").is_none(), "no environment section is written");
}

#[test]
fn declare_queue_is_opt_in() {
    let mut d = Draft {
        kind: "amqp".into(),
        name: "orders".into(),
        addr: "amqp://localhost".into(),
        ..Default::default()
    };
    let (t, _) = connections::build(Family::Messaging, &d).unwrap();
    assert!(t.get("declare").is_none());
    d.declare = true;
    let (t, _) = connections::build(Family::Messaging, &d).unwrap();
    assert_eq!(t["declare"].as_bool(), Some(true));
    // The messaging form picks it up from the connection.
    let mut f = super::messaging::model::Form::new(super::messaging::model::Source::Amqp);
    f.apply_connection(&t).unwrap();
    assert!(f.declare);
    use super::messaging::session::{declare_if_missing, queue_missing};
    assert!(queue_missing("NOT_FOUND - no queue 'orders' in vhost '/'"));
    assert!(!queue_missing("ACCESS_REFUSED - Login was refused"));
    assert!(declare_if_missing().auto_delete);
}

#[test]
fn form_fields_read_back_from_each_kind() {
    for (kind, family, addr) in [
        ("amqp", Family::Messaging, "amqp://h:5672"),
        ("redis", Family::Messaging, "redis://h:6379"),
        ("mqtt", Family::Messaging, "h:1883"),
        ("nats", Family::Messaging, "h:4222, h2:4222"),
        ("kafka", Family::Messaging, "h:9092"),
        ("minio", Family::Storage, "http://h:9000"),
        ("loki", Family::Observability, "http://h:3100"),
    ] {
        let d = Draft {
            kind: kind.into(),
            name: "x".into(),
            addr: addr.into(),
            ..Default::default()
        };
        let (t, _) = connections::build(family, &d).unwrap();
        assert_eq!(connections::fields_of(kind, &t)[0], addr, "{kind}");
    }
}
