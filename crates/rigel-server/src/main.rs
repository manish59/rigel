//! `rigel-server` binary: structured JSON logs, config from env.
//! `rigel-server healthcheck` probes `/healthz` (for container health checks).

use std::io::{Read, Write};
use std::net::TcpStream;

use rigel_server::{Config, serve};
use tracing_subscriber::EnvFilter;

fn healthcheck() -> anyhow::Result<()> {
    let port = std::env::var("RIGEL_BIND")
        .ok()
        .and_then(|b| b.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()))
        .unwrap_or(8080);
    let mut s = TcpStream::connect(("127.0.0.1", port))?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(3)))?;
    s.write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut buf = String::new();
    s.read_to_string(&mut buf)?;
    if buf.starts_with("HTTP/1.0 200") || buf.starts_with("HTTP/1.1 200") {
        Ok(())
    } else {
        anyhow::bail!("unhealthy")
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        return healthcheck();
    }
    if std::env::args().nth(1).as_deref() == Some("audit") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(rigel_server::audit::cli::run(&args).await);
    }
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_env("RIGEL_LOG").unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let cfg = Config::from_env()?;
    serve(cfg).await
}
