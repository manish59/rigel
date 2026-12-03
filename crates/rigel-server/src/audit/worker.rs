//! Background work: SIEM delivery, dropped-record accounting and the daily retention purge.

use std::time::Duration;

use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::throttle::AuditGuard;
use super::{NewEvent, PLATFORM_CHAIN, catalog, outbox, retention};
use crate::app::Shared;
use crate::error::AppError;

/// Write `audit.records_dropped` for `chain` if the guard dropped records for it.
pub async fn flush_chain_drops(
    db: &PgPool,
    guard: &AuditGuard,
    chain: Uuid,
) -> Result<(), AppError> {
    let n = guard.take_drops(chain);
    if n > 0 {
        write_drop_event(db, chain, n).await?;
    }
    Ok(())
}

async fn write_drop_event(db: &PgPool, chain: Uuid, n: u64) -> Result<(), AppError> {
    super::append(
        db,
        NewEvent {
            chain_id: chain,
            actor: "system:audit".into(),
            action: "audit.records_dropped".into(),
            method: "SYSTEM".into(),
            path: "audit".into(),
            status: 429,
            ip: "-".into(),
            detail: json!({ "dropped": n, "reason": "failure-record throttle" }).to_string(),
            event: "audit.records_dropped".into(),
            category: catalog::Category::Audit.as_str().into(),
            outcome: "denied".into(),
            target: "audit".into(),
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}

/// Write the dropped-record counters of every chain (also covers chains beyond the table bound,
/// which are attributed to the platform chain).
pub async fn flush_all_drops(st: &Shared) -> Result<(), AppError> {
    for (chain, n) in st.audit_guard.take_all() {
        write_drop_event(
            &st.db,
            if chain.is_nil() {
                PLATFORM_CHAIN
            } else {
                chain
            },
            n,
        )
        .await?;
    }
    Ok(())
}

/// Start the background loop (delivery every few seconds, purge once a day).
pub fn spawn(st: Shared) {
    tokio::spawn(async move {
        let mut last_purge: Option<std::time::Instant> = None;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if let Err(e) = outbox::deliver_due(&st, chrono::Utc::now()).await {
                tracing::error!(error = ?e, "siem delivery pass failed");
            }
            if let Err(e) = flush_all_drops(&st).await {
                tracing::error!(error = ?e, "flushing dropped-record counters failed");
            }
            if last_purge.is_none_or(|t| t.elapsed() >= Duration::from_secs(24 * 3600)) {
                last_purge = Some(std::time::Instant::now());
                if let Err(e) = retention::run_all(&st, chrono::Utc::now()).await {
                    tracing::error!(error = ?e, "retention run failed");
                }
            }
        }
    });
}
