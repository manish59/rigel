//! SSH tunnels.
//!
//! No pure-Rust SSH client is in the dependency tree, so the tunnel spawns the system
//! OpenSSH client: `ssh -N -L 127.0.0.1:<random port>:<db host>:<db port> user@bastion`.
//! Authentication must be non-interactive (key file or ssh-agent; `BatchMode=yes`), and
//! unknown host keys are recorded on first use (`StrictHostKeyChecking=accept-new`).
//! The child is killed when the [`Tunnel`] is dropped. Because the driver connects to
//! `127.0.0.1`, use TLS verify `ca` (not `full`) for tunnelled TLS connections.

use std::process::Stdio;
use std::time::Duration;

use tokio::process::{Child, Command};

use crate::config::SshSpec;
use crate::core::{DbError, DbResult};

/// A running `ssh -N -L` forward.
pub struct Tunnel {
    child: Child,
    local_port: u16,
}

impl Tunnel {
    /// The loopback port that forwards to the database.
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    /// Start the tunnel and wait (up to 15 s) until the local port accepts connections.
    pub async fn open(ssh: &SshSpec, remote_host: &str, remote_port: u16) -> DbResult<Self> {
        let local_port = free_port().map_err(|e| DbError::Connect(format!("tunnel port: {e}")))?;
        let args = ssh_args(ssh, local_port, remote_host, remote_port)?;
        let mut child = Command::new("ssh")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                DbError::Connect(format!("cannot run `ssh` (is OpenSSH installed?): {e}"))
            })?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|e| DbError::Connect(e.to_string()))?
            {
                let mut msg = String::new();
                if let Some(mut err) = child.stderr.take() {
                    use tokio::io::AsyncReadExt;
                    let _ = err.read_to_string(&mut msg).await;
                }
                return Err(DbError::Connect(format!(
                    "ssh tunnel exited ({status}): {}",
                    msg.trim()
                )));
            }
            if tokio::net::TcpStream::connect(("127.0.0.1", local_port))
                .await
                .is_ok()
            {
                return Ok(Self { child, local_port });
            }
            if tokio::time::Instant::now() >= deadline {
                let _ = child.start_kill();
                return Err(DbError::Connect(
                    "ssh tunnel did not come up in 15 s".into(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

fn free_port() -> std::io::Result<u16> {
    let l = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    Ok(l.local_addr()?.port())
}

/// Refuse a value that `ssh` could read as an option (`-oProxyCommand=...`) or that
/// could split the forward spec: empty, a leading `-`, whitespace or control characters.
fn check_part(what: &str, v: &str) -> DbResult<()> {
    if v.is_empty() || v.starts_with('-') || v.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(DbError::Config(format!(
            "ssh {what} `{}` is not valid (empty, starts with `-`, or has spaces)",
            v.escape_default()
        )));
    }
    Ok(())
}

/// Arguments for the `ssh` invocation (exposed for tests).
pub fn ssh_args(
    ssh: &SshSpec,
    local_port: u16,
    remote_host: &str,
    remote_port: u16,
) -> DbResult<Vec<String>> {
    check_part("user", &ssh.user)?;
    check_part("host", &ssh.host)?;
    check_part("database host", remote_host)?;
    if ssh.user.contains('@') || ssh.host.contains('@') {
        return Err(DbError::Config(
            "ssh user and host must not contain `@`".into(),
        ));
    }
    let mut a: Vec<String> = [
        "-N",
        "-T",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-o",
        "ServerAliveInterval=30",
    ]
    .map(String::from)
    .to_vec();
    a.push("-L".into());
    a.push(format!(
        "127.0.0.1:{local_port}:{remote_host}:{remote_port}"
    ));
    a.push("-p".into());
    a.push(ssh.port.to_string());
    if let Some(k) = &ssh.key_file {
        a.push("-i".into());
        a.push(k.to_string_lossy().into_owned());
        a.push("-o".into());
        a.push("IdentitiesOnly=yes".into());
    }
    // `--`: nothing after this is an option, whatever the destination says.
    a.push("--".into());
    a.push(format!("{}@{}", ssh.user, ssh.host));
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_ssh_command() {
        let spec = SshSpec {
            host: "bastion.example.com".into(),
            port: 2222,
            user: "deploy".into(),
            key_file: Some("/keys/id".into()),
        };
        let a = ssh_args(&spec, 40000, "db.internal", 5432).unwrap();
        assert!(a.contains(&"127.0.0.1:40000:db.internal:5432".to_string()));
        assert!(a.windows(2).any(|w| w == ["-p", "2222"]));
        assert!(a.windows(2).any(|w| w == ["-i", "/keys/id"]));
        assert_eq!(a.last().unwrap(), "deploy@bastion.example.com");
        assert!(a.contains(&"-N".to_string()));
        assert_eq!(a[a.len() - 2], "--");
    }

    /// A shared connection file cannot inject ssh options through user or host.
    #[test]
    fn option_like_user_or_host_is_refused() {
        let spec = |user: &str, host: &str| SshSpec {
            host: host.into(),
            port: 22,
            user: user.into(),
            key_file: None,
        };
        for (u, h, db) in [
            ("-oProxyCommand=touch /tmp/x", "bastion", "db"),
            ("deploy", "-oProxyCommand=x", "db"),
            ("deploy", "bastion -oProxyCommand=x", "db"),
            ("de\nploy", "bastion", "db"),
            ("", "bastion", "db"),
            ("a@b", "bastion", "db"),
            ("deploy", "bastion", "db -R x"),
        ] {
            assert!(
                ssh_args(&spec(u, h), 1, db, 5432).is_err(),
                "{u:?} {h:?} {db:?}"
            );
        }
    }

    #[test]
    fn picks_a_free_loopback_port() {
        assert_ne!(free_port().unwrap(), 0);
    }
}
