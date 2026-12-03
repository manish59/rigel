//! Per-org retention for audit records, run history and artifacts, with legal hold.
//!
//! * A legal hold blocks every deletion for the org (audit, runs, artifacts).
//! * Audit purges delete only a prefix of the chain, keep the newest record, and store an
//!   anchor (`audit_anchors`) so the remaining chain still verifies end to end.
//! * With `export_before_purge` the records about to be deleted are first queued to the
//!   org's SIEM sinks in the same transaction; with no enabled sink the purge is skipped.
//! * Run history and artifacts belong to other lanes: they register a [`RetentionTarget`].

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{NewEvent, outbox};
use crate::app::Shared;
use crate::error::AppError;

/// Records deleted per purge transaction.
const AUDIT_BATCH: i64 = 5000;

/// An org's retention settings. `None` days = keep forever.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct Policy {
    /// Keep audit records this many days (at least 30).
    pub audit_days: Option<i32>,
    /// Keep run history this many days.
    pub run_days: Option<i32>,
    /// Keep artifacts this many days.
    pub artifact_days: Option<i32>,
    /// Queue records to the SIEM sinks before deleting them.
    pub export_before_purge: bool,
    /// While true nothing is deleted.
    pub legal_hold: bool,
    /// Why the hold was placed.
    pub hold_reason: String,
}

/// Read an org's policy (defaults when none is stored).
pub async fn get(db: &PgPool, org: Uuid) -> Result<Policy, AppError> {
    let row = sqlx::query(
        "SELECT audit_days, run_days, artifact_days, export_before_purge, legal_hold, hold_reason
         FROM org_retention WHERE org_id = $1",
    )
    .bind(org)
    .fetch_optional(db)
    .await?;
    Ok(match row {
        None => Policy::default(),
        Some(r) => Policy {
            audit_days: r.get("audit_days"),
            run_days: r.get("run_days"),
            artifact_days: r.get("artifact_days"),
            export_before_purge: r.get("export_before_purge"),
            legal_hold: r.get("legal_hold"),
            hold_reason: r.get("hold_reason"),
        },
    })
}

/// Validate retention periods.
pub fn validate(p: &Policy) -> Result<(), String> {
    if p.audit_days.is_some_and(|d| !(30..=36_500).contains(&d)) {
        return Err("audit_days must be 30 to 36500".into());
    }
    for (n, d) in [("run_days", p.run_days), ("artifact_days", p.artifact_days)] {
        if d.is_some_and(|d| !(1..=36_500).contains(&d)) {
            return Err(format!("{n} must be 1 to 36500"));
        }
    }
    Ok(())
}

/// Which retention period applies to a registered target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// `run_days`.
    Runs,
    /// `artifact_days`.
    Artifacts,
}

/// Context handed to a target.
pub struct PurgeCtx<'a> {
    /// Database pool.
    pub db: &'a PgPool,
    /// Org being purged.
    pub org: Uuid,
    /// Delete everything older than this.
    pub cutoff: DateTime<Utc>,
    /// The org asked for export-before-purge; targets that cannot export must refuse (error).
    pub export_first: bool,
}

/// Future returned by a target.
pub type PurgeFuture<'a> = Pin<Box<dyn Future<Output = Result<u64, AppError>> + Send + 'a>>;

/// Run history, artifacts and similar data owned by other lanes implement this.
/// Implementations must delete only rows of `ctx.org` older than `ctx.cutoff`.
pub trait RetentionTarget: Send + Sync {
    /// Stable name used in reports and audit detail.
    fn name(&self) -> &'static str;
    /// Delete expired rows; returns how many.
    fn purge<'a>(&'a self, ctx: &'a PurgeCtx<'a>) -> PurgeFuture<'a>;
}

type Registry = Vec<(Which, Arc<dyn RetentionTarget>)>;
static TARGETS: Mutex<Registry> = Mutex::new(Vec::new());

/// Register a target (call once at start-up; the same name replaces the earlier one).
pub fn register_target(which: Which, target: Arc<dyn RetentionTarget>) {
    if let Ok(mut t) = TARGETS.lock() {
        t.retain(|(_, x)| x.name() != target.name());
        t.push((which, target));
    }
}

/// Result of purging one org.
#[derive(Debug, Default, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct PurgeReport {
    /// Audit records deleted.
    pub audit_deleted: u64,
    /// Rows deleted per registered target.
    pub targets: Vec<(String, u64)>,
    /// Set when nothing was deleted because of a hold or a missing export sink.
    pub skipped: Option<String>,
}

fn chain_lock_key(chain: Uuid) -> String {
    chain.to_string()
}

/// Delete audit records older than `cutoff` (never the newest one), anchoring the chain.
async fn purge_audit(
    db: &PgPool,
    org: Uuid,
    cutoff: DateTime<Utc>,
    export_first: bool,
) -> Result<u64, AppError> {
    let mut total = 0u64;
    loop {
        let mut tx = db.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 7264001))")
            .bind(chain_lock_key(org))
            .execute(&mut *tx)
            .await?;
        // Highest purgeable seq in this batch: older than the cutoff, not the head.
        let cut: Option<i64> = sqlx::query_scalar(
            "SELECT max(seq) FROM (
                SELECT seq FROM audit_log
                WHERE chain_id = $1 AND ts_micros < $2
                  AND seq < (SELECT max(seq) FROM audit_log WHERE chain_id = $1)
                ORDER BY seq LIMIT $3) t",
        )
        .bind(org)
        .bind(cutoff.timestamp_micros())
        .bind(AUDIT_BATCH)
        .fetch_one(&mut *tx)
        .await?;
        let Some(cut) = cut else { break };
        if export_first {
            // Durable copy in the outbox of every enabled sink, committed with the delete.
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {} FROM audit_log WHERE chain_id = $1 AND seq <= $2 ORDER BY seq",
                super::COLS
            )))
            .bind(org)
            .bind(cut)
            .fetch_all(&mut *tx)
            .await?;
            for r in &rows {
                let rec = super::row_to_record(r)?;
                outbox::enqueue(&mut tx, &rec).await?;
            }
        }
        let last_hash: Vec<u8> =
            sqlx::query_scalar("SELECT hash FROM audit_log WHERE chain_id = $1 AND seq = $2")
                .bind(org)
                .bind(cut)
                .fetch_one(&mut *tx)
                .await?;
        sqlx::query("SELECT set_config('rigel.audit_purge', 'on', true)")
            .execute(&mut *tx)
            .await?;
        let n = sqlx::query("DELETE FROM audit_log WHERE chain_id = $1 AND seq <= $2")
            .bind(org)
            .bind(cut)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        sqlx::query(
            "INSERT INTO audit_anchors (chain_id, seq, hash, purged_count) VALUES ($1,$2,$3,$4)
             ON CONFLICT (chain_id) DO UPDATE SET seq = EXCLUDED.seq, hash = EXCLUDED.hash,
               purged_count = audit_anchors.purged_count + EXCLUDED.purged_count, updated_at = now()",
        )
        .bind(org)
        .bind(cut)
        .bind(last_hash)
        .bind(n as i64)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        total += n;
        if n < AUDIT_BATCH as u64 {
            break;
        }
    }
    Ok(total)
}

async fn has_enabled_sink(db: &PgPool, org: Uuid) -> Result<bool, AppError> {
    Ok(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM siem_sinks WHERE org_id = $1 AND enabled)",
        )
        .bind(org)
        .fetch_one(db)
        .await?,
    )
}

fn system_event(org: Uuid, event: &str, detail: serde_json::Value, status: i32) -> NewEvent {
    NewEvent {
        chain_id: org,
        actor: "system:retention".into(),
        action: event.into(),
        method: "SYSTEM".into(),
        path: "retention".into(),
        status,
        ip: "-".into(),
        detail: super::sanitize::detail(detail).to_string(),
        event: event.into(),
        category: super::catalog::Category::Policy.as_str().into(),
        outcome: if status < 400 { "success" } else { "denied" }.into(),
        target: "retention".into(),
        ..Default::default()
    }
}

/// Apply an org's retention policy as of `now`. Every effective purge, and every purge blocked
/// by a legal hold, is itself written to the org's audit chain.
pub async fn purge_org(
    st: &Shared,
    org: Uuid,
    now: DateTime<Utc>,
) -> Result<PurgeReport, AppError> {
    let p = get(&st.db, org).await?;
    let mut rep = PurgeReport::default();
    let wants = p.audit_days.is_some() || p.run_days.is_some() || p.artifact_days.is_some();
    if !wants {
        return Ok(rep);
    }
    if p.legal_hold {
        rep.skipped = Some("legal hold".into());
        super::append(
            &st.db,
            system_event(
                org,
                "retention.purge.blocked",
                serde_json::json!({ "reason": "legal_hold", "hold_reason": p.hold_reason }),
                403,
            ),
        )
        .await?;
        return Ok(rep);
    }
    let export_ok = !p.export_before_purge || has_enabled_sink(&st.db, org).await?;
    if !export_ok {
        rep.skipped = Some("export_before_purge needs an enabled SIEM sink".into());
    }
    if export_ok && let Some(days) = p.audit_days {
        let cutoff = now - chrono::Duration::days(i64::from(days));
        rep.audit_deleted = purge_audit(&st.db, org, cutoff, p.export_before_purge).await?;
    }
    let targets: Registry = TARGETS.lock().map(|t| t.clone()).unwrap_or_default();
    for (which, t) in targets {
        let days = match which {
            Which::Runs => p.run_days,
            Which::Artifacts => p.artifact_days,
        };
        let Some(days) = days else { continue };
        if !export_ok {
            continue;
        }
        let ctx = PurgeCtx {
            db: &st.db,
            org,
            cutoff: now - chrono::Duration::days(i64::from(days)),
            export_first: p.export_before_purge,
        };
        let n = t.purge(&ctx).await?;
        rep.targets.push((t.name().to_string(), n));
    }
    let any = rep.audit_deleted > 0 || rep.targets.iter().any(|(_, n)| *n > 0);
    if any {
        super::append(
            &st.db,
            system_event(
                org,
                "retention.purge",
                serde_json::json!({
                    "audit_deleted": rep.audit_deleted,
                    "targets": rep.targets.iter().map(|(k, v)| (k.clone(), *v)).collect::<std::collections::BTreeMap<_, _>>(),
                    "export_before_purge": p.export_before_purge,
                }),
                200,
            ),
        )
        .await?;
    }
    Ok(rep)
}

/// The daily job: purge every org that has a retention period configured.
pub async fn run_all(st: &Shared, now: DateTime<Utc>) -> Result<u64, AppError> {
    let orgs: Vec<Uuid> = sqlx::query_scalar(
        "SELECT org_id FROM org_retention
         WHERE audit_days IS NOT NULL OR run_days IS NOT NULL OR artifact_days IS NOT NULL",
    )
    .fetch_all(&st.db)
    .await?;
    let mut n = 0;
    for org in orgs {
        match purge_org(st, org, now).await {
            Ok(r) => n += r.audit_deleted + r.targets.iter().map(|t| t.1).sum::<u64>(),
            Err(e) => tracing::error!(%org, error = ?e, "retention purge failed"),
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_are_validated() {
        let ok = Policy {
            audit_days: Some(365),
            run_days: Some(30),
            ..Policy::default()
        };
        assert!(validate(&ok).is_ok());
        assert!(
            validate(&Policy {
                audit_days: Some(7),
                ..ok.clone()
            })
            .is_err()
        );
        assert!(
            validate(&Policy {
                run_days: Some(0),
                ..ok.clone()
            })
            .is_err()
        );
        assert!(validate(&Policy::default()).is_ok());
    }
}
