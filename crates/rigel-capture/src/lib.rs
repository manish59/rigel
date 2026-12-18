//! Capture servers for end-to-end tests.
//!
//! The application under test sends mail, webhooks, SMS and push messages to
//! local fakes instead of real providers; scripts then wait for them with
//! `pm.mail.waitFor`, `pm.webhook.waitFor` and `pm.sms.waitFor`.
//!
//! * [`CaptureStore`]: bounded in-memory store (optionally persisted) with
//!   queries, `wait_for` and a `subscribe()` stream a UI can render.
//! * [`serve_smtp`]: SMTP catcher (never relays).
//! * [`serve_http`]: webhook catcher plus fake Twilio, AWS SNS and FCM v1.
//! * [`Proxy`]: forward proxy that records the HTTP the app under test sends out.
//! * [`Capture`]: starts both and refuses non-loopback binds unless allowed.
//! * [`oidc`]: a fake OpenID Connect / OAuth 2 provider with provider presets.
//! * [`services`]: the project's "Test services" (`services/services.toml`).
//! * [`CaptureHandler`]: the `ScriptHost` backend for `pm.mail`, `pm.oauth` and friends.

pub mod flow_export;
pub mod html;
pub mod http;
pub mod mime;
pub mod model;
pub mod oidc;
pub mod proxy;
pub mod service;
pub mod services;
pub mod smtp;
pub mod store;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

pub use flow_export::{
    ExportOptions, ExportedFlow, ExportedStep, RecordedExchange, WriteOptions, exchanges_to_flow,
    sync_environment_vars, write_flow, write_flow_with_options,
};
pub use http::{HttpConfig, WebhookRoute, serve_http};
pub use model::{Attachment, Channel, Item, Mail, Mailbox, Payload, Sms, Webhook};
pub use proxy::{HostAction, HostRule, Proxy, ProxyState};
pub use service::{CaptureHandler, item_json};
pub use smtp::{Faults, ServerHandle, SmtpConfig, serve_smtp};
pub use store::{CaptureStore, Filter, StoreConfig};

/// Default SMTP address.
pub const DEFAULT_SMTP: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1025);
/// Default HTTP (webhook + SMS fakes) address.
pub const DEFAULT_HTTP: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8025);

/// What to start.
#[derive(Debug, Clone)]
pub struct CaptureOptions {
    /// SMTP bind address; `None` disables the SMTP catcher.
    pub smtp: Option<SocketAddr>,
    /// HTTP bind address; `None` disables the HTTP catcher.
    pub http: Option<SocketAddr>,
    /// Allow binding to a non-loopback address (exposes the fakes to the network).
    pub allow_remote: bool,
    /// Store limits and persistence.
    pub store: StoreConfig,
    /// SMTP settings (the size limit is taken from `store`).
    pub smtp_config: SmtpConfig,
    /// HTTP settings (the body limit is taken from `store`).
    pub http_config: HttpConfig,
    /// The fake identity provider; `None` leaves it off.
    pub oidc: Option<oidc::OidcOptions>,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            smtp: Some(DEFAULT_SMTP),
            http: Some(DEFAULT_HTTP),
            allow_remote: false,
            store: StoreConfig::default(),
            smtp_config: SmtpConfig::default(),
            http_config: HttpConfig::default(),
            oidc: None,
        }
    }
}

/// Running capture servers and their store; dropping stops the servers.
pub struct Capture {
    /// The shared store.
    pub store: Arc<CaptureStore>,
    /// Bound SMTP address, when enabled.
    pub smtp_addr: Option<SocketAddr>,
    /// Bound HTTP address, when enabled.
    pub http_addr: Option<SocketAddr>,
    /// Bound identity-provider address, when enabled.
    pub oidc_addr: Option<SocketAddr>,
    /// The identity provider, when enabled.
    pub oidc: Option<Arc<oidc::Idp>>,
    _handles: Vec<ServerHandle>,
}

impl Capture {
    /// Bind and start the servers.
    pub async fn start(opts: CaptureOptions) -> anyhow::Result<Self> {
        Self::start_in(opts, None).await
    }

    /// Like [`start`](Self::start), keeping what an earlier run captured in `store`.
    pub async fn start_in(
        mut opts: CaptureOptions,
        store: Option<Arc<CaptureStore>>,
    ) -> anyhow::Result<Self> {
        let oidc_bind = opts.oidc.as_ref().map(|o| o.addr);
        for a in [opts.smtp, opts.http, oidc_bind].into_iter().flatten() {
            if !a.ip().is_loopback() && !opts.allow_remote {
                anyhow::bail!(
                    "refusing to bind {a}: capture servers accept anything from anyone; \
                     pass --allow-remote to bind a non-loopback address"
                );
            }
        }
        opts.smtp_config.max_message_bytes = opts.store.max_message_bytes;
        opts.http_config.max_body_bytes = opts.store.max_message_bytes;
        let store = match store {
            Some(s) => s,
            None => CaptureStore::open(opts.store.clone())?,
        };
        let mut handles = Vec::new();
        let mut smtp_addr = None;
        let mut http_addr = None;
        if let Some(a) = opts.smtp {
            let h = serve_smtp(a, store.clone(), opts.smtp_config.clone())
                .await
                .map_err(|e| anyhow::anyhow!("binding SMTP {a}: {e}"))?;
            smtp_addr = Some(h.local_addr);
            handles.push(h);
        }
        if let Some(a) = opts.http {
            let h = serve_http(a, store.clone(), opts.http_config.clone())
                .await
                .map_err(|e| anyhow::anyhow!("binding HTTP {a}: {e}"))?;
            http_addr = Some(h.local_addr);
            handles.push(h);
        }
        let mut oidc_addr = None;
        let mut idp = None;
        if let Some(o) = opts.oidc {
            let (h, p) = oidc::serve_oidc(o).await?;
            oidc_addr = Some(h.local_addr);
            idp = Some(p);
            handles.push(h);
        }
        Ok(Self {
            store,
            smtp_addr,
            http_addr,
            oidc_addr,
            oidc: idp,
            _handles: handles,
        })
    }

    /// A script backend whose `runOnly` filters by `run_id`. Call inside a tokio runtime.
    pub fn handler(&self, run_id: Option<String>) -> Arc<CaptureHandler> {
        Arc::new(CaptureHandler::new(self.store.clone(), run_id).with_oidc(self.oidc.clone()))
    }
}

/// A fresh run id (short, safe in e-mail local parts and URL paths).
pub fn new_run_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_owned()
}
