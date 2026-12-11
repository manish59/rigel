//! Compose import: fixtures for ports, overrides, `.env`, environments, unknown images,
//! hostile YAML, oversize files, secrets and name clashes.

use std::collections::BTreeMap;

use super::*;

fn no_files(_: &str) -> Option<String> {
    None
}

fn parse_one(yaml: &str, dotenv: &str) -> Compose {
    parse("compose.yaml", yaml, &[], dotenv, &no_files).unwrap()
}

fn svc<'a>(c: &'a Compose, name: &str) -> &'a ServiceInfo {
    c.services.iter().find(|s| s.service == name).unwrap()
}

fn found<'a>(c: &'a Compose, name: &str) -> &'a Found {
    svc(c, name).found.as_ref().unwrap()
}

#[derive(Default)]
struct FakeVault {
    values: BTreeMap<String, String>,
    fail_on: Option<String>,
    unreadable: bool,
    stuck: bool,
}

impl SecretSink for FakeVault {
    fn put_new(&mut self, name: &str, value: &str) -> Result<bool, String> {
        if self.fail_on.as_deref() == Some(name) {
            return Err("the vault is locked".into());
        }
        if self.values.keys().any(|k| k.eq_ignore_ascii_case(name)) {
            return Ok(false);
        }
        self.values.insert(name.to_owned(), value.to_owned());
        Ok(true)
    }
    fn exists(&self, name: &str) -> Result<bool, String> {
        if self.unreadable {
            return Err("the key is locked".into());
        }
        Ok(self.values.keys().any(|k| k.eq_ignore_ascii_case(name)))
    }
    fn forget(&mut self, name: &str) -> Result<(), String> {
        if self.stuck {
            return Err("locked".into());
        }
        self.values.remove(name);
        Ok(())
    }
}

const FULL: &str = r#"
services:
  db:
    image: postgres:16-alpine
    ports:
      - "127.0.0.1:55432:5432"
    environment:
      POSTGRES_USER: orders
      POSTGRES_PASSWORD: s3cret-pg
      POSTGRES_DB: ordersdb
  mysql:
    image: docker.io/library/mysql:8
    ports: ["3307:3306"]
    environment:
      - MYSQL_ROOT_PASSWORD=rootpw
      - MYSQL_DATABASE=shop
  maria:
    image: mariadb:11
    ports:
      - target: 3306
        published: 3308
        protocol: tcp
    environment:
      MARIADB_USER: app
      MARIADB_PASSWORD: mariapw
      MARIADB_DATABASE: m
  mongo:
    image: mongo:7
    ports: ["27018:27017"]
    environment:
      MONGO_INITDB_ROOT_USERNAME: root
      MONGO_INITDB_ROOT_PASSWORD: mongopw
      MONGO_INITDB_DATABASE: app
  cache:
    image: redis:7
    command: ["redis-server", "--requirepass", "redispw"]
    ports: ["6380:6379"]
  rabbit:
    image: rabbitmq:3-management
    ports: ["5673:5672", "15673:15672"]
    environment:
      RABBITMQ_DEFAULT_USER: bunny
      RABBITMQ_DEFAULT_PASS: carrot
  files:
    image: quay.io/minio/minio:latest
    ports: ["9100:9000", "9101:9001"]
    environment:
      MINIO_ROOT_USER: admin
      MINIO_ROOT_PASSWORD: minio-secret
  mail:
    image: axllent/mailpit
    ports: ["1025:1025", "8025:8025"]
  web:
    image: nginx:1.27
    ports: ["8080:80"]
  built:
    build: .
"#;

#[test]
fn known_images_are_read_and_unknown_ones_are_not_guessed() {
    let c = parse_one(FULL, "");
    assert_eq!(c.services.len(), 10);
    let pg = found(&c, "db");
    assert_eq!(pg.product, Product::Postgres);
    assert_eq!((pg.published, pg.container_port), (Some(55432), 5432));
    assert_eq!(pg.user.as_deref(), Some("orders"));
    assert_eq!(pg.database.as_deref(), Some("ordersdb"));
    assert_eq!(pg.password.as_ref().unwrap().reveal(), "s3cret-pg");

    let my = found(&c, "mysql");
    assert_eq!(my.user.as_deref(), Some("root"));
    assert_eq!(my.database.as_deref(), Some("shop"));
    assert_eq!(my.published, Some(3307));

    let ma = found(&c, "maria");
    assert_eq!(ma.product, Product::Mariadb);
    assert_eq!(
        (ma.published, ma.user.as_deref()),
        (Some(3308), Some("app"))
    );

    let mo = found(&c, "mongo");
    assert_eq!(mo.user.as_deref(), Some("root"));
    assert_eq!(mo.database.as_deref(), Some("app"));

    let re = found(&c, "cache");
    assert_eq!(re.password.as_ref().unwrap().reveal(), "redispw");
    assert_eq!(re.published, Some(6380));

    let rb = found(&c, "rabbit");
    assert_eq!(rb.user.as_deref(), Some("bunny"));
    assert_eq!(rb.published, Some(5673));

    let mi = found(&c, "files");
    assert_eq!(mi.product, Product::Minio);
    assert_eq!(mi.user.as_deref(), Some("admin"));
    assert_eq!(mi.published, Some(9100));

    assert_eq!(found(&c, "mail").product, Product::Smtp);
    assert!(svc(&c, "web").found.is_none());
    assert!(svc(&c, "built").found.is_none());
}

#[test]
fn environment_as_a_list_and_a_map_read_the_same() {
    let list = "services:\n  a:\n    image: postgres\n    environment: [\"POSTGRES_USER=u\", \"POSTGRES_PASSWORD=p\"]\n";
    let map = "services:\n  a:\n    image: postgres\n    environment:\n      POSTGRES_USER: u\n      POSTGRES_PASSWORD: p\n";
    let (a, b) = (parse_one(list, ""), parse_one(map, ""));
    assert_eq!(found(&a, "a"), found(&b, "a"));
    assert_eq!(found(&a, "a").user.as_deref(), Some("u"));
}

#[test]
fn env_file_values_sit_under_environment() {
    let yaml = "services:\n  a:\n    image: postgres\n    env_file: [db.env]\n    environment:\n      POSTGRES_DB: fromenv\n";
    let read = |p: &str| {
        (p == "db.env")
            .then(|| "POSTGRES_USER=filed\nPOSTGRES_DB=ignored\nPOSTGRES_PASSWORD=pw\n".to_owned())
    };
    let c = parse("c.yaml", yaml, &[], "", &read).unwrap();
    let f = found(&c, "a");
    assert_eq!(f.user.as_deref(), Some("filed"));
    assert_eq!(f.database.as_deref(), Some("fromenv"));
    assert_eq!(f.password.as_ref().unwrap().reveal(), "pw");
    let c = parse("c.yaml", yaml, &[], "", &no_files).unwrap();
    assert!(found(&c, "a").notes.iter().any(|n| n.contains("db.env")));
}

#[test]
fn an_override_file_is_merged_the_way_docker_does() {
    let base = "services:\n  db:\n    image: postgres:15\n    ports: [\"5432:5432\"]\n    environment:\n      POSTGRES_PASSWORD: base\n      POSTGRES_USER: keep\n";
    let over = "services:\n  db:\n    image: postgres:16\n    ports: [\"6000:5432\"]\n    environment:\n      POSTGRES_PASSWORD: over\n  extra:\n    image: redis\n    ports: [\"6379:6379\"]\n";
    let c = parse("c.yaml", base, &[over], "", &no_files).unwrap();
    assert_eq!(c.services.len(), 2);
    let db = svc(&c, "db");
    assert_eq!(db.image, "postgres:16");
    let f = db.found.as_ref().unwrap();
    // Ports are added to: the first matching entry (the base one) is used.
    assert_eq!(f.published, Some(5432));
    assert_eq!(f.user.as_deref(), Some("keep"));
    assert_eq!(f.password.as_ref().unwrap().reveal(), "over");
    assert!(svc(&c, "extra").found.is_some());
}

#[test]
fn dotenv_fills_variables_and_unset_ones_become_references() {
    let yaml = r#"
services:
  db:
    image: postgres
    ports: ["${PG_PORT:-5432}:5432"]
    environment:
      POSTGRES_USER: ${PG_USER}
      POSTGRES_PASSWORD: ${PG_PASSWORD}
      POSTGRES_DB: ${PG_DB:-orders}
  cache:
    image: redis
    command: redis-server --requirepass ${REDIS_PASSWORD}
  other:
    image: mysql
    environment:
      MYSQL_ROOT_PASSWORD: pre-${UNSET_PART}-post
      MYSQL_DATABASE: cost$$5
"#;
    let c = parse_one(yaml, "PG_USER=app\nPG_PORT=5433\n");
    let db = found(&c, "db");
    assert_eq!(db.published, Some(5433));
    assert_eq!(db.user.as_deref(), Some("app"));
    assert_eq!(db.database.as_deref(), Some("orders"));
    assert_eq!(
        db.password.as_ref().unwrap().variable(),
        Some("PG_PASSWORD")
    );
    assert_eq!(
        found(&c, "cache").password.as_ref().unwrap().variable(),
        Some("REDIS_PASSWORD")
    );
    let other = found(&c, "other");
    assert!(other.password.as_ref().unwrap().is_partial());
    assert_eq!(other.database.as_deref(), Some("cost$5"));
}

#[test]
fn profiles_mark_inactive_services() {
    let yaml = "services:\n  a:\n    image: redis\n    profiles: [debug]\n  b:\n    image: redis\n  c:\n    image: redis\n    profiles: [tools]\n";
    let c = parse_one(yaml, "COMPOSE_PROFILES=tools\n");
    assert!(svc(&c, "a").inactive);
    assert!(!svc(&c, "b").inactive);
    assert!(!svc(&c, "c").inactive);
}

#[test]
fn a_yaml_alias_bomb_is_refused() {
    let mut y = String::from(
        "x-a: &a [\"lol\", \"lol\", \"lol\", \"lol\", \"lol\", \"lol\", \"lol\", \"lol\", \"lol\"]\n",
    );
    let mut prev = "a".to_owned();
    for (i, n) in ["b", "c", "d", "e", "f", "g", "h", "i", "j", "k"]
        .iter()
        .enumerate()
    {
        y.push_str(&format!(
            "x-{n}: &{n} [*{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}]\n"
        ));
        prev = (*n).to_owned();
        let _ = i;
    }
    y.push_str("services:\n  a:\n    image: redis\n");
    let e = parse("c.yaml", &y, &[], "", &no_files).unwrap_err();
    assert!(matches!(e, ComposeError::Bomb(_)), "{e}");

    // Thousands of aliases of one small anchor.
    let mut y = String::from("x: &x hello\nlist:\n");
    for _ in 0..400 {
        y.push_str("  - *x\n");
    }
    y.push_str("services:\n  a:\n    image: redis\n");
    assert!(matches!(
        parse("c.yaml", &y, &[], "", &no_files),
        Err(ComposeError::Bomb(_))
    ));
}

#[test]
fn deeply_nested_yaml_is_refused() {
    let mut y = String::from("services:\n  a:\n    image: redis\n    x: ");
    y.push_str(&"[".repeat(300));
    y.push_str(&"]".repeat(300));
    y.push('\n');
    assert!(parse("c.yaml", &y, &[], "", &no_files).is_err());
}

#[test]
fn an_oversize_file_is_refused() {
    let big = format!(
        "services:\n  a:\n    image: redis\n# {}\n",
        "x".repeat(MAX_FILE_BYTES)
    );
    assert_eq!(
        parse("c.yaml", &big, &[], "", &no_files).unwrap_err(),
        ComposeError::TooBig("c.yaml".into())
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("compose.yaml");
    std::fs::write(&path, big).unwrap();
    assert!(matches!(load(&path), Err(ComposeError::TooBig(_))));
}

#[test]
fn a_file_with_no_services_or_bad_yaml_says_so() {
    assert!(matches!(
        parse("c.yaml", "version: '3'\n", &[], "", &no_files),
        Err(ComposeError::NoServices(_))
    ));
    assert!(matches!(
        parse("c.yaml", "services: [unclosed\n", &[], "", &no_files),
        Err(ComposeError::Yaml(..))
    ));
}

#[test]
fn load_reads_override_dotenv_and_env_files_next_to_the_file() {
    let outer = tempfile::tempdir().unwrap();
    let d = &outer.path().join("project");
    std::fs::create_dir_all(d).unwrap();
    std::fs::write(
        d.join("docker-compose.yml"),
        "services:\n  db:\n    image: postgres\n    env_file: [./db.env, ../outside.env]\n    ports: ['${P}:5432']\n    environment:\n      POSTGRES_PASSWORD: ${PW}\n",
    )
    .unwrap();
    std::fs::write(
        d.join("docker-compose.override.yml"),
        "services:\n  db:\n    environment:\n      POSTGRES_DB: fromoverride\n",
    )
    .unwrap();
    std::fs::write(d.join(".env"), "P=5499\nPW=envpw\n").unwrap();
    std::fs::write(d.join("db.env"), "POSTGRES_USER=filed\n").unwrap();
    std::fs::write(
        d.parent().unwrap().join("outside.env"),
        "POSTGRES_USER=escaped\n",
    )
    .unwrap();
    let c = load(&d.join("docker-compose.yml")).unwrap();
    assert_eq!(c.also_read.len(), 2);
    let f = found(&c, "db");
    assert_eq!(f.published, Some(5499));
    assert_eq!(f.user.as_deref(), Some("filed"));
    assert_eq!(f.database.as_deref(), Some("fromoverride"));
    assert_eq!(f.password.as_ref().unwrap().reveal(), "envpw");
    assert!(f.notes.iter().any(|n| n.contains("outside.env")));
    assert_eq!(find(d), Some(d.join("docker-compose.yml")));
    // A custom file name takes no override.
    std::fs::copy(d.join("docker-compose.yml"), d.join("stack.yml")).unwrap();
    assert!(load(&d.join("stack.yml")).unwrap().also_read.len() == 1);
}

const KAFKA: &str = r#"
services:
  kafka:
    image: bitnami/kafka:3.7
    ports:
      - "9092:9092"
      - "9094:9094"
    environment:
      KAFKA_CFG_ADVERTISED_LISTENERS: INTERNAL://kafka:9092,EXTERNAL://kafka-host:9094
  conf:
    image: confluentinc/cp-kafka:7.6.0
    ports: ["29092:29092"]
    environment:
      KAFKA_ADVERTISED_LISTENERS: PLAINTEXT://kafka:9092,PLAINTEXT_HOST://localhost:29092
"#;

#[test]
fn kafka_uses_the_listener_clients_outside_docker_use() {
    let mut c = parse_one(KAFKA, "");
    let k = found(&c, "kafka");
    assert_eq!(k.published, Some(9094));
    assert_eq!(k.kafka.as_ref().unwrap().advertised_host, "kafka-host");
    let k2 = found(&c, "conf");
    assert_eq!(k2.kafka.as_ref().unwrap().advertised_host, "localhost");
    c.check_hosts(&|_| false);
    assert_eq!(
        found(&c, "kafka").kafka.as_ref().unwrap().resolves,
        Some(false)
    );
    assert_eq!(
        found(&c, "conf").kafka.as_ref().unwrap().resolves,
        Some(true)
    );
    c.check_hosts(&|h| h == "kafka-host");
    assert_eq!(
        found(&c, "kafka").kafka.as_ref().unwrap().resolves,
        Some(true)
    );
}

#[test]
fn a_kafka_host_this_computer_cannot_find_gets_no_alias_but_guidance() {
    let mut c = parse_one(KAFKA, "");
    c.check_hosts(&|_| false);
    // The announced host is not in the brokers list, so an alias could not fix it.
    let d = build(svc(&c, "kafka"), "events", HostChoice::Localhost, true).unwrap();
    assert_eq!(d.table["brokers"].as_str(), Some("localhost:9094"));
    assert_eq!(d.alias, None);
    assert_eq!(d.hosts_line.as_deref(), Some("127.0.0.1 kafka-host"));
    assert!(
        d.warnings.iter().any(
            |w| w.contains("kafka-host:9094, which this computer can't find")
                && w.contains("advertised.listeners")
        ),
        "{:?}",
        d.warnings
    );
    // Found host: no alias is needed.
    let d = build(svc(&c, "conf"), "conf", HostChoice::Localhost, true).unwrap();
    assert_eq!(d.alias, None);
}

fn draft(c: &Compose, service: &str, name: &str) -> Draft {
    build(svc(c, service), name, HostChoice::Localhost, false).unwrap()
}

#[test]
fn drafts_hold_no_password_and_name_the_vault_entry() {
    let c = parse_one(FULL, "");
    let d = draft(&c, "db", "orders-db");
    assert_eq!(d.area, Area::Databases);
    assert_eq!(d.table["kind"].as_str(), Some("postgres"));
    assert_eq!(d.table["host"].as_str(), Some("localhost"));
    assert_eq!(d.table["port"].as_integer(), Some(55432));
    assert_eq!(d.table["database"].as_str(), Some("ordersdb"));
    assert_eq!(d.table["user"].as_str(), Some("orders"));
    assert_eq!(
        d.table["password_var"].as_str(),
        Some("DB_ORDERS_DB_PASSWORD")
    );
    assert_eq!(d.secrets.len(), 1);
    assert_eq!(d.secrets[0].0, "DB_ORDERS_DB_PASSWORD");
    let text = toml::to_string(&d.table).unwrap();
    assert!(!text.contains("s3cret-pg"), "{text}");
    // Debug never prints the password.
    assert!(!format!("{d:?}").contains("s3cret-pg"));
    assert!(!format!("{:?}", found(&c, "db")).contains("s3cret-pg"));
}

#[test]
fn every_known_product_builds_a_valid_file() {
    let c = parse_one(FULL, "");
    for (service, name, kind) in [
        ("db", "a1", "postgres"),
        ("mysql", "a2", "mysql"),
        ("maria", "a3", "mysql"),
        ("mongo", "a4", "mongodb"),
        ("cache", "a5", "redis"),
        ("rabbit", "a6", "amqp"),
        ("files", "a7", "minio"),
    ] {
        let d = draft(&c, service, name);
        assert_eq!(d.kind, kind);
        let t = &d.table;
        assert!(
            rigel_model::connection::missing_required(kind, t).is_empty(),
            "{service}: {t:?}"
        );
    }
    let d = draft(&c, "files", "files");
    assert_eq!(d.table["endpoint"].as_str(), Some("http://localhost:9100"));
    // The access key is a credential: vault, not file.
    assert!(d.table.get("access_key").is_none());
    assert_eq!(d.table["access_key_var"].as_str(), Some("FILES_ACCESS_KEY"));
    assert!(
        d.secrets
            .iter()
            .any(|(n, v)| n == "FILES_ACCESS_KEY" && v.reveal() == "admin")
    );
    assert_eq!(d.table["secret_key_var"].as_str(), Some("FILES_PASSWORD"));
    let d = draft(&c, "rabbit", "rabbit");
    assert_eq!(d.table["username"].as_str(), Some("bunny"));
    assert_eq!(d.table["port"].as_integer(), Some(5673));
    let d = draft(&c, "mail", "mail");
    assert_eq!(d.kind, "smtp");
    assert_eq!(d.table["host"].as_str(), Some("localhost"));
    assert_eq!(d.table["port"].as_integer(), Some(1025));
    assert!(d.secrets.is_empty());
    assert!(build(svc(&c, "web"), "web", HostChoice::Localhost, false).is_err());
}

#[test]
fn an_unset_variable_password_names_the_variable_not_a_value() {
    let c = parse_one(
        "services:\n  db:\n    image: postgres\n    ports: ['5432:5432']\n    environment:\n      POSTGRES_PASSWORD: ${DB_PASS}\n  m:\n    image: mysql\n    ports: ['3306:3306']\n    environment:\n      MYSQL_ROOT_PASSWORD: a-${PART}\n",
        "",
    );
    let d = draft(&c, "db", "db");
    assert_eq!(d.table["password_var"].as_str(), Some("DB_PASS"));
    assert!(d.secrets.is_empty());
    let d = draft(&c, "m", "m");
    assert!(d.table.get("password_var").is_none());
    assert!(d.secrets.is_empty());
    assert!(d.warnings.iter().any(|w| w.contains("Set the password")));
}

#[test]
fn a_service_without_a_published_port_needs_its_service_name() {
    let c = parse_one(
        "services:\n  db:\n    image: postgres\n    environment:\n      POSTGRES_PASSWORD: p\n",
        "",
    );
    let e = build(svc(&c, "db"), "db", HostChoice::Localhost, false).unwrap_err();
    assert!(e.contains("no published port"), "{e}");
    let d = build(svc(&c, "db"), "db", HostChoice::ServiceName, true).unwrap();
    assert_eq!(d.table["host"].as_str(), Some("db"));
    assert_eq!(d.table["port"].as_integer(), Some(5432));
    assert_eq!(d.alias.as_deref(), Some("db"));
}

#[test]
fn write_stores_secrets_in_the_vault_and_never_in_files() {
    let c = parse_one(FULL, "");
    let drafts = vec![
        draft(&c, "db", "orders-db"),
        draft(&c, "cache", "cache"),
        draft(&c, "rabbit", "queue"),
        draft(&c, "files", "files"),
        draft(&c, "mongo", "docs"),
    ];
    let dir = tempfile::tempdir().unwrap();
    let mut vault = FakeVault::default();
    let out = write(dir.path(), &drafts, &[], &mut vault, None).unwrap();
    assert_eq!(out.files.len(), 5);
    assert_eq!(vault.values["DB_ORDERS_DB_PASSWORD"], "s3cret-pg");
    assert_eq!(vault.values["DB_CACHE_PASSWORD"], "redispw");
    assert_eq!(vault.values["QUEUE_PASSWORD"], "carrot");
    assert_eq!(vault.values["FILES_PASSWORD"], "minio-secret");
    assert_eq!(vault.values["DB_DOCS_PASSWORD"], "mongopw");
    let mut all = String::new();
    for p in &out.files {
        all.push_str(&std::fs::read_to_string(p).unwrap());
    }
    for secret in ["s3cret-pg", "redispw", "carrot", "minio-secret", "mongopw"] {
        assert!(!all.contains(secret), "{secret} leaked into a file");
    }
    assert!(all.contains("password_var = \"DB_ORDERS_DB_PASSWORD\""));
    assert!(dir.path().join("databases/orders-db.toml").is_file());
    assert!(dir.path().join("messaging/queue.toml").is_file());
    assert!(dir.path().join("storage/files.toml").is_file());
    // The files load again as the app reads them.
    let listed =
        rigel_model::connection::list(dir.path(), rigel_model::connection::Family::Messaging);
    assert_eq!(listed.len(), 1);
    assert!(listed[0].error.is_none(), "{:?}", listed[0].error);
}

#[test]
fn a_name_that_exists_is_refused_and_nothing_is_written() {
    let c = parse_one(FULL, "");
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("messaging")).unwrap();
    std::fs::write(
        dir.path().join("messaging/queue.toml"),
        "kind = \"amqp\"\nhost = \"h\"\n",
    )
    .unwrap();
    // The same name in another group is a clash too (a name is unique in the project).
    let drafts = vec![draft(&c, "db", "fresh"), draft(&c, "cache", "queue")];
    let mut vault = FakeVault::default();
    let e = write(dir.path(), &drafts, &[], &mut vault, None).unwrap_err();
    assert!(e.contains("already exists"), "{e}");
    assert!(vault.values.is_empty());
    assert!(!dir.path().join("databases/fresh.toml").exists());

    let drafts = vec![draft(&c, "db", "Same"), draft(&c, "cache", "same")];
    let e = write(dir.path(), &drafts, &[], &mut vault, None).unwrap_err();
    assert!(e.contains("same name"), "{e}");

    let taken = vec!["Orders".to_owned()];
    assert!(
        name_problem("orders", &taken, &[])
            .unwrap()
            .contains("already exists")
    );
    assert!(name_problem("", &taken, &[]).is_some());
    assert!(name_problem("a/b", &taken, &[]).is_some());
    assert!(name_problem("ok_name-1", &taken, &["other"]).is_none());
    assert_eq!(default_name("my.service"), "my-service");
}

#[test]
fn a_vault_failure_writes_no_file_and_forgets_earlier_secrets() {
    let c = parse_one(FULL, "");
    let drafts = vec![draft(&c, "db", "orders-db"), draft(&c, "cache", "cache")];
    let dir = tempfile::tempdir().unwrap();
    let mut vault = FakeVault {
        fail_on: Some("DB_CACHE_PASSWORD".into()),
        ..Default::default()
    };
    let e = write(dir.path(), &drafts, &[], &mut vault, None).unwrap_err();
    assert!(e.contains("Cannot save the secret"), "{e}");
    assert!(!e.contains("redispw") && !e.contains("s3cret-pg"));
    assert!(vault.values.is_empty());
    assert!(!dir.path().join("databases").exists());
}

#[test]
fn colliding_secret_names_get_a_unique_suffix_and_nothing_is_overwritten() {
    let c = parse_one(FULL, "");
    // orders-db and orders_db would both be DB_ORDERS_DB_PASSWORD.
    let drafts = vec![
        draft(&c, "db", "orders-db"),
        draft(&c, "cache", "orders_db"),
    ];
    let dir = tempfile::tempdir().unwrap();
    // An existing vault entry and an existing connection that names another one.
    let mut vault = FakeVault::default();
    vault
        .values
        .insert("DB_ORDERS_DB_PASSWORD".into(), "old-value".into());
    std::fs::create_dir_all(dir.path().join("messaging")).unwrap();
    std::fs::write(
        dir.path().join("messaging/q.toml"),
        "kind = \"amqp\"\nhost = \"h\"\npassword_var = \"db_orders_db_password_2\"\n",
    )
    .unwrap();
    let out = write(dir.path(), &drafts, &[], &mut vault, None).unwrap();
    assert_eq!(vault.values["DB_ORDERS_DB_PASSWORD"], "old-value");
    assert_eq!(vault.values["DB_ORDERS_DB_PASSWORD_3"], "s3cret-pg");
    assert_eq!(vault.values["DB_ORDERS_DB_PASSWORD_4"], "redispw");
    assert_eq!(out.warnings.len(), 2);
    let f1 = std::fs::read_to_string(dir.path().join("databases/orders-db.toml")).unwrap();
    assert!(
        f1.contains("password_var = \"DB_ORDERS_DB_PASSWORD_3\""),
        "{f1}"
    );
    let f2 = std::fs::read_to_string(dir.path().join("databases/orders_db.toml")).unwrap();
    assert!(
        f2.contains("password_var = \"DB_ORDERS_DB_PASSWORD_4\""),
        "{f2}"
    );
}

#[test]
fn a_failure_never_forgets_a_secret_that_existed_before() {
    let c = parse_one(FULL, "");
    let drafts = vec![draft(&c, "db", "orders-db"), draft(&c, "cache", "cache")];
    let dir = tempfile::tempdir().unwrap();
    let mut vault = FakeVault {
        fail_on: Some("DB_CACHE_PASSWORD".into()),
        ..Default::default()
    };
    vault
        .values
        .insert("DB_ORDERS_DB_PASSWORD".into(), "old-value".into());
    write(dir.path(), &drafts, &[], &mut vault, None).unwrap_err();
    assert_eq!(vault.values.len(), 1);
    assert_eq!(vault.values["DB_ORDERS_DB_PASSWORD"], "old-value");
}

#[test]
fn secret_names_are_valid_variable_names() {
    use super::build::secret_name_for;
    assert_eq!(
        secret_name_for(Area::Databases, "orders-db", "password"),
        "DB_ORDERS_DB_PASSWORD"
    );
    assert_eq!(
        secret_name_for(Area::Messaging, "9-queue", "password"),
        "S_9_QUEUE_PASSWORD"
    );
    let long = secret_name_for(Area::Databases, &"x".repeat(200), "password");
    assert!(long.len() <= 64 && long.ends_with("_PASSWORD"), "{long}");
}

#[test]
fn a_yaml_error_shows_the_place_not_the_text() {
    let e = parse(
        "c.yaml",
        "services:\n  db:\n    image: postgres\n    environment: {POSTGRES_PASSWORD: hunter2-secret, [}\n",
        &[],
        "",
        &no_files,
    )
    .unwrap_err();
    let msg = e.to_string();
    assert!(matches!(e, ComposeError::Yaml(..)), "{msg}");
    assert!(msg.contains("line "), "{msg}");
    assert!(!msg.contains("hunter2"), "{msg}");
}

#[test]
fn a_merge_key_fixture_with_one_anchor_in_many_services_is_read() {
    let mut y = String::from(
        "x-common: &c\n  restart: always\n  environment:\n    POSTGRES_PASSWORD: pw\nservices:\n",
    );
    for i in 0..120 {
        y.push_str(&format!(
            "  db{i}:\n    <<: *c\n    image: postgres\n    ports: ['{}:5432']\n",
            6000 + i
        ));
    }
    let c = parse_one(&y, "");
    assert_eq!(c.services.len(), 120);
    assert_eq!(found(&c, "db7").published, Some(6007));
    assert_eq!(found(&c, "db7").password.as_ref().unwrap().reveal(), "pw");
}

#[cfg(unix)]
#[test]
fn symlinks_that_leave_the_compose_folder_are_not_read() {
    let outer = tempfile::tempdir().unwrap();
    let d = outer.path().join("project");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        outer.path().join("secret.env"),
        "POSTGRES_PASSWORD=escaped\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(outer.path().join("secret.env"), d.join("db.env")).unwrap();
    std::os::unix::fs::symlink(outer.path().join("secret.env"), d.join(".env")).unwrap();
    std::fs::write(
        d.join("compose.yaml"),
        "services:\n  db:\n    image: postgres\n    env_file: db.env\n    environment:\n      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:-none}\n",
    )
    .unwrap();
    let c = load(&d.join("compose.yaml")).unwrap();
    let f = found(&c, "db");
    assert_eq!(f.password.as_ref().unwrap().reveal(), "none");
    assert!(f.notes.iter().any(|n| n.contains("db.env")));
    assert!(c.also_read.is_empty());
    assert!(
        c.warnings
            .iter()
            .any(|w| w.contains("outside the compose folder"))
    );
}

#[test]
fn env_file_values_use_the_project_dotenv_and_a_chosen_env_file_may_be_anywhere() {
    let outer = tempfile::tempdir().unwrap();
    let d = outer.path().join("project");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("compose.yaml"), "services:\n  db:\n    image: postgres\n    env_file: db.env\n    ports: ['${P:-1}:5432']\n").unwrap();
    std::fs::write(d.join("db.env"), "POSTGRES_PASSWORD=${PW}\n").unwrap();
    std::fs::write(d.join(".env"), "PW=beside\nP=5001\n").unwrap();
    let qa = outer.path().join("elsewhere.qa");
    std::fs::write(&qa, "PW=chosen\nP=5002\n").unwrap();
    let pw = |c: &Compose| {
        found(c, "db")
            .password
            .as_ref()
            .unwrap()
            .reveal()
            .to_owned()
    };
    let c = load(&d.join("compose.yaml")).unwrap();
    assert_eq!(pw(&c), "beside");
    let c = load_with(&d.join("compose.yaml"), &EnvSource::File(qa.clone())).unwrap();
    assert_eq!(pw(&c), "chosen");
    assert_eq!(found(&c, "db").published, Some(5002));
    // The chosen file's path is not kept.
    assert!(c.also_read.iter().all(|p| p != &qa));
    assert!(!format!("{c:?}").contains("elsewhere.qa"));
    let c = load_with(&d.join("compose.yaml"), &EnvSource::Nothing).unwrap();
    assert_eq!(pw(&c), "{{PW}}");
    let missing = load_with(
        &d.join("compose.yaml"),
        &EnvSource::File(outer.path().join("nope.env")),
    );
    let e = missing.unwrap_err().to_string();
    assert!(!e.contains("nope.env"), "{e}");
}

#[test]
fn smtp_catchers_map_to_their_ports() {
    let y = "services:\n  mp: {image: axllent/mailpit, ports: ['1026:1025']}\n  mh: {image: mailhog/mailhog, ports: ['1025:1025']}\n  s4: {image: rnwood/smtp4dev, ports: ['2525:25']}\n  s4b: {image: rnwood/smtp4dev}\n";
    let c = parse_one(y, "");
    assert_eq!(found(&c, "mp").container_port, 1025);
    assert_eq!(found(&c, "s4").container_port, 25);
    assert_eq!(found(&c, "s4b").container_port, 25);
    let d = build(svc(&c, "s4"), "s4", HostChoice::Localhost, false).unwrap();
    assert_eq!(d.table["port"].as_integer(), Some(2525));
    let d = build(svc(&c, "s4b"), "s4b", HostChoice::ServiceName, false).unwrap();
    assert_eq!(d.table["port"].as_integer(), Some(25));
    assert!(rigel_model::connection::missing_required("smtp", &d.table).is_empty());
}

#[test]
fn an_unreadable_vault_stops_the_import_with_a_clear_message() {
    let c = parse_one(FULL, "");
    let dir = tempfile::tempdir().unwrap();
    let mut vault = FakeVault {
        unreadable: true,
        ..Default::default()
    };
    let e = write(
        dir.path(),
        &[draft(&c, "db", "orders-db")],
        &[],
        &mut vault,
        None,
    )
    .unwrap_err();
    assert!(e.starts_with("The project vault cannot be opened"), "{e}");
    assert!(!dir.path().join("databases").exists());
}

#[test]
fn the_unique_suffix_search_is_capped() {
    let c = parse_one(FULL, "");
    let dir = tempfile::tempdir().unwrap();
    let mut vault = FakeVault::default();
    vault
        .values
        .insert("DB_ORDERS_DB_PASSWORD".into(), "x".into());
    for i in 2..=200 {
        vault
            .values
            .insert(format!("DB_ORDERS_DB_PASSWORD_{i}"), "x".into());
    }
    let e = write(
        dir.path(),
        &[draft(&c, "db", "orders-db")],
        &[],
        &mut vault,
        None,
    )
    .unwrap_err();
    assert!(e.contains("Too many secrets"), "{e}");
}

#[test]
fn a_failure_reports_secrets_it_could_not_remove() {
    let c = parse_one(FULL, "");
    let dir = tempfile::tempdir().unwrap();
    // The second file clashes on disk after the first secrets were stored.
    std::fs::create_dir_all(dir.path().join("databases")).unwrap();
    let drafts = vec![draft(&c, "db", "orders-db"), draft(&c, "cache", "cache")];
    let mut vault = FakeVault {
        stuck: true,
        fail_on: Some("DB_CACHE_PASSWORD".into()),
        ..Default::default()
    };
    let e = write(dir.path(), &drafts, &[], &mut vault, None).unwrap_err();
    assert!(
        e.contains("1 secret could not be removed again: DB_ORDERS_DB_PASSWORD"),
        "{e}"
    );
    assert!(!e.contains("s3cret-pg"));
}

#[test]
fn a_password_with_literal_braces_is_kept_but_an_unset_variable_is_not() {
    let y = "services:\n  a:\n    image: postgres\n    ports: ['5432:5432']\n    environment:\n      POSTGRES_PASSWORD: 'p{{x}}w'\n  b:\n    image: postgres\n    ports: ['5433:5432']\n    environment:\n      POSTGRES_PASSWORD: ${UNSET_PW}\n  c:\n    image: postgres\n    ports: ['5434:5432']\n    environment:\n      POSTGRES_PASSWORD: pre-${UNSET_PW}\n";
    let c = parse_one(y, "");
    let a = found(&c, "a").password.as_ref().unwrap();
    assert!(a.variable().is_none() && !a.is_partial());
    assert_eq!(a.reveal(), "p{{x}}w");
    assert_eq!(
        found(&c, "b").password.as_ref().unwrap().variable(),
        Some("UNSET_PW")
    );
    assert!(found(&c, "c").password.as_ref().unwrap().is_partial());
}

#[test]
fn only_plain_service_names_get_an_alias() {
    assert!(is_service_host("db_1-x"));
    assert!(!is_service_host("a.b"));
    let c = parse_one(
        "services:\n  my.db:\n    image: postgres\n    environment:\n      POSTGRES_PASSWORD: p\n",
        "",
    );
    let d = build(svc(&c, "my.db"), "x", HostChoice::ServiceName, true).unwrap();
    assert_eq!(d.alias, None);
}

#[test]
fn a_huge_chain_of_variables_in_dotenv_is_a_bomb_not_a_hang() {
    let mut env = String::from("A0=xxxxxxxxxxxxxxxx\n");
    for i in 1..40 {
        env.push_str(&format!("A{i}=${{A{}}}${{A{}}}\n", i - 1, i - 1));
    }
    let e = parse(
        "c.yaml",
        "services:\n  a:\n    image: redis\n",
        &[],
        &env,
        &no_files,
    )
    .unwrap_err();
    assert!(matches!(e, ComposeError::Bomb(_)), "{e}");
}
