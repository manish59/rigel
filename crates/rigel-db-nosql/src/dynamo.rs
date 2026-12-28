//! DynamoDB over plain HTTPS with SigV4 (no AWS SDK). Queries take and return plain JSON;
//! conversion to and from DynamoDB JSON happens here.
//!
//! Plain JSON mapping: string `S`, number `N`, bool `BOOL`, null `NULL`, array `L`, object `M`.
//! Escapes for the types plain JSON cannot express: `{"$binary": "<base64>"}` is `B` and
//! `{"$set": [..]}` is `SS`/`NS`/`BS` (by element type; binary elements use `{"$binary":..}`).

use std::time::{Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use rigel_queues::aws::{AwsCredentials, Signer};
use rigel_script::Header;
use serde_json::{Map, Value, json};

use crate::{
    Collector, Engine, Limits, Query, ResultSet, SchemaItem, SchemaKind, args_map, target,
};

/// Connection settings.
#[derive(Clone)]
pub struct DynamoConfig {
    /// Region, e.g. `us-east-1`.
    pub region: String,
    /// Credentials (from env or profile via [`AwsCredentials::resolve`]).
    pub creds: AwsCredentials,
    /// Endpoint override (DynamoDB Local); default is `https://dynamodb.<region>.amazonaws.com`.
    pub endpoint: Option<String>,
    /// Refuse PutItem / UpdateItem / DeleteItem.
    pub read_only: bool,
    /// Row, byte and time limits.
    pub limits: Limits,
}

impl std::fmt::Debug for DynamoConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DynamoConfig")
            .field("region", &self.region)
            .field("creds", &self.creds)
            .field("endpoint", &self.endpoint)
            .field("read_only", &self.read_only)
            .finish()
    }
}

/// DynamoDB driver.
pub struct DynamoDb {
    http: reqwest::Client,
    signer: Signer,
    endpoint: String,
    read_only: bool,
    limits: Limits,
}

impl std::fmt::Debug for DynamoDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DynamoDb")
            .field("endpoint", &self.endpoint)
            .field("signer", &self.signer)
            .finish_non_exhaustive()
    }
}

/// True for PutItem / UpdateItem / DeleteItem.
pub fn op_is_write(op: &str) -> bool {
    matches!(
        op.to_ascii_lowercase().as_str(),
        "put_item" | "update_item" | "delete_item"
    )
}

/// Plain JSON to DynamoDB JSON.
pub fn to_dynamo(v: &Value) -> Result<Value> {
    Ok(match v {
        Value::Null => json!({"NULL": true}),
        Value::Bool(b) => json!({"BOOL": b}),
        Value::Number(n) => json!({"N": n.to_string()}),
        Value::String(s) => json!({"S": s}),
        Value::Array(a) => json!({"L": a.iter().map(to_dynamo).collect::<Result<Vec<_>>>()?}),
        Value::Object(m) => {
            if let Some(b) = m.get("$binary").filter(|_| m.len() == 1) {
                let s = b.as_str().context("$binary must be a base64 string")?;
                json!({"B": s})
            } else if let Some(set) = m.get("$set").filter(|_| m.len() == 1) {
                let items = set.as_array().context("$set must be an array")?;
                match items.first() {
                    Some(Value::String(_)) => json!({"SS": strs(items)?}),
                    Some(Value::Number(_)) => {
                        json!({"NS": items.iter().map(|x| match x {
                            Value::Number(n) => Ok(n.to_string()),
                            _ => bail!("mixed types in $set"),
                        }).collect::<Result<Vec<_>>>()?})
                    }
                    Some(Value::Object(_)) => {
                        json!({"BS": items.iter().map(|x| {
                            x.get("$binary").and_then(Value::as_str).map(str::to_owned)
                                .context("binary set elements must be {\"$binary\": ..}")
                        }).collect::<Result<Vec<_>>>()?})
                    }
                    _ => bail!("$set must be a non-empty array of strings, numbers or binaries"),
                }
            } else {
                json!({"M": to_dynamo_map(m)?})
            }
        }
    })
}

fn strs(items: &[Value]) -> Result<Vec<String>> {
    items
        .iter()
        .map(|x| match x {
            Value::String(s) => Ok(s.clone()),
            _ => bail!("mixed types in $set"),
        })
        .collect()
}

/// Plain JSON object to a DynamoDB attribute map.
pub fn to_dynamo_map(m: &Map<String, Value>) -> Result<Map<String, Value>> {
    m.iter()
        .map(|(k, v)| Ok((k.clone(), to_dynamo(v)?)))
        .collect()
}

fn parse_number(s: &str) -> Result<Value> {
    serde_json::from_str::<Value>(s)
        .ok()
        .filter(Value::is_number)
        .ok_or_else(|| anyhow!("bad DynamoDB number {s:?}"))
}

/// DynamoDB JSON to plain JSON.
pub fn from_dynamo(v: &Value) -> Result<Value> {
    let m = v.as_object().context("attribute value must be an object")?;
    let (tag, inner) = m.iter().next().context("empty attribute value")?;
    let text = || inner.as_str().context("attribute value must be a string");
    Ok(match tag.as_str() {
        "S" => Value::String(text()?.to_owned()),
        "N" => parse_number(text()?)?,
        "BOOL" => Value::Bool(inner.as_bool().context("BOOL must be a boolean")?),
        "NULL" => Value::Null,
        "B" => json!({"$binary": text()?}),
        "L" => Value::Array(
            inner
                .as_array()
                .context("L must be an array")?
                .iter()
                .map(from_dynamo)
                .collect::<Result<_>>()?,
        ),
        "M" => Value::Object(from_dynamo_map(
            inner.as_object().context("M must be an object")?,
        )?),
        "SS" => json!({"$set": inner}),
        "NS" => {
            let a = inner.as_array().context("NS must be an array")?;
            json!({"$set": a.iter().map(|x| parse_number(x.as_str().unwrap_or_default()))
                .collect::<Result<Vec<_>>>()?})
        }
        "BS" => {
            let a = inner.as_array().context("BS must be an array")?;
            json!({"$set": a.iter().map(|x| json!({"$binary": x})).collect::<Vec<_>>()})
        }
        other => bail!("unknown DynamoDB attribute type {other}"),
    })
}

/// DynamoDB attribute map to a plain JSON object.
pub fn from_dynamo_map(m: &Map<String, Value>) -> Result<Map<String, Value>> {
    m.iter()
        .map(|(k, v)| Ok((k.clone(), from_dynamo(v)?)))
        .collect()
}

/// Copy `args[from]` into `req[to]`, converting an attribute map (`values`) when asked.
fn put_map(
    req: &mut Map<String, Value>,
    args: &Map<String, Value>,
    from: &str,
    to: &str,
) -> Result<()> {
    if let Some(v) = args.get(from) {
        let m = v
            .as_object()
            .with_context(|| format!("`{from}` must be an object"))?;
        req.insert(to.into(), Value::Object(to_dynamo_map(m)?));
    }
    Ok(())
}

fn put_raw(req: &mut Map<String, Value>, args: &Map<String, Value>, pairs: &[(&str, &str)]) {
    for (from, to) in pairs {
        if let Some(v) = args.get(*from) {
            req.insert((*to).into(), v.clone());
        }
    }
}

impl DynamoDb {
    /// Build the driver (no network traffic yet).
    pub fn new(cfg: &DynamoConfig) -> Result<Self> {
        let endpoint = cfg
            .endpoint
            .clone()
            .unwrap_or_else(|| format!("https://dynamodb.{}.amazonaws.com", cfg.region));
        let http = reqwest::Client::builder()
            .user_agent(concat!("rigel/", env!("CARGO_PKG_VERSION")))
            .timeout(cfg.limits.timeout)
            .build()?;
        Ok(Self {
            http,
            signer: Signer {
                creds: cfg.creds.clone(),
                region: cfg.region.clone(),
                service: "dynamodb",
            },
            endpoint,
            read_only: cfg.read_only,
            limits: cfg.limits,
        })
    }

    /// Signed `X-Amz-Target` call; returns the parsed JSON response.
    async fn call(&self, action: &str, body: &Value) -> Result<Value> {
        let payload = Bytes::from(serde_json::to_vec(body)?);
        let headers = vec![
            Header {
                key: "Content-Type".into(),
                value: "application/x-amz-json-1.0".into(),
            },
            Header {
                key: "X-Amz-Target".into(),
                value: format!("DynamoDB_20120810.{action}"),
            },
        ];
        let signed =
            self.signer
                .sign_post(&self.endpoint, headers, payload.clone(), SystemTime::now())?;
        let mut rb = self.http.post(&self.endpoint).body(payload);
        for h in signed
            .iter()
            .filter(|h| !h.key.eq_ignore_ascii_case("host"))
        {
            rb = rb.header(&h.key, &h.value);
        }
        let mut resp = rb
            .send()
            .await
            .with_context(|| format!("DynamoDB {action}"))?;
        let status = resp.status().as_u16();
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            if buf.len() + chunk.len() > self.limits.max_bytes {
                bail!(
                    "DynamoDB response exceeds the {} byte limit",
                    self.limits.max_bytes
                );
            }
            buf.extend_from_slice(&chunk);
        }
        let parsed: Value = serde_json::from_slice(&buf).unwrap_or(Value::Null);
        if status != 200 {
            let ty = parsed["__type"].as_str().unwrap_or("Error");
            let ty = ty.rsplit('#').next().unwrap_or(ty);
            let msg = parsed["message"]
                .as_str()
                .or_else(|| parsed["Message"].as_str())
                .unwrap_or("");
            bail!("DynamoDB {action} failed ({status}) {ty}: {msg}");
        }
        Ok(parsed)
    }

    /// One `Query` / `Scan` page as plain JSON rows, with the key to continue from. `None`
    /// when `deadline` passed first.
    async fn page(
        &self,
        action: &str,
        req: Map<String, Value>,
        deadline: tokio::time::Instant,
    ) -> Result<Option<Page>> {
        let body = Value::Object(req);
        let Ok(resp) = tokio::time::timeout_at(deadline, self.call(action, &body)).await else {
            return Ok(None);
        };
        let resp = resp?;
        let mut rows = Vec::new();
        for it in resp["Items"].as_array().into_iter().flatten() {
            rows.push(Value::Object(from_dynamo_map(
                it.as_object().context("item must be an object")?,
            )?));
        }
        Ok(Some(Page {
            rows,
            scanned: resp["ScannedCount"].as_u64().unwrap_or(0),
            next: resp
                .get("LastEvaluatedKey")
                .filter(|k| !k.is_null())
                .cloned(),
        }))
    }

    /// Query/Scan with pagination until `max_rows`, the byte cap, the last page,
    /// [`MAX_SCAN_PAGES`] requests or the connection's timeout for the whole walk.
    ///
    /// A page is kept whole or not at all, so `next_page` never skips an item.
    async fn paged(
        &self,
        action: &str,
        mut req: Map<String, Value>,
        args: &Map<String, Value>,
    ) -> Result<ResultSet> {
        let started = Instant::now();
        let deadline = tokio::time::Instant::now() + self.limits.timeout;
        let mut col = Collector::new(self.limits);
        let mut next: Option<Value> = match args.get("start_key") {
            Some(Value::Object(m)) => Some(Value::Object(to_dynamo_map(m)?)),
            _ => None,
        };
        let user_limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        if user_limit == Some(0) {
            bail!("`limit` must be at least 1");
        }
        let mut fetched = 0usize;
        let mut pages = 0;
        let mut shrunk = usize::MAX;
        loop {
            let left = user_limit.map_or(usize::MAX, |l| l.saturating_sub(fetched));
            let want = col.remaining().min(left).min(shrunk);
            if want == 0 {
                // The row cap (not the caller's own limit) left items behind.
                col.truncated |= left > 0 && next.is_some();
                break;
            }
            if pages >= MAX_SCAN_PAGES {
                col.truncated = true;
                break;
            }
            req.insert("Limit".into(), json!(want));
            match &next {
                Some(k) => req.insert("ExclusiveStartKey".into(), k.clone()),
                None => req.remove("ExclusiveStartKey"),
            };
            let Some(page) = self.page(action, req.clone(), deadline).await? else {
                if pages == 0 {
                    bail!("DynamoDB {action} timed out");
                }
                col.truncated = true;
                break;
            };
            pages += 1;
            if !col.fits(&page.rows) {
                if !col.is_empty() {
                    col.truncated = true;
                    break;
                }
                shrunk = smaller_page(want, self.limits.max_bytes)?;
                continue;
            }
            fetched += page.rows.len();
            for row in page.rows {
                col.push(row);
            }
            next = page.next;
            if next.is_none() {
                break;
            }
        }
        let next_page = match &next {
            Some(Value::Object(k)) => Some(Value::Object(from_dynamo_map(k)?)),
            _ => None,
        };
        let mut rs = col.finish(0, started);
        rs.next_page = next_page;
        Ok(rs)
    }
}

/// One decoded `Query` / `Scan` reply.
struct Page {
    rows: Vec<Value>,
    scanned: u64,
    next: Option<Value>,
}

/// The `Limit` to retry with when even the first page is over the byte cap.
fn smaller_page(limit: usize, max_bytes: usize) -> Result<usize> {
    if limit <= 1 {
        bail!("an item is larger than the {max_bytes} byte result limit");
    }
    Ok(limit / 2)
}

/// How the attribute is compared in [`find_by_attribute`](DynamoDb::find_by_attribute).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AttrMatch {
    /// `attribute = value`.
    #[default]
    Equals,
    /// `contains(attribute, value)` (strings; also set members).
    Contains,
    /// `begins_with(attribute, value)` (strings).
    BeginsWith,
}

/// Most requests one query or scan makes, whatever the caller asks.
pub const MAX_SCAN_PAGES: usize = 200;
/// Most items one attribute search reads, whatever the caller asks.
pub const MAX_SCANNED_ITEMS: u64 = 1_000_000;

/// A bounded search for items by one attribute value, done with `Scan`.
#[derive(Debug, Clone)]
pub struct AttrSearch {
    /// Table name.
    pub table: String,
    /// Attribute (top-level name; sent as a placeholder, so any name is safe).
    pub attribute: String,
    /// Value to compare: a string, number or boolean in plain JSON.
    pub value: Value,
    /// Comparison.
    pub op: AttrMatch,
    /// Stop after reading this many items (the cost cap; also capped per page by `page_size`).
    pub max_scanned: u64,
    /// Stop after this many Scan requests.
    pub max_pages: usize,
    /// Items read per request (`Limit`, applied before the filter).
    pub page_size: u64,
}

impl AttrSearch {
    /// A search with conservative caps (1,000 items read, 10 requests).
    pub fn new(table: &str, attribute: &str, value: Value) -> Self {
        Self {
            table: table.to_owned(),
            attribute: attribute.to_owned(),
            value,
            op: AttrMatch::Equals,
            max_scanned: 1_000,
            max_pages: 10,
            page_size: 100,
        }
    }
}

/// Outcome of [`DynamoDb::find_by_attribute`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AttrSearchResult {
    /// Matching items (plain JSON), up to the connection's row and byte caps.
    pub items: Vec<Value>,
    /// Items DynamoDB read, which is what the request is billed on.
    pub scanned: u64,
    /// Scan requests made.
    pub pages: usize,
    /// A cap stopped the search before the table ended.
    pub truncated: bool,
    /// Where to continue (`start_key` of a later scan), when truncated.
    pub next_page: Option<Value>,
}

/// Build the `Scan` request body (DynamoDB JSON) for a search page; pure and validated.
pub fn attr_scan_request(s: &AttrSearch, limit: u64) -> Result<Map<String, Value>> {
    if s.table.is_empty() || s.attribute.is_empty() {
        bail!("a table and an attribute are needed");
    }
    let scalar = matches!(
        s.value,
        Value::String(_) | Value::Number(_) | Value::Bool(_)
    );
    if !scalar {
        bail!("the value must be a string, number or boolean");
    }
    if s.op != AttrMatch::Equals && !s.value.is_string() {
        bail!("contains and begins_with need a string value");
    }
    let filter = match s.op {
        AttrMatch::Equals => "#a = :v",
        AttrMatch::Contains => "contains(#a, :v)",
        AttrMatch::BeginsWith => "begins_with(#a, :v)",
    };
    let mut req = Map::new();
    req.insert("TableName".into(), json!(s.table));
    req.insert("FilterExpression".into(), json!(filter));
    req.insert(
        "ExpressionAttributeNames".into(),
        json!({"#a": s.attribute}),
    );
    req.insert(
        "ExpressionAttributeValues".into(),
        json!({":v": to_dynamo(&s.value)?}),
    );
    req.insert("Limit".into(), json!(limit));
    Ok(req)
}

impl DynamoDb {
    /// Find items whose `attribute` matches a value, by scanning the table.
    ///
    /// **Cost warning.** DynamoDB has no way to look up a non-key attribute: this runs
    /// `Scan`, which reads items one page at a time and applies the filter *after* reading,
    /// so read capacity is consumed (and billed) for every item read, matching or not. On a
    /// large table, prefer a query on a key or index. The search is bounded by
    /// `max_scanned`, `max_pages` and the connection's row and byte caps, and reports
    /// `scanned` so the cost is visible. Read-only: allowed on read-only connections.
    pub async fn find_by_attribute(&self, s: &AttrSearch) -> Result<AttrSearchResult> {
        if s.max_scanned == 0 {
            bail!("max_scanned must be at least 1");
        }
        let deadline = tokio::time::Instant::now() + self.limits.timeout;
        let max_scanned = s.max_scanned.min(MAX_SCANNED_ITEMS);
        let max_pages = s.max_pages.clamp(1, MAX_SCAN_PAGES);
        let mut out = AttrSearchResult::default();
        let mut col = Collector::new(self.limits);
        let mut next: Option<Value> = None;
        let mut shrunk = u64::MAX;
        loop {
            let budget = max_scanned.saturating_sub(out.scanned);
            // `Limit` bounds the items evaluated, so a page cannot overrun the row cap.
            let limit = budget
                .min(s.page_size.max(1))
                .min(col.remaining() as u64)
                .min(shrunk);
            if limit == 0 || out.pages >= max_pages {
                out.truncated = next.is_some() || out.pages == 0;
                break;
            }
            let mut req = attr_scan_request(s, limit)?;
            if let Some(k) = &next {
                req.insert("ExclusiveStartKey".into(), k.clone());
            }
            let Some(page) = self.page("Scan", req, deadline).await? else {
                if out.pages == 0 {
                    bail!("DynamoDB Scan timed out");
                }
                out.truncated = true;
                break;
            };
            out.pages += 1;
            out.scanned += page.scanned;
            if !col.fits(&page.rows) {
                if !col.is_empty() {
                    out.truncated = true;
                    break;
                }
                let want = usize::try_from(limit).unwrap_or(usize::MAX);
                shrunk = smaller_page(want, self.limits.max_bytes)? as u64;
                continue;
            }
            for row in page.rows {
                col.push(row);
            }
            next = page.next;
            if next.is_none() {
                break;
            }
        }
        if let Some(Value::Object(k)) = &next {
            out.next_page = Some(Value::Object(from_dynamo_map(k)?));
        }
        out.items = col.finish(0, Instant::now()).rows;
        Ok(out)
    }
}

impl Engine for DynamoDb {
    async fn query(&self, q: &Query) -> Result<ResultSet> {
        let op = q.op.to_ascii_lowercase();
        let write = matches!(op.as_str(), "put_item" | "update_item" | "delete_item");
        if write && self.read_only {
            bail!("DynamoDB {op} is a write; this connection is read-only");
        }
        let table = target(q, "table name")?;
        let args = args_map(q)?;
        let started = Instant::now();
        let mut req = Map::new();
        req.insert("TableName".into(), json!(table));
        match op.as_str() {
            "get_item" => {
                let key = args
                    .get("key")
                    .and_then(Value::as_object)
                    .context("get_item needs `key`")?;
                req.insert("Key".into(), Value::Object(to_dynamo_map(key)?));
                if let Some(c) = args.get("consistent_read") {
                    req.insert("ConsistentRead".into(), c.clone());
                }
                put_raw(
                    &mut req,
                    &args,
                    &[
                        ("projection", "ProjectionExpression"),
                        ("names", "ExpressionAttributeNames"),
                    ],
                );
                let resp = self.call("GetItem", &Value::Object(req)).await?;
                let mut col = Collector::new(self.limits);
                if let Some(item) = resp.get("Item").and_then(Value::as_object) {
                    col.push(Value::Object(from_dynamo_map(item)?));
                }
                Ok(col.finish(0, started))
            }
            "query" | "scan" => {
                put_raw(
                    &mut req,
                    &args,
                    &[
                        ("key_condition", "KeyConditionExpression"),
                        ("filter", "FilterExpression"),
                        ("projection", "ProjectionExpression"),
                        ("names", "ExpressionAttributeNames"),
                        ("index", "IndexName"),
                        ("consistent_read", "ConsistentRead"),
                    ],
                );
                put_map(&mut req, &args, "values", "ExpressionAttributeValues")?;
                if op == "query" {
                    if !req.contains_key("KeyConditionExpression") {
                        bail!("query needs `key_condition`");
                    }
                    if let Some(f) = args.get("forward") {
                        req.insert("ScanIndexForward".into(), f.clone());
                    }
                }
                self.paged(if op == "query" { "Query" } else { "Scan" }, req, &args)
                    .await
            }
            "put_item" => {
                let item = args
                    .get("item")
                    .and_then(Value::as_object)
                    .context("put_item needs `item`")?;
                req.insert("Item".into(), Value::Object(to_dynamo_map(item)?));
                put_raw(
                    &mut req,
                    &args,
                    &[
                        ("condition", "ConditionExpression"),
                        ("names", "ExpressionAttributeNames"),
                    ],
                );
                put_map(&mut req, &args, "values", "ExpressionAttributeValues")?;
                self.call("PutItem", &Value::Object(req)).await?;
                Ok(Collector::new(self.limits).finish(1, started))
            }
            "update_item" | "delete_item" => {
                let key = args
                    .get("key")
                    .and_then(Value::as_object)
                    .context("needs `key`")?;
                req.insert("Key".into(), Value::Object(to_dynamo_map(key)?));
                put_raw(
                    &mut req,
                    &args,
                    &[
                        ("condition", "ConditionExpression"),
                        ("names", "ExpressionAttributeNames"),
                    ],
                );
                put_map(&mut req, &args, "values", "ExpressionAttributeValues")?;
                let action = if op == "update_item" {
                    let u = args.get("update").context("update_item needs `update`")?;
                    req.insert("UpdateExpression".into(), u.clone());
                    "UpdateItem"
                } else {
                    "DeleteItem"
                };
                self.call(action, &Value::Object(req)).await?;
                Ok(Collector::new(self.limits).finish(1, started))
            }
            _ => bail!("unknown DynamoDB operation `{}`", q.op),
        }
    }

    async fn ping(&self) -> Result<()> {
        self.call("ListTables", &json!({"Limit": 1}))
            .await
            .map(|_| ())
    }

    async fn schema(&self) -> Result<Vec<SchemaItem>> {
        let mut out = Vec::new();
        let mut start: Option<String> = None;
        loop {
            let mut req = json!({});
            if let Some(s) = &start {
                req["ExclusiveStartTableName"] = json!(s);
            }
            let resp = self.call("ListTables", &req).await?;
            for t in resp["TableNames"].as_array().into_iter().flatten() {
                if let Some(n) = t.as_str() {
                    out.push(SchemaItem {
                        name: n.to_owned(),
                        kind: SchemaKind::Table,
                        detail: None,
                    });
                }
            }
            if out.len() >= self.limits.max_rows {
                out.truncate(self.limits.max_rows);
                break;
            }
            start = resp["LastEvaluatedTableName"].as_str().map(str::to_owned);
            if start.is_none() {
                break;
            }
        }
        Ok(out)
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn is_write(&self, q: &Query) -> Result<bool> {
        Ok(op_is_write(&q.op))
    }

    fn database(&self) -> String {
        "dynamodb".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::{Digest, Sha256};
    use wiremock::matchers::{header, method};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";

    fn hmac(key: &[u8], data: &str) -> Vec<u8> {
        let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).unwrap();
        m.update(data.as_bytes());
        m.finalize().into_bytes().to_vec()
    }

    /// Independent SigV4 recomputation for a POST to `/`.
    fn verify(req: &Request) -> Result<(), String> {
        let h = |n: &str| {
            req.headers
                .get(n)
                .map(|v| v.to_str().unwrap().trim().to_owned())
        };
        let auth = h("authorization").ok_or("no Authorization")?;
        let signed = auth
            .split("SignedHeaders=")
            .nth(1)
            .and_then(|s| s.split(',').next())
            .ok_or("no SignedHeaders")?;
        let sig = auth.split("Signature=").nth(1).ok_or("no Signature")?;
        let amz_date = h("x-amz-date").ok_or("no x-amz-date")?;
        let mut canon = String::from("POST\n/\n\n");
        for name in signed.split(';') {
            let v = h(name).ok_or(format!("missing signed header {name}"))?;
            canon.push_str(&format!("{name}:{v}\n"));
        }
        canon.push_str(&format!(
            "\n{signed}\n{}",
            hex::encode(Sha256::digest(&req.body))
        ));
        let date = &amz_date[..8];
        let sts = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{date}/us-east-1/dynamodb/aws4_request\n{}",
            hex::encode(Sha256::digest(canon.as_bytes()))
        );
        let k = hmac(format!("AWS4{SECRET}").as_bytes(), date);
        let k = hmac(&k, "us-east-1");
        let k = hmac(&k, "dynamodb");
        let k = hmac(&k, "aws4_request");
        let want = hex::encode(hmac(&k, &sts));
        if want == sig {
            Ok(())
        } else {
            Err(format!("signature mismatch: want {want} got {sig}"))
        }
    }

    /// Verifies the signature, then answers from `f(body)`.
    struct Verified<F: Fn(&Value) -> Value + Send + Sync>(F);
    impl<F: Fn(&Value) -> Value + Send + Sync> Respond for Verified<F> {
        fn respond(&self, req: &Request) -> ResponseTemplate {
            if let Err(e) = verify(req) {
                return ResponseTemplate::new(403)
                    .set_body_json(json!({"__type": "x#BadSig", "message": e}));
            }
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            ResponseTemplate::new(200).set_body_json((self.0)(&body))
        }
    }

    fn driver(server: &MockServer, read_only: bool, max_rows: usize) -> DynamoDb {
        with_limits(
            server,
            read_only,
            Limits {
                max_rows,
                ..Limits::default()
            },
        )
    }

    fn sized(server: &MockServer, max_bytes: usize) -> DynamoDb {
        with_limits(
            server,
            true,
            Limits {
                max_bytes,
                ..Limits::default()
            },
        )
    }

    fn timed(server: &MockServer, ms: u64) -> DynamoDb {
        with_limits(
            server,
            true,
            Limits {
                timeout: std::time::Duration::from_millis(ms),
                ..Limits::default()
            },
        )
    }

    fn with_limits(server: &MockServer, read_only: bool, limits: Limits) -> DynamoDb {
        DynamoDb::new(&DynamoConfig {
            region: "us-east-1".into(),
            creds: AwsCredentials {
                access_key: "AKIDEXAMPLE".into(),
                secret_key: SECRET.into(),
                session_token: None,
            },
            endpoint: Some(server.uri()),
            read_only,
            limits,
        })
        .unwrap()
    }

    #[test]
    fn attribute_scan_request_is_a_parameterised_filter() {
        let mut s = AttrSearch::new("T", "weird name", json!("x"));
        let r = attr_scan_request(&s, 50).unwrap();
        assert_eq!(r["FilterExpression"], "#a = :v");
        assert_eq!(r["ExpressionAttributeNames"]["#a"], "weird name");
        assert_eq!(r["ExpressionAttributeValues"][":v"], json!({"S": "x"}));
        assert_eq!(r["Limit"], 50);
        s.op = AttrMatch::BeginsWith;
        assert_eq!(
            attr_scan_request(&s, 1).unwrap()["FilterExpression"],
            "begins_with(#a, :v)"
        );
        s.value = json!(5);
        assert!(attr_scan_request(&s, 1).is_err());
        s.op = AttrMatch::Equals;
        assert_eq!(
            attr_scan_request(&s, 1).unwrap()["ExpressionAttributeValues"][":v"],
            json!({"N": "5"})
        );
        s.value = json!({"a": 1});
        assert!(attr_scan_request(&s, 1).is_err());
        assert!(attr_scan_request(&AttrSearch::new("", "a", json!("x")), 1).is_err());
    }

    #[tokio::test]
    async fn find_by_attribute_pages_within_the_scan_budget() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("x-amz-target", "DynamoDB_20120810.Scan"))
            .respond_with(Verified(|b| {
                assert_eq!(b["FilterExpression"], "#a = :v");
                if b.get("ExclusiveStartKey").is_none() {
                    assert_eq!(b["Limit"], json!(2));
                    json!({"Items": [{"id": {"S": "1"}}], "ScannedCount": 2,
                        "LastEvaluatedKey": {"id": {"S": "9"}}})
                } else {
                    json!({"Items": [{"id": {"S": "3"}}], "ScannedCount": 2,
                        "LastEvaluatedKey": {"id": {"S": "10"}}})
                }
            }))
            .mount(&server)
            .await;
        // Read-only connection: a scan is a read.
        let d = driver(&server, true, 100);
        let mut s = AttrSearch::new("T", "email", json!("a@x.io"));
        s.page_size = 2;
        s.max_scanned = 4;
        let r = d.find_by_attribute(&s).await.unwrap();
        assert_eq!(r.items, [json!({"id": "1"}), json!({"id": "3"})]);
        assert_eq!((r.scanned, r.pages), (4, 2));
        assert!(r.truncated);
        assert_eq!(r.next_page, Some(json!({"id": "10"})));

        s.max_scanned = 1000;
        s.max_pages = 1;
        let r = d.find_by_attribute(&s).await.unwrap();
        assert_eq!((r.pages, r.truncated), (1, true));
    }

    #[tokio::test]
    async fn find_by_attribute_finishes_when_the_table_ends() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(Verified(|_| json!({"Items": [], "ScannedCount": 7})))
            .mount(&server)
            .await;
        let d = driver(&server, true, 100);
        let r = d
            .find_by_attribute(&AttrSearch::new("T", "a", json!(true)))
            .await
            .unwrap();
        assert!(r.items.is_empty() && !r.truncated && r.next_page.is_none());
        assert_eq!(r.scanned, 7);
    }

    #[tokio::test]
    async fn a_search_never_cuts_a_page_at_the_row_cap() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(Verified(|b| {
                // Like DynamoDB, evaluate at most `Limit` items; every one matches.
                let limit = b["Limit"].as_u64().unwrap();
                let from: u64 = b["ExclusiveStartKey"]["id"]["N"]
                    .as_str()
                    .map_or(0, |n| n.parse().unwrap());
                let to = (from + limit).min(5);
                let items: Vec<Value> = (from..to)
                    .map(|i| json!({"id": {"N": (i + 1).to_string()}}))
                    .collect();
                let mut r = json!({"Items": items, "ScannedCount": to - from});
                if to < 5 {
                    r["LastEvaluatedKey"] = json!({"id": {"N": to.to_string()}});
                }
                r
            }))
            .mount(&server)
            .await;
        let d = driver(&server, true, 3);
        let r = d
            .find_by_attribute(&AttrSearch::new("T", "a", json!("x")))
            .await
            .unwrap();
        assert_eq!(r.items.len(), 3);
        assert!(r.truncated);
        assert_eq!(r.next_page, Some(json!({"id": 3})));
    }

    #[tokio::test]
    async fn the_byte_cap_never_skips_items_on_resume() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(Verified(|b| {
                let big = "x".repeat(400);
                let limit = b["Limit"].as_u64().unwrap();
                let from: u64 = b["ExclusiveStartKey"]["id"]["N"]
                    .as_str()
                    .map_or(0, |n| n.parse().unwrap());
                let to = (from + limit.min(2)).min(4);
                let items: Vec<Value> = (from..to)
                    .map(|i| json!({"id": {"N": (i + 1).to_string()}, "v": {"S": big}}))
                    .collect();
                let mut r = json!({"Items": items, "ScannedCount": to - from});
                if to < 4 {
                    r["LastEvaluatedKey"] = json!({"id": {"N": to.to_string()}});
                }
                r
            }))
            .mount(&server)
            .await;
        // Room for three items: the second page of two does not fit.
        let d = sized(&server, 1400);
        let r = d
            .find_by_attribute(&AttrSearch::new("T", "a", json!("x")))
            .await
            .unwrap();
        assert_eq!(r.items.len(), 2);
        assert!(r.truncated);
        assert_eq!(r.next_page, Some(json!({"id": 2})));
        let rs = d.query(&Query::new("scan", Some("T"))).await.unwrap();
        assert!(rs.truncated);
        assert_eq!((rs.rows.len(), rs.next_page), (2, Some(json!({"id": 2}))));
    }

    #[tokio::test]
    async fn scans_have_hard_caps_and_a_total_deadline() {
        let server = MockServer::builder()
            .disable_request_recording()
            .start()
            .await;
        Mock::given(method("POST"))
            .respond_with(Verified(|_| {
                json!({"Items": [], "ScannedCount": 1, "LastEvaluatedKey": {"id": {"N": "1"}}})
            }))
            .mount(&server)
            .await;
        let d = driver(&server, true, 100);
        let mut s = AttrSearch::new("T", "a", json!("x"));
        s.max_pages = usize::MAX;
        s.max_scanned = u64::MAX;
        let r = d.find_by_attribute(&s).await.unwrap();
        assert!(r.truncated && r.pages == MAX_SCAN_PAGES, "{}", r.pages);
        let rs = d.query(&Query::new("scan", Some("T"))).await.unwrap();
        assert!(rs.truncated && rs.next_page.is_some());

        s.max_scanned = 0;
        assert!(d.find_by_attribute(&s).await.is_err());
        let zero = Query::new("scan", Some("T")).with_args(json!({"limit": 0}));
        assert!(d.query(&zero).await.is_err());

        let slow = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_millis(120))
                    .set_body_json(json!({"Items": [], "ScannedCount": 1,
                        "LastEvaluatedKey": {"id": {"N": "1"}}})),
            )
            .mount(&slow)
            .await;
        let d = timed(&slow, 500);
        let r = d
            .find_by_attribute(&AttrSearch::new("T", "a", json!("x")))
            .await
            .unwrap();
        assert!(r.truncated && r.pages < 10 && r.next_page.is_some());
        let rs = d.query(&Query::new("scan", Some("T"))).await.unwrap();
        assert!(rs.truncated && rs.next_page.is_some());
    }

    #[test]
    fn converts_between_plain_and_dynamo_json() {
        let plain = json!({"id": "a", "n": 1.5, "ok": true, "z": null, "l": [1, "x"],
            "m": {"k": "v"}, "b": {"$binary": "aGk="}, "ss": {"$set": ["a", "b"]}, "ns": {"$set": [1, 2]}});
        let d = to_dynamo(&plain).unwrap();
        assert_eq!(d["M"]["id"], json!({"S": "a"}));
        assert_eq!(d["M"]["n"], json!({"N": "1.5"}));
        assert_eq!(d["M"]["b"], json!({"B": "aGk="}));
        assert_eq!(d["M"]["ss"], json!({"SS": ["a", "b"]}));
        assert_eq!(d["M"]["ns"], json!({"NS": ["1", "2"]}));
        assert_eq!(from_dynamo(&d).unwrap(), plain);
        assert!(from_dynamo(&json!({"Q": 1})).is_err());
    }

    #[tokio::test]
    async fn get_item_is_signed_and_converted() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("x-amz-target", "DynamoDB_20120810.GetItem"))
            .respond_with(Verified(|b| {
                assert_eq!(b["Key"]["id"], json!({"S": "u1"}));
                json!({"Item": {"id": {"S": "u1"}, "age": {"N": "30"}}})
            }))
            .mount(&server)
            .await;
        let d = driver(&server, true, 100);
        let q = Query::new("get_item", Some("Users")).with_args(json!({"key": {"id": "u1"}}));
        let r = d.query(&q).await.unwrap();
        assert_eq!(r.rows, [json!({"id": "u1", "age": 30})]);
        assert_eq!(r.columns, ["id", "age"]);
    }

    #[tokio::test]
    async fn query_paginates_until_last_page() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("x-amz-target", "DynamoDB_20120810.Query"))
            .respond_with(Verified(|b| {
                assert_eq!(b["ExpressionAttributeValues"][":p"], json!({"S": "a"}));
                if b.get("ExclusiveStartKey").is_none() {
                    json!({"Items": [{"id": {"S": "1"}}], "LastEvaluatedKey": {"id": {"S": "1"}}})
                } else {
                    assert_eq!(b["ExclusiveStartKey"]["id"], json!({"S": "1"}));
                    json!({"Items": [{"id": {"S": "2"}}]})
                }
            }))
            .mount(&server)
            .await;
        let d = driver(&server, true, 100);
        let q = Query::new("query", Some("T")).with_args(json!({
            "key_condition": "pk = :p", "values": {":p": "a"}
        }));
        let r = d.query(&q).await.unwrap();
        assert_eq!(r.rows, [json!({"id": "1"}), json!({"id": "2"})]);
        assert!(r.next_page.is_none());
    }

    #[tokio::test]
    async fn scan_stops_at_row_cap_and_returns_next_page() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(Verified(|b| {
                assert_eq!(b["Limit"], json!(1));
                json!({"Items": [{"id": {"S": "1"}}], "LastEvaluatedKey": {"id": {"S": "1"}}})
            }))
            .mount(&server)
            .await;
        let d = driver(&server, true, 1);
        let r = d.query(&Query::new("scan", Some("T"))).await.unwrap();
        assert_eq!(r.rows.len(), 1);
        assert_eq!(r.next_page, Some(json!({"id": "1"})));
    }

    #[tokio::test]
    async fn writes_refused_in_read_only_and_sent_otherwise() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("x-amz-target", "DynamoDB_20120810.PutItem"))
            .respond_with(Verified(|b| {
                assert_eq!(b["Item"]["id"], json!({"S": "n"}));
                json!({})
            }))
            .expect(1)
            .mount(&server)
            .await;
        let q = Query::new("put_item", Some("T")).with_args(json!({"item": {"id": "n"}}));
        let ro = driver(&server, true, 10);
        assert!(
            ro.query(&q)
                .await
                .unwrap_err()
                .to_string()
                .contains("read-only")
        );
        let rw = driver(&server, false, 10);
        assert_eq!(rw.query(&q).await.unwrap().affected, 1);
    }

    #[tokio::test]
    async fn errors_surface_type_and_message() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "__type": "com.amazonaws.dynamodb.v20120810#ResourceNotFoundException",
                "message": "Requested resource not found"
            })))
            .mount(&server)
            .await;
        let d = driver(&server, true, 10);
        let e = d.ping().await.unwrap_err().to_string();
        assert!(
            e.contains("ResourceNotFoundException") && e.contains("not found"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn schema_lists_tables_across_pages() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(Verified(|b| {
                if b.get("ExclusiveStartTableName").is_none() {
                    json!({"TableNames": ["A"], "LastEvaluatedTableName": "A"})
                } else {
                    json!({"TableNames": ["B"]})
                }
            }))
            .mount(&server)
            .await;
        let d = driver(&server, true, 10);
        let names: Vec<_> = d
            .schema()
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert_eq!(names, ["A", "B"]);
    }

    #[test]
    fn config_debug_hides_secret() {
        let cfg = DynamoConfig {
            region: "r".into(),
            creds: AwsCredentials {
                access_key: "AK".into(),
                secret_key: "TOPSECRET".into(),
                session_token: None,
            },
            endpoint: None,
            read_only: true,
            limits: Limits::default(),
        };
        assert!(!format!("{cfg:?}").contains("TOPSECRET"));
    }
}
