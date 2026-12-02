//! Endpoints used by runners. The org is always the runner's own; a runner can only see
//! jobs it holds a claim on, and every report is fenced on the attempt number.

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::api::{labels_ok, load_settings};
use super::artifacts::{self, KINDS, MAX_ARTIFACT_BYTES, MAX_ARTIFACTS};
use super::queue::{self, Finished, Outcome};
use super::runner_auth::{
    RUNNER_TOKEN_PREFIX, RunnerCtx, audit_runner, registration_authorize, runner_authorize,
};
use super::secrets::{self, Scrubber};
use super::{LEASE_SECS, MAX_LOG_LINE_CHARS, MAX_LOG_LINES, maintenance};
use crate::app::Shared;
use crate::crypto;
use crate::error::{ApiResult, AppError};

// -------------------------------------------------------------------------------- register

/// Registration request.
#[derive(Debug, Deserialize)]
pub struct RegisterReq {
    /// One-time registration token (`rgt_...`).
    pub token: String,
    /// Runner name.
    pub name: String,
    /// Labels to carry; must be a subset of the token's labels when the token has any.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Runner software version.
    #[serde(default)]
    pub version: String,
}

/// Registration result. The runner token is shown once.
#[derive(Debug, Serialize)]
pub struct RegisterOut {
    /// Runner id.
    pub runner_id: Uuid,
    /// Org the runner belongs to.
    pub org_id: Uuid,
    /// Bearer token for all later calls (`rgr_...`).
    pub runner_token: String,
    /// Labels granted.
    pub labels: Vec<String>,
}

/// Exchange a registration token for a runner identity.
pub async fn register(
    State(st): State<Shared>,
    Json(req): Json<RegisterReq>,
) -> ApiResult<(StatusCode, Json<RegisterOut>)> {
    let name = req.name.trim().to_string();
    if name.is_empty() || name.len() > 100 || name.chars().any(char::is_control) {
        return Err(AppError::bad("name must be 1 to 100 characters"));
    }
    labels_ok(&req.labels)?;
    let reg = registration_authorize(&st, &req.token).await?;
    // The token's labels are what the org admin approved: a runner cannot grant itself more.
    let labels = if reg.labels.is_empty() {
        req.labels
    } else if req.labels.iter().all(|l| reg.labels.contains(l)) {
        if req.labels.is_empty() {
            reg.labels
        } else {
            req.labels
        }
    } else {
        // The token is already spent; the admin must issue another.
        return Err(AppError::forbidden(
            "requested labels exceed the registration token's labels",
        ));
    };
    let id = Uuid::new_v4();
    let token = format!("{RUNNER_TOKEN_PREFIX}{}", crypto::random_token(32));
    sqlx::query(
        "INSERT INTO runners (id, org_id, name, labels, token_hash, version) VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(id)
    .bind(reg.org_id)
    .bind(&name)
    .bind(&labels)
    .bind(crypto::sha256(&token))
    .bind(req.version.chars().take(50).collect::<String>())
    .execute(&st.db)
    .await?;
    audit_runner(
        &st,
        reg.org_id,
        &format!("runner:{name}"),
        "runner.register",
        "/api/v1/runner/register",
        json!({"runner_id": id, "labels": labels}),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(RegisterOut {
            runner_id: id,
            org_id: reg.org_id,
            runner_token: token,
            labels,
        }),
    ))
}

// ------------------------------------------------------------------------------ heartbeat

/// Heartbeat request.
#[derive(Debug, Deserialize)]
pub struct HeartbeatReq {
    /// Jobs the runner is working on.
    #[serde(default)]
    pub jobs: Vec<Uuid>,
    /// Runner software version.
    #[serde(default)]
    pub version: Option<String>,
}

/// Heartbeat answer.
#[derive(Debug, Serialize)]
pub struct HeartbeatOut {
    /// The runner's status (`active`, `draining`, `disabled`).
    pub status: String,
    /// Reported jobs the runner must stop: cancelled, timed out, or no longer its own.
    pub stop: Vec<Uuid>,
    /// Seconds a claim stays valid without news.
    pub lease_secs: i64,
}

/// Record liveness, extend leases of the runner's own jobs and learn which to stop.
pub async fn heartbeat(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<HeartbeatReq>,
) -> ApiResult<Json<HeartbeatOut>> {
    let runner = runner_authorize(&st, &headers).await?;
    sqlx::query(
        "UPDATE runners SET last_heartbeat_at = now(), version = coalesce($2, version) WHERE id = $1",
    )
    .bind(runner.id)
    .bind(req.version.as_ref().map(|v| v.chars().take(50).collect::<String>()))
    .execute(&st.db)
    .await?;
    let jobs: Vec<Uuid> = req.jobs.into_iter().take(100).collect();
    let live: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE jobs SET lease_expires_at = now() + make_interval(secs => $3::double precision)
         WHERE runner_id = $1 AND org_id = $2 AND id = ANY($4) AND state IN ('claimed','running')
           AND NOT cancel_requested AND (deadline_at IS NULL OR deadline_at > now())
         RETURNING id",
    )
    .bind(runner.id)
    .bind(runner.org_id)
    .bind(LEASE_SECS as f64)
    .bind(&jobs)
    .fetch_all(&st.db)
    .await?;
    let stop = jobs.into_iter().filter(|j| !live.contains(j)).collect();
    Ok(Json(HeartbeatOut {
        status: runner.status,
        stop,
        lease_secs: LEASE_SECS,
    }))
}

// ------------------------------------------------------------------------------- claim

/// Claim request.
#[derive(Debug, Deserialize, Default)]
pub struct ClaimReq {
    /// Long-poll up to this many seconds (at most 25).
    #[serde(default)]
    pub wait_secs: u64,
}

/// A job as given to the runner. `secrets` exists only in this response.
#[derive(Serialize)]
pub struct ClaimedJob {
    /// Job id.
    pub id: Uuid,
    /// Attempt number; echo it in every report.
    pub attempt: i32,
    /// Snapshot hash (fetch the bundle from `/runner/jobs/{id}/snapshot`).
    pub snapshot: String,
    /// Environment name.
    pub environment: Option<String>,
    /// Run options.
    pub options: Value,
    /// Secret values by name, resolved now for this job only.
    pub secrets: std::collections::BTreeMap<String, String>,
    /// Seconds the attempt may run.
    pub deadline_secs: i64,
    /// Whether the workspace is trusted for scripts on runners.
    pub trusted: bool,
    /// Label used as the policy location `runner:<label>`.
    pub location_label: String,
    /// Org policy (TOML) to merge with the runner's own.
    pub policy_toml: String,
}

// Secrets must never reach logs through a derived Debug.
impl std::fmt::Debug for ClaimedJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaimedJob")
            .field("id", &self.id)
            .field(
                "secrets",
                &format_args!("<{} redacted>", self.secrets.len()),
            )
            .finish_non_exhaustive()
    }
}

/// Claim answer.
#[derive(Debug, Serialize)]
pub struct ClaimOut {
    /// The claimed job, if any.
    pub job: Option<ClaimedJob>,
    /// Runner status; a non-`active` runner receives no jobs.
    pub status: String,
}

async fn current_status(st: &Shared, id: Uuid) -> Result<Option<String>, AppError> {
    Ok(
        sqlx::query_scalar("SELECT status FROM runners WHERE id = $1 AND status <> 'revoked'")
            .bind(id)
            .fetch_optional(&st.db)
            .await?,
    )
}

/// Claim the next matching job, waiting up to `wait_secs` for one.
pub async fn claim(
    State(st): State<Shared>,
    headers: HeaderMap,
    body: Option<Json<ClaimReq>>,
) -> ApiResult<Json<ClaimOut>> {
    let mut runner = runner_authorize(&st, &headers).await?;
    let wait = body.map_or(0, |b| b.0.wait_secs).min(25);
    sqlx::query("UPDATE runners SET last_heartbeat_at = now() WHERE id = $1")
        .bind(runner.id)
        .execute(&st.db)
        .await?;
    // Housekeeping rides on polling so a deployment without the background task still
    // recovers lost runners and fires schedules.
    if let Err(e) = maintenance::tick(&st).await {
        tracing::warn!(error = ?e, "maintenance during claim failed");
    }
    let until = Instant::now() + Duration::from_secs(wait);
    loop {
        match current_status(&st, runner.id).await? {
            Some(s) => runner.status = s,
            None => return Err(AppError::Unauthorized),
        }
        if runner.status != "active" {
            return Ok(Json(ClaimOut {
                job: None,
                status: runner.status,
            }));
        }
        if let Some(c) = queue::claim(&st, &runner).await? {
            return finish_claim(&st, &runner, c).await.map(Json);
        }
        let now = Instant::now();
        if now >= until {
            return Ok(Json(ClaimOut {
                job: None,
                status: runner.status,
            }));
        }
        tokio::time::sleep((until - now).min(Duration::from_millis(400))).await;
    }
}

async fn finish_claim(
    st: &Shared,
    runner: &RunnerCtx,
    c: queue::Claimed,
) -> Result<ClaimOut, AppError> {
    let secrets = match secrets::resolve(st, runner.org_id, c.ws, &c.secret_refs).await {
        Ok(s) => s,
        Err(msg) => {
            // Not retryable: the job fails without ever reaching the runner.
            let _ = queue::finish(
                &st.db,
                runner.org_id,
                c.id,
                runner.id,
                c.attempt,
                Outcome::Cancelled,
                Some(&msg),
                Some("secret"),
                None,
            )
            .await;
            return Ok(ClaimOut {
                job: None,
                status: runner.status.clone(),
            });
        }
    };
    let trusted: bool = sqlx::query_scalar(
        "SELECT coalesce((SELECT trusted FROM workspace_runner_settings WHERE workspace_id = $1), false)",
    )
    .bind(c.ws)
    .fetch_one(&st.db)
    .await?;
    let policy_toml = load_settings(st, runner.org_id).await?.policy_toml;
    let location_label = c
        .labels
        .first()
        .or_else(|| runner.labels.first())
        .cloned()
        .unwrap_or_else(|| runner.name.clone());
    audit_runner(
        st,
        runner.org_id,
        &format!("runner:{}", runner.name),
        "job.claim",
        "/api/v1/runner/claim",
        json!({"job_id": c.id, "runner_id": runner.id, "attempt": c.attempt}),
    )
    .await?;
    Ok(ClaimOut {
        job: Some(ClaimedJob {
            id: c.id,
            attempt: c.attempt,
            snapshot: c.snapshot,
            environment: c.environment,
            options: c.options,
            secrets,
            deadline_secs: c.deadline_secs,
            trusted,
            location_label,
            policy_toml,
        }),
        status: runner.status.clone(),
    })
}

/// The collection bundle of a job this runner holds.
pub async fn job_snapshot(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(job): Path<Uuid>,
) -> ApiResult<Response> {
    let runner = runner_authorize(&st, &headers).await?;
    let data: Vec<u8> = sqlx::query_scalar(
        "SELECT s.data FROM jobs j
         JOIN job_snapshots s ON s.org_id = j.org_id AND s.workspace_id = j.workspace_id AND s.hash = j.snapshot_hash
         WHERE j.id = $1 AND j.org_id = $2 AND j.runner_id = $3 AND j.state IN ('claimed','running')",
    )
    .bind(job)
    .bind(runner.org_id)
    .bind(runner.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::NotFound)?;
    Ok(([(header::CONTENT_TYPE, "application/json")], data).into_response())
}

// ----------------------------------------------------------------------------- progress

/// Progress report.
#[derive(Debug, Deserialize)]
pub struct ProgressReq {
    /// Attempt number from the claim.
    pub attempt: i32,
    /// New log lines.
    #[serde(default)]
    pub lines: Vec<String>,
}

/// Progress answer.
#[derive(Debug, Serialize)]
pub struct ProgressOut {
    /// The runner must stop (cancelled or past its deadline).
    pub stop: bool,
}

struct Owned {
    ws: Uuid,
    secret_refs: Vec<String>,
}

/// Build the scrubber for a job from its secret references.
async fn scrubber_for(st: &Shared, org: Uuid, o: &Owned) -> Result<Scrubber, AppError> {
    if o.secret_refs.is_empty() {
        return Ok(Scrubber::new([]));
    }
    // Failing to resolve means we cannot guarantee scrubbing: refuse the upload.
    let vals = secrets::resolve(st, org, o.ws, &o.secret_refs)
        .await
        .map_err(|e| AppError::Internal(format!("scrub: {e}")))?;
    Ok(Scrubber::new(vals.values()))
}

/// Append log lines, mark the job running and extend its lease.
pub async fn progress(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(job): Path<Uuid>,
    Json(req): Json<ProgressReq>,
) -> ApiResult<Json<ProgressOut>> {
    let runner = runner_authorize(&st, &headers).await?;
    let r = sqlx::query(
        "UPDATE jobs SET state = 'running', started_at = coalesce(started_at, now()),
                lease_expires_at = now() + make_interval(secs => $5::double precision)
         WHERE id = $1 AND org_id = $2 AND runner_id = $3 AND attempt = $4
           AND state IN ('claimed','running')
         RETURNING workspace_id, secret_refs, cancel_requested,
                   coalesce(deadline_at < now(), false) AS past_deadline",
    )
    .bind(job)
    .bind(runner.org_id)
    .bind(runner.id)
    .bind(req.attempt)
    .bind(LEASE_SECS as f64)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| AppError::Conflict("job is no longer yours".into()))?;
    let owned = Owned {
        ws: r.try_get("workspace_id")?,
        secret_refs: r.try_get("secret_refs")?,
    };
    let stop =
        r.try_get::<bool, _>("cancel_requested")? || r.try_get::<bool, _>("past_deadline")?;
    if !req.lines.is_empty() {
        let scrub = scrubber_for(&st, runner.org_id, &owned).await?;
        let lines: Vec<String> = req
            .lines
            .iter()
            .take(500)
            .map(|l| scrub.text(&l.chars().take(MAX_LOG_LINE_CHARS).collect::<String>()))
            .collect();
        sqlx::query(
            "INSERT INTO job_logs (job_id, attempt, line)
             SELECT $1, $2, l FROM unnest($3::text[]) AS l
             WHERE (SELECT count(*) FROM job_logs WHERE job_id = $1) < $4",
        )
        .bind(job)
        .bind(req.attempt)
        .bind(&lines)
        .bind(MAX_LOG_LINES)
        .execute(&st.db)
        .await?;
    }
    Ok(Json(ProgressOut { stop }))
}

// ---------------------------------------------------------------------------- complete

/// One uploaded artifact.
#[derive(Deserialize)]
pub struct ArtifactIn {
    /// File name.
    pub name: String,
    /// `json`, `junit`, `html`, `log` or `other`.
    pub kind: String,
    /// Base64 content.
    pub data_b64: String,
}

/// Completion report.
#[derive(Deserialize)]
pub struct CompleteReq {
    /// Attempt number from the claim.
    pub attempt: i32,
    /// `succeeded`, `failed`, `error` or `cancelled`.
    pub outcome: String,
    /// Failure reason.
    #[serde(default)]
    pub error: Option<String>,
    /// Failure class (`policy`, `snapshot`, `engine`, ...).
    #[serde(default)]
    pub error_kind: Option<String>,
    /// Run summary.
    #[serde(default)]
    pub summary: Option<Value>,
    /// Reports and other files.
    #[serde(default)]
    pub artifacts: Vec<ArtifactIn>,
}

/// Completion answer.
#[derive(Debug, Serialize)]
pub struct CompleteOut {
    /// `succeeded`, `failed`, `cancelled`, `timed_out` or `queued` (retry scheduled).
    pub state: String,
}

/// Finish an attempt: scrub and store results, then decide the job's next state.
pub async fn complete(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(job): Path<Uuid>,
    Json(req): Json<CompleteReq>,
) -> ApiResult<Json<CompleteOut>> {
    let runner = runner_authorize(&st, &headers).await?;
    let outcome = Outcome::parse(&req.outcome).ok_or_else(|| AppError::bad("unknown outcome"))?;
    if req.artifacts.len() > MAX_ARTIFACTS {
        return Err(AppError::bad("too many artifacts"));
    }
    let r = sqlx::query(
        "SELECT workspace_id, secret_refs FROM jobs
         WHERE id = $1 AND org_id = $2 AND runner_id = $3 AND attempt = $4
           AND state IN ('claimed','running')",
    )
    .bind(job)
    .bind(runner.org_id)
    .bind(runner.id)
    .bind(req.attempt)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| AppError::Conflict("job is no longer yours".into()))?;
    let owned = Owned {
        ws: r.try_get("workspace_id")?,
        secret_refs: r.try_get("secret_refs")?,
    };
    let scrub = scrubber_for(&st, runner.org_id, &owned).await?;

    // Decode and size-check everything before touching storage.
    let mut files = Vec::new();
    for a in &req.artifacts {
        if !artifacts::name_ok(&a.name) || !KINDS.contains(&a.kind.as_str()) {
            return Err(AppError::bad("invalid artifact name or kind"));
        }
        if a.data_b64.len() > MAX_ARTIFACT_BYTES / 3 * 4 + 8 {
            return Err(AppError::bad("artifact exceeds the size limit"));
        }
        let raw = base64::engine::general_purpose::STANDARD
            .decode(a.data_b64.as_bytes())
            .map_err(|_| AppError::bad("artifact data is not base64"))?;
        if raw.len() > MAX_ARTIFACT_BYTES {
            return Err(AppError::bad("artifact exceeds the size limit"));
        }
        files.push((a, scrub.bytes(&raw)));
    }
    let mut summary = req.summary.clone();
    if let Some(s) = &mut summary {
        scrub.json(s);
        if s.to_string().len() > 1024 * 1024 {
            *s = json!({"truncated": true});
        }
    }
    let error = req.error.as_deref().map(|e| scrub.text(e));
    let kind = req
        .error_kind
        .as_deref()
        .map(|k| k.chars().take(40).collect::<String>());

    let settings = load_settings(&st, runner.org_id).await?;
    let dir = artifacts::configured_dir();
    let mut stored: Vec<Uuid> = Vec::new();
    for (a, data) in &files {
        let id = Uuid::new_v4();
        let on_fs = dir.is_some();
        if let Some(d) = &dir {
            artifacts::write_file(&artifacts::path_for(d, runner.org_id, job, id), data).await?;
        }
        sqlx::query(
            "INSERT INTO job_artifacts (id, org_id, workspace_id, job_id, name, kind, content_type,
                    size, sha256, data, expires_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10, now() + make_interval(days => $11))",
        )
        .bind(id)
        .bind(runner.org_id)
        .bind(owned.ws)
        .bind(job)
        .bind(&a.name)
        .bind(&a.kind)
        .bind(artifacts::content_type(&a.kind))
        .bind(data.len() as i64)
        .bind(artifacts::sha256_hex(data))
        .bind(if on_fs { None } else { Some(data.clone()) })
        .bind(settings.artifact_retention_days)
        .execute(&st.db)
        .await?;
        stored.push(id);
    }
    let fin = queue::finish(
        &st.db,
        runner.org_id,
        job,
        runner.id,
        req.attempt,
        outcome,
        error.as_deref(),
        kind.as_deref(),
        summary.as_ref(),
    )
    .await?;
    let Some(fin) = fin else {
        // Lost the fence while uploading: drop what we stored.
        sqlx::query("DELETE FROM job_artifacts WHERE id = ANY($1)")
            .bind(&stored)
            .execute(&st.db)
            .await?;
        if let Some(d) = &dir {
            for id in &stored {
                let _ =
                    tokio::fs::remove_file(artifacts::path_for(d, runner.org_id, job, *id)).await;
            }
        }
        return Err(AppError::Conflict("job is no longer yours".into()));
    };
    let state = match fin {
        Finished::Final(s) => s,
        Finished::Requeued => "queued".to_string(),
    };
    audit_runner(
        &st,
        runner.org_id,
        &format!("runner:{}", runner.name),
        "job.finish",
        "/api/v1/runner/jobs/complete",
        json!({"job_id": job, "runner_id": runner.id, "attempt": req.attempt, "state": state}),
    )
    .await?;
    Ok(Json(CompleteOut { state }))
}
