//! Transactional outbox for SIEM delivery.
//!
//! Appending an audit record also inserts one outbox row per enabled sink of the org, in the
//! same transaction. A background worker ([`deliver_due`]) sends batches, so the request path
//! never waits on a network call and a crash cannot lose an event (at-least-once; receivers
//! de-duplicate on `event_id`). After [`MAX_ATTEMPTS`] failures a row moves to
//! `siem_dead_letter`, from where an admin can requeue it.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use super::sinks::{self, Kind, SinkSpec};
use super::{AuditRecord, sanitize};
use crate::app::Shared;
use crate::crypto;
use crate::error::AppError;

/// Delivery attempts before an event is dead-lettered.
pub const MAX_ATTEMPTS: i32 = 8;
/// Events per delivery batch.
const BATCH: i64 = 100;

/// Stable id of an event: unique per record, identical on every redelivery.
pub fn event_id(chain: Uuid, seq: i64) -> String {
    format!("{chain}:{seq}")
}

/// The JSON a sink receives for a record.
pub fn event_payload(r: &AuditRecord) -> Value {
    let detail: Value = serde_json::from_str(&r.detail).unwrap_or(Value::Null);
    json!({
        "event_id": event_id(r.chain_id, r.seq),
        "org_id": r.chain_id,
        "seq": r.seq,
        "ts_micros": r.ts_micros,
        "time": chrono::DateTime::from_timestamp_micros(r.ts_micros).map(|d| d.to_rfc3339()),
        "event": r.event,
        "category": r.category,
        "outcome": r.outcome,
        "actor": r.actor,
        "actor_id": r.actor_id,
        "target": r.target,
        "ip": r.ip,
        "user_agent": r.user_agent,
        "request_id": r.request_id,
        "action": r.action,
        "method": r.method,
        "path": r.path,
        "status": r.status,
        "detail": sanitize::detail(detail),
        "hash": r.hash,
    })
}

/// Insert outbox rows for every enabled sink of the record's org (same transaction).
pub(crate) async fn enqueue(
    tx: &mut Transaction<'_, Postgres>,
    rec: &AuditRecord,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO siem_outbox (sink_id, org_id, event_id, payload)
         SELECT id, org_id, $2, $3 FROM siem_sinks WHERE org_id = $1 AND enabled
         ON CONFLICT (sink_id, event_id) DO NOTHING",
    )
    .bind(rec.chain_id)
    .bind(event_id(rec.chain_id, rec.seq))
    .bind(event_payload(rec))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Retry delay after `attempts` failures: 5 s doubling, capped at one hour.
pub fn backoff(attempts: i32) -> Duration {
    let n = attempts.clamp(1, 20) as u32;
    Duration::from_secs((5u64 << (n - 1).min(10)).min(3600))
}

/// What one delivery pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Events delivered.
    pub delivered: u64,
    /// Events scheduled for retry.
    pub retried: u64,
    /// Events moved to the dead-letter table.
    pub dead: u64,
}

/// Decrypt a sink's credential.
pub(crate) fn decrypt_secret(st: &Shared, sink: Uuid, enc: Option<Vec<u8>>) -> Option<String> {
    enc.and_then(|b| crypto::decrypt(&st.cfg.secret_key, sink.as_bytes(), &b).ok())
}

/// Deliver every event due at `now`, one batch per sink.
pub async fn deliver_due(st: &Shared, now: DateTime<Utc>) -> Result<Report, AppError> {
    let sinks: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT sink_id FROM siem_outbox WHERE next_attempt_at <= $1 LIMIT 100",
    )
    .bind(now)
    .fetch_all(&st.db)
    .await?;
    let mut total = Report::default();
    for sink in sinks {
        let r = deliver_sink(st, sink, now).await?;
        total.delivered += r.delivered;
        total.retried += r.retried;
        total.dead += r.dead;
    }
    Ok(total)
}

async fn deliver_sink(st: &Shared, sink: Uuid, now: DateTime<Utc>) -> Result<Report, AppError> {
    let mut tx = st.db.begin().await?;
    // The row locks keep a second worker from sending the same batch.
    let rows = sqlx::query(
        "SELECT id, org_id, event_id, payload, attempts FROM siem_outbox
         WHERE sink_id = $1 AND next_attempt_at <= $2 ORDER BY id LIMIT $3
         FOR UPDATE SKIP LOCKED",
    )
    .bind(sink)
    .bind(now)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    if rows.is_empty() {
        return Ok(Report::default());
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.get("id")).collect();
    let events: Vec<Value> = rows.iter().map(|r| r.get("payload")).collect();
    let sink_row = sqlx::query(
        "SELECT org_id, kind, config, secret_enc, enabled FROM siem_sinks WHERE id = $1",
    )
    .bind(sink)
    .fetch_optional(&mut *tx)
    .await?;
    let outcome: Result<(), String> = match sink_row {
        None => Err("sink was deleted".into()),
        Some(r) if !r.get::<bool, _>("enabled") => Err("sink is disabled".into()),
        Some(r) => match Kind::parse(&r.get::<String, _>("kind")) {
            None => Err("unknown sink kind".into()),
            Some(kind) => {
                let spec = SinkSpec {
                    kind,
                    org_id: r.get("org_id"),
                    config: r.get("config"),
                    secret: decrypt_secret(st, sink, r.get("secret_enc")),
                };
                match sinks::check_egress(
                    kind,
                    &spec.config,
                    st.cfg.allow_insecure_idp,
                    &st.cfg.outbound_allow,
                )
                .await
                {
                    Err(e) => Err(e),
                    Ok(()) => sinks::deliver(&st.http, &spec, &events).await,
                }
            }
        },
    };
    let mut rep = Report::default();
    match outcome {
        Ok(()) => {
            sqlx::query("DELETE FROM siem_outbox WHERE id = ANY($1)")
                .bind(&ids)
                .execute(&mut *tx)
                .await?;
            rep.delivered = ids.len() as u64;
        }
        Err(msg) => {
            let msg: String = rigel_secretscan::redact_text(&msg)
                .chars()
                .take(300)
                .collect();
            for r in &rows {
                let id: i64 = r.get("id");
                let attempts: i32 = r.get::<i32, _>("attempts") + 1;
                if attempts >= MAX_ATTEMPTS {
                    sqlx::query(
                        "INSERT INTO siem_dead_letter (sink_id, org_id, event_id, payload, attempts, last_error)
                         SELECT sink_id, org_id, event_id, payload, $2, $3 FROM siem_outbox WHERE id = $1",
                    )
                    .bind(id)
                    .bind(attempts)
                    .bind(&msg)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query("DELETE FROM siem_outbox WHERE id = $1")
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                    rep.dead += 1;
                } else {
                    let next =
                        now + chrono::Duration::from_std(backoff(attempts)).unwrap_or_default();
                    sqlx::query(
                        "UPDATE siem_outbox SET attempts = $2, next_attempt_at = $3, last_error = $4 WHERE id = $1",
                    )
                    .bind(id)
                    .bind(attempts)
                    .bind(next)
                    .bind(&msg)
                    .execute(&mut *tx)
                    .await?;
                    rep.retried += 1;
                }
            }
            tracing::warn!(%sink, error = %msg, dead = rep.dead, retried = rep.retried, "siem delivery failed");
        }
    }
    tx.commit().await?;
    Ok(rep)
}

/// Move dead-lettered events of `org` (optionally one sink) back to the outbox.
pub async fn requeue_dead(db: &PgPool, org: Uuid, sink: Option<Uuid>) -> Result<u64, AppError> {
    let mut tx = db.begin().await?;
    let n = sqlx::query(
        "WITH moved AS (
            DELETE FROM siem_dead_letter d
            WHERE d.org_id = $1 AND ($2::uuid IS NULL OR d.sink_id = $2)
              AND EXISTS (SELECT 1 FROM siem_sinks s WHERE s.id = d.sink_id AND s.org_id = $1)
            RETURNING sink_id, org_id, event_id, payload)
         INSERT INTO siem_outbox (sink_id, org_id, event_id, payload)
         SELECT sink_id, org_id, event_id, payload FROM moved
         ON CONFLICT (sink_id, event_id) DO NOTHING",
    )
    .bind(org)
    .bind(sink)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(1), Duration::from_secs(5));
        assert_eq!(backoff(2), Duration::from_secs(10));
        assert_eq!(backoff(5), Duration::from_secs(80));
        assert_eq!(backoff(20), Duration::from_secs(3600));
    }

    #[test]
    fn event_ids_are_stable() {
        let c = Uuid::from_u128(9);
        assert_eq!(event_id(c, 4), event_id(c, 4));
        assert_ne!(event_id(c, 4), event_id(c, 5));
    }
}
