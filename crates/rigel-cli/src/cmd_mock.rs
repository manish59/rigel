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
}

/// Run the mock server until interrupted.
pub async fn run(args: MockArgs) -> Result<()> {
    let collection = load_collection(&args.collection)?;
    let mock = rigel_mock::Mock::new(&collection, &args.collection);
    if mock.is_empty() {
        eprintln!("warning: no saved examples in this collection; every request will 404");
    }
    let n = mock.len();
    rigel_mock::serve(mock, SocketAddr::new(args.host, args.port), |addr| {
        eprintln!("mocking {n} example(s) on http://{addr}");
    })
    .await
    .context("mock server failed")
}
