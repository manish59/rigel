//! Control plane for private runners: jobs, runner identity, secret delivery, artifacts.
//!
//! * **Jobs** (`api.rs`, `queue.rs`): a job is a content-addressed collection snapshot plus
//!   an environment name and options. The queue is a Postgres table claimed with
//!   `FOR UPDATE SKIP LOCKED`; states are `queued`, `claimed`, `running`, `succeeded`,
//!   `failed`, `cancelled` and `timed_out`. Per-org concurrency, deadlines, retries with
//!   exponential backoff, idempotency keys, cancellation and cron schedules are all
//!   server-side and driven by [`maintenance::tick`].
//! * **Runners** (`runner_auth.rs`, `runner_api.rs`): a runner registers once with a
//!   one-time org-scoped token and then authenticates with an opaque bearer token that is
//!   stored hashed and checked against the database on every request, so revocation is
//!   immediate. The server runs behind a TLS-terminating proxy, so a per-org mTLS CA kept
//!   in the server could not be enforced end to end; mTLS can still be required at the
//!   proxy in front of `/api/v1/runner/*`. See `docs/server.md`.
//! * **Secrets** (`secrets.rs`): resolved at claim time, delivered only in that response,
//!   and scrubbed from everything a runner uploads.
//! * **Artifacts** (`artifacts.rs`): reports stored in Postgres or under
//!   `RIGEL_ARTIFACT_DIR`, with per-org retention.

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, patch, post, put};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::ToSchema;

use crate::app::Shared;

pub mod api;
pub mod artifacts;
pub mod cron;
pub mod maintenance;
pub mod queue;
pub mod runner_api;
pub mod runner_auth;
pub mod secrets;

/// Largest collection snapshot bundle.
pub const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
/// Largest runner result upload (base64 inflates artifacts by a third).
pub const MAX_RESULT_BYTES: usize = 16 * 1024 * 1024;
/// How long a claim stays valid without a heartbeat or progress report.
pub const LEASE_SECS: i64 = 60;
/// Log lines kept per job (later lines are dropped).
pub const MAX_LOG_LINES: i64 = 20_000;
/// Longest stored log line, in characters.
pub const MAX_LOG_LINE_CHARS: usize = 4096;

/// Per-run options a submitter may set. Unknown fields are rejected.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct JobOptions {
    /// Run only this folder or request.
    #[serde(default)]
    pub folder: Option<String>,
    /// Iteration count.
    #[serde(default)]
    pub iterations: Option<u32>,
    /// Stop at the first failure.
    #[serde(default)]
    pub bail: bool,
    /// Pause between requests in milliseconds.
    #[serde(default)]
    pub delay_ms: Option<u64>,
    /// Seed for random data.
    #[serde(default)]
    pub seed: Option<u64>,
    /// Non-secret environment overrides (use `secret_refs` for secrets).
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    /// Retry the job when tests fail, not only on infrastructure errors.
    #[serde(default)]
    pub retry_failed: bool,
}

/// What a schedule submits each time it fires.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct JobTemplate {
    /// Snapshot hash from `POST .../job-snapshots`.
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
    /// Names of workspace secrets delivered to the runner.
    #[serde(default)]
    pub secret_refs: Vec<String>,
    /// Attempts including the first (1 to 10).
    #[serde(default)]
    pub max_attempts: Option<i32>,
    /// Base retry backoff in seconds.
    #[serde(default)]
    pub backoff_secs: Option<i32>,
    /// Seconds a single attempt may run.
    #[serde(default)]
    pub deadline_secs: Option<i32>,
}

/// Routes for users and tokens (org/workspace scoped, audited by the middleware).
pub fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/orgs/{org_id}/runner-tokens",
            post(api::create_runner_token),
        )
        .route("/orgs/{org_id}/runners", get(api::list_runners))
        .route(
            "/orgs/{org_id}/runners/{runner_id}",
            patch(api::update_runner).delete(api::revoke_runner),
        )
        .route(
            "/orgs/{org_id}/job-settings",
            get(api::get_settings).put(api::put_settings),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/runner-trust",
            put(api::put_runner_trust),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/runner-secrets",
            get(api::list_secrets),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/runner-secrets/{name}",
            put(api::put_secret).delete(api::delete_secret),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/job-snapshots",
            post(api::upload_snapshot).layer(DefaultBodyLimit::max(MAX_SNAPSHOT_BYTES + 1024)),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/jobs",
            get(api::list_jobs).post(api::submit_job),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/jobs/{job_id}",
            get(api::get_job),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/jobs/{job_id}/cancel",
            post(api::cancel_job),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/jobs/{job_id}/logs",
            get(api::job_logs),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/jobs/{job_id}/artifacts",
            get(api::list_artifacts),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/jobs/{job_id}/artifacts/{artifact_id}",
            get(api::download_artifact),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/job-schedules",
            get(api::list_schedules).post(api::create_schedule),
        )
        .route(
            "/orgs/{org_id}/workspaces/{ws_id}/job-schedules/{schedule_id}",
            delete(api::delete_schedule),
        )
}

/// Routes used by runners (their own credential, not a user session). Merged outside the
/// per-request audit layer: polling would flood the log, so significant events are
/// recorded explicitly in the org audit chain.
pub fn runner_routes() -> Router<Shared> {
    Router::new()
        .route("/runner/register", post(runner_api::register))
        .route("/runner/heartbeat", post(runner_api::heartbeat))
        .route("/runner/claim", post(runner_api::claim))
        .route(
            "/runner/jobs/{job_id}/snapshot",
            get(runner_api::job_snapshot),
        )
        .route("/runner/jobs/{job_id}/progress", post(runner_api::progress))
        .route(
            "/runner/jobs/{job_id}/complete",
            post(runner_api::complete).layer(DefaultBodyLimit::max(MAX_RESULT_BYTES)),
        )
}
