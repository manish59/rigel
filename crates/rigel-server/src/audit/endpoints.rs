//! HTTP API of the audit-compliance lane: audit search, SIEM sinks and dead letters,
//! retention and legal hold, secret-scan policy. Every handler calls `rbac::authorize`.
//!
//! Reads use `AuditRead` (owner, admin, auditor). Changes use `OrgUpdate` (owner only):
//! turning off, redirecting or purging audit data is an owner decision.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::sinks::{self, Kind, SinkSpec};
use super::{AuditRecord, COLS, catalog, outbox, retention, row_to_record, scanning};
use crate::app::Shared;
use crate::auth::AuthCtx;
use crate::crypto;
use crate::error::{ApiResult, AppError};
use crate::rbac::{self, Action, ResourceRef};

const MAX_SINKS_PER_ORG: i64 = 10;

fn detail(ctx: &AuthCtx, v: Value) {
    ctx.slot.update(|a| a.detail = Some(v));
}

// ---------------------------------------------------------------- audit search

/// Search filters.
#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    /// Category (`auth`, `membership`, ...).
    pub category: Option<String>,
    /// Exact event name.
    pub event: Option<String>,
    /// `success`, `denied` or `failure`.
    pub outcome: Option<String>,
    /// Acting user id.
    pub actor_id: Option<Uuid>,
    /// Request id.
    pub request_id: Option<String>,
    /// Earliest time, RFC 3339.
    pub from: Option<chrono::DateTime<chrono::Utc>>,
    /// Latest time, RFC 3339.
    pub to: Option<chrono::DateTime<chrono::Utc>>,
    /// Return records below this `seq`.
    pub before_seq: Option<i64>,
    /// Page size (1 to 1000, default 100).
    pub limit: Option<i64>,
}

/// Search the org's audit records, newest first.
pub async fn search_audit(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Query(q): Query<SearchQuery>,
) -> ApiResult<Json<Vec<AuditRecord>>> {
    rbac::authorize(&st, &ctx, Action::AuditRead, &ResourceRef::org(org)).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM audit_log
         WHERE chain_id = $1 AND seq < $2
           AND ($3::text IS NULL OR category = $3)
           AND ($4::text IS NULL OR event = $4)
           AND ($5::text IS NULL OR outcome = $5)
           AND ($6::uuid IS NULL OR actor_id = $6)
           AND ($7::text IS NULL OR request_id = $7)
           AND ($8::bigint IS NULL OR ts_micros >= $8)
           AND ($9::bigint IS NULL OR ts_micros <= $9)
         ORDER BY seq DESC LIMIT $10"
    )))
    .bind(org)
    .bind(q.before_seq.unwrap_or(i64::MAX))
    .bind(q.category)
    .bind(q.event)
    .bind(q.outcome)
    .bind(q.actor_id)
    .bind(q.request_id)
    .bind(q.from.map(|t| t.timestamp_micros()))
    .bind(q.to.map(|t| t.timestamp_micros()))
    .bind(q.limit.unwrap_or(100).clamp(1, 1000))
    .fetch_all(&st.db)
    .await?;
    Ok(Json(
        rows.iter().map(row_to_record).collect::<Result<_, _>>()?,
    ))
}

/// The typed event catalog.
pub async fn list_event_types(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    rbac::authorize(&st, &ctx, Action::AuditRead, &ResourceRef::org(org)).await?;
    let events: Vec<Value> = catalog::CATALOG
        .iter()
        .map(|(m, r, n, c)| json!({"event": n, "category": c.as_str(), "method": m, "route": r}))
        .collect();
    Ok(Json(json!({ "events": events })))
}

// ---------------------------------------------------------------- SIEM sinks

/// A sink as returned by the API (never includes credentials).
#[derive(Debug, Serialize)]
pub struct SinkOut {
    /// Sink id.
    pub id: Uuid,
    /// Kind (`syslog`, `webhook`, `splunk`, `otlp`, `s3`).
    pub kind: String,
    /// Display name.
    pub name: String,
    /// Non-secret configuration.
    pub config: Value,
    /// Whether events are queued for this sink.
    pub enabled: bool,
    /// Whether a credential is stored.
    pub has_secret: bool,
    /// Events waiting for delivery.
    pub pending: i64,
    /// Dead-lettered events.
    pub dead: i64,
}

async fn sink_out(st: &Shared, org: Uuid, id: Option<Uuid>) -> Result<Vec<SinkOut>, AppError> {
    let rows = sqlx::query(
        "SELECT s.id, s.kind, s.name, s.config, s.enabled, s.secret_enc IS NOT NULL AS has_secret,
                (SELECT count(*) FROM siem_outbox o WHERE o.sink_id = s.id) AS pending,
                (SELECT count(*) FROM siem_dead_letter d WHERE d.sink_id = s.id) AS dead
         FROM siem_sinks s WHERE s.org_id = $1 AND ($2::uuid IS NULL OR s.id = $2) ORDER BY s.name",
    )
    .bind(org)
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| SinkOut {
            id: r.get("id"),
            kind: r.get("kind"),
            name: r.get("name"),
            config: r.get("config"),
            enabled: r.get("enabled"),
            has_secret: r.get("has_secret"),
            pending: r.get("pending"),
            dead: r.get("dead"),
        })
        .collect())
}

/// List the org's sinks.
pub async fn list_sinks(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<SinkOut>>> {
    rbac::authorize(&st, &ctx, Action::AuditRead, &ResourceRef::org(org)).await?;
    Ok(Json(sink_out(&st, org, None).await?))
}

/// Create-sink request.
#[derive(Debug, Deserialize)]
pub struct CreateSinkReq {
    /// Kind.
    pub kind: String,
    /// Name, unique in the org.
    pub name: String,
    /// Non-secret configuration.
    pub config: Value,
    /// Credential (HMAC key, HEC token, bearer token, or AWS credentials JSON).
    pub secret: Option<String>,
    /// Start enabled (default true).
    pub enabled: Option<bool>,
}

fn sink_name(n: &str) -> Result<String, AppError> {
    let n = n.trim();
    if n.is_empty() || n.len() > 64 || n.chars().any(char::is_control) {
        return Err(AppError::bad("name must be 1 to 64 characters"));
    }
    Ok(n.to_string())
}

/// Create a sink (owner only). The destination must pass the server's outbound rules.
pub async fn create_sink(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<CreateSinkReq>,
) -> ApiResult<(StatusCode, Json<SinkOut>)> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let kind = Kind::parse(&req.kind).ok_or_else(|| AppError::bad("unknown sink kind"))?;
    let name = sink_name(&req.name)?;
    let config =
        sinks::validate(kind, &req.config, req.secret.as_deref()).map_err(AppError::bad)?;
    sinks::check_egress(
        kind,
        &config,
        st.cfg.allow_insecure_idp,
        &st.cfg.outbound_allow,
    )
    .await
    .map_err(AppError::bad)?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM siem_sinks WHERE org_id = $1")
        .bind(org)
        .fetch_one(&st.db)
        .await?;
    if n >= MAX_SINKS_PER_ORG {
        return Err(AppError::Conflict("sink limit reached".into()));
    }
    let id = Uuid::new_v4();
    let enc = req
        .secret
        .as_deref()
        .map(|s| crypto::encrypt(&st.cfg.secret_key, id.as_bytes(), s))
        .transpose()?;
    sqlx::query(
        "INSERT INTO siem_sinks (id, org_id, kind, name, config, secret_enc, enabled, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(id)
    .bind(org)
    .bind(kind.as_str())
    .bind(&name)
    .bind(&config)
    .bind(enc)
    .bind(req.enabled.unwrap_or(true))
    .bind(ctx.user_id)
    .execute(&st.db)
    .await?;
    detail(
        &ctx,
        json!({"sink_id": id, "kind": kind.as_str(), "name": name}),
    );
    let out = sink_out(&st, org, Some(id)).await?.remove(0);
    Ok((StatusCode::CREATED, Json(out)))
}

/// Update-sink request; omitted fields keep their value.
#[derive(Debug, Deserialize)]
pub struct UpdateSinkReq {
    /// New name.
    pub name: Option<String>,
    /// Replacement configuration.
    pub config: Option<Value>,
    /// Replacement credential.
    pub secret: Option<String>,
    /// Enable or disable.
    pub enabled: Option<bool>,
}

/// Update a sink (owner only).
pub async fn update_sink(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, sink)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateSinkReq>,
) -> ApiResult<Json<SinkOut>> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let row = sqlx::query(
        "SELECT kind, name, config, secret_enc, enabled FROM siem_sinks WHERE id = $1 AND org_id = $2",
    )
    .bind(sink)
    .bind(org)
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::NotFound)?;
    let kind = Kind::parse(&row.get::<String, _>("kind"))
        .ok_or_else(|| AppError::Internal("bad sink kind".into()))?;
    let name = match &req.name {
        Some(n) => sink_name(n)?,
        None => row.get("name"),
    };
    let old_enc: Option<Vec<u8>> = row.get("secret_enc");
    let secret = match &req.secret {
        Some(s) => Some(s.clone()),
        None => outbox::decrypt_secret(&st, sink, old_enc.clone()),
    };
    let config = match &req.config {
        Some(c) => sinks::validate(kind, c, secret.as_deref()).map_err(AppError::bad)?,
        None => {
            let c: Value = row.get("config");
            sinks::validate(kind, &c, secret.as_deref()).map_err(AppError::bad)?
        }
    };
    sinks::check_egress(
        kind,
        &config,
        st.cfg.allow_insecure_idp,
        &st.cfg.outbound_allow,
    )
    .await
    .map_err(AppError::bad)?;
    let enc = match &req.secret {
        Some(s) => Some(crypto::encrypt(&st.cfg.secret_key, sink.as_bytes(), s)?),
        None => old_enc,
    };
    sqlx::query(
        "UPDATE siem_sinks SET name = $3, config = $4, secret_enc = $5, enabled = $6
         WHERE id = $1 AND org_id = $2",
    )
    .bind(sink)
    .bind(org)
    .bind(&name)
    .bind(&config)
    .bind(enc)
    .bind(req.enabled.unwrap_or_else(|| row.get("enabled")))
    .execute(&st.db)
    .await?;
    detail(
        &ctx,
        json!({"sink_id": sink, "name": name, "secret_changed": req.secret.is_some(), "enabled": req.enabled}),
    );
    Ok(Json(sink_out(&st, org, Some(sink)).await?.remove(0)))
}

/// Delete a sink and its pending events (owner only).
pub async fn delete_sink(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, sink)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let n = sqlx::query("DELETE FROM siem_sinks WHERE id = $1 AND org_id = $2")
        .bind(sink)
        .bind(org)
        .execute(&st.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    detail(&ctx, json!({"sink_id": sink}));
    Ok(StatusCode::NO_CONTENT)
}

/// Send a test event to a sink right away and report the result (owner only).
pub async fn test_sink(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, sink)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let row = sqlx::query(
        "SELECT kind, config, secret_enc FROM siem_sinks WHERE id = $1 AND org_id = $2",
    )
    .bind(sink)
    .bind(org)
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::NotFound)?;
    let kind = Kind::parse(&row.get::<String, _>("kind"))
        .ok_or_else(|| AppError::Internal("bad sink kind".into()))?;
    let spec = SinkSpec {
        kind,
        org_id: org,
        config: row.get("config"),
        secret: outbox::decrypt_secret(&st, sink, row.get("secret_enc")),
    };
    let now = chrono::Utc::now();
    let event = json!({
        "event_id": format!("test:{}", Uuid::new_v4()), "org_id": org, "seq": 0,
        "ts_micros": now.timestamp_micros(), "time": now.to_rfc3339(),
        "event": "siem.test", "category": "audit", "outcome": "success",
        "actor": "system:test", "detail": {}
    });
    let res = match sinks::check_egress(
        kind,
        &spec.config,
        st.cfg.allow_insecure_idp,
        &st.cfg.outbound_allow,
    )
    .await
    {
        Ok(()) => sinks::deliver(&st.http, &spec, &[event]).await,
        Err(e) => Err(e),
    };
    detail(&ctx, json!({"sink_id": sink, "ok": res.is_ok()}));
    Ok(Json(json!({"ok": res.is_ok(), "error": res.err()})))
}

/// Dead-letter paging.
#[derive(Debug, Deserialize)]
pub struct DeadQuery {
    /// Return rows with `id` below this.
    pub before_id: Option<i64>,
    /// Page size (1 to 500, default 100).
    pub limit: Option<i64>,
}

/// List dead-lettered events (payloads are the already-sanitised event JSON).
pub async fn list_dead_letters(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Query(q): Query<DeadQuery>,
) -> ApiResult<Json<Vec<Value>>> {
    rbac::authorize(&st, &ctx, Action::AuditRead, &ResourceRef::org(org)).await?;
    let rows = sqlx::query(
        "SELECT id, sink_id, event_id, attempts, last_error, dead_at, payload FROM siem_dead_letter
         WHERE org_id = $1 AND id < $2 ORDER BY id DESC LIMIT $3",
    )
    .bind(org)
    .bind(q.before_id.unwrap_or(i64::MAX))
    .bind(q.limit.unwrap_or(100).clamp(1, 500))
    .fetch_all(&st.db)
    .await?;
    Ok(Json(
        rows.iter()
            .map(|r| {
                json!({
                    "id": r.get::<i64, _>("id"),
                    "sink_id": r.get::<Uuid, _>("sink_id"),
                    "event_id": r.get::<String, _>("event_id"),
                    "attempts": r.get::<i32, _>("attempts"),
                    "last_error": r.get::<String, _>("last_error"),
                    "dead_at": r.get::<chrono::DateTime<chrono::Utc>, _>("dead_at"),
                    "payload": r.get::<Value, _>("payload"),
                })
            })
            .collect(),
    ))
}

/// Requeue request.
#[derive(Debug, Deserialize, Default)]
pub struct RequeueReq {
    /// Only this sink (default: all of the org's sinks).
    pub sink_id: Option<Uuid>,
}

/// Move dead-lettered events back to the outbox (owner only).
pub async fn requeue_dead_letters(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<RequeueReq>,
) -> ApiResult<Json<Value>> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let n = outbox::requeue_dead(&st.db, org, req.sink_id).await?;
    detail(&ctx, json!({"requeued": n, "sink_id": req.sink_id}));
    Ok(Json(json!({ "requeued": n })))
}

// ---------------------------------------------------------------- retention

/// Read the retention policy.
pub async fn get_retention(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<retention::Policy>> {
    rbac::authorize(&st, &ctx, Action::AuditRead, &ResourceRef::org(org)).await?;
    Ok(Json(retention::get(&st.db, org).await?))
}

/// Retention periods (the legal hold has its own endpoints).
#[derive(Debug, Deserialize)]
pub struct PutRetentionReq {
    /// Audit retention in days (at least 30), or null to keep forever.
    pub audit_days: Option<i32>,
    /// Run history retention in days.
    pub run_days: Option<i32>,
    /// Artifact retention in days.
    pub artifact_days: Option<i32>,
    /// Queue records to the SIEM sinks before deleting.
    pub export_before_purge: Option<bool>,
}

/// Set retention periods (owner only).
pub async fn put_retention(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<PutRetentionReq>,
) -> ApiResult<Json<retention::Policy>> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let mut p = retention::get(&st.db, org).await?;
    p.audit_days = req.audit_days;
    p.run_days = req.run_days;
    p.artifact_days = req.artifact_days;
    p.export_before_purge = req.export_before_purge.unwrap_or(false);
    retention::validate(&p).map_err(AppError::bad)?;
    sqlx::query(
        "INSERT INTO org_retention (org_id, audit_days, run_days, artifact_days, export_before_purge)
         VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT (org_id) DO UPDATE SET audit_days = EXCLUDED.audit_days, run_days = EXCLUDED.run_days,
           artifact_days = EXCLUDED.artifact_days, export_before_purge = EXCLUDED.export_before_purge,
           updated_at = now()",
    )
    .bind(org)
    .bind(p.audit_days)
    .bind(p.run_days)
    .bind(p.artifact_days)
    .bind(p.export_before_purge)
    .execute(&st.db)
    .await?;
    detail(
        &ctx,
        json!({"audit_days": p.audit_days, "run_days": p.run_days, "artifact_days": p.artifact_days,
               "export_before_purge": p.export_before_purge}),
    );
    Ok(Json(retention::get(&st.db, org).await?))
}

/// Legal-hold request.
#[derive(Debug, Deserialize)]
pub struct HoldReq {
    /// Why (shown in the audit trail).
    pub reason: String,
}

/// Place a legal hold: nothing is deleted while it is active (owner only).
pub async fn set_legal_hold(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<HoldReq>,
) -> ApiResult<Json<retention::Policy>> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let reason = req.reason.trim();
    if reason.is_empty() || reason.len() > 500 {
        return Err(AppError::bad("reason is required (up to 500 characters)"));
    }
    sqlx::query(
        "INSERT INTO org_retention (org_id, legal_hold, hold_reason, hold_set_by, hold_set_at)
         VALUES ($1, true, $2, $3, now())
         ON CONFLICT (org_id) DO UPDATE SET legal_hold = true, hold_reason = EXCLUDED.hold_reason,
           hold_set_by = EXCLUDED.hold_set_by, hold_set_at = now(), updated_at = now()",
    )
    .bind(org)
    .bind(reason)
    .bind(ctx.user_id)
    .execute(&st.db)
    .await?;
    detail(&ctx, json!({"reason": reason}));
    Ok(Json(retention::get(&st.db, org).await?))
}

/// Release the legal hold (owner only).
pub async fn release_legal_hold(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<retention::Policy>> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    sqlx::query(
        "UPDATE org_retention SET legal_hold = false, updated_at = now() WHERE org_id = $1",
    )
    .bind(org)
    .execute(&st.db)
    .await?;
    Ok(Json(retention::get(&st.db, org).await?))
}

/// Run the org's purge now (owner only). The daily job does the same.
pub async fn purge_now(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<retention::PurgeReport>> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    let rep = retention::purge_org(&st, org, chrono::Utc::now()).await?;
    detail(
        &ctx,
        json!({"audit_deleted": rep.audit_deleted, "skipped": rep.skipped}),
    );
    Ok(Json(rep))
}

// ---------------------------------------------------------------- secret scanning

/// Scan policy.
#[derive(Debug, Serialize, Deserialize)]
pub struct ScanPolicy {
    /// `off`, `warn` or `block`.
    pub mode: scanning::Mode,
}

/// Read the org's secret-scan policy.
pub async fn get_scan_policy(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<ScanPolicy>> {
    rbac::authorize(&st, &ctx, Action::OrgRead, &ResourceRef::org(org)).await?;
    Ok(Json(ScanPolicy {
        mode: scanning::mode(&st.db, org).await?,
    }))
}

/// Set the org's secret-scan policy (owner only).
pub async fn put_scan_policy(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<ScanPolicy>,
) -> ApiResult<Json<ScanPolicy>> {
    rbac::authorize(&st, &ctx, Action::OrgUpdate, &ResourceRef::org(org)).await?;
    sqlx::query(
        "INSERT INTO org_scan_policy (org_id, mode) VALUES ($1,$2)
         ON CONFLICT (org_id) DO UPDATE SET mode = EXCLUDED.mode, updated_at = now()",
    )
    .bind(org)
    .bind(req.mode.as_str())
    .execute(&st.db)
    .await?;
    detail(&ctx, json!({"mode": req.mode.as_str()}));
    Ok(Json(req))
}

/// One file to scan.
#[derive(Debug, Deserialize)]
pub struct ScanFile {
    /// Path used to label findings.
    pub path: String,
    /// Text content.
    pub content: String,
}

/// Scan request.
#[derive(Debug, Deserialize)]
pub struct ScanReq {
    /// Files (collections, environments, history entries).
    pub files: Vec<ScanFile>,
}

/// Scan content under the org's policy; findings are redacted (any org member).
pub async fn scan_content(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<ScanReq>,
) -> ApiResult<Json<scanning::ScanOutcome>> {
    rbac::authorize(&st, &ctx, Action::OrgRead, &ResourceRef::org(org)).await?;
    if req.files.len() > 2000 {
        return Err(AppError::bad("too many files"));
    }
    let out = scanning::scan(
        &st.db,
        org,
        req.files.into_iter().map(|f| (f.path, f.content)).collect(),
    )
    .await?;
    detail(
        &ctx,
        json!({
            "mode": out.mode.as_str(), "blocked": out.blocked, "findings": out.findings.len(),
            "locations": out.findings.iter().take(50)
                .map(|f| json!({"file": f.file, "line": f.line, "rule": f.rule})).collect::<Vec<_>>(),
        }),
    );
    Ok(Json(out))
}
