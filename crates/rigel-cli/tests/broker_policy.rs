//! The direct broker commands (`rigel mqtt|amqp|nats|kafka|redis|sqs|sns|pubsub|servicebus`)
//! follow the governance policy like `rigel run` does (RIGEL-AUDIT-093): a host the policy
//! refuses is refused before anything is dialed. No network: refused hosts are under
//! `.invalid` or local (`localhost`, port 1), and the one server contacted is a local mock.

use std::path::Path;
use std::process::{Command, Output};

use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A policy allowing only `api.example.com`.
const HOSTS: &str = "version = 1\n[[rule]]\nid = \"hosts\"\nallow_hosts = [\"api.example.com\"]\n";
/// A policy refusing private networks (loopback included).
const PRIVATE: &str = "version = 1\n[[rule]]\nid = \"private\"\nno_private_networks = true\n";

fn write_policy(dir: &Path, text: &str) -> String {
    let p = dir.join("org-policy.toml");
    std::fs::write(&p, text).unwrap();
    p.to_str().unwrap().to_owned()
}

/// `rigel` in `cwd`, with no policy or trust from the developer's environment.
fn rigel_in(cwd: &Path) -> Command {
    let mut c = rigel_isolated();
    c.current_dir(cwd)
        .env_remove("RIGEL_POLICY")
        .env_remove("RIGEL_TRUST_POLICY_FILES")
        .env_remove("REDIS_URL")
        .env_remove("PUBSUB_EMULATOR_HOST")
        .env_remove("RIGEL_TRUST");
    c
}

fn all(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Refused by policy, before connecting: exit 4 (configuration), the `rigel run` wording.
fn assert_refused(o: &Output, want: &str, rule: &str) {
    let text = all(o);
    assert_eq!(o.status.code(), Some(4), "{text}");
    assert!(text.contains(want), "want {want:?} in:\n{text}");
    assert!(text.contains("refused by policy"), "{text}");
    assert!(text.contains(rule), "{text}");
}

#[test]
fn mqtt_refuses_a_host_the_policy_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), HOSTS);
    let o = rigel_in(dir.path())
        .args(["mqtt", "--host", "mq.blocked.invalid", "pub", "t", "x"])
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `mqtt` to mq.blocked.invalid:1883 refused by policy",
        "org/hosts",
    );
}

#[test]
fn mqtt_saved_request_is_named_and_policy_flag_applies() {
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), HOSTS);
    let f = dir.path().join("orders.mqtt.toml");
    std::fs::write(
        &f,
        "name = \"orders\"\nhost = \"mq.blocked.invalid\"\nport = 1999\ntopic = \"t\"\n",
    )
    .unwrap();
    let o = rigel_in(dir.path())
        .args(["mqtt", "--file", f.to_str().unwrap(), "pub", "t", "x"])
        .args(["--policy", &policy])
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `orders` to mq.blocked.invalid:1999 refused by policy",
        "org/hosts",
    );
}

#[test]
fn amqp_url_host_is_checked() {
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), HOSTS);
    let o = rigel_in(dir.path())
        .args([
            "amqp",
            "--url",
            "amqp://guest@rabbit.blocked.invalid:5673/%2f",
        ])
        .args(["pub", "x", "--routing-key", "q"])
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `amqp` to rabbit.blocked.invalid:5673 refused by policy",
        "org/hosts",
    );
}

#[test]
fn nats_follows_a_trusted_project_policy_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".rigel")).unwrap();
    std::fs::write(dir.path().join(".rigel/policy.toml"), HOSTS).unwrap();
    let o = rigel_in(dir.path())
        .args(["nats", "--server", "nats://n.blocked.invalid:4223"])
        .args(["pub", "s", "x"])
        .env("RIGEL_TRUST_POLICY_FILES", "1")
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `nats` to n.blocked.invalid:4223 refused by policy",
        "local/hosts",
    );
}

#[test]
fn an_untrusted_project_policy_file_is_not_applied() {
    // As for `rigel run`: the collection's own file is read only when trusted.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".rigel")).unwrap();
    std::fs::write(dir.path().join(".rigel/policy.toml"), PRIVATE).unwrap();
    let o = rigel_in(dir.path())
        .args(["nats", "--server", "nats://localhost:1"])
        .args(["pub", "s", "x"])
        .output()
        .unwrap();
    let text = all(&o);
    assert!(!o.status.success(), "{text}");
    assert!(!text.contains("refused by policy"), "{text}");
    assert!(text.contains("not trusted"), "{text}");
}

#[test]
fn no_policy_leaves_the_commands_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let o = rigel_in(dir.path())
        .args([
            "mqtt",
            "--host",
            "localhost",
            "--port",
            "1",
            "pub",
            "t",
            "x",
        ])
        .output()
        .unwrap();
    let text = all(&o);
    assert!(!o.status.success(), "{text}");
    assert_ne!(o.status.code(), Some(4), "{text}");
    assert!(!text.contains("policy"), "{text}");
}

#[test]
fn kafka_brokers_and_profile_name_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), HOSTS);
    let o = rigel_in(dir.path())
        .args(["kafka", "--brokers", "k1.blocked.invalid:9093", "topics"])
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `kafka` to k1.blocked.invalid:9093 refused by policy",
        "org/hosts",
    );

    // A saved connection of the project: the refusal names it.
    std::fs::write(dir.path().join("rigel-project.toml"), "name = \"t\"\n").unwrap();
    let conns = dir.path().join("connections/messaging");
    std::fs::create_dir_all(&conns).unwrap();
    std::fs::write(
        conns.join("orders.toml"),
        "kind = \"kafka\"\nbrokers = \"k2.blocked.invalid:9094\"\n",
    )
    .unwrap();
    let o = rigel_in(dir.path())
        .args(["kafka", "--profile", "orders", "topics"])
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `orders` to k2.blocked.invalid:9094 refused by policy",
        "org/hosts",
    );
}

#[test]
fn redis_address_rules_judge_the_resolved_address() {
    // `localhost` is refused by `no_private_networks` by name and by its loopback address.
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), PRIVATE);
    let o = rigel_in(dir.path())
        .args(["redis", "--url", "redis://127.0.0.1:1", "cmd", "PING"])
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `redis` to 127.0.0.1:1 refused by policy",
        "org/private",
    );
}

#[test]
fn deny_cidrs_judge_the_address_a_name_resolves_to() {
    // The name `localhost` matches no CIDR; the loopback address it resolves to does.
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(
        dir.path(),
        "version = 1\n[[rule]]\nid = \"cidrs\"\ndeny_cidrs = [\"127.0.0.0/8\", \"::1/128\"]\n",
    );
    let o = rigel_in(dir.path())
        .args(["nats", "--server", "nats://localhost:1", "pub", "s", "x"])
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `nats` to localhost:1 refused by policy",
        "org/cidrs",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sqs_endpoint_is_refused_before_it_is_contacted() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"MessageId":"m-1"}"#))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), HOSTS);
    let uri = server.uri();
    let cwd = dir.path().to_owned();
    let o = tokio::task::spawn_blocking(move || {
        rigel_in(&cwd)
            .args(["sqs", "send", "http://q/1/orders", "hello", "--region"])
            .args(["us-east-1", "--endpoint", &uri])
            .env("RIGEL_POLICY", &policy)
            .env("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE")
            .env("AWS_SECRET_ACCESS_KEY", "example-secret")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert_refused(&o, "connection `sqs` to 127.0.0.1:", "org/hosts");
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "the refused endpoint was contacted"
    );
}

#[test]
fn sns_pubsub_and_servicebus_endpoints_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(dir.path(), HOSTS);
    let o = rigel_in(dir.path())
        .args([
            "sns",
            "publish",
            "arn:aws:sns:us-east-1:1:t",
            "hi",
            "--region",
        ])
        .args(["us-east-1", "--endpoint", "http://sns.blocked.invalid:4566"])
        .env("RIGEL_POLICY", &policy)
        .env("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE")
        .env("AWS_SECRET_ACCESS_KEY", "example-secret")
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `sns` to sns.blocked.invalid:4566 refused by policy",
        "org/hosts",
    );

    let o = rigel_in(dir.path())
        .args(["pubsub", "--project", "p", "--endpoint"])
        .args(["http://ps.blocked.invalid:8085", "publish", "t", "hi"])
        .env("RIGEL_POLICY", &policy)
        .env_remove("GOOGLE_APPLICATION_CREDENTIALS")
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `pubsub` to ps.blocked.invalid:8085 refused by policy",
        "org/hosts",
    );

    let o = rigel_in(dir.path())
        .args(["servicebus", "--connection-string-env", "RIGEL_TEST_SB_CS"])
        .args(["send", "q", "hi"])
        .env(
            "RIGEL_TEST_SB_CS",
            "Endpoint=sb://ns.blocked.invalid/;SharedAccessKeyName=root;SharedAccessKey=k",
        )
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(
        &o,
        "connection `servicebus` to ns.blocked.invalid:443 refused by policy",
        "org/hosts",
    );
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

/// RIGEL-AUDIT-099: `forbid_insecure_tls` refuses the broker commands' `--insecure` before
/// anything is dialed; without the flag that rule does not refuse them.
#[test]
fn forbid_insecure_tls_refuses_insecure_broker_commands() {
    let dir = tempfile::tempdir().unwrap();
    let policy = write_policy(
        dir.path(),
        "version = 1\n[[rule]]\nid = \"tls\"\nforbid_insecure_tls = true\n",
    );
    let cases: [&[&str]; 5] = [
        &["mqtt", "--host", "mq.blocked.invalid", "pub", "t", "x"],
        &[
            "amqp",
            "--url",
            "amqps://rabbit.blocked.invalid:5671/%2f",
            "pub",
            "x",
            "--routing-key",
            "q",
        ],
        &[
            "nats",
            "--server",
            "nats://n.blocked.invalid:4222",
            "pub",
            "s",
            "x",
        ],
        &[
            "redis",
            "--url",
            "rediss://r.blocked.invalid:6380",
            "cmd",
            "PING",
        ],
        &["kafka", "--brokers", "k.blocked.invalid:9093", "topics"],
    ];
    for args in cases {
        let (head, tail) = args.split_at(1);
        let o = rigel_in(dir.path())
            .args(head)
            .arg("--insecure")
            .args(tail)
            .env("RIGEL_POLICY", &policy)
            .output()
            .unwrap();
        assert_refused(&o, "refused by policy", "verify_tls = false is forbidden");
        let o = rigel_in(dir.path())
            .args(args)
            .env("RIGEL_POLICY", &policy)
            .output()
            .unwrap();
        assert!(
            !all(&o).contains("refused by policy"),
            "{args:?}: {}",
            all(&o)
        );
    }
    // A `rediss://...#insecure` URL turns checks off without the flag (review of 099).
    let o = rigel_in(dir.path())
        .args([
            "redis",
            "--url",
            "rediss://r.blocked.invalid:6380/#insecure",
            "cmd",
            "PING",
        ])
        .env("RIGEL_POLICY", &policy)
        .output()
        .unwrap();
    assert_refused(&o, "refused by policy", "verify_tls = false is forbidden");
}
