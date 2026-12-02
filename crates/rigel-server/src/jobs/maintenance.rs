//! Periodic work: deadlines, lost-runner recovery, due schedules and retention.
//! [`tick`] is idempotent and safe to run concurrently on several server instances.

use std::time::Duration;

use chrono::Utc;
use sqlx::Row;
use uuid::Uuid;

use super::cron::Cron;
use super::queue::{self, NewJob};
use super::{JobTemplate, artifacts};
use crate::app::Shared;
use crate::error::AppError;
use crate::rbac::{Action, Level, OrgRole, allows, workspace_level_of};

/// What one tick did (for tests and logs).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickReport {
    /// Attempts that exceeded their deadline.
    pub timed_out: u64,
    /// Attempts whose runner stopped heartbeating.
    pub lease_expired: u64,
    /// Jobs created by schedules.
    pub scheduled: u64,
    /// Expired artifacts removed.
    pub artifacts_expired: u64,
}

/// Run all maintenance once.
pub async fn tick(st: &Shared) -> Result<TickReport, AppError> {
    let timed_out = sqlx::query(
        "UPDATE jobs SET state = 'timed_out', finished_at = now(), lease_expires_at = NULL,
                error = 'deadline exceeded', error_kind = 'timeout'
         WHERE state IN ('claimed','running') AND deadline_at < now()",
    )
    .execute(&st.db)
    .await?
    .rows_affected();
    let lease_expired = sqlx::query(
        "UPDATE jobs SET
            state = CASE WHEN cancel_requested THEN 'cancelled'
                         WHEN attempt >= max_attempts THEN 'failed' ELSE 'queued' END,
            finished_at = CASE WHEN cancel_requested OR attempt >= max_attempts THEN now() END,
            error = CASE WHEN cancel_requested THEN error ELSE 'runner lost (lease expired)' END,
            error_kind = CASE WHEN cancel_requested THEN error_kind ELSE 'lost' END,
            runner_id = CASE WHEN cancel_requested OR attempt >= max_attempts THEN runner_id END,
            run_after = now() + make_interval(secs =>
                (backoff_secs * power(2, least(attempt - 1, 10)))::double precision),
            lease_expires_at = NULL
         WHERE state IN ('claimed','running') AND lease_expires_at < now()",
    )
    .execute(&st.db)
    .await?
    .rows_affected();
    let scheduled = fire_schedules(st).await?;
    let artifacts_expired = expire_artifacts(st).await?;
    sqlx::query(
        "DELETE FROM runner_registration_tokens WHERE expires_at < now() - interval '7 days'",
    )
    .execute(&st.db)
    .await?;
    Ok(TickReport {
        timed_out,
        lease_expired,
        scheduled,
        artifacts_expired,
    })
}

async fn fire_schedules(st: &Shared) -> Result<u64, AppError> {
    let mut tx = st.db.begin().await?;
    let due = sqlx::query(
        "SELECT id, org_id, workspace_id, cron, template::text AS template, created_by, next_run_at
         FROM job_schedules WHERE enabled AND next_run_at <= now()
         ORDER BY next_run_at LIMIT 50 FOR NO KEY UPDATE SKIP LOCKED",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut fired = 0;
    for r in due {
        let id: Uuid = r.try_get("id")?;
        let org: Uuid = r.try_get("org_id")?;
        let ws: Uuid = r.try_get("workspace_id")?;
        let user: Uuid = r.try_get("created_by")?;
        let planned: chrono::DateTime<Utc> = r.try_get("next_run_at")?;
        let cron = Cron::parse(&r.try_get::<String, _>("cron")?);
        let tpl: Option<JobTemplate> =
            serde_json::from_str(&r.try_get::<String, _>("template")?).ok();
        let allowed = creator_may_run(st, org, ws, user).await?;
        let (Ok(cron), Some(t), true) = (cron, tpl, allowed) else {
            // A schedule whose creator lost access (or whose data is bad) is disabled,
            // never run with stale authority.
            sqlx::query("UPDATE job_schedules SET enabled = false WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            continue;
        };
        let secrets_ok =
            t.secret_refs.is_empty() || creator_may_use_secrets(st, org, ws, user).await?;
        if secrets_ok {
            let res = queue::insert_job(
                &st.db,
                NewJob {
                    org,
                    ws,
                    snapshot: t.snapshot,
                    environment: t.environment,
                    options: serde_json::to_value(&t.options).unwrap_or_default(),
                    secret_refs: t.secret_refs,
                    labels: t.labels,
                    max_attempts: t.max_attempts.unwrap_or(1).clamp(1, 10),
                    backoff_secs: t.backoff_secs.unwrap_or(5).clamp(0, 3600),
                    deadline_secs: t.deadline_secs.unwrap_or(900).clamp(1, 86_400),
                    idempotency_key: Some(format!("sched:{id}:{}", planned.timestamp())),
                    created_by: Some(user),
                    schedule_id: Some(id),
                },
            )
            .await;
            match res {
                Ok((_, true)) => fired += 1,
                Ok(_) => {}
                Err(e) => tracing::warn!(schedule = %id, error = ?e, "scheduled job not created"),
            }
        }
        let next = cron.next_after(Utc::now());
        sqlx::query(
            "UPDATE job_schedules SET last_run_at = now(),
                    next_run_at = coalesce($2, now() + interval '100 years'), enabled = ($2 IS NOT NULL)
             WHERE id = $1",
        )
        .bind(id)
        .bind(next)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(fired)
}

async fn creator_may_run(st: &Shared, org: Uuid, ws: Uuid, user: Uuid) -> Result<bool, AppError> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT m.role FROM org_members m JOIN users u ON u.id = m.user_id
         WHERE m.org_id = $1 AND m.user_id = $2 AND NOT u.disabled",
    )
    .bind(org)
    .bind(user)
    .fetch_optional(&st.db)
    .await?;
    let Some(role) = role.as_deref().and_then(OrgRole::parse) else {
        return Ok(false);
    };
    if !allows(role, Action::CollectionRun) || !allows(role, Action::RunnerUse) {
        return Ok(false);
    }
    Ok(workspace_level_of(st, role, ws, user).await? >= Level::Write)
}

async fn creator_may_use_secrets(
    st: &Shared,
    org: Uuid,
    ws: Uuid,
    user: Uuid,
) -> Result<bool, AppError> {
    let role: Option<String> =
        sqlx::query_scalar("SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2")
            .bind(org)
            .bind(user)
            .fetch_optional(&st.db)
            .await?;
    let Some(role) = role.as_deref().and_then(OrgRole::parse) else {
        return Ok(false);
    };
    Ok(allows(role, Action::SecretUse)
        && workspace_level_of(st, role, ws, user).await? >= Level::Write)
}

async fn expire_artifacts(st: &Shared) -> Result<u64, AppError> {
    let rows = sqlx::query(
        "DELETE FROM job_artifacts WHERE expires_at < now()
         RETURNING id, org_id, job_id, data IS NULL AS on_fs",
    )
    .fetch_all(&st.db)
    .await?;
    if let Some(dir) = artifacts::configured_dir() {
        for r in &rows {
            if r.try_get::<bool, _>("on_fs")? {
                let p = artifacts::path_for(
                    &dir,
                    r.try_get("org_id")?,
                    r.try_get("job_id")?,
                    r.try_get("id")?,
                );
                let _ = tokio::fs::remove_file(p).await;
            }
        }
    }
    Ok(rows.len() as u64)
}

/// Spawn the background loop (every 10 seconds) for a running server.
pub fn spawn(st: Shared) {
    tokio::spawn(async move {
        let mut t = tokio::time::interval(Duration::from_secs(10));
        loop {
            t.tick().await;
            if let Err(e) = tick(&st).await {
                tracing::warn!(error = ?e, "job maintenance failed");
            }
        }
    });
}
