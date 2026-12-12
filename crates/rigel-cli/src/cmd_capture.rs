//! `rigel capture serve`: run the mail / webhook / SMS capture servers.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use regex::Regex;
use rigel_capture::{
    Capture, CaptureOptions, Faults, Item, Payload, SmtpConfig, StoreConfig, WebhookRoute,
    item_json,
};

#[derive(clap::Args)]
pub struct CaptureArgs {
    #[command(subcommand)]
    cmd: CaptureCmd,
}

#[derive(clap::Subcommand)]
enum CaptureCmd {
    /// Run the SMTP catcher, webhook catcher and fake Twilio/SNS/FCM, printing what arrives.
    Serve(Box<ServeArgs>),
}

/// Where the servers listen and how they behave (shared with `rigel run --capture`).
#[derive(clap::Args, Clone)]
pub struct ServerArgs {
    /// SMTP catcher address.
    #[arg(long, value_name = "ADDR", default_value = "127.0.0.1:1025")]
    pub smtp: SocketAddr,
    /// Webhook / SMS-fake HTTP address.
    #[arg(long, value_name = "ADDR", default_value = "127.0.0.1:8025")]
    pub http: SocketAddr,
    /// Allow binding a non-loopback address (anyone on the network can then
    /// push items into the store and use the SMTP port).
    #[arg(long)]
    pub allow_remote: bool,
    /// Keep captured items in this directory across restarts.
    #[arg(long, value_name = "DIR")]
    pub persist: Option<PathBuf>,
    /// Keep at most this many items (oldest are dropped).
    #[arg(long, value_name = "N", default_value_t = 1000)]
    pub max_items: usize,
    /// Largest accepted message or request body, in bytes.
    #[arg(long, value_name = "BYTES", default_value_t = 10 * 1024 * 1024)]
    pub max_size: usize,
    /// Reject SMTP recipients matching this regex (fault simulation).
    #[arg(long, value_name = "REGEX")]
    pub fail_rcpt: Option<String>,
    /// Reply code for `--fail-rcpt` (use 4xx for a temporary failure).
    #[arg(long, value_name = "CODE", default_value_t = 550)]
    pub fail_rcpt_code: u16,
    /// Answer 451 to the first N messages (retry testing).
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub tempfail_first: usize,
    /// Delay the answer to every message, in milliseconds.
    #[arg(long, value_name = "MS", default_value_t = 0)]
    pub smtp_delay_ms: u64,
    /// Webhook response rule `[METHOD ]PATH=STATUS[:DELAY_MS]`; PATH may end
    /// with `*` (repeatable). Unmatched requests get `200 {"ok":true}`.
    #[arg(long, value_name = "RULE")]
    pub hook_route: Vec<String>,
    /// Also start the fake OpenID Connect / OAuth 2 provider (default 127.0.0.1:4030);
    /// scripts get `rigel.oauth`.
    #[arg(long, value_name = "ADDR", num_args = 0..=1, default_missing_value = "127.0.0.1:4030")]
    pub oidc: Option<SocketAddr>,
    /// Test users and clients for `--oidc` (default: services/oidc.toml format, built-in users).
    #[arg(long, value_name = "FILE", requires = "oidc")]
    pub oidc_config: Option<PathBuf>,
}

#[derive(clap::Args)]
struct ServeArgs {
    #[command(flatten)]
    server: ServerArgs,
    /// Print each item as one JSON line.
    #[arg(long)]
    json: bool,
}

fn parse_route(spec: &str) -> Result<WebhookRoute> {
    let (lhs, rhs) = spec.rsplit_once('=').with_context(|| {
        format!("hook route {spec:?}: expected [METHOD ]PATH=STATUS[:DELAY_MS]")
    })?;
    let (method, path) = match lhs.split_once(' ') {
        Some((m, p)) => (Some(m.trim().to_owned()), p.trim()),
        None => (None, lhs.trim()),
    };
    let (status, delay) = rhs.split_once(':').unwrap_or((rhs, "0"));
    let mut route = WebhookRoute::new(
        path,
        status
            .trim()
            .parse()
            .with_context(|| format!("hook route {spec:?}: bad status"))?,
    );
    route.method = method;
    route.delay = Duration::from_millis(
        delay
            .trim()
            .parse()
            .with_context(|| format!("hook route {spec:?}: bad delay"))?,
    );
    Ok(route)
}

/// Translate flags into capture options.
pub fn options(a: &ServerArgs) -> Result<CaptureOptions> {
    let mut o = CaptureOptions {
        smtp: Some(a.smtp),
        http: Some(a.http),
        allow_remote: a.allow_remote,
        store: StoreConfig {
            max_items: a.max_items,
            max_message_bytes: a.max_size,
            persist_dir: a.persist.clone(),
        },
        smtp_config: SmtpConfig {
            faults: Faults {
                reject_rcpt: a
                    .fail_rcpt
                    .as_deref()
                    .map(Regex::new)
                    .transpose()
                    .context("--fail-rcpt")?,
                reject_code: a.fail_rcpt_code,
                delay: Duration::from_millis(a.smtp_delay_ms),
                tempfail_first: a.tempfail_first,
            },
            ..SmtpConfig::default()
        },
        ..CaptureOptions::default()
    };
    for r in &a.hook_route {
        o.http_config.routes.push(parse_route(r)?);
    }
    if let Some(addr) = a.oidc {
        let config = match &a.oidc_config {
            Some(f) => rigel_capture::oidc::OidcConfig::load(f).map_err(anyhow::Error::msg)?,
            None => rigel_capture::oidc::OidcConfig::dev_default(),
        };
        o.oidc = Some(rigel_capture::oidc::OidcOptions {
            addr,
            config,
            key_file: None,
        });
    }
    Ok(o)
}

/// Start the servers, warning when they are reachable from the network.
pub async fn start(a: &ServerArgs) -> Result<Capture> {
    if a.allow_remote && !(a.smtp.ip().is_loopback() && a.http.ip().is_loopback()) {
        eprintln!(
            "warning: capture servers are bound to a non-loopback address; anyone who can \
             reach them can send mail or requests into the store"
        );
    }
    Capture::start(options(a)?).await
}

fn summary(item: &Item) -> String {
    let run = item
        .run_id
        .as_deref()
        .map_or(String::new(), |r| format!(" [run {r}]"));
    match &item.payload {
        Payload::Mail(m) => format!(
            "#{} mail{run} from {} to {} subject {:?} ({} attachments, {} links)",
            item.id,
            m.from
                .first()
                .map_or(m.envelope_from.as_str(), |f| f.address.as_str()),
            m.envelope_to.join(", "),
            m.subject,
            m.attachments.len(),
            m.links.len()
        ),
        Payload::Webhook(w) => format!(
            "#{} webhook{run} {} {}{}{} ({} bytes)",
            item.id,
            w.method,
            w.path,
            if w.query.is_empty() { "" } else { "?" },
            w.query,
            w.body.len()
        ),
        Payload::Sms(s) => format!("#{} {}{run} to {}: {}", item.id, s.provider, s.to, s.body),
    }
}

pub async fn run(args: CaptureArgs) -> Result<bool> {
    match args.cmd {
        CaptureCmd::Serve(a) => serve(*a).await,
    }
}

async fn serve(a: ServeArgs) -> Result<bool> {
    let cap = start(&a.server).await?;
    let mut rx = cap.store.subscribe();
    eprintln!(
        "capture: SMTP on {}, HTTP on {} (webhooks at /hooks/**, Twilio, SNS, FCM). Ctrl-C to stop.",
        cap.smtp_addr.map_or_else(String::new, |s| s.to_string()),
        cap.http_addr.map_or_else(String::new, |s| s.to_string()),
    );
    if let Some(o) = cap.oidc_addr {
        eprintln!(
            "capture: test identity provider on http://{o} (issuers /google, /okta/..., see /)"
        );
    }
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(true),
            got = rx.recv() => match got {
                Ok(item) => {
                    if a.json {
                        let mut v = item_json(&item);
                        if let Some(o) = v.as_object_mut() {
                            o.insert("channel".into(), serde_json::json!(item.channel()));
                        }
                        println!("{v}");
                    } else {
                        println!("{}", summary(&item));
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    eprintln!("capture: {n} items were not printed (output too slow)");
                }
                Err(_) => bail!("capture store closed"),
            },
        }
    }
}
