//! Per-request connection-phase timing.
//!
//! A [`Recorder`] is installed in a tokio task-local around each request.
//! Hyper's pool drives the connection future inside the requesting task, so
//! three hooks can see it:
//! - [`TimingResolver`] (DNS start/end),
//! - [`TimingLayer`] (start/end of the whole connect: TCP, proxy tunnel, TLS),
//! - [`TimingSessionStore`] (rustls asks it for a resumption ticket when the
//!   ClientHello is built, i.e. exactly when TCP is done and TLS begins).
//!
//! A request that reuses a pooled connection never triggers the hooks, so
//! all connect phases are reported as zero.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use rustls::NamedGroup;
use rustls::client::{
    ClientSessionMemoryCache, ClientSessionStore, Tls12ClientSessionValue, Tls13ClientSessionValue,
};
use rustls::pki_types::ServerName;
use tower_layer::Layer;
use tower_service::Service;

tokio::task_local! {
    /// The recorder of the request running in this task.
    pub(crate) static CURRENT: Arc<Recorder>;
}

#[derive(Default)]
struct Marks {
    dns_start: Option<Instant>,
    dns_end: Option<Instant>,
    connect_start: Option<Instant>,
    connect_end: Option<Instant>,
    tls_start: Option<Instant>,
}

/// Collects phase marks for one request, and carries the address filters
/// the resolver must apply for it.
#[derive(Default)]
pub(crate) struct Recorder {
    marks: Mutex<Marks>,
    filters: Vec<Arc<dyn super::AddressFilter>>,
}

/// Connect phases of one request; all zero when the connection was reused.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Phases {
    pub dns: Duration,
    pub tcp: Duration,
    pub tls: Duration,
    pub reused: bool,
}

impl Recorder {
    /// A recorder whose resolver refuses addresses any of `filters` rejects.
    pub(crate) fn with_filters(filters: Vec<Arc<dyn super::AddressFilter>>) -> Self {
        Recorder {
            marks: Mutex::default(),
            filters,
        }
    }

    /// Run every filter on one resolved (or literal) address.
    pub(crate) fn check_addr(&self, host: &str, ip: std::net::IpAddr) -> Result<(), String> {
        self.filters.iter().try_for_each(|f| f.check(host, ip))
    }

    fn with(&self, f: impl FnOnce(&mut Marks)) {
        f(&mut self.marks.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// A QUIC connection was made: DNS took `dns_start..dns_end`, the handshake (transport and
    /// TLS together) ended at `end`. QUIC has no separate TCP phase, so the time reports as
    /// "connect" with no TLS share.
    pub(crate) fn record_quic(&self, dns_start: Instant, dns_end: Instant, end: Instant) {
        self.with(|m| {
            *m = Marks {
                dns_start: Some(dns_start),
                dns_end: Some(dns_end),
                connect_start: Some(dns_start),
                connect_end: Some(end),
                tls_start: None,
            };
        });
    }

    /// Turn the marks into durations.
    pub(crate) fn phases(&self) -> Phases {
        let m = self.marks.lock().unwrap_or_else(|e| e.into_inner());
        let (Some(cs), Some(ce)) = (m.connect_start, m.connect_end) else {
            return Phases {
                reused: m.connect_start.is_none(),
                ..Phases::default()
            };
        };
        let dns = match (m.dns_start, m.dns_end) {
            (Some(a), Some(b)) => b.saturating_duration_since(a),
            _ => Duration::ZERO,
        };
        let (tcp, tls) = match m.tls_start {
            Some(t) => (
                t.saturating_duration_since(cs).saturating_sub(dns),
                ce.saturating_duration_since(t),
            ),
            None => (
                ce.saturating_duration_since(cs).saturating_sub(dns),
                Duration::ZERO,
            ),
        };
        Phases {
            dns,
            tcp,
            tls,
            reused: false,
        }
    }
}

fn current() -> Option<Arc<Recorder>> {
    CURRENT.try_with(Arc::clone).ok()
}

/// DNS resolver that records lookup time, optionally answers some hosts from
/// a static table, and applies the request's [`super::AddressFilter`]s to the
/// resolved addresses. The connector connects to exactly the addresses
/// returned here (no second lookup), so a checked address is the one used.
#[derive(Default)]
pub(crate) struct TimingResolver {
    pub(crate) overrides: Option<super::HostOverride>,
}

impl Resolve for TimingResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let rec = current();
        let host = name.as_str().to_owned();
        let overrides = self.overrides.clone();
        Box::pin(async move {
            if let Some(r) = &rec {
                r.with(|m| m.dns_start = Some(Instant::now()));
            }
            let fixed = overrides.as_ref().and_then(|o| o(&host));
            let res: std::io::Result<Vec<SocketAddr>> = match fixed {
                Some(ips) => Ok(ips.into_iter().map(|ip| SocketAddr::new(ip, 0)).collect()),
                None => tokio::net::lookup_host((host.as_str(), 0))
                    .await
                    .map(Iterator::collect),
            };
            if let Some(r) = &rec {
                r.with(|m| m.dns_end = Some(Instant::now()));
            }
            let mut addrs = res?;
            if let Some(r) = &rec {
                let mut refused = None;
                addrs.retain(|a| match r.check_addr(&host, a.ip()) {
                    Ok(()) => true,
                    Err(why) => {
                        refused.get_or_insert(why);
                        false
                    }
                });
                if addrs.is_empty()
                    && let Some(why) = refused
                {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("refused by address policy: {why}"),
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Tower layer marking the start and end of every new connection.
#[derive(Clone, Copy)]
pub(crate) struct TimingLayer;

impl<S> Layer<S> for TimingLayer {
    type Service = TimingService<S>;
    fn layer(&self, inner: S) -> TimingService<S> {
        TimingService(inner)
    }
}

/// See [`TimingLayer`].
#[derive(Clone)]
pub(crate) struct TimingService<S>(S);

impl<S, R> Service<R> for TimingService<S>
where
    S: Service<R>,
    S::Future: Send + 'static,
    S::Response: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, req: R) -> Self::Future {
        let rec = current();
        if let Some(r) = &rec {
            r.with(|m| {
                // A new connection attempt (e.g. after a redirect) starts fresh.
                *m = Marks {
                    connect_start: Some(Instant::now()),
                    ..Marks::default()
                };
            });
        }
        let fut = self.0.call(req);
        Box::pin(async move {
            let out = fut.await;
            if let Some(r) = &rec {
                r.with(|m| m.connect_end = Some(Instant::now()));
            }
            out
        })
    }
}

/// rustls session cache that notes when a TLS handshake begins.
#[derive(Debug)]
pub(crate) struct TimingSessionStore(ClientSessionMemoryCache);

impl TimingSessionStore {
    pub(crate) fn new() -> Self {
        Self(ClientSessionMemoryCache::new(256))
    }

    fn mark(&self) {
        if let Some(r) = current() {
            r.with(|m| {
                if m.tls_start.is_none() {
                    m.tls_start = Some(Instant::now());
                }
            });
        }
    }
}

impl ClientSessionStore for TimingSessionStore {
    fn set_kx_hint(&self, server_name: ServerName<'static>, group: NamedGroup) {
        self.0.set_kx_hint(server_name, group);
    }
    fn kx_hint(&self, server_name: &ServerName<'_>) -> Option<NamedGroup> {
        self.0.kx_hint(server_name)
    }
    fn set_tls12_session(&self, server_name: ServerName<'static>, value: Tls12ClientSessionValue) {
        self.0.set_tls12_session(server_name, value);
    }
    fn tls12_session(&self, server_name: &ServerName<'_>) -> Option<Tls12ClientSessionValue> {
        self.0.tls12_session(server_name)
    }
    fn remove_tls12_session(&self, server_name: &ServerName<'static>) {
        self.0.remove_tls12_session(server_name);
    }
    fn insert_tls13_ticket(
        &self,
        server_name: ServerName<'static>,
        value: Tls13ClientSessionValue,
    ) {
        self.0.insert_tls13_ticket(server_name, value);
    }
    fn take_tls13_ticket(
        &self,
        server_name: &ServerName<'static>,
    ) -> Option<Tls13ClientSessionValue> {
        // Called first when the ClientHello is assembled: TCP is done, TLS starts.
        self.mark();
        self.0.take_tls13_ticket(server_name)
    }
}
