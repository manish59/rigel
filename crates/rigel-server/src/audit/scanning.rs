//! Server-side secret scanning policy: scan uploaded or synced collections, environments and
//! history, then warn or block per org. Upload/sync handlers call [`enforce`].

use rigel_secretscan::Finding;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::AppError;

/// What happens when a scan finds a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Do not scan.
    Off,
    /// Accept the upload, report findings.
    Warn,
    /// Reject the upload.
    Block,
}

impl Mode {
    /// Stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Warn => "warn",
            Mode::Block => "block",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "off" => Mode::Off,
            "block" => Mode::Block,
            _ => Mode::Warn,
        }
    }
}

/// Outcome of scanning one upload.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct ScanOutcome {
    /// Policy that applied.
    pub mode: Mode,
    /// Redacted findings (file, line, rule; never the secret).
    #[schema(value_type = Vec<Object>)]
    pub findings: Vec<Finding>,
    /// True when the policy says the upload must be rejected.
    pub blocked: bool,
}

/// The org's mode (default `warn`).
pub async fn mode(db: &PgPool, org: Uuid) -> Result<Mode, AppError> {
    let m: Option<String> =
        sqlx::query_scalar("SELECT mode FROM org_scan_policy WHERE org_id = $1")
            .bind(org)
            .fetch_optional(db)
            .await?;
    Ok(m.map_or(Mode::Warn, |m| Mode::parse(&m)))
}

/// Largest total upload scanned in one call.
const MAX_BYTES: usize = 8 * 1024 * 1024;

/// Scan `(path, content)` pairs under the org's policy without failing the caller.
pub async fn scan(
    db: &PgPool,
    org: Uuid,
    files: Vec<(String, String)>,
) -> Result<ScanOutcome, AppError> {
    let mode = mode(db, org).await?;
    if mode == Mode::Off {
        return Ok(ScanOutcome {
            mode,
            findings: vec![],
            blocked: false,
        });
    }
    if files.iter().map(|f| f.1.len()).sum::<usize>() > MAX_BYTES {
        return Err(AppError::bad("upload too large to scan"));
    }
    let findings = tokio::task::spawn_blocking(move || {
        files
            .iter()
            .flat_map(|(p, c)| rigel_secretscan::scan_text(p, c))
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|_| AppError::Internal("scan task failed".into()))?;
    let blocked = mode == Mode::Block && !findings.is_empty();
    Ok(ScanOutcome {
        mode,
        findings,
        blocked,
    })
}

/// Hook for upload and sync handlers: returns the findings (warn mode) or a 400 that names
/// each finding's file, line and rule (block mode). Findings are redacted either way.
pub async fn enforce(
    db: &PgPool,
    org: Uuid,
    files: Vec<(String, String)>,
) -> Result<ScanOutcome, AppError> {
    let out = scan(db, org, files).await?;
    if out.blocked {
        let first: Vec<String> = out
            .findings
            .iter()
            .take(5)
            .map(|f| format!("{}:{} {}", f.file, f.line, f.rule))
            .collect();
        return Err(AppError::bad(format!(
            "upload blocked by secret scanning ({} finding(s)): {}",
            out.findings.len(),
            first.join(", ")
        )));
    }
    Ok(out)
}
