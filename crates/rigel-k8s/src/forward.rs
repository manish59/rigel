//! Port forwarding from 127.0.0.1 to a port of a pod.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use k8s_openapi::api::core::v1::Pod;
use kube::api::Api;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

use crate::error::{Error, Result};
use crate::sanitize::clean_message;
use crate::session::Session;

const MAX_CONNECTIONS: usize = 64;

/// Local and pod port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortSpec {
    /// Port on this computer; 0 picks a free one.
    pub local: u16,
    /// Port in the pod.
    pub remote: u16,
}

impl std::str::FromStr for PortSpec {
    type Err = Error;

    /// `8080:80`, `80` (same on both sides) or `:80` (any free local port).
    fn from_str(s: &str) -> Result<Self> {
        let bad = || Error::Invalid(format!("not a port like 8080:80, 80 or :80: {s:?}"));
        let port = |p: &str| p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(bad);
        match s.split_once(':') {
            Some(("", remote)) => Ok(Self {
                local: 0,
                remote: port(remote)?,
            }),
            Some((local, remote)) => Ok(Self {
                local: port(local)?,
                remote: port(remote)?,
            }),
            None => Ok(Self {
                local: port(s)?,
                remote: port(s)?,
            }),
        }
    }
}

/// What happens on a running forward.
#[derive(Debug)]
pub enum ForwardEvent {
    /// A program connected.
    Opened(SocketAddr),
    /// One connection failed; the forward keeps listening.
    Failed(String),
}

/// A listening forward. Dropping it closes the port and every connection.
#[derive(Debug)]
pub struct PortForward {
    local: SocketAddr,
    events: mpsc::Receiver<ForwardEvent>,
    _task: JoinSet<()>,
}

impl PortForward {
    /// Where it listens (always 127.0.0.1).
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// The next event.
    pub async fn next(&mut self) -> Option<ForwardEvent> {
        self.events.recv().await
    }
}

async fn connection(api: Api<Pod>, pod: String, port: u16, mut tcp: TcpStream) -> Result<()> {
    let mut forwarder = api
        .portforward(&pod, &[port])
        .await
        .map_err(|e| Error::from_kube(&e))?;
    let mut stream = forwarder
        .take_stream(port)
        .ok_or_else(|| Error::Unreachable("the cluster opened no stream".into()))?;
    let failed = forwarder.take_error(port);
    let refused = async {
        match failed {
            Some(f) => f.await,
            None => None,
        }
    };
    let copy = tokio::io::copy_bidirectional(&mut tcp, &mut stream);
    tokio::select! {
        // A reset by either side is the normal end of many connections.
        _ = copy => Ok(()),
        Some(message) = refused => Err(Error::Unreachable(clean_message(&message, 400))),
    }
}

impl Session {
    /// Listen on 127.0.0.1 and forward each connection to the pod. Needs exec permission.
    pub async fn port_forward(&self, pod: &str, ports: PortSpec) -> Result<PortForward> {
        self.need_exec()?;
        self.get_pod(pod).await?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, ports.local))
            .await
            .map_err(|e| {
                Error::Io(format!(
                    "cannot listen on 127.0.0.1:{}: {}",
                    ports.local,
                    e.kind()
                ))
            })?;
        let local = listener
            .local_addr()
            .map_err(|e| Error::Io(format!("cannot listen: {}", e.kind())))?;
        let api: Api<Pod> = self.namespaced();
        let pod = pod.to_owned();
        let (tx, events) = mpsc::channel(64);
        let mut task = JoinSet::new();
        task.spawn(async move {
            let limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
            let mut open = JoinSet::new();
            let mut pause = Duration::from_millis(50);
            loop {
                let Ok(permit) = limit.clone().acquire_owned().await else {
                    return;
                };
                let (tcp, peer) = tokio::select! {
                    accepted = listener.accept() => match accepted {
                        Ok(a) => a,
                        // Out of file handles, or a client that gave up: both pass.
                        Err(e) => {
                            let why = format!("cannot accept a connection: {}", e.kind());
                            let _ = tx.try_send(ForwardEvent::Failed(why));
                            tokio::time::sleep(pause).await;
                            pause = (pause * 2).min(Duration::from_secs(2));
                            continue;
                        }
                    },
                    Some(_) = open.join_next() => continue,
                };
                pause = Duration::from_millis(50);
                let _ = tx.try_send(ForwardEvent::Opened(peer));
                let (api, pod, tx) = (api.clone(), pod.clone(), tx.clone());
                open.spawn(async move {
                    if let Err(e) = connection(api, pod, ports.remote, tcp).await {
                        let _ = tx.try_send(ForwardEvent::Failed(e.to_string()));
                    }
                    drop(permit);
                });
            }
        });
        Ok(PortForward {
            local,
            events,
            _task: task,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_specs() {
        let p = |s: &str| s.parse::<PortSpec>().map(|p| (p.local, p.remote)).ok();
        assert_eq!(p("8080:80"), Some((8080, 80)));
        assert_eq!(p("80"), Some((80, 80)));
        assert_eq!(p(":80"), Some((0, 80)));
        assert_eq!(p("0:80"), None);
        assert_eq!(p("80:"), None);
        assert_eq!(p("70000"), None);
    }
}
