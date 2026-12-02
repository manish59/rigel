//! The job queue: submit, claim (`SKIP LOCKED`), finish with retry/backoff, cancel.

use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::LEASE_SECS;
use super::runner_auth::RunnerCtx;
use crate::app::Shared;
use crate::error::AppError;

/// A job to enqueue.
pub struct NewJob {
    /// Owning org.
    pub org: Uuid,
    /// Workspace the snapshot belongs to.
    pub ws: Uuid,
    /// Snapshot hash.
    pub snapshot: String,
    /// Environment name.
    pub environment: Option<String>,
    /// Validated options.
    pub options: Value,
    /// Secret names to deliver at claim time.
    pub secret_refs: Vec<String>,
    /// Required runner labels.
    pub labels: Vec<String>,
    /// Attempts including the first.
    pub max_attempts: i32,
    /// Base backoff seconds.
    pub backoff_secs: i32,
    /// Per-attempt deadline seconds.
    pub deadline_secs: i32,
    /// Idempotency key.
    pub idempotency_key: Option<String>,
    /// Submitting user.
    pub created_by: Option<Uuid>,
    /// Originating schedule.
    pub schedule_id: Option<Uuid>,
}

/// Enqueue a job. With an idempotency key already used in the org, returns the existing
/// job id and `false`.
pub async fn insert_job(db: &PgPool, j: NewJob) -> Result<(Uuid, bool), AppError> {
    let id = Uuid::new_v4();
    let inserted = sqlx::query(
        "INSERT INTO jobs (id, org_id, workspace_id, snapshot_hash, environment, options, secret_refs,
                           labels, max_attempts, backoff_secs, deadline_secs, idempotency_key,
                           created_by, schedule_id)
         VALUES ($1,$2,$3,$4,$5,$6::text::jsonb,$7,$8,$9,$10,$11,$12,$13,$14)
         ON CONFLICT (org_id, idempotency_key) WHERE idempotency_key IS NOT NULL DO NOTHING
         RETURNING id",
    )
    .bind(id)
    .bind(j.org)
    .bind(j.ws)
    .bind(&j.snapshot)
    .bind(&j.environment)
    .bind(j.options.to_string())
    .bind(&j.secret_refs)
    .bind(&j.labels)
    .bind(j.max_attempts)
    .bind(j.backoff_secs)
    .bind(j.deadline_secs)
    .bind(&j.idempotency_key)
    .bind(j.created_by)
    .bind(j.schedule_id)
    .fetch_optional(db)
    .await?;
    if inserted.is_some() {
        return Ok((id, true));
    }
    let existing: Uuid = sqlx::query_scalar(
        "SELECT id FROM jobs WHERE org_id = $1 AND idempotency_key = $2 AND workspace_id = $3",
    )
    .bind(j.org)
    .bind(&j.idempotency_key)
    .bind(j.ws)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| AppError::Conflict("idempotency key belongs to another workspace".into()))?;
    Ok((existing, false))
}

/// A job handed to a runner.
pub struct Claimed {
    /// Job id.
    pub id: Uuid,
    /// Workspace.
    pub ws: Uuid,
    /// Attempt number (fences stale runners).
    pub attempt: i32,
    /// Snapshot hash.
    pub snapshot: String,
    /// Environment name.
    pub environment: Option<String>,
    /// Options.
    pub options: Value,
    /// Secret names to resolve.
    pub secret_refs: Vec<String>,
    /// Labels the job required.
    pub labels: Vec<String>,
    /// Seconds until this attempt's deadline.
    pub deadline_secs: i64,
}

/// Claim the oldest runnable job for `runner`: same org, labels covered by the runner's,
/// run_after reached, and the org's concurrency limit not exhausted.
pub async fn claim(st: &Shared, runner: &RunnerCtx) -> Result<Option<Claimed>, AppError> {
    let mut tx = st.db.begin().await?;
    // Serialise claims per org so the concurrency check cannot be raced.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 7264002))")
        .bind(runner.org_id.to_string())
        .execute(&mut *tx)
        .await?;
    let max: i32 =
        sqlx::query_scalar("SELECT max_concurrent FROM org_job_settings WHERE org_id = $1")
            .bind(runner.org_id)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(10);
    if max > 0 {
        let active: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM jobs WHERE org_id = $1 AND state IN ('claimed','running')",
        )
        .bind(runner.org_id)
        .fetch_one(&mut *tx)
        .await?;
        if active >= i64::from(max) {
            return Ok(None);
        }
    }
    let Some(id) = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM jobs
         WHERE org_id = $1 AND state = 'queued' AND run_after <= now()
           AND NOT cancel_requested AND labels <@ $2
         ORDER BY created_at LIMIT 1
         FOR UPDATE SKIP LOCKED",
    )
    .bind(runner.org_id)
    .bind(&runner.labels)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    let r = sqlx::query(
        "UPDATE jobs SET state = 'claimed', runner_id = $2, attempt = attempt + 1,
                claimed_at = now(), started_at = NULL, finished_at = NULL,
                lease_expires_at = now() + make_interval(secs => $3::double precision),
                deadline_at = now() + make_interval(secs => deadline_secs::double precision)
         WHERE id = $1 AND org_id = $4
         RETURNING id, workspace_id, attempt, snapshot_hash, environment, options::text AS options, secret_refs,
                   labels, deadline_secs",
    )
    .bind(id)
    .bind(runner.id)
    .bind(LEASE_SECS as f64)
    .bind(runner.org_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(Claimed {
        id: r.try_get("id")?,
        ws: r.try_get("workspace_id")?,
        attempt: r.try_get("attempt")?,
        snapshot: r.try_get("snapshot_hash")?,
        environment: r.try_get("environment")?,
        options: serde_json::from_str(&r.try_get::<String, _>("options")?).unwrap_or(Value::Null),
        secret_refs: r.try_get("secret_refs")?,
        labels: r.try_get("labels")?,
        deadline_secs: i64::from(r.try_get::<i32, _>("deadline_secs")?),
    }))
}

/// How a runner says an attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Everything passed.
    Succeeded,
    /// The run completed with failing tests or requests.
    Failed,
    /// The attempt could not run (infrastructure, policy, bad snapshot).
    Error,
    /// The runner stopped because it was told to.
    Cancelled,
}

impl Outcome {
    /// Parse the wire value.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "succeeded" => Outcome::Succeeded,
            "failed" => Outcome::Failed,
            "error" => Outcome::Error,
            "cancelled" => Outcome::Cancelled,
            _ => return None,
        })
    }
}

/// What happened to the job after a completion report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finished {
    /// The job reached this terminal state.
    Final(String),
    /// The job went back to the queue for another attempt.
    Requeued,
}

/// Record the end of an attempt, fenced on runner and attempt number. `None` means the
/// runner no longer owns the job (cancelled, timed out, requeued after a lost lease, ...).
#[allow(clippy::too_many_arguments)]
pub async fn finish(
    db: &PgPool,
    org: Uuid,
    job: Uuid,
    runner: Uuid,
    attempt: i32,
    outcome: Outcome,
    error: Option<&str>,
    error_kind: Option<&str>,
    summary: Option<&Value>,
) -> Result<Option<Finished>, AppError> {
    let mut tx = db.begin().await?;
    let Some(r) = sqlx::query(
        "SELECT attempt, max_attempts, cancel_requested, options::text AS options,
                coalesce(deadline_at < now(), false) AS past_deadline
         FROM jobs
         WHERE id = $1 AND org_id = $2 AND runner_id = $3 AND attempt = $4
           AND state IN ('claimed','running')
         FOR UPDATE",
    )
    .bind(job)
    .bind(org)
    .bind(runner)
    .bind(attempt)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    let max: i32 = r.try_get("max_attempts")?;
    let cancel: bool = r.try_get("cancel_requested")?;
    let past: bool = r.try_get("past_deadline")?;
    let retry_failed = serde_json::from_str::<Value>(&r.try_get::<String, _>("options")?)
        .unwrap_or(Value::Null)
        .get("retry_failed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let can_retry = attempt < max;
    let (state, requeue) = if cancel {
        ("cancelled", false)
    } else if past {
        ("timed_out", false)
    } else {
        match outcome {
            Outcome::Succeeded => ("succeeded", false),
            Outcome::Failed if retry_failed && can_retry => ("queued", true),
            Outcome::Error if can_retry => ("queued", true),
            _ => ("failed", false),
        }
    };
    let error = error.map(|e| e.chars().take(2000).collect::<String>());
    sqlx::query(
        "UPDATE jobs SET state = $2,
                finished_at = CASE WHEN $3 THEN NULL ELSE now() END,
                runner_id = CASE WHEN $3 THEN NULL ELSE runner_id END,
                lease_expires_at = NULL,
                run_after = CASE WHEN $3
                    THEN now() + make_interval(secs => (backoff_secs * power(2, least(attempt - 1, 10)))::double precision)
                    ELSE run_after END,
                error = $4, error_kind = $5, summary = $6::text::jsonb
         WHERE id = $1",
    )
    .bind(job)
    .bind(state)
    .bind(requeue)
    .bind(&error)
    .bind(error_kind)
    .bind(summary.map(ToString::to_string))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(if requeue {
        Finished::Requeued
    } else {
        Finished::Final(state.to_string())
    }))
}

/// Cancel a job: queued jobs stop at once; claimed or running ones are flagged and the
/// runner learns on its next heartbeat or progress call. Returns the resulting state, or
/// `None` when the job does not exist in `(org, ws)`.
pub async fn cancel(
    db: &PgPool,
    org: Uuid,
    ws: Uuid,
    job: Uuid,
) -> Result<Option<String>, AppError> {
    let row = sqlx::query(
        "UPDATE jobs SET
            state = CASE WHEN state = 'queued' THEN 'cancelled' ELSE state END,
            finished_at = CASE WHEN state = 'queued' THEN now() ELSE finished_at END,
            cancel_requested = true
         WHERE id = $1 AND org_id = $2 AND workspace_id = $3
           AND state IN ('queued','claimed','running')
         RETURNING state",
    )
    .bind(job)
    .bind(org)
    .bind(ws)
    .fetch_optional(db)
    .await?;
    if let Some(r) = row {
        return Ok(Some(r.try_get("state")?));
    }
    // Already finished: report its state (idempotent), or hide a foreign id.
    Ok(sqlx::query_scalar(
        "SELECT state FROM jobs WHERE id = $1 AND org_id = $2 AND workspace_id = $3",
    )
    .bind(job)
    .bind(org)
    .bind(ws)
    .fetch_optional(db)
    .await?)
}

/// Put every unfinished job of a runner back in the queue (runner revoked).
pub async fn requeue_runner_jobs(db: &PgPool, runner: Uuid) -> Result<u64, AppError> {
    let r = sqlx::query(
        "UPDATE jobs SET
            state = CASE WHEN cancel_requested THEN 'cancelled'
                         WHEN attempt >= max_attempts THEN 'failed' ELSE 'queued' END,
            finished_at = CASE WHEN cancel_requested OR attempt >= max_attempts THEN now() END,
            error = CASE WHEN cancel_requested THEN error ELSE 'runner revoked' END,
            error_kind = CASE WHEN cancel_requested THEN error_kind ELSE 'lost' END,
            runner_id = CASE WHEN cancel_requested OR attempt >= max_attempts THEN runner_id END,
            lease_expires_at = NULL, run_after = now()
         WHERE runner_id = $1 AND state IN ('claimed','running')",
    )
    .bind(runner)
    .execute(db)
    .await?;
    Ok(r.rows_affected())
}
