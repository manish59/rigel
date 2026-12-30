//! Download an asset into a resumable temp file and verify its size and SHA-256.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt as _;
use url::Url;

use crate::UpdateError;
use crate::check::{Release, secure_url};
use crate::manifest::Asset;

/// What is happening to an update. Only [`Stage::Downloading`] moves the byte count and
/// can be cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Receiving bytes.
    Downloading,
    /// Checking the size and SHA-256.
    Verifying,
    /// Unpacking the verified file next to the installed one.
    Preparing,
}

/// Shared progress and cancel flag for a download.
#[derive(Debug, Default)]
pub struct Progress {
    /// Bytes on disk so far.
    pub done: AtomicU64,
    /// Expected total.
    pub total: AtomicU64,
    /// Set to stop; the partial file is kept for resuming.
    pub cancel: AtomicBool,
    stage: AtomicU8,
}

impl Progress {
    /// The current step.
    pub fn stage(&self) -> Stage {
        match self.stage.load(Ordering::Relaxed) {
            1 => Stage::Verifying,
            2 => Stage::Preparing,
            _ => Stage::Downloading,
        }
    }

    /// Move to `stage`, for whoever is showing progress.
    pub fn set_stage(&self, stage: Stage) {
        self.stage.store(stage as u8, Ordering::Relaxed);
    }

    /// Fraction done, 0.0..=1.0.
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Ordering::Relaxed);
        if t == 0 {
            0.0
        } else {
            (self.done.load(Ordering::Relaxed) as f64 / t as f64).clamp(0.0, 1.0) as f32
        }
    }
}

/// A safe local file name for a release asset (the URL's last segment, sanitized).
pub fn file_name(release: &Release) -> String {
    let seg = Url::parse(&release.asset.url)
        .ok()
        .and_then(|u| u.path_segments()?.next_back().map(str::to_owned))
        .unwrap_or_default();
    let clean: String = seg
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let clean = clean.trim_start_matches('.').to_owned();
    if clean.is_empty() {
        format!("rigel-update-{}", release.version)
    } else {
        clean
    }
}

/// Lowercase hex SHA-256 of a file (blocking).
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(crate::hex::encode(&h.finalize()))
}

/// Check a file against the manifest's size and SHA-256 (blocking).
pub fn verify_file(path: &Path, asset: &Asset) -> Result<(), UpdateError> {
    let len = std::fs::metadata(path)?.len();
    if len != asset.size {
        return Err(UpdateError::Size {
            expected: asset.size,
            got: len,
        });
    }
    let got = sha256_file(path)?;
    if !got.eq_ignore_ascii_case(&asset.sha256) {
        return Err(UpdateError::Hash {
            expected: asset.sha256.to_ascii_lowercase(),
            got,
        });
    }
    Ok(())
}

async fn verify_async(path: PathBuf, asset: Asset) -> Result<(), UpdateError> {
    tokio::task::spawn_blocking(move || verify_file(&path, &asset))
        .await
        .map_err(|e| UpdateError::Io(e.to_string()))?
}

fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// Download `asset` to `dest`, resuming a `dest.part` left by an earlier attempt when the
/// server supports ranges. Returns only after the size and SHA-256 match; a mismatch
/// deletes the file.
pub async fn download(
    client: &reqwest::Client,
    asset: &Asset,
    dest: &Path,
    progress: &Progress,
) -> Result<PathBuf, UpdateError> {
    let url = Url::parse(&asset.url).map_err(|e| UpdateError::Manifest(e.to_string()))?;
    if !secure_url(&url) {
        return Err(UpdateError::Insecure(asset.url.clone()));
    }
    progress.total.store(asset.size, Ordering::Relaxed);
    if let Some(dir) = dest.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    // A finished, verified file from an earlier run.
    if tokio::fs::try_exists(dest).await.unwrap_or(false) {
        progress.set_stage(Stage::Verifying);
        if verify_async(dest.to_owned(), asset.clone()).await.is_ok() {
            progress.done.store(asset.size, Ordering::Relaxed);
            return Ok(dest.to_owned());
        }
        let _ = tokio::fs::remove_file(dest).await;
        progress.set_stage(Stage::Downloading);
    }
    let part = part_path(dest);
    let mut have = match tokio::fs::metadata(&part).await {
        Ok(m) if m.len() < asset.size => m.len(),
        Ok(_) => {
            let _ = tokio::fs::remove_file(&part).await;
            0
        }
        Err(_) => 0,
    };
    let mut req = client.get(url.clone());
    if have > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
    }
    let net = |e: reqwest::Error| UpdateError::Network(e.without_url().to_string());
    let mut resp = req.send().await.map_err(net)?;
    let status = resp.status();
    let mut file = if have > 0 && status == reqwest::StatusCode::PARTIAL_CONTENT {
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(&part)
            .await?
    } else if status.is_success() {
        have = 0;
        tokio::fs::File::create(&part).await?
    } else {
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            let _ = tokio::fs::remove_file(&part).await;
        }
        return Err(UpdateError::Http {
            url: asset.url.clone(),
            status: status.as_u16(),
        });
    };
    progress.done.store(have, Ordering::Relaxed);
    let mut written = have;
    loop {
        if progress.cancel.load(Ordering::Relaxed) {
            file.flush().await?;
            return Err(UpdateError::Cancelled);
        }
        let Some(chunk) = resp.chunk().await.map_err(net)? else {
            break;
        };
        written += chunk.len() as u64;
        if written > asset.size {
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(UpdateError::Size {
                expected: asset.size,
                got: written,
            });
        }
        file.write_all(&chunk).await?;
        progress.done.store(written, Ordering::Relaxed);
    }
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    if written < asset.size {
        // Keep the partial file: the next attempt resumes from here.
        return Err(UpdateError::Network(format!(
            "download ended early ({written} of {} bytes); try again to resume",
            asset.size
        )));
    }
    progress.set_stage(Stage::Verifying);
    if let Err(e) = verify_async(part.clone(), asset.clone()).await {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e);
    }
    tokio::fs::rename(&part, dest).await?;
    Ok(dest.to_owned())
}
