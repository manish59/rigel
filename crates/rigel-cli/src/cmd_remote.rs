//! `rigel run --remote <server>`: submit the collection as a job to a team server's private
//! runners, stream its log and write the reports the runner produced.

use anyhow::{Result, bail};
use rigel_runner::remote::{self, RemoteJob};
use serde_json::{Value, json};

use crate::{Reporter, RunArgs};

/// Flags for running on a private runner.
#[derive(clap::Args, Default)]
pub struct RemoteOpts {
    /// Run on a team server's private runner instead of this machine: the server URL.
    #[arg(long, value_name = "URL")]
    pub remote: Option<String>,
    /// Runner labels the job needs (comma separated or repeated).
    #[arg(long = "runner-label", value_delimiter = ',', requires = "remote")]
    pub runner_label: Vec<String>,
    /// Org id on the server (default: `$RIGEL_ORG`).
    #[arg(long, requires = "remote")]
    pub org: Option<String>,
    /// Workspace id on the server (default: `$RIGEL_WORKSPACE`).
    #[arg(long, requires = "remote")]
    pub workspace: Option<String>,
    /// API token (`rgl_...`); default: `$RIGEL_TOKEN`.
    #[arg(long = "server-token", requires = "remote")]
    pub server_token: Option<String>,
    /// Names of workspace secrets to deliver to the runner (repeatable).
    #[arg(long = "remote-secret", requires = "remote")]
    pub remote_secret: Vec<String>,
    /// Seconds the job may run before the server times it out.
    #[arg(long = "remote-deadline", value_name = "SECS", requires = "remote")]
    pub remote_deadline: Option<i32>,
}

fn pick(flag: &Option<String>, var: &str, what: &str) -> Result<String> {
    flag.clone()
        .or_else(|| std::env::var(var).ok().filter(|v| !v.is_empty()))
        .ok_or_else(|| anyhow::anyhow!("{what} is required (flag or ${var})"))
}

/// Run `args` remotely; `Ok(false)` when the job did not succeed.
pub async fn run(args: &RunArgs, json_out: bool) -> Result<bool> {
    let o = &args.remote;
    let Some(url) = o.remote.clone() else {
        bail!("--remote needs a server URL");
    };
    let [collection] = args.collection.as_slice() else {
        bail!("--remote takes a single collection");
    };
    let job = RemoteJob {
        url,
        token: pick(&o.server_token, "RIGEL_TOKEN", "--server-token")?,
        org: pick(&o.org, "RIGEL_ORG", "--org")?,
        workspace: pick(&o.workspace, "RIGEL_WORKSPACE", "--workspace")?,
        labels: o.runner_label.clone(),
        environment: args.environment.clone(),
        secret_refs: o.remote_secret.clone(),
        options: json!({
            "folder": args.folder,
            "iterations": (args.iterations > 0).then_some(args.iterations),
            "bail": args.bail,
            "delay_ms": args.delay,
            "seed": args.seed,
            "env_vars": crate::parse_kv(&args.env_vars)?,
        }),
        deadline_secs: o.remote_deadline,
        idempotency_key: None,
    };
    let result = remote::run(collection, &job, |l| {
        if !json_out {
            eprintln!("{l}");
        }
    })
    .await?;

    // Fetch the reports the runner produced for the reporters that were asked for.
    for (rep, name, path) in [
        (Reporter::Json, "report.json", &args.report_json),
        (Reporter::Junit, "junit.xml", &args.report_junit),
        (Reporter::Html, "report.html", &args.report_html),
    ] {
        if args.reporters.contains(&rep) {
            match remote::download(&job, &result.job, name).await {
                Ok(bytes) => {
                    std::fs::write(path, bytes)?;
                    if !json_out {
                        eprintln!("wrote {}", path.display());
                    }
                }
                Err(e) => eprintln!("warning: could not fetch {name}: {e:#}"),
            }
        }
    }
    let ok = result.success();
    if json_out {
        crate::json_out::emit(
            "run",
            ok,
            &json!({
                "remote": true,
                "job": result.job,
                "state": result.state,
                "error": result.error,
                "summary": result.summary.unwrap_or(Value::Null),
            }),
            &[],
        );
    } else {
        eprintln!(
            "job {}: {}{}",
            result.job,
            result.state,
            result
                .error
                .as_deref()
                .map(|e| format!(" ({e})"))
                .unwrap_or_default()
        );
    }
    Ok(ok)
}
