//! `rigel-runner`: `register` once with a one-time token, then `run` to pull and execute jobs.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use clap::{Parser, Subcommand};
use rigel_runner::identity::{self, Identity};
use rigel_runner::{Agent, AgentConfig, ExecConfig, Poll, client};

#[derive(Parser)]
#[command(name = "rigel-runner", version, about = "Rigel private runner")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Exchange a one-time registration token for a runner identity.
    Register {
        /// Server base URL.
        #[arg(long)]
        url: String,
        /// Registration token (`rgt_...`) created by an org admin.
        #[arg(long)]
        token: Option<String>,
        /// Comma-separated labels (must be within the token's labels, if it has any).
        #[arg(long, value_delimiter = ',')]
        labels: Vec<String>,
        /// Runner name (default: the host name).
        #[arg(long)]
        name: Option<String>,
        /// Where to save the identity (default `./rigel-runner.json`, or `$RIGEL_RUNNER_CONFIG`).
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Pull jobs from the server and run them.
    Run {
        /// Identity file written by `register`.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Extra policy file merged with the org policy (repeatable; can only restrict).
        #[arg(long = "policy")]
        policy: Vec<PathBuf>,
        /// Parent directory for per-job scratch directories.
        #[arg(long)]
        work_dir: Option<PathBuf>,
        /// Run at most one job, then exit.
        #[arg(long)]
        once: bool,
    },
}

fn host_name() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "runner".into())
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Cmd::Register {
            url,
            token,
            labels,
            name,
            config,
        } => {
            let name = name.unwrap_or_else(host_name);
            let token = token
                .or_else(|| std::env::var("RIGEL_RUNNER_REGISTRATION_TOKEN").ok())
                .ok_or_else(|| {
                    anyhow::anyhow!("--token or $RIGEL_RUNNER_REGISTRATION_TOKEN is required")
                })?;
            let v = client::register(&url, &token, &name, &labels).await?;
            let path = config.unwrap_or_else(identity::default_path);
            identity::save(
                &path,
                &Identity {
                    url,
                    runner_id: v["runner_id"].as_str().unwrap_or_default().into(),
                    org_id: v["org_id"].as_str().unwrap_or_default().into(),
                    runner_token: v["runner_token"].as_str().unwrap_or_default().into(),
                },
            )?;
            println!(
                "registered runner {} (labels: {}); identity saved to {}",
                v["runner_id"].as_str().unwrap_or("?"),
                v["labels"]
                    .as_array()
                    .map(|a| a
                        .iter()
                        .filter_map(|l| l.as_str())
                        .collect::<Vec<_>>()
                        .join(","))
                    .unwrap_or_default(),
                path.display()
            );
            Ok(())
        }
        Cmd::Run {
            config,
            policy,
            work_dir,
            once,
        } => {
            let id = identity::load(&config.unwrap_or_else(identity::default_path))?;
            let agent = Agent::new(AgentConfig {
                url: id.url,
                token: id.runner_token,
                exec: ExecConfig {
                    policy_files: policy,
                    work_dir,
                },
                wait_secs: 20,
            })?;
            if once {
                loop {
                    match agent.poll_once().await? {
                        Poll::Ran { job, state } => {
                            println!("job {job}: {state}");
                            return Ok(());
                        }
                        Poll::Idle => {}
                        Poll::NotAccepting(s) => {
                            anyhow::bail!("the server is not giving this runner work (status {s})")
                        }
                    }
                }
            }
            let stop = Arc::new(AtomicBool::new(false));
            let s2 = stop.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                eprintln!("rigel-runner: stopping after the current job");
                s2.store(true, Ordering::Relaxed);
            });
            agent.run_forever(stop).await
        }
    }
}
