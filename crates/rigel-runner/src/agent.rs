//! The pull loop: claim a job, run it, stream progress, upload results.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use uuid::Uuid;

use crate::client::{Api, is_status};
use crate::exec::{self, ExecConfig, Job, Outcome};

/// Runner settings.
#[derive(Clone)]
pub struct AgentConfig {
    /// Server base URL.
    pub url: String,
    /// Runner token (`rgr_...`).
    pub token: String,
    /// Local execution settings (policy files, work dir).
    pub exec: ExecConfig,
    /// Long-poll seconds per claim call (at most 25).
    pub wait_secs: u64,
}

/// What one poll did.
#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    /// Nothing to do.
    Idle,
    /// The server does not give this runner work (`draining`, `disabled`).
    NotAccepting(String),
    /// A job was run; the state the server recorded.
    Ran {
        /// Job id.
        job: Uuid,
        /// State after completion.
        state: String,
    },
}

#[derive(Deserialize)]
struct ClaimOut {
    job: Option<Job>,
    status: String,
}

/// A registered runner.
pub struct Agent {
    api: Api,
    cfg: AgentConfig,
}

impl Agent {
    /// Build an agent.
    pub fn new(cfg: AgentConfig) -> Result<Self> {
        Ok(Agent {
            api: Api::new(&cfg.url, Some(cfg.token.clone()))?,
            cfg,
        })
    }

    /// Claim one job (waiting up to `wait_secs`) and run it to completion.
    pub async fn poll_once(&self) -> Result<Poll> {
        let wait = self.cfg.wait_secs.min(25);
        let out: ClaimOut = self
            .api
            .post_t(
                "runner/claim",
                &json!({"wait_secs": wait}),
                Some(Duration::from_secs(wait + 30)),
            )
            .await?;
        let Some(job) = out.job else {
            return Ok(if out.status == "active" {
                Poll::Idle
            } else {
                Poll::NotAccepting(out.status)
            });
        };
        let id = job.id;
        let state = self.run_job(job).await?;
        Ok(Poll::Ran { job: id, state })
    }

    async fn run_job(&self, job: Job) -> Result<String> {
        let bundle = self
            .api
            .get_raw(&format!("runner/jobs/{}/snapshot", job.id))
            .await
            .context("fetching snapshot")?;
        let (tx, mut rx) = unbounded_channel::<String>();
        let cancel = Arc::new(AtomicBool::new(false));
        let cfg = self.cfg.exec.clone();
        let (c2, tx2) = (cancel.clone(), tx.clone());
        let attempt = job.attempt;
        let job_id = job.id;
        let deadline = Duration::from_secs(job.deadline_secs);
        let job = Arc::new(job);
        let j2 = job.clone();
        // The engine's futures are not `Send`: run the job on its own thread with a
        // private single-threaded runtime (which also keeps jobs from sharing a reactor).
        let mut task = tokio::task::spawn_blocking(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match rt {
                Ok(rt) => rt.block_on(exec::execute(&j2, &bundle, &cfg, tx2, c2)),
                Err(e) => Outcome {
                    outcome: "error",
                    error: Some(format!("cannot start runtime: {e}")),
                    error_kind: Some("infrastructure".into()),
                    summary: None,
                    artifacts: vec![],
                },
            }
        });
        drop(tx);

        let started = tokio::time::Instant::now();
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        let mut lost = false;
        let outcome: Outcome = loop {
            tokio::select! {
                res = &mut task => {
                    break res.unwrap_or_else(|e| Outcome {
                        outcome: "error",
                        error: Some(format!("run crashed: {e}")),
                        error_kind: Some("infrastructure".into()),
                        summary: None,
                        artifacts: vec![],
                    });
                }
                _ = tick.tick() => {
                    let mut lines = Vec::new();
                    while let Ok(l) = rx.try_recv() { lines.push(l); }
                    match self.progress(job_id, attempt, lines).await {
                        Ok(true) => cancel.store(true, Ordering::Relaxed),
                        Ok(false) => {}
                        Err(e) if is_status(&e, 409) || is_status(&e, 401) => {
                            // The server no longer considers the job ours: stop quietly.
                            lost = true;
                            cancel.store(true, Ordering::Relaxed);
                        }
                        Err(_) => {} // transient: the lease tolerates a few misses
                    }
                    if started.elapsed() > deadline {
                        cancel.store(true, Ordering::Relaxed);
                    }
                }
            }
        };
        // Flush what is left of the log.
        let mut lines = Vec::new();
        while let Ok(l) = rx.try_recv() {
            lines.push(l);
        }
        if !lost {
            let _ = self.progress(job_id, attempt, lines).await;
            let body = json!({
                "attempt": attempt,
                "outcome": outcome.outcome,
                "error": outcome.error,
                "error_kind": outcome.error_kind,
                "summary": outcome.summary,
                "artifacts": outcome.artifacts,
            });
            let r: Value = self
                .api
                .post(&format!("runner/jobs/{job_id}/complete"), &body)
                .await
                .context("uploading results")?;
            return Ok(r["state"].as_str().unwrap_or("unknown").to_string());
        }
        Ok("lost".into())
    }

    async fn progress(&self, job: Uuid, attempt: i32, lines: Vec<String>) -> Result<bool> {
        let v: Value = self
            .api
            .post(
                &format!("runner/jobs/{job}/progress"),
                &json!({"attempt": attempt, "lines": lines}),
            )
            .await?;
        Ok(v["stop"].as_bool().unwrap_or(false))
    }

    /// Poll until `stop` is set. A revoked runner (401) ends the loop with an error.
    pub async fn run_forever(&self, stop: Arc<AtomicBool>) -> Result<()> {
        while !stop.load(Ordering::Relaxed) {
            match self.poll_once().await {
                Ok(Poll::Idle | Poll::Ran { .. }) => {}
                Ok(Poll::NotAccepting(_)) => tokio::time::sleep(Duration::from_secs(5)).await,
                Err(e) if is_status(&e, 401) => {
                    anyhow::bail!("the server rejected this runner's credential (revoked?)")
                }
                Err(e) => {
                    eprintln!("rigel-runner: {e:#}");
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            }
        }
        Ok(())
    }
}
