//! Runner credentials. Every runner request is authenticated against the database, so a
//! revoked runner is rejected on its very next call, and the org always comes from the
//! runner's own row, never from anything the runner sends.

use axum::http::{HeaderMap, header};
use sqlx::Row;
use uuid::Uuid;

use crate::app::Shared;
use crate::audit::{self, NewEvent};
use crate::crypto;
use crate::error::{ApiResult, AppError};

/// Prefix of runner bearer tokens.
pub const RUNNER_TOKEN_PREFIX: &str = "rgr_";
/// Prefix of one-time registration tokens.
pub const REGISTRATION_PREFIX: &str = "rgt_";

/// An authenticated runner.
#[derive(Debug, Clone)]
pub struct RunnerCtx {
    /// Runner id.
    pub id: Uuid,
    /// The org the runner belongs to (the only org it can ever see).
    pub org_id: Uuid,
    /// Display name.
    pub name: String,
    /// Labels granted at registration (or changed by an admin).
    pub labels: Vec<String>,
    /// `active`, `draining` or `disabled` (`revoked` never authenticates).
    pub status: String,
}

/// Authenticate a runner from `Authorization: Bearer rgr_...`.
pub async fn runner_authorize(st: &Shared, headers: &HeaderMap) -> ApiResult<RunnerCtx> {
    let tok = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|t| t.starts_with(RUNNER_TOKEN_PREFIX) && t.len() < 200)
        .ok_or(AppError::Unauthorized)?;
    let row = sqlx::query(
        "SELECT id, org_id, name, labels, status FROM runners
         WHERE token_hash = $1 AND status <> 'revoked'",
    )
    .bind(crypto::sha256(tok))
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::Unauthorized)?;
    Ok(RunnerCtx {
        id: row.try_get("id")?,
        org_id: row.try_get("org_id")?,
        name: row.try_get("name")?,
        labels: row.try_get("labels")?,
        status: row.try_get("status")?,
    })
}

/// A redeemed registration token.
pub struct Registration {
    /// Org the token was issued for.
    pub org_id: Uuid,
    /// Labels the token grants (empty = the runner may ask for any).
    pub labels: Vec<String>,
}

/// Redeem a one-time registration token atomically; a second use, an expired or an unknown
/// token all fail identically.
pub async fn registration_authorize(st: &Shared, token: &str) -> ApiResult<Registration> {
    if !token.starts_with(REGISTRATION_PREFIX) || token.len() > 200 {
        return Err(AppError::Unauthorized);
    }
    let row = sqlx::query(
        "UPDATE runner_registration_tokens SET used_at = now()
         WHERE token_hash = $1 AND used_at IS NULL AND expires_at > now()
         RETURNING org_id, labels",
    )
    .bind(crypto::sha256(token))
    .fetch_optional(&st.db)
    .await?
    .ok_or(AppError::Unauthorized)?;
    Ok(Registration {
        org_id: row.try_get("org_id")?,
        labels: row.try_get("labels")?,
    })
}

/// Record a runner event in the org's audit chain (secret-free detail only).
pub async fn audit_runner(
    st: &Shared,
    org: Uuid,
    actor: &str,
    action: &str,
    path: &str,
    detail: serde_json::Value,
) -> ApiResult<()> {
    audit::append(
        &st.db,
        NewEvent {
            chain_id: org,
            actor_id: None,
            actor: actor.chars().take(254).collect(),
            action: action.into(),
            method: "POST".into(),
            path: path.into(),
            status: 200,
            ip: "runner".into(),
            detail: detail.to_string(),
            event: action.into(),
            category: "jobs".into(),
            outcome: "success".into(),
            target: path.into(),
            user_agent: String::new(),
            request_id: String::new(),
        },
    )
    .await?;
    Ok(())
}
