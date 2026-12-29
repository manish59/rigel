//! Running commands in containers: one-shot exec and an interactive shell.

use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Status;
use kube::api::{AttachParams, AttachedProcess, TerminalSize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::error::{Error, Result};
use crate::logs::default_container;
use crate::sanitize::clean_message;
use crate::session::Session;

/// bash when the image has it, else sh.
const SHELL: &str = "TERM=${TERM:-xterm}; export TERM; \
                     command -v bash >/dev/null 2>&1 && exec bash; exec sh";

/// What a running command produces. Output bytes are passed on as they are: a front end that
/// shows them on a terminal outside a shell session should clean them.
#[derive(Debug)]
pub enum ExecEvent {
    /// Standard output.
    Stdout(Vec<u8>),
    /// Standard error.
    Stderr(Vec<u8>),
    /// The command ended with this exit code. Last event.
    Exit(i32),
    /// The command could not run or the connection broke. Last event.
    Failed(Error),
}

/// A running command. Dropping it closes the connection.
#[derive(Debug)]
pub struct ExecSession {
    rx: mpsc::Receiver<ExecEvent>,
    _task: JoinSet<()>,
}

impl ExecSession {
    /// The next event; `None` after `Exit` or `Failed`.
    pub async fn next(&mut self) -> Option<ExecEvent> {
        self.rx.recv().await
    }
}

/// Where a shell reads the keys typed by the user.
pub type ShellInput = Box<dyn AsyncWrite + Send + Unpin>;
/// Tells a shell the terminal's size (columns, rows).
pub type ShellResize = Box<dyn FnMut(u16, u16) + Send>;

/// The input side of a shell.
pub struct ShellHandle {
    /// Keys typed by the user.
    pub input: ShellInput,
    resize: ShellResize,
}

impl std::fmt::Debug for ShellHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellHandle").finish_non_exhaustive()
    }
}

impl ShellHandle {
    /// Tell the shell the terminal's size.
    pub fn resize(&mut self, columns: u16, rows: u16) {
        (self.resize)(columns, rows);
    }

    /// Both halves, for a front end that types and resizes from different tasks.
    pub fn split(self) -> (ShellInput, ShellResize) {
        (self.input, self.resize)
    }
}

/// Exit code from the status the server sends when a command ends.
fn exit_of(status: Option<Status>) -> ExecEvent {
    let Some(status) = status else {
        return ExecEvent::Failed(Error::Unreachable(
            "the connection closed before the command finished".into(),
        ));
    };
    if status.status.as_deref() == Some("Success") {
        return ExecEvent::Exit(0);
    }
    let code = status
        .details
        .as_ref()
        .and_then(|d| d.causes.as_ref())
        .into_iter()
        .flatten()
        .find(|c| c.reason.as_deref() == Some("ExitCode"))
        .and_then(|c| c.message.as_deref()?.parse().ok());
    match code {
        Some(code) => ExecEvent::Exit(code),
        None => ExecEvent::Failed(Error::Unreachable(format!(
            "the command could not run: {}",
            clean_message(status.message.as_deref().unwrap_or("no reason given"), 500)
        ))),
    }
}

async fn forward(
    reader: Option<impl AsyncRead + Unpin>,
    tx: &mpsc::Sender<ExecEvent>,
    wrap: fn(Vec<u8>) -> ExecEvent,
) {
    let Some(mut reader) = reader else { return };
    let mut buf = vec![0; 16 * 1024];
    let mut listening = true;
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            // Keep reading when nobody listens: a full pipe would stall the connection.
            Ok(n) if listening => listening = tx.send(wrap(buf[..n].to_vec())).await.is_ok(),
            Ok(_) => {}
        }
    }
}

fn watch(mut process: AttachedProcess) -> ExecSession {
    let (tx, rx) = mpsc::channel(64);
    let stdout = process.stdout();
    let stderr = process.stderr();
    let status = process.take_status();
    let mut task = JoinSet::new();
    task.spawn(async move {
        tokio::join!(
            forward(stdout, &tx, ExecEvent::Stdout),
            forward(stderr, &tx, ExecEvent::Stderr),
        );
        let status = match status {
            Some(s) => s.await,
            None => None,
        };
        let _ = tx.send(exit_of(status)).await;
        drop(process);
    });
    ExecSession { rx, _task: task }
}

impl Session {
    async fn attach(
        &self,
        pod: &str,
        container: Option<&str>,
        command: Vec<String>,
        params: AttachParams,
    ) -> Result<AttachedProcess> {
        self.need_exec()?;
        let found = self.get_pod(pod).await?;
        let container = container.map(str::to_owned).or(default_container(&found).0);
        let params = AttachParams {
            container,
            max_stdout_buf_size: Some(64 * 1024),
            max_stderr_buf_size: Some(64 * 1024),
            ..params
        };
        self.call(self.namespaced::<Pod>().exec(pod, command, &params))
            .await
    }

    /// Run a command (no shell, no input) and stream its output. Needs exec permission.
    pub async fn exec(
        &self,
        pod: &str,
        container: Option<&str>,
        command: Vec<String>,
    ) -> Result<ExecSession> {
        if command.is_empty() {
            return Err(Error::Invalid("give a command to run".into()));
        }
        let process = self
            .attach(pod, container, command, AttachParams::default())
            .await?;
        Ok(watch(process))
    }

    /// An interactive terminal (bash, else sh). Needs exec permission. The output is a raw
    /// terminal stream, control sequences included: show it only in a terminal emulator.
    pub async fn shell(
        &self,
        pod: &str,
        container: Option<&str>,
    ) -> Result<(ExecSession, ShellHandle)> {
        let command = vec!["/bin/sh".into(), "-c".into(), SHELL.into()];
        let mut process = self
            .attach(pod, container, command, AttachParams::interactive_tty())
            .await?;
        let input = process
            .stdin()
            .ok_or_else(|| Error::Unreachable("the shell has no input".into()))?;
        let mut sizes = process.terminal_size();
        let handle = ShellHandle {
            input: Box::new(input),
            resize: Box::new(move |width, height| {
                if let Some(tx) = &mut sizes {
                    // A full queue means a newer size is on its way anyway.
                    let _ = tx.try_send(TerminalSize { width, height });
                }
            }),
        };
        Ok((watch(process), handle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(json: serde_json::Value) -> Option<Status> {
        serde_json::from_value(json).ok()
    }

    #[test]
    fn exit_codes_come_from_the_status() {
        assert!(matches!(
            exit_of(status(serde_json::json!({"status": "Success"}))),
            ExecEvent::Exit(0)
        ));
        let failed = status(serde_json::json!({
            "status": "Failure", "reason": "NonZeroExitCode",
            "details": {"causes": [{"reason": "ExitCode", "message": "42"}]}
        }));
        assert!(matches!(exit_of(failed), ExecEvent::Exit(42)));
        let missing = status(serde_json::json!({"status": "Failure", "message": "no such file"}));
        assert!(matches!(exit_of(missing), ExecEvent::Failed(_)));
        assert!(matches!(exit_of(None), ExecEvent::Failed(_)));
    }
}
