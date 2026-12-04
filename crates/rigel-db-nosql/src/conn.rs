//! Adapters from the engines to `rigel_db`'s `DbDriver` / `DbConnection` contract.
//!
//! A statement is `<VERB> <json>` where the JSON is `{"op", "target", "args"}`. The verb exists so
//! the shared `Database` guard (which classifies the leading keyword) sees reads as `SELECT` and
//! writes as `UPDATE`; the connection re-checks that the verb matches the operation and refuses
//! writes itself unless the spec has `allow_writes`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use rigel_db::Registry;
use rigel_db::config::{ConnectionSpec, TlsVerify};
use rigel_db::core::{
    BoxFuture, Column, ColumnInfo, DbConnection, DbDriver, DbError, DbResult, DbValue,
    QueryOptions, RowStream, SchemaInfo, SchemaNode, TableInfo, TableKind,
};
use rigel_queues::aws::{AwsCredentials, region_from_env};
use rigel_queues::redis_client::RedisConfig;
use serde_json::{Value, json};

use crate::dynamo::{DynamoConfig, DynamoDb};
use crate::mongo::{Mongo, MongoConfig};
use crate::redis_store::{RedisStore, RedisStoreConfig};
use crate::{Engine, Limits, Query};

/// Register the `mongodb`, `redis` and `dynamodb` drivers (plus `mongo` and `dynamo` aliases).
pub fn register(r: &mut Registry) {
    r.register(Arc::new(MongoDriver));
    r.register(Arc::new(RedisDriver));
    r.register(Arc::new(DynamoDriver));
    r.alias("mongo", "mongodb");
    r.alias("dynamo", "dynamodb");
}

fn is_write(kind: &str, q: &Query) -> DbResult<bool> {
    let r = match kind {
        "mongodb" => crate::mongo::plan(q).map(|p| p.is_write()),
        "redis" => crate::redis_store::command_is_write(&q.op),
        _ => Ok(crate::dynamo::op_is_write(&q.op)),
    };
    r.map_err(|e| DbError::Query(format!("{e:#}")))
}

/// Encode a query as a statement for `Database::query` (`SELECT {...}` for reads, `UPDATE {...}`
/// for writes). `kind` is `mongodb`, `redis` or `dynamodb`.
pub fn statement(kind: &str, q: &Query) -> DbResult<String> {
    let verb = if is_write(kind, q)? {
        "UPDATE"
    } else {
        "SELECT"
    };
    let body = json!({"op": q.op, "target": q.target, "args": q.args});
    Ok(format!("{verb} {body}"))
}

fn parse_statement(sql: &str) -> DbResult<(bool, Query)> {
    let sql = sql.trim();
    let (verb, rest) = sql
        .split_once(char::is_whitespace)
        .ok_or_else(|| DbError::Query("expected `SELECT|UPDATE {json}`".into()))?;
    let declared_write = match verb.to_ascii_uppercase().as_str() {
        "SELECT" => false,
        "UPDATE" => true,
        _ => {
            return Err(DbError::Query(
                "statement must start with SELECT or UPDATE".into(),
            ));
        }
    };
    let v: Value = serde_json::from_str(rest.trim())
        .map_err(|e| DbError::Query(format!("statement body is not valid JSON: {e}")))?;
    let op = v["op"]
        .as_str()
        .ok_or_else(|| DbError::Query("statement needs an `op`".into()))?
        .to_owned();
    Ok((
        declared_write,
        Query {
            op,
            target: v["target"].as_str().map(str::to_owned),
            args: v.get("args").cloned().unwrap_or(Value::Null),
        },
    ))
}

fn err(e: anyhow::Error) -> DbError {
    DbError::Query(format!("{e:#}"))
}

fn json_to_value(v: &Value) -> DbValue {
    match v {
        Value::Null => DbValue::Null,
        Value::Bool(b) => DbValue::Bool(*b),
        Value::Number(n) => n
            .as_i64()
            .map(DbValue::Int)
            .or_else(|| n.as_u64().map(DbValue::UInt))
            .or_else(|| n.as_f64().map(DbValue::Float))
            .unwrap_or(DbValue::Null),
        Value::String(s) => DbValue::Text(s.clone()),
        other => DbValue::Json(other.clone()),
    }
}

struct VecStream {
    columns: Vec<Column>,
    rows: VecDeque<Vec<DbValue>>,
}

impl RowStream for VecStream {
    fn columns(&self) -> &[Column] {
        &self.columns
    }
    fn next(&mut self) -> BoxFuture<'_, DbResult<Option<Vec<DbValue>>>> {
        Box::pin(async move { Ok(self.rows.pop_front()) })
    }
}

fn to_stream(rs: crate::ResultSet, max_rows: usize) -> VecStream {
    let objects = rs.rows.iter().all(Value::is_object) && !rs.columns.is_empty();
    let names: Vec<String> = if objects {
        rs.columns
    } else {
        vec!["value".into()]
    };
    let columns = names
        .iter()
        .map(|n| Column {
            name: n.clone(),
            type_name: "json".into(),
        })
        .collect();
    let rows = rs
        .rows
        .iter()
        .take(max_rows.saturating_add(1))
        .map(|r| {
            if objects {
                names
                    .iter()
                    .map(|n| r.get(n).map_or(DbValue::Null, json_to_value))
                    .collect()
            } else {
                vec![json_to_value(r)]
            }
        })
        .collect();
    VecStream { columns, rows }
}

/// A `DbConnection` over an [`Engine`].
pub struct NoSqlConn<E: Engine> {
    kind: &'static str,
    engine: E,
}

impl<E: Engine> NoSqlConn<E> {
    /// Wrap an engine; `kind` is `mongodb`, `redis` or `dynamodb`.
    pub fn new(kind: &'static str, engine: E) -> Self {
        Self { kind, engine }
    }

    async fn run(
        &self,
        sql: &str,
        params: &[DbValue],
        timeout: Duration,
    ) -> DbResult<crate::ResultSet> {
        if !params.is_empty() {
            return Err(DbError::Unsupported(
                "bound parameters (put values in the JSON statement)".into(),
            ));
        }
        let (declared_write, q) = parse_statement(sql)?;
        let write = is_write(self.kind, &q)?;
        if write && !declared_write {
            return Err(DbError::WriteRefused(format!(
                "`{}` writes but the statement says SELECT",
                q.op
            )));
        }
        if write && self.engine.read_only() {
            return Err(DbError::WriteRefused(format!("`{}` modifies data", q.op)));
        }
        match tokio::time::timeout(timeout, self.engine.query(&q)).await {
            Ok(r) => r.map_err(err),
            Err(_) => Err(DbError::Timeout(timeout.as_millis() as u64)),
        }
    }
}

impl<E: Engine> DbConnection for NoSqlConn<E> {
    fn query<'a>(
        &'a self,
        sql: &'a str,
        params: &'a [DbValue],
        opts: &'a QueryOptions,
    ) -> BoxFuture<'a, DbResult<Box<dyn RowStream>>> {
        Box::pin(async move {
            let rs = self.run(sql, params, opts.timeout).await?;
            Ok(Box::new(to_stream(rs, opts.max_rows)) as Box<dyn RowStream>)
        })
    }

    fn execute<'a>(&'a self, sql: &'a str, params: &'a [DbValue]) -> BoxFuture<'a, DbResult<u64>> {
        Box::pin(async move {
            let rs = self
                .run(
                    sql,
                    params,
                    Duration::from_millis(rigel_db::config::DEFAULT_TIMEOUT_MS),
                )
                .await?;
            Ok(if rs.affected > 0 {
                rs.affected
            } else {
                rs.rows.len() as u64
            })
        })
    }

    fn schema<'a>(&'a self) -> BoxFuture<'a, DbResult<SchemaInfo>> {
        Box::pin(async move {
            let items = self.engine.schema().await.map_err(err)?;
            let db = self.engine.database();
            let tables = items
                .into_iter()
                .map(|i| TableInfo {
                    name: i.name,
                    kind: TableKind::Table,
                    columns: i
                        .detail
                        .map(|d| {
                            vec![ColumnInfo {
                                name: "value".into(),
                                data_type: d,
                                nullable: true,
                                primary_key: false,
                                default: None,
                            }]
                        })
                        .unwrap_or_default(),
                    indexes: Vec::new(),
                })
                .collect();
            Ok(SchemaInfo {
                databases: vec![db.clone()],
                schemas: vec![SchemaNode { name: db, tables }],
            })
        })
    }

    fn cancel<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        // No server-side cancel for these protocols; the guard drops the pending future.
        Box::pin(async { Ok(()) })
    }

    fn ping<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(async move { self.engine.ping().await.map_err(err) })
    }

    fn close<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(async { Ok(()) })
    }
}

fn limits(spec: &ConnectionSpec) -> Limits {
    Limits {
        max_rows: spec.max_rows.saturating_add(1),
        timeout: Duration::from_millis(spec.timeout_ms),
        ..Limits::default()
    }
}

fn connect_err(e: anyhow::Error) -> DbError {
    DbError::Connect(format!("{e:#}"))
}

fn host_port(spec: &ConnectionSpec, default_port: u16) -> String {
    format!(
        "{}:{}",
        spec.host.as_deref().unwrap_or("127.0.0.1"),
        spec.port.unwrap_or(default_port)
    )
}

/// MongoDB: `url` (e.g. `mongodb+srv://...`, a secret) or `host`/`port`; `user`/`password`;
/// `database`; `tls.verify` / `tls.ca`.
pub struct MongoDriver;

impl MongoDriver {
    fn config(spec: &ConnectionSpec) -> MongoConfig {
        let tls = spec.tls.as_ref().filter(|t| t.verify != TlsVerify::Disable);
        MongoConfig {
            uri: spec
                .url
                .clone()
                .unwrap_or_else(|| format!("mongodb://{}", host_port(spec, 27017))),
            database: spec.database.clone().unwrap_or_else(|| "test".into()),
            username: spec.user.clone(),
            password: spec.password.clone(),
            tls: tls.is_some(),
            ca_file: tls.and_then(|t| t.ca.clone()),
            insecure: tls.is_some_and(|t| t.verify == TlsVerify::None),
            read_only: !spec.allow_writes,
            limits: limits(spec),
        }
    }
}

impl DbDriver for MongoDriver {
    fn kind(&self) -> &'static str {
        "mongodb"
    }
    fn connect<'a>(
        &'a self,
        spec: &'a ConnectionSpec,
    ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>> {
        Box::pin(async move {
            let m = Mongo::connect(&Self::config(spec))
                .await
                .map_err(connect_err)?;
            Ok(Box::new(NoSqlConn::new("mongodb", m)) as Box<dyn DbConnection>)
        })
    }
}

/// Redis as a store: `url` or `host`/`port`; `user`/`password`; `database` is the db index.
pub struct RedisDriver;

impl RedisDriver {
    fn config(spec: &ConnectionSpec) -> DbResult<RedisStoreConfig> {
        let tls = spec.tls.as_ref().filter(|t| t.verify != TlsVerify::Disable);
        let scheme = if tls.is_some() { "rediss" } else { "redis" };
        let db = match spec.database.as_deref().filter(|d| !d.is_empty()) {
            Some(d) => Some(
                d.parse::<i64>()
                    .map_err(|_| DbError::Config("redis `database` must be a number".into()))?,
            ),
            None => None,
        };
        let l = limits(spec);
        Ok(RedisStoreConfig {
            redis: RedisConfig {
                url: spec
                    .url
                    .clone()
                    .unwrap_or_else(|| format!("{scheme}://{}", host_port(spec, 6379))),
                username: spec.user.clone(),
                password: spec.password.clone(),
                db,
                ca_file: tls.and_then(|t| t.ca.clone()),
                client_cert: tls.and_then(|t| t.cert.clone().zip(t.key.clone())),
                insecure: tls.is_some_and(|t| t.verify == TlsVerify::None),
                connect_timeout: l.timeout,
                command_timeout: l.timeout,
                ..RedisConfig::default()
            },
            read_only: !spec.allow_writes,
            limits: l,
        })
    }
}

impl DbDriver for RedisDriver {
    fn kind(&self) -> &'static str {
        "redis"
    }
    fn connect<'a>(
        &'a self,
        spec: &'a ConnectionSpec,
    ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>> {
        Box::pin(async move {
            let s = RedisStore::connect(&Self::config(spec)?)
                .await
                .map_err(connect_err)?;
            Ok(Box::new(NoSqlConn::new("redis", s)) as Box<dyn DbConnection>)
        })
    }
}

/// DynamoDB: options `region`, `endpoint` (DynamoDB Local) and `profile`; credentials come from
/// `user` (access key id) plus `password` (secret key), else the AWS env vars or profile.
pub struct DynamoDriver;

impl DynamoDriver {
    fn config(spec: &ConnectionSpec) -> DbResult<DynamoConfig> {
        let creds = match (&spec.user, &spec.password) {
            (Some(k), Some(s)) => AwsCredentials {
                access_key: k.clone(),
                secret_key: s.clone(),
                session_token: None,
            },
            _ => AwsCredentials::resolve(spec.options.get("profile").map(String::as_str))
                .map_err(|e| DbError::Config(format!("{e:#}")))?,
        };
        let region = spec
            .options
            .get("region")
            .cloned()
            .or_else(region_from_env)
            .ok_or_else(|| {
                DbError::Config("dynamodb needs option `region` (or AWS_REGION)".into())
            })?;
        Ok(DynamoConfig {
            region,
            creds,
            endpoint: spec
                .options
                .get("endpoint")
                .cloned()
                .or_else(|| spec.url.clone()),
            read_only: !spec.allow_writes,
            limits: limits(spec),
        })
    }
}

impl DbDriver for DynamoDriver {
    fn kind(&self) -> &'static str {
        "dynamodb"
    }
    fn connect<'a>(
        &'a self,
        spec: &'a ConnectionSpec,
    ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>> {
        Box::pin(async move {
            let d = DynamoDb::new(&Self::config(spec)?).map_err(connect_err)?;
            Ok(Box::new(NoSqlConn::new("dynamodb", d)) as Box<dyn DbConnection>)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_db::{Database, WritePolicy};

    #[test]
    fn statements_round_trip_and_pick_the_verb() {
        let q = Query::new("find", Some("users")).with_args(json!({"filter": {"a": 1}}));
        let s = statement("mongodb", &q).unwrap();
        assert!(s.starts_with("SELECT {"), "{s}");
        let (w, back) = parse_statement(&s).unwrap();
        assert!(!w);
        assert_eq!(back, q);
        let w = Query::new("delete", Some("users")).with_args(json!({"filter": {"id": 1}}));
        assert!(statement("mongodb", &w).unwrap().starts_with("UPDATE "));
        assert!(
            statement("redis", &Query::new("set", Some("k")))
                .unwrap()
                .starts_with("UPDATE")
        );
        assert!(
            statement("dynamodb", &Query::new("put_item", Some("t")))
                .unwrap()
                .starts_with("UPDATE")
        );
        assert!(statement("redis", &Query::new("flushall", None)).is_err());
    }

    #[test]
    fn spec_maps_to_driver_configs() {
        let mut s = ConnectionSpec::new("mongodb");
        s.url = Some("mongodb+srv://u:p@cluster/".into());
        s.database = Some("app".into());
        let c = MongoDriver::config(&s);
        assert!(c.read_only);
        assert_eq!(c.database, "app");
        assert_eq!(c.limits.max_rows, s.max_rows + 1);
        s.allow_writes = true;
        assert!(!MongoDriver::config(&s).read_only);

        let mut r = ConnectionSpec::new("redis");
        r.host = Some("h".into());
        r.database = Some("3".into());
        let c = RedisDriver::config(&r).unwrap();
        assert_eq!(
            (c.redis.url.as_str(), c.redis.db),
            ("redis://h:6379", Some(3))
        );
        r.database = Some("x".into());
        assert!(RedisDriver::config(&r).is_err());

        let mut d = ConnectionSpec::new("dynamodb");
        d.user = Some("AK".into());
        d.password = Some("SK".into());
        d.options.insert("region".into(), "eu-west-1".into());
        d.options
            .insert("endpoint".into(), "http://localhost:8000".into());
        let c = DynamoDriver::config(&d).unwrap();
        assert_eq!(c.endpoint.as_deref(), Some("http://localhost:8000"));
        assert!(c.read_only);
    }

    #[test]
    fn registers_kinds_and_aliases() {
        let mut r = Registry::new();
        register(&mut r);
        for k in ["mongodb", "mongo", "redis", "dynamodb", "dynamo"] {
            assert!(r.get(k).is_ok(), "{k}");
        }
    }

    /// A tiny RESP server for the guard test.
    async fn fake_redis() -> String {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((sock, _)) = l.accept().await {
                tokio::spawn(async move {
                    let (r, mut w) = sock.into_split();
                    let mut r = BufReader::new(r);
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                            break;
                        }
                        let n: usize = line.trim()[1..].parse().unwrap();
                        let mut cmd = Vec::new();
                        for _ in 0..n {
                            line.clear();
                            r.read_line(&mut line).await.unwrap();
                            let len: usize = line.trim()[1..].parse().unwrap();
                            let mut b = vec![0u8; len + 2];
                            r.read_exact(&mut b).await.unwrap();
                            b.truncate(len);
                            cmd.push(String::from_utf8_lossy(&b).into_owned());
                        }
                        let reply = match cmd[0].as_str() {
                            "GET" => "$2\r\nv1\r\n".to_owned(),
                            "SET" => "+OK\r\n".to_owned(),
                            _ => "+PONG\r\n".to_owned(),
                        };
                        w.write_all(reply.as_bytes()).await.unwrap();
                    }
                });
            }
        });
        format!("redis://{addr}")
    }

    #[tokio::test]
    async fn database_guard_reads_and_refuses_writes_through_the_registry() {
        let mut reg = Registry::new();
        register(&mut reg);
        let mut spec = ConnectionSpec::new("redis");
        spec.url = Some(fake_redis().await);
        let db = Database::open(&reg, &spec, WritePolicy::default())
            .await
            .unwrap();
        db.ping().await.unwrap();

        let get = statement("redis", &Query::new("get", Some("k"))).unwrap();
        let r = db.query(&get, &[], None).await.unwrap();
        assert_eq!(r.rows, [vec![DbValue::Text("v1".into())]]);
        assert_eq!(r.columns[0].name, "value");

        let set = statement(
            "redis",
            &Query::new("set", Some("k")).with_args(json!(["v"])),
        )
        .unwrap();
        let e = db.query(&set, &[], None).await.unwrap_err();
        assert!(matches!(e, DbError::WriteRefused(_)), "{e}");

        // A write disguised as SELECT is refused by the connection itself.
        let sneaky = format!(
            "SELECT {}",
            json!({"op": "set", "target": "k", "args": ["v"]})
        );
        let e = db
            .raw()
            .query(&sneaky, &[], &QueryOptions::default())
            .await
            .err()
            .unwrap();
        assert!(matches!(e, DbError::WriteRefused(_)), "{e}");

        // With allow_writes the write goes through.
        spec.allow_writes = true;
        let db = Database::open(&reg, &spec, WritePolicy::default())
            .await
            .unwrap();
        assert_eq!(db.query(&set, &[], None).await.unwrap().rows.len(), 1);
    }

    #[tokio::test]
    async fn schema_becomes_a_schema_tree() {
        let mut reg = Registry::new();
        register(&mut reg);
        let mut spec = ConnectionSpec::new("redis");
        spec.url = Some(fake_redis().await);
        let c = reg.connect(&spec).await.unwrap();
        // The fake server answers SCAN with PONG, which is an error: schema surfaces it.
        assert!(c.schema().await.is_err());
    }
}
