//! Test data for the live QA cases (suites I and J): a temp collection with the testenv
//! connection files (`testenv/collection/connections/databases/*.toml`, reused verbatim) and a `qa`
//! environment whose ports come from the `RIGEL_TEST_*` variables (defaults: the ports of
//! `testenv/docker-compose.yml`). Throwaway credentials of the local stack only.

use super::Collection;
use super::qa_ui::{closed_port, svc};

/// The port at the end of `addr` (`postgres://u:p@h:15432/db`, `h:19092`, `tcp:h,11433;…`).
pub fn port_of(addr: &str, default: u16) -> u16 {
    // The last `:digits` or `,digits` run is the port.
    let mut port = None;
    for (i, ch) in addr.char_indices() {
        if ch == ':' || ch == ',' {
            let digits: String = addr[i + 1..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            let next = addr[i + 1 + digits.len()..].chars().next();
            if !digits.is_empty() && !matches!(next, Some('.')) {
                port = digits.parse().ok().or(port);
            }
        }
    }
    port.unwrap_or(default)
}

/// Ports of the stack under test.
pub struct Ports {
    pub pg: u16,
    pub mysql: u16,
    pub mssql: u16,
    pub mongo: u16,
    pub redis: u16,
    pub dynamo: u16,
    pub amqp: u16,
    pub kafka: u16,
    pub mqtt: u16,
    pub nats: u16,
}

impl Ports {
    /// From the environment (`scripts/test-services.sh env`), testenv defaults otherwise.
    pub fn from_env() -> Self {
        let p = |var: &str, default: u16| port_of(&svc(var, ""), default);
        Self {
            pg: p("RIGEL_TEST_PG_URL", 15432),
            mysql: p("RIGEL_TEST_MYSQL_URL", 13306),
            mssql: p("RIGEL_TEST_MSSQL_URL", 11433),
            mongo: p("RIGEL_MONGO_URI", 17017),
            redis: p("RIGEL_TEST_REDIS_URL", 16379),
            dynamo: p("RIGEL_TEST_DYNAMO_URL", 18000),
            amqp: p("RIGEL_TEST_AMQP_URL", 15672),
            kafka: p("RIGEL_TEST_KAFKA", 19092),
            mqtt: p("RIGEL_TEST_MQTT_URL", 11883),
            nats: p("RIGEL_TEST_NATS_URL", 14222),
        }
    }
}

fn testenv_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testenv/collection")
}

/// The live QA collection (name `QA live`, environment `qa` active by default when the
/// test selects it): every testenv database and broker plus the failure variants
/// `pg-wrong-password`, `mysql-wrong-password`, `amqp-wrong-password` and `pg-down`.
pub fn testenv_collection() -> Collection {
    let c = Collection::new();
    c.file("rigel.toml", "name = \"QA live\"\nformat = 1\n");
    for name in ["pg", "mysql", "mssql", "mongo", "redis", "dynamo"] {
        let src = std::fs::read_to_string(
            testenv_dir().join(format!("connections/databases/{name}.toml")),
        )
        .unwrap();
        c.file(&format!("connections/databases/{name}.toml"), src);
    }
    c.file(
        "connections/databases/pg-wrong-password.toml",
        "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = \"{{pg_port}}\"\ndatabase = \"rigel\"\n\
         user = \"rigel\"\npassword_var = \"WRONG_PASSWORD\"\n",
    );
    c.file(
        "connections/databases/mysql-wrong-password.toml",
        "kind = \"mysql\"\nhost = \"127.0.0.1\"\nport = \"{{mysql_port}}\"\ndatabase = \"rigel\"\n\
         user = \"rigel\"\npassword_var = \"WRONG_PASSWORD\"\n",
    );
    c.file(
        "connections/databases/pg-down.toml",
        format!(
            "kind = \"postgres\"\nhost = \"127.0.0.1\"\nport = {}\ndatabase = \"rigel\"\n\
             user = \"rigel\"\npassword_var = \"PG_PASSWORD\"\n",
            closed_port()
        ),
    );
    let p = Ports::from_env();
    c.file(
        "connections/messaging/amqp.toml",
        format!(
            "kind = \"amqp\"\nurl = \"amqp://rigel@127.0.0.1:{}\"\npassword_var = \"AMQP_PASSWORD\"\n\
             declare = true\n",
            p.amqp
        ),
    );
    c.file(
        "connections/messaging/amqp-wrong-password.toml",
        format!(
            "kind = \"amqp\"\nurl = \"amqp://rigel@127.0.0.1:{}\"\npassword_var = \"WRONG_PASSWORD\"\n",
            p.amqp
        ),
    );
    c.file(
        "connections/messaging/kafka.toml",
        format!("kind = \"kafka\"\nbrokers = \"127.0.0.1:{}\"\n", p.kafka),
    );
    c.file(
        "connections/messaging/mqtt.toml",
        format!("kind = \"mqtt\"\nhost = \"127.0.0.1\"\nport = {}\n", p.mqtt),
    );
    c.file(
        "connections/messaging/nats.toml",
        format!("kind = \"nats\"\nurl = \"127.0.0.1:{}\"\n", p.nats),
    );
    c.file(
        "connections/messaging/redis-bus.toml",
        format!(
            "kind = \"redis\"\nurl = \"redis://127.0.0.1:{}\"\n",
            p.redis
        ),
    );
    let ports = [
        ("pg_port", p.pg),
        ("mysql_port", p.mysql),
        ("mssql_port", p.mssql),
        ("mongo_port", p.mongo),
        ("redis_port", p.redis),
        ("dynamo_port", p.dynamo),
    ];
    let mut vars: Vec<(&str, String)> = ports.iter().map(|(k, v)| (*k, v.to_string())).collect();
    vars.extend([
        ("mssql_db", "tempdb".to_owned()),
        ("PG_PASSWORD", "rigel".to_owned()),
        ("MYSQL_PASSWORD", "rigel".to_owned()),
        ("MSSQL_PASSWORD", "Rigel_pass1".to_owned()),
        ("AMQP_PASSWORD", "rigel".to_owned()),
        ("WRONG_PASSWORD", "not-the-password".to_owned()),
    ]);
    let refs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    c.env("qa", &refs);
    // DynamoDB Local accepts any keys; the driver reads AWS_ACCESS_KEY_ID /
    // AWS_SECRET_ACCESS_KEY from the process environment (the live run sets them).
    crate::trust::WorkspaceTrust::trust_created(&c.dir);
    c
}

/// Select environment `name` in the app, the way the environment picker does.
pub fn select_env(
    app: &gpui::Entity<crate::app::AppView>,
    cx: &mut gpui::VisualTestContext,
    name: &str,
) {
    let ix = app.read_with(cx, |v, _| {
        v.ws.as_ref()
            .unwrap()
            .envs
            .iter()
            .position(|e| e.name == name)
            .unwrap()
    });
    app.update(cx, |v, cx| v.set_env(Some(ix), cx));
    cx.run_until_parked();
}

#[test]
fn port_of_reads_every_address_form() {
    assert_eq!(
        port_of("postgres://rigel:rigel@127.0.0.1:25432/rigel", 1),
        25432
    );
    assert_eq!(
        port_of("mysql://rigel:rigel@127.0.0.1:13306/rigel", 1),
        13306
    );
    assert_eq!(
        port_of(
            "server=tcp:127.0.0.1,21433;user=sa;password=x;database=tempdb",
            1
        ),
        21433
    );
    assert_eq!(port_of("127.0.0.1:29092", 1), 29092);
    assert_eq!(port_of("mongodb://127.0.0.1:27017", 1), 27017);
    assert_eq!(port_of("", 17), 17);
}
