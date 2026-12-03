//! Append-only, hash-chained audit log with SIEM export, retention and secret scanning.
//!
//! One chain per org (`chain_id` = org id) plus a platform chain (nil UUID).
//! Each record stores the SHA-256 of the previous record in its chain; the hash
//! covers every field. Database triggers additionally forbid UPDATE/DELETE/TRUNCATE
//! (except the retention purge, which anchors the purged prefix so the chain still verifies).

pub mod catalog;
pub mod cli;
pub mod endpoints;
pub mod outbox;
pub mod retention;
pub mod sanitize;
pub mod scanning;
pub mod sinks;
pub mod throttle;
pub mod worker;

use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::error::AppError;

/// Chain id of the platform-level chain (events that belong to no org).
pub const PLATFORM_CHAIN: Uuid = Uuid::nil();
/// Hash that precedes the first record of every chain.
pub const GENESIS: [u8; 32] = [0u8; 32];

/// A fully materialised audit record.
#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct AuditRecord {
    /// Chain (org id, or nil for the platform chain).
    pub chain_id: Uuid,
    /// 1-based position within the chain.
    pub seq: i64,
    /// Unix time in microseconds.
    pub ts_micros: i64,
    /// Acting user, if authenticated.
    pub actor_id: Option<Uuid>,
    /// Human readable actor (email, `token:<prefix>` or `anonymous`).
    pub actor: String,
    /// Event name, e.g. `auth.login` or `POST /api/v1/orgs/{org_id}/teams`.
    pub action: String,
    /// HTTP method.
    pub method: String,
    /// Request path.
    pub path: String,
    /// HTTP status of the outcome.
    pub status: i32,
    /// Client address as seen by the server.
    pub ip: String,
    /// Extra structured detail (JSON text, never secrets).
    pub detail: String,
    /// Hash format version (1 = legacy fields only, 2 = typed catalog fields).
    pub version: i16,
    /// Typed event name from the catalog, e.g. `team.create`.
    pub event: String,
    /// Event category, e.g. `membership`.
    pub category: String,
    /// `success`, `denied` or `failure`.
    pub outcome: String,
    /// What the event acted on (path below the org), never a secret.
    pub target: String,
    /// Client user agent (clipped).
    pub user_agent: String,
    /// Request correlation id (also returned as `x-request-id`).
    pub request_id: String,
    /// Hex hash of the previous record.
    pub prev_hash: String,
    /// Hex hash of this record.
    pub hash: String,
}

/// An event to append (chain position and hashes are assigned on insert).
#[derive(Debug, Clone, Default)]
pub struct NewEvent {
    /// Target chain.
    pub chain_id: Uuid,
    /// Acting user, if authenticated.
    pub actor_id: Option<Uuid>,
    /// Human readable actor.
    pub actor: String,
    /// Event name.
    pub action: String,
    /// HTTP method.
    pub method: String,
    /// Request path.
    pub path: String,
    /// HTTP status.
    pub status: i32,
    /// Client address.
    pub ip: String,
    /// Extra detail (JSON text).
    pub detail: String,
    /// Typed event name.
    pub event: String,
    /// Event category.
    pub category: String,
    /// `success`, `denied` or `failure`.
    pub outcome: String,
    /// Target of the action.
    pub target: String,
    /// Client user agent.
    pub user_agent: String,
    /// Request id.
    pub request_id: String,
}

fn put(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_be_bytes());
    h.update(bytes);
}

/// Compute the record hash: SHA-256 over a domain tag, the previous hash and
/// every field, each length-prefixed so field boundaries are unambiguous.
pub fn compute_hash(prev: &[u8], r: &AuditRecord) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(if r.version >= 2 {
        &b"rigel-audit-v2\0"[..]
    } else {
        &b"rigel-audit-v1\0"[..]
    });
    put(&mut h, prev);
    put(&mut h, r.chain_id.as_bytes());
    put(&mut h, &r.seq.to_be_bytes());
    put(&mut h, &r.ts_micros.to_be_bytes());
    put(&mut h, r.actor_id.unwrap_or_else(Uuid::nil).as_bytes());
    put(&mut h, &[u8::from(r.actor_id.is_some())]);
    put(&mut h, r.actor.as_bytes());
    put(&mut h, r.action.as_bytes());
    put(&mut h, r.method.as_bytes());
    put(&mut h, r.path.as_bytes());
    put(&mut h, &r.status.to_be_bytes());
    put(&mut h, r.ip.as_bytes());
    put(&mut h, r.detail.as_bytes());
    if r.version >= 2 {
        for f in [
            &r.event,
            &r.category,
            &r.outcome,
            &r.target,
            &r.user_agent,
            &r.request_id,
        ] {
            put(&mut h, f.as_bytes());
        }
    }
    h.finalize().into()
}

/// Build the next record in a chain after `prev` (`None` = chain start).
pub fn next_record(prev: Option<&AuditRecord>, ev: NewEvent, ts_micros: i64) -> AuditRecord {
    let (seq, prev_hash) = match prev {
        Some(p) => (p.seq + 1, p.hash.clone()),
        None => (1, hex::encode(GENESIS)),
    };
    let mut rec = AuditRecord {
        chain_id: ev.chain_id,
        seq,
        ts_micros,
        actor_id: ev.actor_id,
        actor: ev.actor,
        action: ev.action,
        method: ev.method,
        path: ev.path,
        status: ev.status,
        ip: ev.ip,
        detail: ev.detail,
        version: 2,
        event: ev.event,
        category: ev.category,
        outcome: ev.outcome,
        target: ev.target,
        user_agent: ev.user_agent,
        request_id: ev.request_id,
        prev_hash,
        hash: String::new(),
    };
    let prev_bytes = hex::decode(&rec.prev_hash).unwrap_or_else(|_| GENESIS.to_vec());
    rec.hash = hex::encode(compute_hash(&prev_bytes, &rec));
    rec
}

/// Result of verifying a chain.
#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct VerifyResult {
    /// True when every record links and hashes correctly.
    pub ok: bool,
    /// Number of records checked.
    pub checked: u64,
    /// First record that failed verification.
    pub first_bad_seq: Option<i64>,
    /// Why verification failed.
    pub reason: Option<String>,
    /// Sequence number of the chain head (anchor this externally).
    pub head_seq: i64,
    /// Hash of the chain head (anchor this externally to detect tail truncation).
    pub head_hash: String,
}

/// Incremental chain verifier (feed records in `seq` order).
#[derive(Debug)]
pub struct ChainVerifier {
    prev_hash: String,
    prev_seq: i64,
    checked: u64,
    bad: Option<(i64, String)>,
}

impl Default for ChainVerifier {
    fn default() -> Self {
        Self {
            prev_hash: hex::encode(GENESIS),
            prev_seq: 0,
            checked: 0,
            bad: None,
        }
    }
}

impl ChainVerifier {
    /// Start after a retention anchor: the last purged record's `seq` and hash.
    pub fn from_anchor(seq: i64, hash: &str) -> Self {
        Self {
            prev_hash: hash.to_string(),
            prev_seq: seq,
            ..Self::default()
        }
    }

    /// Check the next record.
    pub fn push(&mut self, r: &AuditRecord) {
        if self.bad.is_none() {
            let prev_bytes = hex::decode(&self.prev_hash).unwrap_or_default();
            let problem = if r.seq != self.prev_seq + 1 {
                Some("sequence gap or reorder")
            } else if r.prev_hash != self.prev_hash {
                Some("previous hash does not match")
            } else if hex::encode(compute_hash(&prev_bytes, r)) != r.hash {
                Some("record hash does not match contents")
            } else {
                None
            };
            if let Some(p) = problem {
                self.bad = Some((r.seq, p.to_string()));
            }
        }
        self.prev_seq = r.seq;
        self.prev_hash.clone_from(&r.hash);
        self.checked += 1;
    }

    /// Finish and produce the result.
    pub fn finish(self) -> VerifyResult {
        VerifyResult {
            ok: self.bad.is_none(),
            checked: self.checked,
            first_bad_seq: self.bad.as_ref().map(|b| b.0),
            reason: self.bad.map(|b| b.1),
            head_seq: self.prev_seq,
            head_hash: self.prev_hash,
        }
    }
}

const COLS: &str = "chain_id, seq, ts_micros, actor_id, actor, action, method, path, status, ip, detail, v, event, category, outcome, target, user_agent, request_id, encode(prev_hash,'hex') AS prev_hash, encode(hash,'hex') AS hash";

fn row_to_record(r: &sqlx::postgres::PgRow) -> Result<AuditRecord, sqlx::Error> {
    Ok(AuditRecord {
        chain_id: r.try_get("chain_id")?,
        seq: r.try_get("seq")?,
        ts_micros: r.try_get("ts_micros")?,
        actor_id: r.try_get("actor_id")?,
        actor: r.try_get("actor")?,
        action: r.try_get("action")?,
        method: r.try_get("method")?,
        path: r.try_get("path")?,
        status: r.try_get("status")?,
        ip: r.try_get("ip")?,
        detail: r.try_get("detail")?,
        version: r.try_get("v")?,
        event: r.try_get("event")?,
        category: r.try_get("category")?,
        outcome: r.try_get("outcome")?,
        target: r.try_get("target")?,
        user_agent: r.try_get("user_agent")?,
        request_id: r.try_get("request_id")?,
        prev_hash: r.try_get("prev_hash")?,
        hash: r.try_get("hash")?,
    })
}

/// Append an event to its chain. Appends to one chain are serialised with a
/// transaction-scoped advisory lock; different chains proceed in parallel.
pub async fn append(pool: &PgPool, ev: NewEvent) -> Result<AuditRecord, AppError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 7264001))")
        .bind(ev.chain_id.to_string())
        .execute(&mut *tx)
        .await?;
    let prev = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM audit_log WHERE chain_id = $1 ORDER BY seq DESC LIMIT 1"
    )))
    .bind(ev.chain_id)
    .fetch_optional(&mut *tx)
    .await?
    .map(|r| row_to_record(&r))
    .transpose()?;
    let prev = match prev {
        Some(p) => Some(p),
        // Every record was purged: continue after the retention anchor.
        None => anchor(&mut *tx, ev.chain_id)
            .await?
            .map(|(seq, hash)| AuditRecord {
                chain_id: ev.chain_id,
                seq,
                hash,
                ..AuditRecord::anchor_stub()
            }),
    };
    let ts = chrono::Utc::now().timestamp_micros();
    let rec = next_record(prev.as_ref(), ev, ts);
    sqlx::query(
        "INSERT INTO audit_log (chain_id, seq, ts_micros, actor_id, actor, action, method, path, status, ip, detail, v, event, category, outcome, target, user_agent, request_id, prev_hash, hash)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18, decode($19,'hex'), decode($20,'hex'))",
    )
    .bind(rec.chain_id)
    .bind(rec.seq)
    .bind(rec.ts_micros)
    .bind(rec.actor_id)
    .bind(&rec.actor)
    .bind(&rec.action)
    .bind(&rec.method)
    .bind(&rec.path)
    .bind(rec.status)
    .bind(&rec.ip)
    .bind(&rec.detail)
    .bind(rec.version)
    .bind(&rec.event)
    .bind(&rec.category)
    .bind(&rec.outcome)
    .bind(&rec.target)
    .bind(&rec.user_agent)
    .bind(&rec.request_id)
    .bind(&rec.prev_hash)
    .bind(&rec.hash)
    .execute(&mut *tx)
    .await?;
    // Transactional outbox: one row per enabled sink of the org, committed with the record,
    // so export is at-least-once and the request path never waits on a network call.
    if rec.chain_id != PLATFORM_CHAIN {
        outbox::enqueue(&mut tx, &rec).await?;
    }
    tx.commit().await?;
    Ok(rec)
}

/// Retention anchor of a chain: `(seq, hex hash)` of the last purged record.
pub(crate) async fn anchor<'e, E>(ex: E, chain: Uuid) -> Result<Option<(i64, String)>, AppError>
where
    E: sqlx::PgExecutor<'e>,
{
    let row = sqlx::query(
        "SELECT seq, encode(hash,'hex') AS hash FROM audit_anchors WHERE chain_id = $1",
    )
    .bind(chain)
    .fetch_optional(ex)
    .await?;
    Ok(match row {
        Some(r) => Some((r.try_get("seq")?, r.try_get("hash")?)),
        None => None,
    })
}

impl AuditRecord {
    fn anchor_stub() -> Self {
        Self {
            chain_id: Uuid::nil(),
            seq: 0,
            ts_micros: 0,
            actor_id: None,
            actor: String::new(),
            action: String::new(),
            method: String::new(),
            path: String::new(),
            status: 0,
            ip: String::new(),
            detail: String::new(),
            version: 2,
            event: String::new(),
            category: String::new(),
            outcome: String::new(),
            target: String::new(),
            user_agent: String::new(),
            request_id: String::new(),
            prev_hash: String::new(),
            hash: String::new(),
        }
    }
}

/// Page of records, newest first.
pub async fn list(
    pool: &PgPool,
    chain: Uuid,
    before_seq: Option<i64>,
    limit: i64,
) -> Result<Vec<AuditRecord>, AppError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM audit_log WHERE chain_id = $1 AND seq < $2 ORDER BY seq DESC LIMIT $3"
    )))
    .bind(chain)
    .bind(before_seq.unwrap_or(i64::MAX))
    .bind(limit.clamp(1, 1000))
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(row_to_record).collect::<Result<_, _>>()?)
}

/// Verify a whole chain, reading it in batches.
pub async fn verify(pool: &PgPool, chain: Uuid) -> Result<VerifyResult, AppError> {
    let mut v = match anchor(pool, chain).await? {
        Some((seq, hash)) => ChainVerifier::from_anchor(seq, &hash),
        None => ChainVerifier::default(),
    };
    let mut after = v.prev_seq;
    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM audit_log WHERE chain_id = $1 AND seq > $2 ORDER BY seq ASC LIMIT 2000"
        )))
        .bind(chain)
        .bind(after)
        .fetch_all(pool)
        .await?;
        if rows.is_empty() {
            break;
        }
        for r in &rows {
            let rec = row_to_record(r)?;
            after = rec.seq;
            v.push(&rec);
        }
    }
    Ok(v.finish())
}

/// All records of a chain in order (for export).
pub async fn export_all(pool: &PgPool, chain: Uuid) -> Result<Vec<AuditRecord>, AppError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM audit_log WHERE chain_id = $1 ORDER BY seq ASC"
    )))
    .bind(chain)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(row_to_record).collect::<Result<_, _>>()?)
}

/// Neutralise spreadsheet formula injection and quote a CSV cell.
fn csv_cell(s: &str) -> String {
    let mut v = s.to_string();
    if v.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        v.insert(0, '\'');
    }
    format!("\"{}\"", v.replace('"', "\"\""))
}

/// Render records as CSV.
pub fn to_csv(records: &[AuditRecord]) -> String {
    let mut out = String::from(
        "chain_id,seq,time,actor_id,actor,event,category,outcome,action,method,path,target,status,ip,user_agent,request_id,detail,prev_hash,hash\r\n",
    );
    for r in records {
        let t = chrono::DateTime::from_timestamp_micros(r.ts_micros)
            .map(|d| d.to_rfc3339())
            .unwrap_or_default();
        let cells = [
            r.chain_id.to_string(),
            r.seq.to_string(),
            t,
            r.actor_id.map(|u| u.to_string()).unwrap_or_default(),
            r.actor.clone(),
            r.event.clone(),
            r.category.clone(),
            r.outcome.clone(),
            r.action.clone(),
            r.method.clone(),
            r.path.clone(),
            r.target.clone(),
            r.status.to_string(),
            r.ip.clone(),
            r.user_agent.clone(),
            r.request_id.clone(),
            r.detail.clone(),
            r.prev_hash.clone(),
            r.hash.clone(),
        ];
        let line: Vec<String> = cells.iter().map(|c| csv_cell(c)).collect();
        out.push_str(&line.join(","));
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(action: &str) -> NewEvent {
        NewEvent {
            chain_id: Uuid::from_u128(7),
            actor_id: Some(Uuid::from_u128(1)),
            actor: "a@example.com".into(),
            action: action.into(),
            method: "POST".into(),
            path: "/x".into(),
            status: 200,
            ip: "127.0.0.1".into(),
            detail: "{}".into(),
            event: "test.event".into(),
            category: "admin".into(),
            outcome: "success".into(),
            target: "t".into(),
            user_agent: "ua".into(),
            request_id: "rid".into(),
        }
    }

    fn chain(n: usize) -> Vec<AuditRecord> {
        let mut out: Vec<AuditRecord> = Vec::new();
        for i in 0..n {
            let r = next_record(out.last(), ev(&format!("e{i}")), 1_000 + i as i64);
            out.push(r);
        }
        out
    }

    fn verify_all(recs: &[AuditRecord]) -> VerifyResult {
        let mut v = ChainVerifier::default();
        recs.iter().for_each(|r| v.push(r));
        v.finish()
    }

    #[test]
    fn valid_chain_verifies() {
        let c = chain(5);
        assert_eq!(c[0].prev_hash, hex::encode(GENESIS));
        assert_eq!(c[1].prev_hash, c[0].hash);
        let r = verify_all(&c);
        assert!(r.ok);
        assert_eq!(r.checked, 5);
        assert_eq!(r.head_hash, c[4].hash);
    }

    #[test]
    fn tampered_field_is_detected() {
        let mut c = chain(5);
        c[2].status = 403;
        let r = verify_all(&c);
        assert!(!r.ok);
        assert_eq!(r.first_bad_seq, Some(3));
    }

    #[test]
    fn deleted_record_is_detected() {
        let mut c = chain(5);
        c.remove(2);
        let r = verify_all(&c);
        assert!(!r.ok);
        assert_eq!(r.first_bad_seq, Some(4));
    }

    #[test]
    fn rewritten_history_with_recomputed_hash_breaks_next_link() {
        let mut c = chain(4);
        c[1].action = "forged".into();
        let prev = hex::decode(&c[1].prev_hash).unwrap();
        c[1].hash = hex::encode(compute_hash(&prev, &c[1]));
        let r = verify_all(&c);
        assert!(!r.ok);
        assert_eq!(r.first_bad_seq, Some(3));
    }

    #[test]
    fn reordered_records_are_detected() {
        let mut c = chain(4);
        c.swap(1, 2);
        assert!(!verify_all(&c).ok);
    }

    #[test]
    fn field_boundaries_are_unambiguous() {
        let a = next_record(
            None,
            NewEvent {
                actor: "ab".into(),
                action: "c".into(),
                ..ev("x")
            },
            1,
        );
        let b = next_record(
            None,
            NewEvent {
                actor: "a".into(),
                action: "bc".into(),
                ..ev("x")
            },
            1,
        );
        assert_ne!(a.hash, b.hash);
    }

    #[test]
    fn csv_neutralises_formulas_and_quotes() {
        let mut r = chain(1).remove(0);
        r.actor = "=HYPERLINK(\"http://evil\")".into();
        let csv = to_csv(&[r]);
        assert!(csv.contains("\"'=HYPERLINK(\"\"http://evil\"\")\""));
        assert!(csv.starts_with("chain_id,seq"));
    }
}
