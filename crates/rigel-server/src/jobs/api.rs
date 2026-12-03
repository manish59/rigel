//! User-facing job, runner-admin, secret, schedule and artifact endpoints. Org and workspace
//! ids come from the path only; each handler starts with `rbac::authorize`.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use utoipa::ToSchema;
use uuid::Uuid;

use super::queue::{self, NewJob};
use super::runner_auth::REGISTRATION_PREFIX;
use super::{JobOptions, JobTemplate, MAX_SNAPSHOT_BYTES, artifacts, cron::Cron, secrets};
use crate::app::Shared;
use crate::auth::AuthCtx;
use crate::crypto;
use crate::error::{ApiResult, AppError};
use crate::rbac::{self, Action, ResourceRef};

const MAX_LABELS: usize = 16;
const MAX_QUEUED_PER_ORG: i64 = 5000;

/// Labels: 1 to 50 characters of `[A-Za-z0-9._:-]`, at most 16.
pub fn labels_ok(labels: &[String]) -> ApiResult<()> {
    if labels.len() > MAX_LABELS
        || labels.iter().any(|l| {
            l.is_empty()
                || l.len() > 50
                || !l
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
        })
    {
        return Err(AppError::bad(
            "labels: at most 16, each 1 to 50 characters of letters, digits and . _ : -",
        ));
    }
    Ok(())
}

fn secret_names_ok(names: &[String]) -> ApiResult<()> {
    if names.len() > 50 || names.iter().any(|n| !secret_name_ok(n)) {
        return Err(AppError::bad(
            "secret names: at most 50, each 1 to 100 characters of letters, digits and . _ -",
        ));
    }
    Ok(())
}

fn secret_name_ok(n: &str) -> bool {
    (1..=100).contains(&n.len())
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Validate a snapshot bundle: `{"files": {"relative/path": "text"}}` containing `rigel.toml`.
pub fn validate_bundle(bytes: &[u8]) -> Result<usize, String> {
    #[derive(Deserialize)]
    struct Bundle {
        files: std::collections::BTreeMap<String, String>,
    }
    let b: Bundle = serde_json::from_slice(bytes).map_err(|e| format!("invalid bundle: {e}"))?;
    if b.files.is_empty() || b.files.len() > 5000 {
        return Err("bundle must hold 1 to 5000 files".into());
    }
    if !b.files.contains_key("rigel.toml") {
        return Err("bundle must contain rigel.toml".into());
    }
    for p in b.files.keys() {
        let bad = p.is_empty()
            || p.len() > 300
            || p.starts_with('/')
            || p.contains('\\')
            || p.contains('\0')
            || p.split('/').any(|s| s.is_empty() || s == "." || s == "..")
            || p.chars().nth(1) == Some(':');
        if bad {
            return Err(format!("unsafe path in bundle: {p:?}"));
        }
    }
    Ok(b.files.len())
}

// ---------------------------------------------------------------- runner administration

/// Request for a one-time runner registration token.
#[derive(Debug, Deserialize, ToSchema)]
pub struct RunnerTokenReq {
    /// Labels the runner will carry (empty = it may declare its own).
    #[serde(default)]
    pub labels: Vec<String>,
    /// Hours until the token expires (default 24, at most 168).
    pub ttl_hours: Option<u32>,
}

/// A freshly created registration token; the secret is shown once.
#[derive(Debug, Serialize, ToSchema)]
pub struct RunnerTokenOut {
    /// Token id.
    pub id: Uuid,
    /// The registration token (`rgt_...`), shown once.
    pub token: String,
    /// Labels bound to the token.
    pub labels: Vec<String>,
    /// Expiry.
    pub expires_at: DateTime<Utc>,
}

/// Create a one-time registration token for this org.
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/runner-tokens", tag = "runners",
    params(("org_id" = Uuid, Path, description = "Org id")),
    request_body = RunnerTokenReq,
    responses((status = 201, body = RunnerTokenOut), (status = 403), (status = 404)))]
pub async fn create_runner_token(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<RunnerTokenReq>,
) -> ApiResult<(StatusCode, Json<RunnerTokenOut>)> {
    rbac::authorize(&st, &ctx, Action::RunnerManage, &ResourceRef::org(org)).await?;
    labels_ok(&req.labels)?;
    let hours = i64::from(req.ttl_hours.unwrap_or(24).clamp(1, 168));
    let id = Uuid::new_v4();
    let token = format!("{REGISTRATION_PREFIX}{}", crypto::random_token(32));
    let expires_at = Utc::now() + chrono::Duration::hours(hours);
    sqlx::query(
        "INSERT INTO runner_registration_tokens (id, org_id, token_hash, labels, created_by, expires_at)
         VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(id)
    .bind(org)
    .bind(crypto::sha256(&token))
    .bind(&req.labels)
    .bind(ctx.user_id)
    .bind(expires_at)
    .execute(&st.db)
    .await?;
    ctx.slot
        .update(|a| a.detail = Some(json!({"registration_token_id": id, "labels": req.labels})));
    Ok((
        StatusCode::CREATED,
        Json(RunnerTokenOut {
            id,
            token,
            labels: req.labels,
            expires_at,
        }),
    ))
}

/// One runner as listed to admins.
#[derive(Debug, Serialize, ToSchema)]
pub struct RunnerOut {
    /// Runner id.
    pub id: Uuid,
    /// Name.
    pub name: String,
    /// Labels.
    pub labels: Vec<String>,
    /// `active`, `draining`, `disabled` or `revoked`.
    pub status: String,
    /// Runner software version.
    pub version: String,
    /// Last heartbeat.
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    /// Heartbeat within the last 90 seconds.
    pub online: bool,
    /// Jobs currently claimed or running.
    pub active_jobs: i64,
    /// Registration time.
    pub created_at: DateTime<Utc>,
}

/// List the org's runners.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/runners", tag = "runners",
    params(("org_id" = Uuid, Path, description = "Org id")),
    responses((status = 200, body = Vec<RunnerOut>), (status = 404)))]
pub async fn list_runners(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<RunnerOut>>> {
    // RunnerRead is a level-checked action; org-wide listings use the nil runner id, which
    // has no grants and so yields the caller's default org-level access.
    rbac::authorize(
        &st,
        &ctx,
        Action::RunnerRead,
        &ResourceRef::Runner {
            org,
            id: Uuid::nil(),
        },
    )
    .await?;
    let rows = sqlx::query(
        "SELECT r.id, r.name, r.labels, r.status, r.version, r.last_heartbeat_at, r.created_at,
                coalesce(r.last_heartbeat_at > now() - interval '90 seconds', false) AS online,
                (SELECT count(*) FROM jobs j WHERE j.runner_id = r.id AND j.state IN ('claimed','running')) AS active
         FROM runners r WHERE r.org_id = $1 AND r.status <> 'revoked' ORDER BY r.created_at",
    )
    .bind(org)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(RunnerOut {
                id: r.try_get("id")?,
                name: r.try_get("name")?,
                labels: r.try_get("labels")?,
                status: r.try_get("status")?,
                version: r.try_get("version")?,
                last_heartbeat_at: r.try_get("last_heartbeat_at")?,
                online: r.try_get("online")?,
                active_jobs: r.try_get("active")?,
                created_at: r.try_get("created_at")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map(Json)
        .map_err(Into::into)
}

/// Change a runner: drain or disable it, or relabel it.
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateRunnerReq {
    /// `active`, `draining` or `disabled`.
    pub status: Option<String>,
    /// Replacement labels.
    pub labels: Option<Vec<String>>,
}

/// Drain, disable, re-enable or relabel a runner.
#[utoipa::path(patch, path = "/api/v1/orgs/{org_id}/runners/{runner_id}", tag = "runners",
    params(("org_id" = Uuid, Path, description = "Org id"), ("runner_id" = Uuid, Path, description = "Runner id")),
    request_body = UpdateRunnerReq,
    responses((status = 204), (status = 404)))]
pub async fn update_runner(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, runner)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateRunnerReq>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::RunnerManage,
        &ResourceRef::Runner { org, id: runner },
    )
    .await?;
    if let Some(s) = &req.status
        && !matches!(s.as_str(), "active" | "draining" | "disabled")
    {
        return Err(AppError::bad(
            "status must be active, draining or disabled (use DELETE to revoke)",
        ));
    }
    if let Some(l) = &req.labels {
        labels_ok(l)?;
    }
    let n = sqlx::query(
        "UPDATE runners SET status = coalesce($3, status), labels = coalesce($4, labels)
         WHERE id = $1 AND org_id = $2 AND status <> 'revoked'",
    )
    .bind(runner)
    .bind(org)
    .bind(&req.status)
    .bind(&req.labels)
    .execute(&st.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    ctx.slot
        .update(|a| a.detail = Some(json!({"runner_id": runner, "status": req.status})));
    Ok(StatusCode::NO_CONTENT)
}

/// Revoke a runner: its credential stops working at once and its jobs are requeued.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/runners/{runner_id}", tag = "runners",
    params(("org_id" = Uuid, Path, description = "Org id"), ("runner_id" = Uuid, Path, description = "Runner id")),
    responses((status = 204), (status = 404)))]
pub async fn revoke_runner(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, runner)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::RunnerManage,
        &ResourceRef::Runner { org, id: runner },
    )
    .await?;
    let n = sqlx::query(
        "UPDATE runners SET status = 'revoked' WHERE id = $1 AND org_id = $2 AND status <> 'revoked'",
    )
    .bind(runner)
    .bind(org)
    .execute(&st.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    let requeued = queue::requeue_runner_jobs(&st.db, runner).await?;
    rbac::grants::purge(&st.db, org, rbac::GrantKind::Runner, runner).await?;
    ctx.slot
        .update(|a| a.detail = Some(json!({"runner_id": runner, "requeued": requeued})));
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------- settings

/// Org-wide job settings.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct SettingsBody {
    /// Jobs allowed to run at once in the org (0 = unlimited).
    pub max_concurrent: i32,
    /// Days artifacts are kept.
    pub artifact_retention_days: i32,
    /// Org policy (TOML, `rigel-policy`) every runner merges into its own; may restrict
    /// execution locations (`runner:<label>`) and sends.
    #[serde(default)]
    pub policy_toml: String,
}

/// Read job settings.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/job-settings", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id")),
    responses((status = 200, body = SettingsBody), (status = 404)))]
pub async fn get_settings(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<SettingsBody>> {
    // RunnerRead is a level-checked action; org-wide listings use the nil runner id, which
    // has no grants and so yields the caller's default org-level access.
    rbac::authorize(
        &st,
        &ctx,
        Action::RunnerRead,
        &ResourceRef::Runner {
            org,
            id: Uuid::nil(),
        },
    )
    .await?;
    Ok(Json(load_settings(&st, org).await?))
}

/// Load settings, with defaults when unset.
pub async fn load_settings(st: &Shared, org: Uuid) -> Result<SettingsBody, AppError> {
    let r = sqlx::query(
        "SELECT max_concurrent, artifact_retention_days, policy_toml FROM org_job_settings WHERE org_id = $1",
    )
    .bind(org)
    .fetch_optional(&st.db)
    .await?;
    Ok(match r {
        Some(r) => SettingsBody {
            max_concurrent: r.try_get("max_concurrent")?,
            artifact_retention_days: r.try_get("artifact_retention_days")?,
            policy_toml: r.try_get("policy_toml")?,
        },
        None => SettingsBody {
            max_concurrent: 10,
            artifact_retention_days: 30,
            policy_toml: String::new(),
        },
    })
}

/// Replace job settings.
#[utoipa::path(put, path = "/api/v1/orgs/{org_id}/job-settings", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id")),
    request_body = SettingsBody,
    responses((status = 200, body = SettingsBody), (status = 400), (status = 404)))]
pub async fn put_settings(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<SettingsBody>,
) -> ApiResult<Json<SettingsBody>> {
    rbac::authorize(&st, &ctx, Action::RunnerManage, &ResourceRef::org(org)).await?;
    if !(0..=10_000).contains(&req.max_concurrent)
        || !(1..=3650).contains(&req.artifact_retention_days)
    {
        return Err(AppError::bad(
            "max_concurrent must be 0..10000 and artifact_retention_days 1..3650",
        ));
    }
    if !req.policy_toml.trim().is_empty() {
        rigel_policy_check(&req.policy_toml)?;
    }
    sqlx::query(
        "INSERT INTO org_job_settings (org_id, max_concurrent, artifact_retention_days, policy_toml)
         VALUES ($1,$2,$3,$4)
         ON CONFLICT (org_id) DO UPDATE SET max_concurrent = $2, artifact_retention_days = $3,
                policy_toml = $4, updated_at = now()",
    )
    .bind(org)
    .bind(req.max_concurrent)
    .bind(req.artifact_retention_days)
    .bind(&req.policy_toml)
    .execute(&st.db)
    .await?;
    ctx.slot.update(|a| {
        a.detail = Some(json!({
            "max_concurrent": req.max_concurrent,
            "artifact_retention_days": req.artifact_retention_days,
            "policy_bytes": req.policy_toml.len(),
        }));
    });
    Ok(Json(req))
}

/// Cheap structural check so a broken policy is refused at save time, not on every run.
/// Full validation happens on the runner with `rigel-policy`.
fn rigel_policy_check(text: &str) -> ApiResult<()> {
    if text.len() > 65_536 || text.contains('\0') {
        return Err(AppError::bad("policy_toml is too large or malformed"));
    }
    Ok(())
}

// ----------------------------------------------------------- workspace trust and secrets

/// Whether runners may run this workspace's scripts.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct RunnerTrustBody {
    /// `true` lets runners execute scripts from this workspace's collections (full trust);
    /// the default is restricted (no scripts, no file reads).
    pub trusted: bool,
}

/// Mark a workspace trusted (or not) for runner script execution.
#[utoipa::path(put, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/runner-trust", tag = "runners",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id")),
    request_body = RunnerTrustBody,
    responses((status = 200, body = RunnerTrustBody), (status = 404)))]
pub async fn put_runner_trust(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws)): Path<(Uuid, Uuid)>,
    Json(req): Json<RunnerTrustBody>,
) -> ApiResult<Json<RunnerTrustBody>> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceManage,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    sqlx::query(
        "INSERT INTO workspace_runner_settings (workspace_id, org_id, trusted) VALUES ($1,$2,$3)
         ON CONFLICT (workspace_id) DO UPDATE SET trusted = $3",
    )
    .bind(ws)
    .bind(org)
    .bind(req.trusted)
    .execute(&st.db)
    .await?;
    ctx.slot
        .update(|a| a.detail = Some(json!({"workspace_id": ws, "trusted": req.trusted})));
    Ok(Json(req))
}

/// A secret value to store.
#[derive(Deserialize, ToSchema)]
pub struct SecretBody {
    /// The value (write-only; never returned).
    pub value: String,
}

// Redacted `Debug`: a secret must never reach logs through a derived impl.
impl std::fmt::Debug for SecretBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretBody(<redacted>)")
    }
}

/// Store a secret that jobs may reference by name (write-only).
#[utoipa::path(put, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/runner-secrets/{name}", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("name" = String, Path, description = "Secret name")),
    request_body = SecretBody,
    responses((status = 204), (status = 400), (status = 404)))]
pub async fn put_secret(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, name)): Path<(Uuid, Uuid, String)>,
    Json(req): Json<SecretBody>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::SecretWrite,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    if !secret_name_ok(&name) || req.value.is_empty() || req.value.len() > 16 * 1024 {
        return Err(AppError::bad("invalid secret name or value"));
    }
    let ct = crypto::encrypt(
        &st.cfg.secret_key,
        &secrets::aad(org, ws, &name),
        &req.value,
    )?;
    sqlx::query(
        "INSERT INTO runner_secrets (org_id, workspace_id, name, ciphertext) VALUES ($1,$2,$3,$4)
         ON CONFLICT (workspace_id, name) DO UPDATE SET ciphertext = $4, updated_at = now()",
    )
    .bind(org)
    .bind(ws)
    .bind(&name)
    .bind(ct)
    .execute(&st.db)
    .await?;
    ctx.slot
        .update(|a| a.detail = Some(json!({"workspace_id": ws, "secret": name})));
    Ok(StatusCode::NO_CONTENT)
}

/// Delete a stored secret.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/runner-secrets/{name}", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("name" = String, Path, description = "Secret name")),
    responses((status = 204), (status = 404)))]
pub async fn delete_secret(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, name)): Path<(Uuid, Uuid, String)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::SecretWrite,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let n = sqlx::query(
        "DELETE FROM runner_secrets WHERE org_id = $1 AND workspace_id = $2 AND name = $3",
    )
    .bind(org)
    .bind(ws)
    .bind(&name)
    .execute(&st.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// List secret names (never values).
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/runner-secrets", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id")),
    responses((status = 200, body = Vec<String>), (status = 404)))]
pub async fn list_secrets(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Vec<String>>> {
    rbac::authorize(
        &st,
        &ctx,
        Action::SecretRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM runner_secrets WHERE org_id = $1 AND workspace_id = $2 ORDER BY name",
    )
    .bind(org)
    .bind(ws)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(names))
}

// ------------------------------------------------------------------------------- jobs

/// Result of a snapshot upload.
#[derive(Debug, Serialize, ToSchema)]
pub struct SnapshotOut {
    /// SHA-256 of the uploaded bytes; use it as `snapshot` when submitting a job.
    pub hash: String,
    /// Size in bytes.
    pub size: usize,
    /// Number of files in the bundle.
    pub files: usize,
}

/// Upload a collection snapshot: a JSON bundle `{"files": {"rigel.toml": "...", ...}}`,
/// stored content-addressed.
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/job-snapshots", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id")),
    responses((status = 201, body = SnapshotOut), (status = 400), (status = 404)))]
pub async fn upload_snapshot(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws)): Path<(Uuid, Uuid)>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<SnapshotOut>)> {
    rbac::authorize(
        &st,
        &ctx,
        Action::CollectionRun,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    if body.len() > MAX_SNAPSHOT_BYTES {
        return Err(AppError::bad("snapshot is too large"));
    }
    let files = validate_bundle(&body).map_err(AppError::bad)?;
    let hash = artifacts::sha256_hex(&body);
    sqlx::query(
        "INSERT INTO job_snapshots (org_id, hash, workspace_id, size, data) VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT DO NOTHING",
    )
    .bind(org)
    .bind(&hash)
    .bind(ws)
    .bind(body.len() as i32)
    .bind(body.to_vec())
    .execute(&st.db)
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(SnapshotOut {
            hash,
            size: body.len(),
            files,
        }),
    ))
}

/// Submit a job.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SubmitJobReq {
    /// Snapshot hash from the upload endpoint.
    pub snapshot: String,
    /// Environment name inside the snapshot.
    #[serde(default)]
    pub environment: Option<String>,
    /// Run options.
    #[serde(default)]
    pub options: JobOptions,
    /// Labels a runner must carry.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Workspace secret names delivered to the runner at claim time.
    #[serde(default)]
    pub secret_refs: Vec<String>,
    /// Attempts including the first (1 to 10, default 1).
    #[serde(default)]
    pub max_attempts: Option<i32>,
    /// Base retry backoff in seconds (default 5); doubles per attempt.
    #[serde(default)]
    pub backoff_secs: Option<i32>,
    /// Seconds one attempt may run (default 900, at most 86400).
    #[serde(default)]
    pub deadline_secs: Option<i32>,
    /// Submitting twice with the same key returns the first job.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// A job.
#[derive(Debug, Serialize, ToSchema)]
pub struct JobOut {
    /// Job id.
    pub id: Uuid,
    /// Workspace.
    pub workspace_id: Uuid,
    /// `queued`, `claimed`, `running`, `succeeded`, `failed`, `cancelled` or `timed_out`.
    pub state: String,
    /// Snapshot hash.
    pub snapshot: String,
    /// Environment name.
    pub environment: Option<String>,
    /// Required labels.
    pub labels: Vec<String>,
    /// Attempts started so far.
    pub attempt: i32,
    /// Attempts allowed.
    pub max_attempts: i32,
    /// Runner of the current or last attempt.
    pub runner_id: Option<Uuid>,
    /// Cancellation was requested.
    pub cancel_requested: bool,
    /// Why the job failed.
    pub error: Option<String>,
    /// Machine-readable failure class (`policy`, `timeout`, `lost`, ...).
    pub error_kind: Option<String>,
    /// Run summary (secrets scrubbed).
    #[schema(value_type = Option<Object>)]
    pub summary: Option<Value>,
    /// Originating schedule.
    pub schedule_id: Option<Uuid>,
    /// Created.
    pub created_at: DateTime<Utc>,
    /// Claimed.
    pub claimed_at: Option<DateTime<Utc>>,
    /// Finished.
    pub finished_at: Option<DateTime<Utc>>,
}

const JOB_COLS: &str =
    "id, workspace_id, state, snapshot_hash, environment, labels, attempt, max_attempts,
    runner_id, cancel_requested, error, error_kind, summary::text AS summary, schedule_id,
    created_at, claimed_at, finished_at";

fn job_from_row(r: &sqlx::postgres::PgRow) -> Result<JobOut, sqlx::Error> {
    let summary: Option<String> = r.try_get("summary")?;
    Ok(JobOut {
        id: r.try_get("id")?,
        workspace_id: r.try_get("workspace_id")?,
        state: r.try_get("state")?,
        snapshot: r.try_get("snapshot_hash")?,
        environment: r.try_get("environment")?,
        labels: r.try_get("labels")?,
        attempt: r.try_get("attempt")?,
        max_attempts: r.try_get("max_attempts")?,
        runner_id: r.try_get("runner_id")?,
        cancel_requested: r.try_get("cancel_requested")?,
        error: r.try_get("error")?,
        error_kind: r.try_get("error_kind")?,
        summary: summary.and_then(|s| serde_json::from_str(&s).ok()),
        schedule_id: r.try_get("schedule_id")?,
        created_at: r.try_get("created_at")?,
        claimed_at: r.try_get("claimed_at")?,
        finished_at: r.try_get("finished_at")?,
    })
}

async fn fetch_job(st: &Shared, org: Uuid, ws: Uuid, id: Uuid) -> ApiResult<JobOut> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {JOB_COLS} FROM jobs WHERE id = $1 AND org_id = $2 AND workspace_id = $3"
    )))
    .bind(id)
    .bind(org)
    .bind(ws)
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::NotFound)?;
    Ok(job_from_row(&r)?)
}

/// Whether the caller may dispatch to at least one runner able to take `labels`. With no
/// matching runner registered yet the job simply waits; with matching runners that are all
/// restricted away from the caller (runner grants), submission is refused.
async fn may_dispatch(
    st: &Shared,
    ctx: &AuthCtx,
    org: Uuid,
    ws: Uuid,
    labels: &[String],
) -> ApiResult<bool> {
    let runners: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM runners WHERE org_id = $1 AND status <> 'revoked' AND labels @> $2 LIMIT 200",
    )
    .bind(org)
    .bind(labels)
    .fetch_all(&st.db)
    .await?;
    if runners.is_empty() {
        return Ok(true);
    }
    for id in runners {
        // Runner grants narrow the workspace level; a runner the caller may not use is skipped.
        if rbac::authorize(st, ctx, Action::RunnerUse, &ResourceRef::Runner { org, id })
            .await
            .is_ok()
        {
            return Ok(true);
        }
    }
    let _ = ws;
    Ok(false)
}

/// Validate a job template's own fields.
fn check_template(t: &JobTemplate) -> ApiResult<()> {
    labels_ok(&t.labels)?;
    secret_names_ok(&t.secret_refs)?;
    if t.snapshot.len() != 64 || !t.snapshot.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(AppError::bad("snapshot must be a 64-character hex hash"));
    }
    if t.environment.as_ref().is_some_and(|e| e.len() > 200)
        || t.options.env_vars.len() > 100
        || t.options.iterations.is_some_and(|n| n > 10_000)
        || t.options.delay_ms.is_some_and(|n| n > 60_000)
        || t.options.folder.as_ref().is_some_and(|f| f.len() > 500)
        || t.options
            .env_vars
            .iter()
            .any(|(k, v)| k.len() > 200 || v.len() > 4096)
    {
        return Err(AppError::bad("job options out of range"));
    }
    if t.max_attempts.is_some_and(|n| !(1..=10).contains(&n))
        || t.backoff_secs.is_some_and(|n| !(0..=3600).contains(&n))
        || t.deadline_secs.is_some_and(|n| !(1..=86_400).contains(&n))
    {
        return Err(AppError::bad(
            "max_attempts 1..10, backoff_secs 0..3600, deadline_secs 1..86400",
        ));
    }
    Ok(())
}

/// Submit a job to the queue.
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/jobs", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id")),
    request_body = SubmitJobReq,
    responses((status = 201, body = JobOut), (status = 200, body = JobOut, description = "idempotent replay"), (status = 400), (status = 403), (status = 404)))]
pub async fn submit_job(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws)): Path<(Uuid, Uuid)>,
    Json(req): Json<SubmitJobReq>,
) -> ApiResult<(StatusCode, Json<JobOut>)> {
    let res = ResourceRef::workspace(org, ws);
    rbac::authorize(&st, &ctx, Action::CollectionRun, &res).await?;
    rbac::authorize(&st, &ctx, Action::RunnerUse, &res).await?;
    if !req.secret_refs.is_empty() {
        rbac::authorize(&st, &ctx, Action::SecretUse, &res).await?;
    }
    let tpl = JobTemplate {
        snapshot: req.snapshot,
        environment: req.environment,
        options: req.options,
        labels: req.labels,
        secret_refs: req.secret_refs,
        max_attempts: req.max_attempts,
        backoff_secs: req.backoff_secs,
        deadline_secs: req.deadline_secs,
    };
    check_template(&tpl)?;
    if req
        .idempotency_key
        .as_ref()
        .is_some_and(|k| k.is_empty() || k.len() > 200)
    {
        return Err(AppError::bad("idempotency_key must be 1 to 200 characters"));
    }
    if !may_dispatch(&st, &ctx, org, ws, &tpl.labels).await? {
        return Err(AppError::forbidden(
            "no runner matching these labels is available to you",
        ));
    }
    let known: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM job_snapshots WHERE org_id = $1 AND workspace_id = $2 AND hash = $3",
    )
    .bind(org)
    .bind(ws)
    .bind(&tpl.snapshot)
    .fetch_optional(&st.db)
    .await?;
    if known.is_none() {
        return Err(AppError::bad("unknown snapshot; upload it first"));
    }
    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs WHERE org_id = $1 AND state = 'queued'")
            .bind(org)
            .fetch_one(&st.db)
            .await?;
    if queued >= MAX_QUEUED_PER_ORG {
        return Err(AppError::TooManyRequests);
    }
    let (id, created) = queue::insert_job(
        &st.db,
        NewJob {
            org,
            ws,
            snapshot: tpl.snapshot,
            environment: tpl.environment,
            options: serde_json::to_value(&tpl.options).unwrap_or_default(),
            secret_refs: tpl.secret_refs,
            labels: tpl.labels,
            max_attempts: tpl.max_attempts.unwrap_or(1),
            backoff_secs: tpl.backoff_secs.unwrap_or(5),
            deadline_secs: tpl.deadline_secs.unwrap_or(900),
            idempotency_key: req.idempotency_key,
            created_by: Some(ctx.user_id),
            schedule_id: None,
        },
    )
    .await?;
    ctx.slot
        .update(|a| a.detail = Some(json!({"job_id": id, "workspace_id": ws, "replay": !created})));
    let job = fetch_job(&st, org, ws, id).await?;
    Ok((
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(job),
    ))
}

/// Job list filter.
#[derive(Debug, Deserialize)]
pub struct ListJobsQuery {
    /// Only this state.
    pub state: Option<String>,
    /// Page size (default 50, at most 200).
    pub limit: Option<i64>,
}

/// List a workspace's jobs, newest first.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/jobs", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id")),
    responses((status = 200, body = Vec<JobOut>), (status = 404)))]
pub async fn list_jobs(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws)): Path<(Uuid, Uuid)>,
    Query(q): Query<ListJobsQuery>,
) -> ApiResult<Json<Vec<JobOut>>> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {JOB_COLS} FROM jobs WHERE org_id = $1 AND workspace_id = $2
         AND ($3::text IS NULL OR state = $3) ORDER BY created_at DESC LIMIT $4"
    )))
    .bind(org)
    .bind(ws)
    .bind(&q.state)
    .bind(q.limit.unwrap_or(50).clamp(1, 200))
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(job_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map(Json)
        .map_err(Into::into)
}

/// Get one job.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/jobs/{job_id}", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("job_id" = Uuid, Path, description = "Job id")),
    responses((status = 200, body = JobOut), (status = 404)))]
pub async fn get_job(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, job)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<Json<JobOut>> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    Ok(Json(fetch_job(&st, org, ws, job).await?))
}

/// Cancel a job (queued jobs stop immediately, running ones at the runner's next check-in).
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/jobs/{job_id}/cancel", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("job_id" = Uuid, Path, description = "Job id")),
    responses((status = 200, body = JobOut), (status = 404)))]
pub async fn cancel_job(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, job)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<Json<JobOut>> {
    rbac::authorize(
        &st,
        &ctx,
        Action::CollectionRun,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    queue::cancel(&st.db, org, ws, job)
        .await?
        .ok_or(AppError::NotFound)?;
    ctx.slot
        .update(|a| a.detail = Some(json!({"job_id": job, "workspace_id": ws})));
    Ok(Json(fetch_job(&st, org, ws, job).await?))
}

/// Log paging.
#[derive(Debug, Deserialize)]
pub struct LogsQuery {
    /// Return lines with an id greater than this.
    pub after: Option<i64>,
}

/// One log line.
#[derive(Debug, Serialize, ToSchema)]
pub struct LogLine {
    /// Monotonic id; pass the last one as `after` to continue.
    pub id: i64,
    /// Attempt that produced it.
    pub attempt: i32,
    /// Timestamp.
    pub ts: DateTime<Utc>,
    /// Text (secrets scrubbed).
    pub line: String,
}

/// Read job logs.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/jobs/{job_id}/logs", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("job_id" = Uuid, Path, description = "Job id")),
    responses((status = 200, body = Vec<LogLine>), (status = 404)))]
pub async fn job_logs(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, job)): Path<(Uuid, Uuid, Uuid)>,
    Query(q): Query<LogsQuery>,
) -> ApiResult<Json<Vec<LogLine>>> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let rows = sqlx::query(
        "SELECT l.id, l.attempt, l.ts, l.line FROM job_logs l JOIN jobs j ON j.id = l.job_id
         WHERE l.job_id = $1 AND j.org_id = $2 AND j.workspace_id = $3 AND l.id > $4
         ORDER BY l.id LIMIT 1000",
    )
    .bind(job)
    .bind(org)
    .bind(ws)
    .bind(q.after.unwrap_or(0))
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(LogLine {
                id: r.try_get("id")?,
                attempt: r.try_get("attempt")?,
                ts: r.try_get("ts")?,
                line: r.try_get("line")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map(Json)
        .map_err(Into::into)
}

// --------------------------------------------------------------------------- artifacts

/// Artifact metadata.
#[derive(Debug, Serialize, ToSchema)]
pub struct ArtifactOut {
    /// Artifact id.
    pub id: Uuid,
    /// File name.
    pub name: String,
    /// `json`, `junit`, `html`, `log` or `other`.
    pub kind: String,
    /// Media type served on download.
    pub content_type: String,
    /// Size in bytes.
    pub size: i64,
    /// SHA-256 of the stored bytes.
    pub sha256: String,
    /// Created.
    pub created_at: DateTime<Utc>,
    /// Deleted after this time.
    pub expires_at: DateTime<Utc>,
}

/// List a job's artifacts.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/jobs/{job_id}/artifacts", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("job_id" = Uuid, Path, description = "Job id")),
    responses((status = 200, body = Vec<ArtifactOut>), (status = 404)))]
pub async fn list_artifacts(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, job)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<Json<Vec<ArtifactOut>>> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let rows = sqlx::query(
        "SELECT id, name, kind, content_type, size, sha256, created_at, expires_at FROM job_artifacts
         WHERE job_id = $1 AND org_id = $2 AND workspace_id = $3 AND expires_at > now()
         ORDER BY created_at, name",
    )
    .bind(job)
    .bind(org)
    .bind(ws)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(ArtifactOut {
                id: r.try_get("id")?,
                name: r.try_get("name")?,
                kind: r.try_get("kind")?,
                content_type: r.try_get("content_type")?,
                size: r.try_get("size")?,
                sha256: r.try_get("sha256")?,
                created_at: r.try_get("created_at")?,
                expires_at: r.try_get("expires_at")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map(Json)
        .map_err(Into::into)
}

/// Download an artifact (workspace read access).
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/jobs/{job_id}/artifacts/{artifact_id}", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("job_id" = Uuid, Path, description = "Job id"), ("artifact_id" = Uuid, Path, description = "Artifact id")),
    responses((status = 200, description = "artifact bytes"), (status = 404)))]
pub async fn download_artifact(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, job, id)): Path<(Uuid, Uuid, Uuid, Uuid)>,
) -> ApiResult<Response> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let r = sqlx::query(
        "SELECT name, kind, content_type, data FROM job_artifacts
         WHERE id = $1 AND job_id = $2 AND org_id = $3 AND workspace_id = $4 AND expires_at > now()",
    )
    .bind(id)
    .bind(job)
    .bind(org)
    .bind(ws)
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::NotFound)?;
    let data: Option<Vec<u8>> = r.try_get("data")?;
    let bytes = match data {
        Some(d) => d,
        None => {
            let dir = artifacts::configured_dir()
                .ok_or_else(|| AppError::Internal("RIGEL_ARTIFACT_DIR is not configured".into()))?;
            artifacts::read_file(&artifacts::path_for(&dir, org, job, id)).await?
        }
    };
    let name: String = r.try_get("name")?;
    let ctype: String = r.try_get("content_type")?;
    // Stored reports may be HTML: never render them inline in the API origin.
    Ok((
        [
            (header::CONTENT_TYPE, ctype),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        bytes,
    )
        .into_response())
}

// -------------------------------------------------------------------------- schedules

/// Create a schedule.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateScheduleReq {
    /// Display name.
    pub name: String,
    /// 5-field cron expression, UTC.
    pub cron: String,
    /// The job submitted each time.
    pub job: JobTemplate,
}

/// A schedule.
#[derive(Debug, Serialize, ToSchema)]
pub struct ScheduleOut {
    /// Schedule id.
    pub id: Uuid,
    /// Name.
    pub name: String,
    /// Cron expression.
    pub cron: String,
    /// Whether it still fires (disabled automatically when its creator loses access).
    pub enabled: bool,
    /// Next firing.
    pub next_run_at: DateTime<Utc>,
    /// Last firing.
    pub last_run_at: Option<DateTime<Utc>>,
    /// The job template.
    #[schema(value_type = Object)]
    pub job: Value,
}

fn schedule_from_row(r: &sqlx::postgres::PgRow) -> Result<ScheduleOut, sqlx::Error> {
    let t: String = r.try_get("template")?;
    Ok(ScheduleOut {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        cron: r.try_get("cron")?,
        enabled: r.try_get("enabled")?,
        next_run_at: r.try_get("next_run_at")?,
        last_run_at: r.try_get("last_run_at")?,
        job: serde_json::from_str(&t).unwrap_or(Value::Null),
    })
}

/// Create a cron schedule that submits a job; it runs with the creator's authority and is
/// disabled if they lose it.
#[utoipa::path(post, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/job-schedules", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id")),
    request_body = CreateScheduleReq,
    responses((status = 201, body = ScheduleOut), (status = 400), (status = 404)))]
pub async fn create_schedule(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws)): Path<(Uuid, Uuid)>,
    Json(req): Json<CreateScheduleReq>,
) -> ApiResult<(StatusCode, Json<ScheduleOut>)> {
    let res = ResourceRef::workspace(org, ws);
    rbac::authorize(&st, &ctx, Action::CollectionRun, &res).await?;
    rbac::authorize(&st, &ctx, Action::RunnerUse, &res).await?;
    if !req.job.secret_refs.is_empty() {
        rbac::authorize(&st, &ctx, Action::SecretUse, &res).await?;
    }
    let name = req.name.trim().to_string();
    if name.is_empty() || name.len() > 100 {
        return Err(AppError::bad("name must be 1 to 100 characters"));
    }
    check_template(&req.job)?;
    let cron = Cron::parse(&req.cron).map_err(AppError::bad)?;
    let next = cron
        .next_after(Utc::now())
        .ok_or_else(|| AppError::bad("cron never fires"))?;
    let known: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM job_snapshots WHERE org_id = $1 AND workspace_id = $2 AND hash = $3",
    )
    .bind(org)
    .bind(ws)
    .bind(&req.job.snapshot)
    .fetch_optional(&st.db)
    .await?;
    if known.is_none() {
        return Err(AppError::bad("unknown snapshot; upload it first"));
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM job_schedules WHERE workspace_id = $1")
        .bind(ws)
        .fetch_one(&st.db)
        .await?;
    if n >= 100 {
        return Err(AppError::bad("at most 100 schedules per workspace"));
    }
    let id = Uuid::new_v4();
    let template =
        serde_json::to_string(&req.job).map_err(|e| AppError::Internal(e.to_string()))?;
    let r = sqlx::query(
        "INSERT INTO job_schedules (id, org_id, workspace_id, name, cron, template, next_run_at, created_by)
         VALUES ($1,$2,$3,$4,$5,$6::text::jsonb,$7,$8)
         RETURNING id, name, cron, enabled, next_run_at, last_run_at, template::text AS template",
    )
    .bind(id)
    .bind(org)
    .bind(ws)
    .bind(&name)
    .bind(&req.cron)
    .bind(&template)
    .bind(next)
    .bind(ctx.user_id)
    .fetch_one(&st.db)
    .await?;
    ctx.slot
        .update(|a| a.detail = Some(json!({"schedule_id": id, "cron": req.cron})));
    Ok((StatusCode::CREATED, Json(schedule_from_row(&r)?)))
}

/// List a workspace's schedules.
#[utoipa::path(get, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/job-schedules", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id")),
    responses((status = 200, body = Vec<ScheduleOut>), (status = 404)))]
pub async fn list_schedules(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Vec<ScheduleOut>>> {
    rbac::authorize(
        &st,
        &ctx,
        Action::WorkspaceRead,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let rows = sqlx::query(
        "SELECT id, name, cron, enabled, next_run_at, last_run_at, template::text AS template
         FROM job_schedules WHERE org_id = $1 AND workspace_id = $2 ORDER BY created_at",
    )
    .bind(org)
    .bind(ws)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(schedule_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map(Json)
        .map_err(Into::into)
}

/// Delete a schedule.
#[utoipa::path(delete, path = "/api/v1/orgs/{org_id}/workspaces/{ws_id}/job-schedules/{schedule_id}", tag = "jobs",
    params(("org_id" = Uuid, Path, description = "Org id"), ("ws_id" = Uuid, Path, description = "Workspace id"), ("schedule_id" = Uuid, Path, description = "Schedule id")),
    responses((status = 204), (status = 404)))]
pub async fn delete_schedule(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, ws, id)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(
        &st,
        &ctx,
        Action::CollectionRun,
        &ResourceRef::workspace(org, ws),
    )
    .await?;
    let n = sqlx::query(
        "DELETE FROM job_schedules WHERE id = $1 AND org_id = $2 AND workspace_id = $3",
    )
    .bind(id)
    .bind(org)
    .bind(ws)
    .execute(&st.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_validation() {
        let ok = br#"{"files":{"rigel.toml":"x","requests/a.toml":"y"}}"#;
        assert_eq!(validate_bundle(ok), Ok(2));
        for bad in [
            &br#"{"files":{}}"#[..],
            br#"{"files":{"a.toml":"x"}}"#,
            br#"{"files":{"rigel.toml":"x","../evil":"y"}}"#,
            br#"{"files":{"rigel.toml":"x","/etc/passwd":"y"}}"#,
            br#"{"files":{"rigel.toml":"x","a\\b":"y"}}"#,
            br#"{"files":{"rigel.toml":"x","a//b":"y"}}"#,
            br#"{"files":{"rigel.toml":"x","C:x":"y"}}"#,
            b"not json",
        ] {
            assert!(
                validate_bundle(bad).is_err(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn label_rules() {
        assert!(labels_ok(&["prod".into(), "eu-west.1".into()]).is_ok());
        assert!(labels_ok(&["".into()]).is_err());
        assert!(labels_ok(&["a b".into()]).is_err());
        assert!(labels_ok(&vec!["x".to_string(); 17]).is_err());
    }
}
