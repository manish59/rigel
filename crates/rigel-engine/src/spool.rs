//! Large response bodies kept in a file instead of memory, and live transfer
//! progress of a send.
//!
//! A caller (the desktop app) runs a send inside [`scope`] with a [`Transfer`]:
//! with a [`SpoolConfig`], response bodies larger than its threshold are
//! written to a file in its directory as they stream in, and the response
//! carries a [`SpooledBody`] (path + size) plus the first [`PREVIEW_BYTES`] in
//! memory; with a [`Progress`], bytes sent and received and the first page of
//! the body are published while the send runs. Without a scope nothing
//! changes: bodies stay in memory, as the CLI and the runner expect.
//!
//! Spool files are deleted when the last [`SpooledBody`] handle drops, and
//! [`clean_stale`] removes those a previous process left behind.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bytes::Bytes;
use rigel_script::Header;

/// Bytes of a spooled body kept in memory (the first page).
pub const PREVIEW_BYTES: usize = 64 * 1024;

/// Largest spooled body scripts, extraction rules and contract checks read
/// back into memory (`pm.response.text()` / `json()`).
pub const SCRIPT_BODY_LIMIT: u64 = 64 * 1024 * 1024;

/// Default spool threshold: bodies above this go to a file.
pub const DEFAULT_THRESHOLD: u64 = 5 * 1024 * 1024;

/// File extension of spool files.
const EXT: &str = "spool";

/// Where and from what size response bodies are spooled.
#[derive(Debug, Clone)]
pub struct SpoolConfig {
    /// Directory of the spool files (created on first use).
    pub dir: PathBuf,
    /// Bodies larger than this many bytes are spooled.
    pub threshold: u64,
}

/// A response body in a file. The file is deleted when the last handle drops.
#[derive(Debug)]
pub struct SpooledBody {
    path: PathBuf,
    size: u64,
}

impl SpooledBody {
    /// Path of the file holding the whole (decoded) body.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Body size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The whole body in memory, refused above `limit` bytes. Blocking.
    pub fn read_blocking(&self, limit: u64) -> Result<Bytes, String> {
        self.check(limit)?;
        std::fs::read(&self.path)
            .map(Bytes::from)
            .map_err(|e| format!("cannot read the response body file: {e}"))
    }

    /// The whole body in memory, refused above `limit` bytes.
    pub async fn read(&self, limit: u64) -> Result<Bytes, String> {
        self.check(limit)?;
        tokio::fs::read(&self.path)
            .await
            .map(Bytes::from)
            .map_err(|e| format!("cannot read the response body file: {e}"))
    }

    fn check(&self, limit: u64) -> Result<(), String> {
        if self.size > limit {
            return Err(too_big_for_scripts(self.size, limit));
        }
        Ok(())
    }
}

/// The message scripts get for a body above the script limit.
pub fn too_big_for_scripts(size: u64, limit: u64) -> String {
    format!(
        "the response body is {} MB, above the {} MB limit for scripts: \
         pm.response.text() and pm.response.json() are not available (status, headers \
         and size are)",
        size.div_ceil(1024 * 1024),
        limit / (1024 * 1024)
    )
}

impl Drop for SpooledBody {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The response head and first page, published as soon as they arrive.
#[derive(Debug, Clone, Default)]
pub struct Head {
    /// Status code.
    pub status: u16,
    /// Response headers.
    pub headers: Vec<Header>,
    /// The first [`PREVIEW_BYTES`] of the body received so far.
    pub first: Bytes,
}

/// Live progress of one send (shared with the UI; all counters are atomic).
#[derive(Debug)]
pub struct Progress {
    started: Instant,
    sent: AtomicU64,
    upload: AtomicU64,
    received: AtomicU64,
    /// `Content-Length` of the response, `u64::MAX` when unknown.
    expected: AtomicU64,
    head: Mutex<Option<Head>>,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            sent: AtomicU64::new(0),
            upload: AtomicU64::new(0),
            received: AtomicU64::new(0),
            expected: AtomicU64::new(u64::MAX),
            head: Mutex::new(None),
        }
    }
}

/// A snapshot of [`Progress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProgressSnapshot {
    /// Milliseconds since the send started.
    pub elapsed_ms: u64,
    /// Request body bytes handed to the connection.
    pub sent: u64,
    /// Request body size, when known (0: none or unknown).
    pub upload: u64,
    /// Response body bytes received (decoded).
    pub received: u64,
    /// Response `Content-Length`, when the server sent one.
    pub expected: Option<u64>,
    /// Response headers arrived.
    pub has_head: bool,
}

impl Progress {
    /// A progress counter starting now.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The counters now.
    pub fn snapshot(&self) -> ProgressSnapshot {
        let e = self.expected.load(Ordering::Relaxed);
        ProgressSnapshot {
            elapsed_ms: self.started.elapsed().as_millis() as u64,
            sent: self.sent.load(Ordering::Relaxed),
            upload: self.upload.load(Ordering::Relaxed),
            received: self.received.load(Ordering::Relaxed),
            expected: (e != u64::MAX).then_some(e),
            has_head: self
                .head
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some(),
        }
    }

    /// The response head and first page, once headers arrived.
    pub fn head(&self) -> Option<Head> {
        self.head.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn add_sent(&self, n: u64) {
        self.sent.fetch_add(n, Ordering::Relaxed);
    }

    pub(crate) fn set_upload(&self, n: u64) {
        self.upload.store(n, Ordering::Relaxed);
        self.sent.store(0, Ordering::Relaxed);
    }

    pub(crate) fn set_head(&self, status: u16, headers: &[Header], expected: Option<u64>) {
        self.expected
            .store(expected.unwrap_or(u64::MAX), Ordering::Relaxed);
        self.received.store(0, Ordering::Relaxed);
        *self.head.lock().unwrap_or_else(|e| e.into_inner()) = Some(Head {
            status,
            headers: headers.to_vec(),
            first: Bytes::new(),
        });
    }

    /// `n` more body bytes arrived; `first` is the body's first page so far
    /// (only passed while it is still growing).
    pub(crate) fn add_received(&self, n: u64, first: Option<&[u8]>) {
        self.received.fetch_add(n, Ordering::Relaxed);
        if let Some(f) = first
            && let Some(h) = self.head.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        {
            h.first = Bytes::copy_from_slice(&f[..f.len().min(PREVIEW_BYTES)]);
        }
    }
}

/// What the sends inside a [`scope`] do with large bodies and progress.
#[derive(Debug, Clone, Default)]
pub struct Transfer {
    /// Spool large response bodies (`None`: keep them in memory).
    pub spool: Option<Arc<SpoolConfig>>,
    /// Publish progress here.
    pub progress: Option<Arc<Progress>>,
}

tokio::task_local! {
    static TRANSFER: Transfer;
}

/// Run `fut` with `t` for the sends it makes (scripts' `pm.sendRequest`
/// sends are never spooled and do not count as progress).
pub async fn scope<F: std::future::Future>(t: Transfer, fut: F) -> F::Output {
    TRANSFER.scope(t, fut).await
}

/// The transfer settings of the current task.
pub(crate) fn current() -> Transfer {
    TRANSFER.try_with(Clone::clone).unwrap_or_default()
}

/// Run `fut` with no spooling and no progress (script sends).
pub(crate) async fn plain<F: std::future::Future>(fut: F) -> F::Output {
    if TRANSFER.try_with(|_| ()).is_ok() {
        TRANSFER.scope(Transfer::default(), fut).await
    } else {
        fut.await
    }
}

/// A new, unique spool file path in `dir`.
pub(crate) fn new_path(dir: &Path) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{}-{n}-{}.{EXT}", std::process::id(), uuid_like()))
}

fn uuid_like() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_owned()
}

/// A body being written to a spool file.
pub(crate) struct Writer {
    file: tokio::io::BufWriter<tokio::fs::File>,
    path: PathBuf,
    size: u64,
}

impl Writer {
    /// Create the file and write what was buffered so far.
    pub(crate) async fn start(dir: &Path, buffered: &[u8]) -> std::io::Result<Self> {
        use tokio::io::AsyncWriteExt as _;
        tokio::fs::create_dir_all(dir).await?;
        let path = new_path(dir);
        let file = tokio::fs::File::create(&path).await?;
        let mut w = Self {
            file: tokio::io::BufWriter::with_capacity(256 * 1024, file),
            path,
            size: 0,
        };
        if let Err(e) = w.file.write_all(buffered).await {
            let _ = std::fs::remove_file(&w.path);
            return Err(e);
        }
        w.size = buffered.len() as u64;
        Ok(w)
    }

    /// Append a chunk.
    pub(crate) async fn write(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        use tokio::io::AsyncWriteExt as _;
        self.size += chunk.len() as u64;
        self.file.write_all(chunk).await
    }

    /// Bytes written so far.
    pub(crate) fn size(&self) -> u64 {
        self.size
    }

    /// Flush and close: the handle owns (and deletes) the file from now on.
    pub(crate) async fn finish(mut self) -> std::io::Result<Arc<SpooledBody>> {
        use tokio::io::AsyncWriteExt as _;
        let body = SpooledBody {
            path: std::mem::take(&mut self.path),
            size: self.size,
        };
        // On error `body` drops here and deletes the file.
        self.file.flush().await?;
        self.file.get_mut().sync_data().await.ok();
        Ok(Arc::new(body))
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Abandoned (cancelled, failed): remove the partial file.
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Delete spool files a previous process left in `dir` (call at startup).
/// Returns how many were removed.
pub fn clean_stale(dir: &Path) -> usize {
    let me = format!("{}-", std::process::id());
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut n = 0;
    for e in rd.flatten() {
        let p = e.path();
        let ours = p
            .file_name()
            .and_then(|f| f.to_str())
            .is_some_and(|f| f.starts_with(&me));
        if p.extension().is_some_and(|x| x == EXT) && !ours && std::fs::remove_file(&p).is_ok() {
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writer_spools_and_the_handle_deletes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = Writer::start(dir.path(), b"abc").await.unwrap();
        w.write(b"def").await.unwrap();
        let body = w.finish().await.unwrap();
        assert_eq!(body.size(), 6);
        assert_eq!(&body.read(10).await.unwrap()[..], b"abcdef");
        assert!(
            body.read(5)
                .await
                .unwrap_err()
                .contains("limit for scripts")
        );
        let path = body.path().to_owned();
        assert!(path.exists());
        drop(body);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn an_abandoned_writer_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let w = Writer::start(dir.path(), b"abc").await.unwrap();
        drop(w);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn stale_files_of_other_processes_are_cleaned() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("1-0-x.spool"), b"x").unwrap();
        std::fs::write(dir.path().join("keep.txt"), b"x").unwrap();
        let mine = new_path(dir.path());
        std::fs::write(&mine, b"x").unwrap();
        assert_eq!(clean_stale(dir.path()), 1);
        assert!(mine.exists());
        assert!(dir.path().join("keep.txt").exists());
    }
}
