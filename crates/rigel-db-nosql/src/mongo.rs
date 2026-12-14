//! MongoDB driver on the official `mongodb` crate (rustls with aws-lc-rs).
//!
//! Queries take extended JSON (`{"_id": {"$oid": "..."}, "at": {"$date": "..."}}`) and rows come
//! back as relaxed extended JSON. Operations: `find`, `aggregate`, `count`, `insert`, `update`,
//! `delete`.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use mongodb::bson::{Bson, Document};
use mongodb::options::{ClientOptions, Credential, Tls, TlsOptions};
use mongodb::{Client, Database};
use serde_json::Value;

use crate::{
    Collector, Engine, Limits, Query, ResultSet, SchemaItem, SchemaKind, args_map, redact, target,
};

/// Connection settings. `Debug` hides the URI (it may carry a password) and the password.
#[derive(Clone)]
pub struct MongoConfig {
    /// `mongodb://` or `mongodb+srv://` URI. Load it from the environment, not from files.
    pub uri: String,
    /// Default database for queries and schema.
    pub database: String,
    /// User name (overrides the URI).
    pub username: Option<String>,
    /// Password (overrides the URI); SCRAM mechanism is negotiated.
    pub password: Option<String>,
    /// Force TLS even for `mongodb://` URIs.
    pub tls: bool,
    /// PEM CA bundle to trust.
    pub ca_file: Option<PathBuf>,
    /// Skip certificate validation (insecure; testing only).
    pub insecure: bool,
    /// Refuse writes.
    pub read_only: bool,
    /// Row, byte and time limits.
    pub limits: Limits,
}

impl Default for MongoConfig {
    fn default() -> Self {
        Self {
            uri: "mongodb://127.0.0.1:27017".into(),
            database: "test".into(),
            username: None,
            password: None,
            tls: false,
            ca_file: None,
            insecure: false,
            read_only: true,
            limits: Limits::default(),
        }
    }
}

impl std::fmt::Debug for MongoConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MongoConfig")
            .field("uri", &"***")
            .field("database", &self.database)
            .field("username", &self.username)
            .field("password", &redact(&self.password))
            .field("tls", &self.tls)
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
}

/// A parsed, validated MongoDB operation (built without touching the network).
#[derive(Debug, PartialEq)]
pub enum Plan {
    /// `find`.
    Find {
        /// Filter.
        filter: Document,
        /// Projection.
        projection: Option<Document>,
        /// Sort.
        sort: Option<Document>,
        /// Documents to skip.
        skip: u64,
        /// Maximum documents.
        limit: Option<i64>,
    },
    /// `aggregate`.
    Aggregate(Vec<Document>),
    /// `count`.
    Count(Document),
    /// `insert`.
    Insert(Vec<Document>),
    /// `update`.
    Update {
        /// Filter.
        filter: Document,
        /// Update document or pipeline.
        update: Document,
        /// Update every match.
        many: bool,
        /// Insert when nothing matches.
        upsert: bool,
    },
    /// `delete`.
    Delete {
        /// Filter.
        filter: Document,
        /// Delete every match.
        many: bool,
    },
}

impl Plan {
    /// True for operations that modify data (including `$out`/`$merge` pipelines).
    pub fn is_write(&self) -> bool {
        match self {
            Plan::Insert(_) | Plan::Update { .. } | Plan::Delete { .. } => true,
            Plan::Aggregate(p) => p
                .iter()
                .any(|s| s.contains_key("$out") || s.contains_key("$merge")),
            _ => false,
        }
    }
}

/// Extended JSON value to BSON.
pub fn to_bson(v: &Value) -> Result<Bson> {
    Bson::try_from(v.clone()).map_err(|e| anyhow!("invalid extended JSON: {e}"))
}

fn to_doc(v: &Value, what: &str) -> Result<Document> {
    match to_bson(v)? {
        Bson::Document(d) => Ok(d),
        _ => bail!("`{what}` must be a JSON object"),
    }
}

fn opt_doc(m: &serde_json::Map<String, Value>, key: &str) -> Result<Option<Document>> {
    m.get(key).map(|v| to_doc(v, key)).transpose()
}

fn doc_or_empty(m: &serde_json::Map<String, Value>, key: &str) -> Result<Document> {
    Ok(opt_doc(m, key)?.unwrap_or_default())
}

/// Parse a query into a [`Plan`].
pub fn plan(q: &Query) -> Result<Plan> {
    let m = args_map(q)?;
    let flag = |k: &str| m.get(k).and_then(Value::as_bool).unwrap_or(false);
    Ok(match q.op.to_ascii_lowercase().as_str() {
        "find" => Plan::Find {
            filter: doc_or_empty(&m, "filter")?,
            projection: opt_doc(&m, "projection")?,
            sort: opt_doc(&m, "sort")?,
            skip: m.get("skip").and_then(Value::as_u64).unwrap_or(0),
            limit: m.get("limit").and_then(Value::as_i64),
        },
        "aggregate" => {
            let stages = m
                .get("pipeline")
                .and_then(Value::as_array)
                .context("aggregate needs a `pipeline` array")?;
            Plan::Aggregate(
                stages
                    .iter()
                    .map(|s| to_doc(s, "pipeline stage"))
                    .collect::<Result<_>>()?,
            )
        }
        "count" => Plan::Count(doc_or_empty(&m, "filter")?),
        "insert" => {
            let docs = match (m.get("documents"), m.get("document")) {
                (Some(Value::Array(a)), _) => a
                    .iter()
                    .map(|d| to_doc(d, "document"))
                    .collect::<Result<_>>()?,
                (_, Some(d)) => vec![to_doc(d, "document")?],
                _ => bail!("insert needs `document` or `documents`"),
            };
            Plan::Insert(docs)
        }
        "update" => Plan::Update {
            filter: write_filter(&m, flag("all"))?,
            update: opt_doc(&m, "update")?.context("update needs `update`")?,
            many: flag("many"),
            upsert: flag("upsert"),
        },
        "delete" => Plan::Delete {
            filter: write_filter(&m, flag("all"))?,
            many: flag("many"),
        },
        other => bail!("unknown MongoDB operation `{other}`"),
    })
}

/// The filter of an update or delete. An empty one matches every document, which is far
/// more often a mistake than a wish, so it needs `"all": true`.
fn write_filter(m: &serde_json::Map<String, Value>, all: bool) -> Result<Document> {
    let f = doc_or_empty(m, "filter")?;
    if f.is_empty() && !all {
        bail!(
            "an update or delete with an empty `filter` matches every document; \
             add a filter, or pass \"all\": true to mean it"
        );
    }
    Ok(f)
}

/// BSON to relaxed extended JSON.
fn to_json(b: Bson) -> Value {
    b.into_relaxed_extjson()
}

/// MongoDB driver.
pub struct Mongo {
    db: Database,
    client: Client,
    read_only: bool,
    limits: Limits,
}

impl std::fmt::Debug for Mongo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mongo")
            .field("db", &self.db.name())
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
}

impl Mongo {
    /// Parse the URI (resolving SRV records) and build the client. The driver connects lazily,
    /// so call [`Engine::ping`] to check reachability.
    pub async fn connect(cfg: &MongoConfig) -> Result<Self> {
        let mut o = ClientOptions::parse(&cfg.uri)
            .await
            .map_err(|e| anyhow!("invalid MongoDB URI: {e}"))?;
        o.app_name = Some("rigel".into());
        o.connect_timeout = Some(cfg.limits.timeout);
        o.server_selection_timeout = Some(cfg.limits.timeout);
        if cfg.username.is_some() || cfg.password.is_some() {
            let mut c = o.credential.take().unwrap_or_default();
            if cfg.username.is_some() {
                c.username = cfg.username.clone();
            }
            if cfg.password.is_some() {
                c.password = cfg.password.clone();
            }
            let c: Credential = c;
            o.credential = Some(c);
        }
        if cfg.tls || cfg.ca_file.is_some() || cfg.insecure {
            let mut t = TlsOptions::default();
            t.ca_file_path = cfg.ca_file.clone();
            t.allow_invalid_certificates = cfg.insecure.then_some(true);
            o.tls = Some(Tls::Enabled(t));
        }
        let client = Client::with_options(o).map_err(|e| anyhow!("{e}"))?;
        Ok(Self {
            db: client.database(&cfg.database),
            client,
            read_only: cfg.read_only,
            limits: cfg.limits,
        })
    }

    async fn run(&self, q: &Query) -> Result<ResultSet> {
        let p = plan(q)?;
        if p.is_write() && self.read_only {
            bail!("MongoDB {} is a write; this connection is read-only", q.op);
        }
        let started = Instant::now();
        let coll = self.db.collection::<Document>(target(q, "collection")?);
        let mut col = Collector::new(self.limits);
        let mut affected = 0u64;
        match p {
            Plan::Find {
                filter,
                projection,
                sort,
                skip,
                limit,
            } => {
                let cap = self.limits.max_rows as i64 + 1;
                let mut f = coll
                    .find(filter)
                    .skip(skip)
                    .limit(limit.map_or(cap, |l| l.min(cap)));
                if let Some(p) = projection {
                    f = f.projection(p);
                }
                if let Some(s) = sort {
                    f = f.sort(s);
                }
                let mut cur = f.await?;
                while cur.advance().await? {
                    let d: Document = cur.deserialize_current()?;
                    if !col.push(to_json(Bson::Document(d))) {
                        break;
                    }
                }
            }
            Plan::Aggregate(pipeline) => {
                let mut cur = coll.aggregate(pipeline).await?;
                while cur.advance().await? {
                    let d: Document = cur.deserialize_current()?;
                    if !col.push(to_json(Bson::Document(d))) {
                        break;
                    }
                }
            }
            Plan::Count(filter) => {
                let n = coll.count_documents(filter).await?;
                col.push(serde_json::json!({ "count": n }));
            }
            Plan::Insert(docs) => {
                let r = coll.insert_many(docs).await?;
                affected = r.inserted_ids.len() as u64;
                let mut ids: Vec<_> = r.inserted_ids.into_iter().collect();
                ids.sort_by_key(|(i, _)| *i);
                for (_, id) in ids {
                    col.push(serde_json::json!({ "_id": to_json(id) }));
                }
            }
            Plan::Update {
                filter,
                update,
                many,
                upsert,
            } => {
                let r = if many {
                    coll.update_many(filter, update).upsert(upsert).await?
                } else {
                    coll.update_one(filter, update).upsert(upsert).await?
                };
                affected = r.modified_count + u64::from(r.upserted_id.is_some());
                col.push(serde_json::json!({
                    "matched": r.matched_count,
                    "modified": r.modified_count,
                    "upserted_id": r.upserted_id.map(to_json),
                }));
            }
            Plan::Delete { filter, many } => {
                let r = if many {
                    coll.delete_many(filter).await?
                } else {
                    coll.delete_one(filter).await?
                };
                affected = r.deleted_count;
            }
        }
        Ok(col.finish(affected, started))
    }
}

impl Engine for Mongo {
    async fn query(&self, q: &Query) -> Result<ResultSet> {
        // Refuse writes before any network use, even for timeouts.
        if self.read_only && plan(q)?.is_write() {
            bail!("MongoDB {} is a write; this connection is read-only", q.op);
        }
        tokio::time::timeout(self.limits.timeout, self.run(q))
            .await
            .map_err(|_| anyhow!("MongoDB query timed out"))?
    }

    async fn ping(&self) -> Result<()> {
        tokio::time::timeout(
            self.limits.timeout,
            self.client
                .database("admin")
                .run_command(mongodb::bson::doc! { "ping": 1 }),
        )
        .await
        .map_err(|_| anyhow!("MongoDB ping timed out"))??;
        Ok(())
    }

    async fn schema(&self) -> Result<Vec<SchemaItem>> {
        let names = tokio::time::timeout(self.limits.timeout, self.db.list_collection_names())
            .await
            .map_err(|_| anyhow!("MongoDB schema timed out"))??;
        Ok(names
            .into_iter()
            .take(self.limits.max_rows)
            .map(|name| SchemaItem {
                name,
                kind: SchemaKind::Collection,
                detail: None,
            })
            .collect())
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn is_write(&self, q: &Query) -> Result<bool> {
        Ok(plan(q)?.is_write())
    }

    fn database(&self) -> String {
        self.db.name().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn find_plan_parses_extended_json() {
        let q = Query::new("find", Some("users")).with_args(json!({
            "filter": {"_id": {"$oid": "507f1f77bcf86cd799439011"}, "age": {"$gt": 18}},
            "sort": {"age": -1}, "limit": 5, "skip": 2, "projection": {"name": 1}
        }));
        let Plan::Find {
            filter,
            sort,
            skip,
            limit,
            projection,
        } = plan(&q).unwrap()
        else {
            panic!("not find");
        };
        assert!(matches!(filter.get("_id"), Some(Bson::ObjectId(_))));
        assert_eq!(
            filter.get_document("age").unwrap().get_i32("$gt").unwrap(),
            18
        );
        assert_eq!(sort.unwrap().get_i32("age").unwrap(), -1);
        assert_eq!((skip, limit), (2, Some(5)));
        assert!(projection.is_some());
    }

    #[test]
    fn date_and_number_long_round_trip() {
        let b = to_bson(&json!({"at": {"$date": "2024-01-02T03:04:05Z"}, "n": {"$numberLong": "9007199254740993"}})).unwrap();
        let Bson::Document(d) = &b else { panic!() };
        assert!(matches!(d.get("at"), Some(Bson::DateTime(_))));
        assert!(matches!(d.get("n"), Some(Bson::Int64(9007199254740993))));
        let back = to_json(b);
        assert_eq!(back["at"]["$date"], json!("2024-01-02T03:04:05Z"));
    }

    #[test]
    fn empty_filter_writes_need_all() {
        let p = |op: &str, args: Value| plan(&Query::new(op, Some("c")).with_args(args));
        assert!(p("delete", json!({"many": true})).is_err());
        assert!(p("delete", json!({"filter": {}})).is_err());
        assert!(
            p(
                "update",
                json!({"update": {"$set": {"a": 1}}, "many": true})
            )
            .is_err()
        );
        assert!(p("delete", json!({"many": true, "all": true})).is_ok());
        assert!(p("delete", json!({"filter": {"a": 1}})).is_ok());
        assert!(
            p(
                "update",
                json!({"filter": {"a": 1}, "update": {"$set": {"a": 2}}})
            )
            .is_ok()
        );
    }

    #[test]
    fn writes_are_classified() {
        let w = |op: &str, args: Value| {
            plan(&Query::new(op, Some("c")).with_args(args))
                .unwrap()
                .is_write()
        };
        assert!(w("insert", json!({"document": {"a": 1}})));
        assert!(w(
            "update",
            json!({"filter": {"a": 0}, "update": {"$set": {"a": 1}}})
        ));
        assert!(w("delete", json!({"filter": {"a": 0}})));
        assert!(w(
            "aggregate",
            json!({"pipeline": [{"$match": {}}, {"$out": "x"}]})
        ));
        assert!(w(
            "aggregate",
            json!({"pipeline": [{"$merge": {"into": "x"}}]})
        ));
        assert!(!w("aggregate", json!({"pipeline": [{"$match": {}}]})));
        assert!(!w("find", json!({})));
        assert!(!w("count", json!({"filter": {"a": 1}})));
    }

    #[test]
    fn bad_input_is_an_error() {
        assert!(plan(&Query::new("find", Some("c")).with_args(json!([1]))).is_err());
        assert!(plan(&Query::new("update", Some("c")).with_args(json!({"filter": {}}))).is_err());
        assert!(plan(&Query::new("aggregate", Some("c"))).is_err());
        assert!(plan(&Query::new("drop", Some("c"))).is_err());
        assert!(plan(&Query::new("find", Some("c")).with_args(json!({"filter": 3}))).is_err());
    }

    #[test]
    fn config_debug_hides_uri_and_password() {
        let c = MongoConfig {
            uri: "mongodb://u:hunter2@h/".into(),
            password: Some("hunter2".into()),
            ..MongoConfig::default()
        };
        let d = format!("{c:?}");
        assert!(!d.contains("hunter2"), "{d}");
    }

    #[tokio::test]
    async fn read_only_refuses_writes_without_connecting() {
        // Nothing listens here; the refusal must come before any network use.
        let m = Mongo::connect(&MongoConfig {
            uri: "mongodb://127.0.0.1:1/?serverSelectionTimeoutMS=200".into(),
            ..MongoConfig::default()
        })
        .await
        .unwrap();
        let q = Query::new("delete", Some("c")).with_args(json!({"filter": {"a": 1}}));
        let e = m.query(&q).await.unwrap_err().to_string();
        assert!(e.contains("read-only"), "{e}");
    }

    /// Docker-backed integration test: `RIGEL_DOCKER_TESTS=1 RIGEL_MONGO_URI=mongodb://127.0.0.1:27017`.
    #[tokio::test]
    #[ignore = "needs MongoDB; run with scripts/test-services.sh test"]
    async fn live_roundtrip_when_docker_tests_enabled() {
        let uri = std::env::var("RIGEL_MONGO_URI")
            .expect("set RIGEL_MONGO_URI (scripts/test-services.sh test)");
        assert_eq!(
            std::env::var("RIGEL_DOCKER_TESTS").as_deref(),
            Ok("1"),
            "set RIGEL_DOCKER_TESTS=1"
        );
        let m = Mongo::connect(&MongoConfig {
            uri,
            database: "rigel_test".into(),
            read_only: false,
            ..MongoConfig::default()
        })
        .await
        .unwrap();
        m.ping().await.unwrap();
        let c = "rigel_nosql";
        m.query(&Query::new("delete", Some(c)).with_args(json!({"many": true})))
            .await
            .unwrap();
        let r = m
            .query(
                &Query::new("insert", Some(c))
                    .with_args(json!({"documents": [{"n": 1}, {"n": 2}]})),
            )
            .await
            .unwrap();
        assert_eq!(r.affected, 2);
        let r = m
            .query(
                &Query::new("find", Some(c))
                    .with_args(json!({"filter": {"n": {"$gte": 1}}, "sort": {"n": 1}})),
            )
            .await
            .unwrap();
        assert_eq!(r.rows.len(), 2);
        let r = m.query(&Query::new("count", Some(c))).await.unwrap();
        assert_eq!(r.rows[0]["count"], json!(2));
        let r = m
            .query(
                &Query::new("update", Some(c))
                    .with_args(json!({"filter": {"n": 1}, "update": {"$set": {"x": true}}})),
            )
            .await
            .unwrap();
        assert_eq!(r.affected, 1);
        let r = m
            .query(
                &Query::new("aggregate", Some(c)).with_args(
                    json!({"pipeline": [{"$group": {"_id": null, "s": {"$sum": "$n"}}}]}),
                ),
            )
            .await
            .unwrap();
        assert_eq!(r.rows[0]["s"], json!(3));
        assert!(m.schema().await.unwrap().iter().any(|i| i.name == c));
        let r = m
            .query(&Query::new("delete", Some(c)).with_args(json!({"many": true})))
            .await
            .unwrap();
        assert_eq!(r.affected, 2);
    }
}
