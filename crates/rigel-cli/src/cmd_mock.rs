//! `rigel mock`: serve a collection's saved examples over HTTP.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Args;
use rigel_model::fs::load_collection;

/// Arguments of `rigel mock`.
#[derive(Args)]
pub struct MockArgs {
    /// Collection directory.
    collection: PathBuf,
    /// Port to listen on (0 picks a free one).
    #[arg(long, default_value_t = 3000)]
    port: u16,
    /// Address to bind; loopback by default, pass 0.0.0.0 to expose it.
    #[arg(long, default_value = "127.0.0.1")]
    host: IpAddr,
    /// Misbehave on matching requests: `[METHOD ]PATH=KIND[:ARG][@N]` with KIND one of
    /// `latency:MS`, `status:CODE`, `drop`, `slow:MS`, `garbage`; `@N` limits it to the
    /// first N matching requests (repeatable).
    #[arg(long, value_name = "RULE")]
    fault: Vec<String>,
    /// Print every request as it arrives, with the route it matched and any fault.
    #[arg(long)]
    log: bool,
}

/// Parse `--fault` rules.
pub fn parse_faults(specs: &[String]) -> Result<Vec<rigel_mock::FaultRule>> {
    specs
        .iter()
        .map(|s| rigel_mock::FaultRule::parse(s).map_err(anyhow::Error::msg))
        .collect()
}

/// A mock running for the length of a `rigel run`; dropping it stops the server.
pub struct RunMock {
    /// Where it listens.
    pub addr: SocketAddr,
    /// Script backend for `pm.mock.*`.
    pub handler: std::sync::Arc<rigel_mock::MockHandler>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for RunMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Serve the examples of the collection in `dir` on loopback `port` (0 picks one).
pub async fn start_for_run(dir: &std::path::Path, port: u16, faults: &[String]) -> Result<RunMock> {
    let collection = load_collection(dir)?;
    let mock = rigel_mock::Mock::new(&collection, dir);
    if mock.is_empty() {
        eprintln!(
            "warning: --mock {}: no saved examples; every request will 404",
            dir.display()
        );
    }
    let traffic = mock.traffic();
    for rule in parse_faults(faults)? {
        traffic.add_fault(rule);
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let addr = SocketAddr::new(IpAddr::from([127, 0, 0, 1]), port);
    let task = tokio::spawn(async move {
        let _ = rigel_mock::serve(mock, addr, |a| {
            let _ = tx.send(a);
        })
        .await;
    });
    let addr = rx.await.context("mock server failed to start")?;
    Ok(RunMock {
        addr,
        handler: std::sync::Arc::new(rigel_mock::MockHandler::new(traffic)),
        task,
    })
}

/// Routes `pm.mock` calls to the mock and everything else to the capture servers.
#[derive(Debug)]
pub struct Composite {
    /// The run's mock, if `--mock` was given.
    pub mock: Option<std::sync::Arc<rigel_mock::MockHandler>>,
    /// The capture servers, if `--capture` was given.
    pub capture: Option<std::sync::Arc<dyn rigel_script::CaptureService>>,
}

impl rigel_script::CaptureService for Composite {
    fn call(
        &self,
        arg: serde_json::Value,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, String> {
        if rigel_mock::MockHandler::is_mock_call(&arg) {
            return match &self.mock {
                Some(m) => m.call(arg, timeout),
                None => Err("pm.mock is not enabled (use `rigel run --mock <dir>`)".into()),
            };
        }
        match &self.capture {
            Some(c) => c.call(arg, timeout),
            None => Err("capture servers are not enabled (use `rigel run --capture`)".into()),
        }
    }
}

/// Run the mock server until interrupted.
pub async fn run(args: MockArgs) -> Result<()> {
    let collection = load_collection(&args.collection)?;
    let mock = rigel_mock::Mock::new(&collection, &args.collection);
    if mock.is_empty() {
        eprintln!("warning: no saved examples in this collection; every request will 404");
    }
    let n = mock.len();
    let traffic = mock.traffic();
    for rule in parse_faults(&args.fault)? {
        eprintln!("fault: {}", rule.describe());
        traffic.add_fault(rule);
    }
    if args.log {
        tokio::spawn(async move {
            let mut seen = 0;
            loop {
                for c in traffic.calls_after(seen) {
                    seen = c.seq;
                    let fault = c
                        .fault
                        .as_deref()
                        .map_or(String::new(), |f| format!("  [{f}]"));
                    let route = c.matched.as_deref().unwrap_or("no match");
                    eprintln!("{} -> {} ({route}){fault}", c.label(), c.status);
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        });
    }
    rigel_mock::serve(mock, SocketAddr::new(args.host, args.port), |addr| {
        eprintln!("mocking {n} example(s) on http://{addr}");
    })
    .await
    .context("mock server failed")
}
