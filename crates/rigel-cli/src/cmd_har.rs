//! `rigel run --har <file>`: write every exchange of the run as HAR 1.2.
//!
//! The run is wrapped in a network-log scope that collects exchanges in
//! memory (bodies cut to 1 MiB each); afterwards they are written masked
//! with every secret the run learned.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use rigel_engine::netlog::{self, Collect, NetScope, Source};

/// Body bytes kept per exchange in the HAR file.
const HAR_BODY_CAP: usize = 1024 * 1024;

/// Collects a run's exchanges when `--har` is given.
pub struct HarRecorder {
    sink: Option<Arc<Collect>>,
}

impl HarRecorder {
    /// Record only when `path` is set.
    pub fn new(path: Option<&Path>) -> Self {
        Self {
            sink: path.map(|_| Arc::new(Collect::with_body_cap(HAR_BODY_CAP))),
        }
    }

    /// Run `fut` with exchanges going to this recorder.
    pub async fn scope<F: Future>(&self, fut: F) -> F::Output {
        match &self.sink {
            Some(s) => netlog::scope(NetScope::new(Source::Runner).with_sink(s.clone()), fut).await,
            None => fut.await,
        }
    }

    /// Write the HAR file (masked with `secrets`); no-op without `--har`.
    pub fn write(&self, path: Option<&Path>, secrets: &[String]) -> Result<()> {
        let (Some(sink), Some(path)) = (&self.sink, path) else {
            return Ok(());
        };
        let entries = sink.take();
        netlog::har::write_har(path, &entries, secrets)
            .with_context(|| format!("writing {}", path.display()))
    }
}
