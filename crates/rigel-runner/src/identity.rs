//! The runner's saved identity (server URL, runner id and bearer token).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Contents of the identity file.
#[derive(Serialize, Deserialize)]
pub struct Identity {
    /// Server base URL.
    pub url: String,
    /// Runner id.
    pub runner_id: String,
    /// Org id.
    pub org_id: String,
    /// Bearer token (`rgr_...`): a credential, keep the file private.
    pub runner_token: String,
}

/// Default identity file: `$RIGEL_RUNNER_CONFIG` or `./rigel-runner.json`.
pub fn default_path() -> PathBuf {
    std::env::var_os("RIGEL_RUNNER_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("rigel-runner.json"))
}

/// Save the identity with owner-only permissions.
pub fn save(path: &Path, id: &Identity) -> Result<()> {
    let text = serde_json::to_vec_pretty(id)?;
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("writing {}", path.display()))?;
        f.write_all(&text)?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Load the identity.
pub fn load(path: &Path) -> Result<Identity> {
    let t = std::fs::read(path).with_context(|| {
        format!(
            "cannot read {} (run `rigel-runner register` first)",
            path.display()
        )
    })?;
    serde_json::from_slice(&t).context("bad identity file")
}
