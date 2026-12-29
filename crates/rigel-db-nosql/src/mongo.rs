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

/// How much work `explain` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExplainVerbosity {
    /// The chosen plan only; nothing is executed.
    #[default]
    QueryPlanner,
    /// Also runs the winning plan to count documents and keys examined. Still read-only,
    /// but it does the query's work.
    ExecutionStats,
}

impl ExplainVerbosity {
    fn as_str(self) -> &'static str {
        match self {
            ExplainVerbosity::QueryPlanner => "queryPlanner",
            ExplainVerbosity::ExecutionStats => "executionStats",
        }
    }
}

/// Build the `explain` command for a read plan on `collection`.
///
/// Only `find`, `count` and `aggregate` (without `$out` / `$merge`) can be explained;
/// writes are refused here, before anything reaches the server.
pub fn explain_command(
    collection: &str,
    plan: &Plan,
    verbosity: ExplainVerbosity,
) -> Result<Document> {
    use mongodb::bson::doc;
    if plan.is_write() {
        bail!("only a read (find, count or aggregate without $out/$merge) can be explained");
    }
    let inner = match plan {
        Plan::Find {
            filter,
            projection,
            sort,
            skip,
            limit,
        } => {
            let mut d = doc! { "find": collection, "filter": filter.clone() };
            if let Some(p) = projection {
                d.insert("projection", p.clone());
            }
            if let Some(s) = sort {
                d.insert("sort", s.clone());
            }
            if *skip > 0 {
                d.insert("skip", i64::try_from(*skip).unwrap_or(i64::MAX));
            }
            if let Some(l) = limit {
                d.insert("limit", *l);
            }
            d
        }
        Plan::Count(filter) => doc! { "count": collection, "query": filter.clone() },
        Plan::Aggregate(stages) => {
            doc! { "aggregate": collection, "pipeline": stages.clone(), "cursor": doc! {} }
        }
        _ => bail!("only a read (find, count or aggregate) can be explained"),
    };
    Ok(doc! { "explain": inner, "verbosity": verbosity.as_str() })
}

/// The useful parts of an `explain` reply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExplainSummary {
    /// Stage names of the winning plan, outermost first (`LIMIT`, `FETCH`, `IXSCAN`, ...).
    pub stages: Vec<String>,
    /// Indexes the winning plan uses.
    pub indexes: Vec<String>,
    /// The winning plan scans the whole collection.
    pub collection_scan: bool,
    /// Documents returned (`executionStats` only).
    pub returned: Option<i64>,
    /// Index keys examined (`executionStats` only).
    pub keys_examined: Option<i64>,
    /// Documents examined (`executionStats` only).
    pub docs_examined: Option<i64>,
    /// Server execution time in milliseconds (`executionStats` only).
    pub millis: Option<i64>,
}

/// A number as relaxed or canonical extended JSON writes it.
fn json_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::Object(m) => ["$numberInt", "$numberLong"]
            .iter()
            .find_map(|k| m.get(*k))
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok()),
        _ => None,
    }
}

fn walk_plan(node: &Value, out: &mut ExplainSummary) {
    let Some(m) = node.as_object() else {
        return;
    };
    if let Some(stage) = m.get("stage").and_then(Value::as_str) {
        out.stages.push(stage.to_owned());
        if stage == "COLLSCAN" {
            out.collection_scan = true;
        }
    }
    if let Some(ix) = m.get("indexName").and_then(Value::as_str)
        && !out.indexes.iter().any(|i| i == ix)
    {
        out.indexes.push(ix.to_owned());
    }
    for key in [
        "inputStage",
        "queryPlan",
        "thenStage",
        "elseStage",
        "outerStage",
        "innerStage",
        "winningPlan",
    ] {
        if let Some(child) = m.get(key) {
            walk_plan(child, out);
        }
    }
    // `shards` is how a sharded `find` lists each shard's own plan.
    for key in ["inputStages", "shards"] {
        for c in m.get(key).and_then(Value::as_array).into_iter().flatten() {
            walk_plan(c, out);
        }
    }
}

/// Add one shard's summary: work sums up; shards run side by side, so time is the slowest.
fn merge_shard(all: &mut ExplainSummary, one: ExplainSummary) {
    let sum = |a: Option<i64>, b: Option<i64>| match (a, b) {
        (Some(a), Some(b)) => Some(a.saturating_add(b)),
        (a, b) => a.or(b),
    };
    all.stages.extend(one.stages);
    for ix in one.indexes {
        if !all.indexes.contains(&ix) {
            all.indexes.push(ix);
        }
    }
    all.collection_scan |= one.collection_scan;
    all.returned = sum(all.returned, one.returned);
    all.keys_examined = sum(all.keys_examined, one.keys_examined);
    all.docs_examined = sum(all.docs_examined, one.docs_examined);
    all.millis = all.millis.max(one.millis);
}

/// Summarise an `explain` reply (as extended JSON) for a `find`, `count` or `aggregate`.
pub fn summarize_explain(reply: &Value) -> ExplainSummary {
    // A sharded aggregation replies with one explain document per shard.
    if let Some(shards) = reply.get("shards").and_then(Value::as_object) {
        let mut all = ExplainSummary::default();
        for shard in shards.values() {
            merge_shard(&mut all, summarize_explain(shard));
        }
        return all;
    }
    // Aggregations nest the plan under the first stage's `$cursor`.
    let root = reply
        .pointer("/stages/0/$cursor")
        .filter(|c| c.is_object())
        .unwrap_or(reply);
    let mut out = ExplainSummary::default();
    if let Some(w) = root.pointer("/queryPlanner/winningPlan") {
        walk_plan(w, &mut out);
    }
    if let Some(s) = root.get("executionStats") {
        out.returned = s.get("nReturned").and_then(json_int);
        out.keys_examined = s.get("totalKeysExamined").and_then(json_int);
        out.docs_examined = s.get("totalDocsExamined").and_then(json_int);
        out.millis = s.get("executionTimeMillis").and_then(json_int);
    }
    out
}

/// One index of a collection.
#[derive(Debug, Clone, PartialEq)]
pub struct MongoIndex {
    /// Index name.
    pub name: String,
    /// Key fields in order, with their direction or type (`1`, `-1`, `text`, `2dsphere`).
    pub keys: Vec<(String, String)>,
    /// Unique index.
    pub unique: bool,
    /// Sparse index.
    pub sparse: bool,
    /// Partial index (has a filter expression).
    pub partial: bool,
    /// TTL index: seconds before documents expire.
    pub ttl_seconds: Option<i64>,
}

fn key_direction(b: &Bson) -> String {
    match b {
        Bson::String(s) => s.clone(),
        Bson::Int32(i) => i.to_string(),
        Bson::Int64(i) => i.to_string(),
        Bson::Double(f) => f.to_string(),
        other => other.to_string(),
    }
}

/// Parse a `listIndexes` reply (`{cursor: {firstBatch: [...]}}`); malformed entries are skipped.
pub fn parse_indexes(reply: &Document) -> Vec<MongoIndex> {
    let Ok(batch) = reply
        .get_document("cursor")
        .and_then(|c| c.get_array("firstBatch"))
    else {
        return Vec::new();
    };
    batch
        .iter()
        .filter_map(|b| parse_index(b.as_document()?))
        .collect()
}

/// One `listIndexes` entry; `None` when it has no name or key.
fn parse_index(d: &Document) -> Option<MongoIndex> {
    let flag = |k: &str| d.get_bool(k).unwrap_or(false);
    Some(MongoIndex {
        name: d.get_str("name").ok()?.to_owned(),
        keys: d
            .get_document("key")
            .ok()?
            .iter()
            .map(|(k, v)| (k.clone(), key_direction(v)))
            .collect(),
        unique: flag("unique"),
        sparse: flag("sparse"),
        partial: d.contains_key("partialFilterExpression"),
        ttl_seconds: d.get("expireAfterSeconds").and_then(|v| match v {
            Bson::Int32(i) => Some(i64::from(*i)),
            Bson::Int64(i) => Some(*i),
            Bson::Double(f) => Some(*f as i64),
            _ => None,
        }),
    })
}

impl Mongo {
    /// Explain a `find`, `count` or `aggregate` query: returns the raw reply and a summary.
    /// Writes are refused whatever the connection's write setting. With
    /// [`ExplainVerbosity::ExecutionStats`] the server runs the query to count what it examined.
    pub async fn explain(
        &self,
        q: &Query,
        verbosity: ExplainVerbosity,
    ) -> Result<(Value, ExplainSummary)> {
        let p = plan(q)?;
        let mut cmd = explain_command(target(q, "collection")?, &p, verbosity)?;
        // The server gives up too, instead of finishing work nobody waits for.
        let ms = i64::try_from(self.limits.timeout.as_millis()).unwrap_or(i64::MAX);
        cmd.insert("maxTimeMS", ms.max(1));
        let reply = tokio::time::timeout(self.limits.timeout, self.db.run_command(cmd))
            .await
            .map_err(|_| anyhow!("MongoDB explain timed out"))??;
        let json = to_json(Bson::Document(reply));
        let summary = summarize_explain(&json);
        Ok((json, summary))
    }

    /// The indexes of `collection`.
    pub async fn list_indexes(&self, collection: &str) -> Result<Vec<MongoIndex>> {
        if collection.is_empty() {
            bail!("list_indexes needs a collection name");
        }
        let cmd = mongodb::bson::doc! { "listIndexes": collection };
        let read = async {
            // A cursor, so indexes past the first batch are not lost.
            let mut cursor = self.db.run_cursor_command(cmd).await?;
            let mut out = Vec::new();
            while cursor.advance().await? {
                out.extend(parse_index(&cursor.deserialize_current()?));
            }
            Ok::<_, mongodb::error::Error>(out)
        };
        Ok(tokio::time::timeout(self.limits.timeout, read)
            .await
            .map_err(|_| anyhow!("MongoDB listIndexes timed out"))??)
    }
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
    use crate::Limits;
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
    fn explain_command_wraps_reads_and_refuses_writes() {
        let find = plan(&Query::new("find", Some("u")).with_args(json!({
            "filter": {"a": 1}, "sort": {"a": -1}, "limit": 3, "skip": 2
        })))
        .unwrap();
        let c = explain_command("u", &find, ExplainVerbosity::ExecutionStats).unwrap();
        assert_eq!(c.get_str("verbosity").unwrap(), "executionStats");
        let inner = c.get_document("explain").unwrap();
        assert_eq!(inner.get_str("find").unwrap(), "u");
        assert_eq!(inner.get_i64("limit").unwrap(), 3);
        assert_eq!(inner.get_i64("skip").unwrap(), 2);
        assert!(inner.contains_key("sort"));

        let agg = plan(&Query::new("aggregate", Some("u")).with_args(json!({
            "pipeline": [{"$match": {"a": 1}}]
        })))
        .unwrap();
        let c = explain_command("u", &agg, ExplainVerbosity::QueryPlanner).unwrap();
        let inner = c.get_document("explain").unwrap();
        assert_eq!(inner.get_array("pipeline").unwrap().len(), 1);
        assert!(inner.contains_key("cursor"));

        let count = plan(&Query::new("count", Some("u"))).unwrap();
        assert!(explain_command("u", &count, ExplainVerbosity::QueryPlanner).is_ok());

        let out = plan(&Query::new("aggregate", Some("u")).with_args(json!({
            "pipeline": [{"$out": "x"}]
        })))
        .unwrap();
        assert!(explain_command("u", &out, ExplainVerbosity::QueryPlanner).is_err());
        let del = plan(&Query::new("delete", Some("u")).with_args(json!({"all": true}))).unwrap();
        assert!(explain_command("u", &del, ExplainVerbosity::QueryPlanner).is_err());
    }

    #[test]
    fn summarizes_plans_and_stats() {
        let reply = json!({
            "queryPlanner": {"winningPlan": {
                "stage": "LIMIT",
                "inputStage": {"stage": "FETCH", "inputStage": {
                    "stage": "IXSCAN", "indexName": "age_1"}}
            }},
            "executionStats": {
                "nReturned": 3, "totalKeysExamined": {"$numberLong": "10"},
                "totalDocsExamined": 3, "executionTimeMillis": 1
            }
        });
        let s = summarize_explain(&reply);
        assert_eq!(s.stages, ["LIMIT", "FETCH", "IXSCAN"]);
        assert_eq!(s.indexes, ["age_1"]);
        assert!(!s.collection_scan);
        assert_eq!(
            (s.returned, s.keys_examined, s.docs_examined, s.millis),
            (Some(3), Some(10), Some(3), Some(1))
        );

        let scan = json!({"queryPlanner": {"winningPlan": {"stage": "COLLSCAN"}}});
        let s = summarize_explain(&scan);
        assert!(s.collection_scan);
        assert_eq!(s.returned, None);

        let agg = json!({"stages": [{"$cursor": {"queryPlanner": {"winningPlan": {
            "stage": "OR", "inputStages": [
                {"stage": "IXSCAN", "indexName": "a_1"},
                {"stage": "IXSCAN", "indexName": "b_1"}]
        }}}}]});
        let s = summarize_explain(&agg);
        assert_eq!(s.indexes, ["a_1", "b_1"]);
        assert_eq!(summarize_explain(&json!({})), ExplainSummary::default());
    }

    #[test]
    fn summarizes_sharded_and_join_plans() {
        let find = json!({"queryPlanner": {"winningPlan": {"stage": "SHARD_MERGE", "shards": [
            {"shardName": "a", "winningPlan": {"stage": "FETCH",
                "inputStage": {"stage": "IXSCAN", "indexName": "a_1"}}},
            {"shardName": "b", "winningPlan": {"queryPlan": {"stage": "COLLSCAN"}}}
        ]}}});
        let s = summarize_explain(&find);
        assert_eq!(s.stages, ["SHARD_MERGE", "FETCH", "IXSCAN", "COLLSCAN"]);
        assert!(s.collection_scan);
        assert_eq!(s.indexes, ["a_1"]);

        let agg = json!({"shards": {
            "a": {"stages": [{"$cursor": {
                "queryPlanner": {"winningPlan": {"stage": "COLLSCAN"}},
                "executionStats": {"nReturned": 2, "totalKeysExamined": 0,
                    "totalDocsExamined": 5, "executionTimeMillis": 7}
            }}]},
            "b": {"queryPlanner": {"winningPlan": {"queryPlan": {"stage": "EQ_LOOKUP",
                    "indexName": "c_1", "inputStage": {"stage": "IXSCAN"}}}},
                "executionStats": {"nReturned": 1, "totalKeysExamined": 4,
                    "totalDocsExamined": 1, "executionTimeMillis": 3}}
        }});
        let s = summarize_explain(&agg);
        assert_eq!(s.stages, ["COLLSCAN", "EQ_LOOKUP", "IXSCAN"]);
        assert!(s.collection_scan);
        // Work adds up across shards; they run side by side, so time is the slowest.
        assert_eq!(
            (s.returned, s.keys_examined, s.docs_examined, s.millis),
            (Some(3), Some(4), Some(6), Some(7))
        );

        let join = json!({"queryPlanner": {"winningPlan": {"stage": "NESTED_LOOP",
            "outerStage": {"stage": "COLLSCAN"}, "innerStage": {"stage": "IXSCAN"}}}});
        assert_eq!(
            summarize_explain(&join).stages,
            ["NESTED_LOOP", "COLLSCAN", "IXSCAN"]
        );
    }

    /// A loopback MongoDB: answers the handshake, `listIndexes` in two batches and `explain`.
    async fn fake_server(seen: std::sync::Arc<std::sync::Mutex<Vec<Document>>>) -> String {
        use mongodb::bson::doc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        fn answer(cmd: &Document) -> Document {
            let index = |n: &str| doc! {"v": 2, "key": {n: 1}, "name": n};
            match cmd.keys().next().map(String::as_str) {
                Some("listIndexes") => doc! {"ok": 1, "cursor": {
                "id": 9_i64, "ns": "test.u", "firstBatch": [index("a")]}},
                Some("getMore") => doc! {"ok": 1, "cursor": {
                "id": 0_i64, "ns": "test.u", "nextBatch": [index("b")]}},
                _ => doc! {"ok": 1, "isWritablePrimary": true,
                "helloOk": true, "minWireVersion": 0, "maxWireVersion": 21,
                "maxBsonObjectSize": 16_777_216, "maxMessageSizeBytes": 48_000_000},
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    loop {
                        let mut head = [0; 16];
                        if sock.read_exact(&mut head).await.is_err() {
                            return;
                        }
                        let int = |i: usize| i32::from_le_bytes(head[i..i + 4].try_into().unwrap());
                        let mut body = vec![0; int(0) as usize - 16];
                        sock.read_exact(&mut body).await.unwrap();
                        // OP_MSG: flags, section kind, document.
                        let at = 5;
                        let len = i32::from_le_bytes(body[at..at + 4].try_into().unwrap()) as usize;
                        let cmd: Document = mongodb::bson::from_slice(&body[at..at + len]).unwrap();
                        let reply = mongodb::bson::to_vec(&answer(&cmd)).unwrap();
                        seen.lock().unwrap().push(cmd);
                        let mut out = Vec::new();
                        out.extend((21 + reply.len() as i32).to_le_bytes());
                        out.extend(1i32.to_le_bytes());
                        out.extend(int(4).to_le_bytes());
                        out.extend(2013i32.to_le_bytes());
                        out.extend([0; 5]);
                        out.extend(reply);
                        if sock.write_all(&out).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        format!("mongodb://{addr}/?directConnection=true")
    }

    #[tokio::test]
    async fn every_index_batch_is_read_and_explain_has_a_server_time_limit() {
        let seen = std::sync::Arc::default();
        let m = Mongo::connect(&MongoConfig {
            uri: fake_server(std::sync::Arc::clone(&seen)).await,
            limits: Limits {
                timeout: std::time::Duration::from_secs(5),
                ..Limits::default()
            },
            ..MongoConfig::default()
        })
        .await
        .unwrap();
        let names: Vec<_> = m
            .list_indexes("u")
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert_eq!(names, ["a", "b"]);
        let q = Query::new("find", Some("u"));
        m.explain(&q, ExplainVerbosity::ExecutionStats)
            .await
            .unwrap();
        let seen = seen.lock().unwrap();
        let explain = seen.iter().find(|c| c.contains_key("explain")).unwrap();
        assert_eq!(explain.get_i64("maxTimeMS").unwrap(), 5_000);
    }

    #[test]
    fn parses_list_indexes_reply() {
        use mongodb::bson::doc;
        let reply = doc! {"cursor": {"firstBatch": [
            {"v": 2, "key": {"_id": 1}, "name": "_id_"},
            {"v": 2, "key": {"email": 1, "ts": -1}, "name": "e_ts", "unique": true,
             "partialFilterExpression": {"a": 1}},
            {"v": 2, "key": {"at": 1}, "name": "ttl", "expireAfterSeconds": 3600, "sparse": true},
            {"v": 2, "key": {"t": "text"}, "name": "t_text"},
            {"bad": 1}
        ]}, "ok": 1.0};
        let ix = parse_indexes(&reply);
        assert_eq!(ix.len(), 4);
        assert_eq!(ix[0].keys, [("_id".to_owned(), "1".to_owned())]);
        assert!(ix[1].unique && ix[1].partial && !ix[1].sparse);
        assert_eq!(ix[1].keys[1], ("ts".to_owned(), "-1".to_owned()));
        assert_eq!((ix[2].ttl_seconds, ix[2].sparse), (Some(3600), true));
        assert_eq!(ix[3].keys[0].1, "text");
        assert!(parse_indexes(&doc! {"ok": 1}).is_empty());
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
