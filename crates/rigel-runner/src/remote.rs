//! Client side of `rigel run --remote`: bundle a collection directory, submit it as a job,
//! stream its log and fetch the result.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::Api;

/// Largest bundle (matches the server limit).
pub const MAX_BUNDLE: usize = 8 * 1024 * 1024;

fn skip_dir(name: &str) -> bool {
    matches!(name, ".git" | ".rigel" | "target" | "node_modules")
}

fn walk(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, String>,
    skipped: &mut Vec<String>,
) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let ft = e.file_type()?;
        // Symlinks could point outside the collection: never followed.
        if ft.is_symlink() {
            skipped.push(format!("{name} (symlink)"));
        } else if ft.is_dir() {
            if !skip_dir(&name) {
                walk(root, &path, out, skipped)?;
            }
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if name == ".env" || name.starts_with(".env.") {
                skipped.push(format!("{rel} (secrets file)"));
                continue;
            }
            match std::fs::read_to_string(&path) {
                Ok(t) => {
                    out.insert(rel, t);
                }
                Err(_) => skipped.push(format!("{rel} (not UTF-8 text)")),
            }
        }
    }
    Ok(())
}

/// Bundle a collection directory as `{"files": {...}}`. Returns the JSON and the skipped
/// entries (symlinks, `.env` files, binaries).
pub fn bundle_dir(root: &Path) -> Result<(Vec<u8>, Vec<String>)> {
    if !root.join("rigel.toml").is_file() {
        bail!("{} is not a collection (no rigel.toml)", root.display());
    }
    let mut files = BTreeMap::new();
    let mut skipped = Vec::new();
    walk(root, root, &mut files, &mut skipped)?;
    let bytes = serde_json::to_vec(&json!({ "files": files }))?;
    if bytes.len() > MAX_BUNDLE {
        bail!(
            "collection is {} bytes; the limit is {MAX_BUNDLE}",
            bytes.len()
        );
    }
    Ok((bytes, skipped))
}

/// What to run remotely.
pub struct RemoteJob {
    /// Server base URL.
    pub url: String,
    /// API token (`rgl_...`).
    pub token: String,
    /// Org id.
    pub org: String,
    /// Workspace id.
    pub workspace: String,
    /// Runner labels the job needs.
    pub labels: Vec<String>,
    /// Environment name.
    pub environment: Option<String>,
    /// Secret names to deliver.
    pub secret_refs: Vec<String>,
    /// Run options (see the server's `JobOptions`).
    pub options: Value,
    /// Seconds one attempt may run.
    pub deadline_secs: Option<i32>,
    /// Idempotency key.
    pub idempotency_key: Option<String>,
}

/// Final answer.
pub struct RemoteResult {
    /// Job id.
    pub job: String,
    /// Final state.
    pub state: String,
    /// Failure reason, if any.
    pub error: Option<String>,
    /// Run summary.
    pub summary: Option<Value>,
}

impl RemoteResult {
    /// The job succeeded.
    pub fn success(&self) -> bool {
        self.state == "succeeded"
    }
}

#[derive(Deserialize)]
struct LogLine {
    id: i64,
    line: String,
}

/// Upload, submit, stream logs until the job ends and return its final state.
pub async fn run(
    dir: &Path,
    job: &RemoteJob,
    mut on_line: impl FnMut(&str),
) -> Result<RemoteResult> {
    let api = Api::new(&job.url, Some(job.token.clone()))?;
    let base = format!("orgs/{}/workspaces/{}", job.org, job.workspace);
    let (bundle, skipped) = bundle_dir(dir)?;
    for s in skipped {
        on_line(&format!("not uploaded: {s}"));
    }
    let snap: Value = api
        .post_raw(&format!("{base}/job-snapshots"), bundle)
        .await
        .context("uploading collection")?;
    let hash = snap["hash"]
        .as_str()
        .context("no snapshot hash")?
        .to_string();
    let body = json!({
        "snapshot": hash,
        "environment": job.environment,
        "options": job.options,
        "labels": job.labels,
        "secret_refs": job.secret_refs,
        "deadline_secs": job.deadline_secs,
        "idempotency_key": job.idempotency_key,
    });
    let created: Value = api
        .post(&format!("{base}/jobs"), &body)
        .await
        .context("submitting job")?;
    let id = created["id"].as_str().context("no job id")?.to_string();
    on_line(&format!("job {id} queued"));
    let mut after = 0i64;
    loop {
        let lines: Vec<LogLine> = api
            .get(&format!("{base}/jobs/{id}/logs?after={after}"))
            .await
            .unwrap_or_default();
        for l in lines {
            after = after.max(l.id);
            on_line(&l.line);
        }
        let j: Value = api.get(&format!("{base}/jobs/{id}")).await?;
        let state = j["state"].as_str().unwrap_or("unknown").to_string();
        if matches!(
            state.as_str(),
            "succeeded" | "failed" | "cancelled" | "timed_out"
        ) {
            // Drain lines written between the last poll and completion.
            let lines: Vec<LogLine> = api
                .get(&format!("{base}/jobs/{id}/logs?after={after}"))
                .await
                .unwrap_or_default();
            for l in lines {
                on_line(&l.line);
            }
            return Ok(RemoteResult {
                job: id,
                state,
                error: j["error"].as_str().map(str::to_string),
                summary: j.get("summary").filter(|s| !s.is_null()).cloned(),
            });
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
    }
}

/// Download one artifact of a finished job by name (for example `junit.xml`).
pub async fn download(job: &RemoteJob, id: &str, name: &str) -> Result<Vec<u8>> {
    let api = Api::new(&job.url, Some(job.token.clone()))?;
    let base = format!("orgs/{}/workspaces/{}/jobs/{id}", job.org, job.workspace);
    let list: Vec<Value> = api.get(&format!("{base}/artifacts")).await?;
    let a = list
        .iter()
        .find(|a| a["name"] == name)
        .with_context(|| format!("no artifact named {name}"))?;
    api.get_raw(&format!(
        "{base}/artifacts/{}",
        a["id"].as_str().unwrap_or("")
    ))
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundles_text_and_skips_secrets_and_git() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("rigel.toml"), "name='x'").unwrap();
        std::fs::create_dir_all(d.path().join("requests")).unwrap();
        std::fs::write(d.path().join("requests/a.toml"), "a").unwrap();
        std::fs::write(d.path().join(".env"), "TOKEN=1").unwrap();
        std::fs::create_dir_all(d.path().join(".git")).unwrap();
        std::fs::write(d.path().join(".git/config"), "x").unwrap();
        std::fs::write(d.path().join("blob.bin"), [0xff, 0xfe]).unwrap();
        let (b, skipped) = bundle_dir(d.path()).unwrap();
        let v: Value = serde_json::from_slice(&b).unwrap();
        let files = v["files"].as_object().unwrap();
        assert!(files.contains_key("rigel.toml") && files.contains_key("requests/a.toml"));
        assert_eq!(files.len(), 2);
        assert_eq!(skipped.len(), 2);
        assert!(bundle_dir(&d.path().join("requests")).is_err());
    }
}
