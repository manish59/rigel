//! Network checks window: DNS, TCP connect, the TLS certificate chain and HTTP
//! reachability of one target, run side by side. Uses the same probes as
//! `rigel check` and `pm.dns` / `pm.tcp` / `pm.tls`.

use std::net::IpAddr;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{Context, Entity, IntoElement, Subscription, Window, div};
use gpui_component::input::{InputEvent, InputState};
use rigel_engine::HttpClient;
use rigel_engine::checks::{
    DnsResult, HealthExpect, HealthResult, TcpResult, TlsOptions, TlsResult,
};

use super::{field_flex, kv, mono, section};
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, badge, button, empty_state_i, icon, vscroll};

/// Per-probe timeout.
const TIMEOUT: Duration = Duration::from_secs(8);

/// What the user typed, split into the parts each probe needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Host name or IP.
    pub host: String,
    /// TCP / TLS port.
    pub port: u16,
    /// URL for the HTTP check.
    pub url: String,
    /// True when `host` is an IP literal (DNS does not apply).
    pub is_ip: bool,
}

/// Parse `host`, `host:port` or a URL.
pub fn parse_target(text: &str) -> Result<Target, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("Enter a host, host:port or URL".into());
    }
    let (host, port, url) = if t.contains("://") {
        let u = url::Url::parse(t).map_err(|e| format!("Not a valid URL: {e}"))?;
        let host = u.host_str().ok_or("The URL has no host")?.to_owned();
        let port = u.port_or_known_default().ok_or("The URL has no port")?;
        (host, port, t.to_owned())
    } else {
        let (host, port) = match t.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') || h.starts_with('[') => (
                h.trim_matches(['[', ']']).to_owned(),
                p.parse::<u16>()
                    .map_err(|_| format!("{p:?} is not a port"))?,
            ),
            _ => (t.trim_matches(['[', ']']).to_owned(), 443),
        };
        let scheme = if port == 443 { "https" } else { "http" };
        let url = if port == 443 || port == 80 {
            format!("{scheme}://{host}/")
        } else {
            format!("{scheme}://{host}:{port}/")
        };
        (host, port, url)
    };
    let is_ip = host.parse::<IpAddr>().is_ok();
    Ok(Target {
        host,
        port,
        url,
        is_ip,
    })
}

/// One probe's progress.
#[derive(Clone)]
pub enum Check<T> {
    /// Not run yet.
    Idle,
    /// In flight.
    Running,
    /// Not applicable to this target (reason).
    Skipped(String),
    /// Finished.
    Done(T),
    /// The probe itself failed (reason).
    Failed(String),
}

impl<T> Check<T> {
    fn running(&self) -> bool {
        matches!(self, Check::Running)
    }
}

/// The network checks view.
pub struct NetCheckView {
    target: Entity<InputState>,
    status: Option<String>,
    /// The target the results belong to.
    checked: Option<Target>,
    dns: Check<DnsResult>,
    tcp: Check<TcpResult>,
    tls: Check<TlsResult>,
    http: Check<HealthResult>,
    _sub: Subscription,
}

impl NetCheckView {
    /// Create an empty view.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let target = cx.new(|cx| {
            InputState::new(window, cx).placeholder("api.example.com, host:port or https://…")
        });
        let sub = cx.subscribe(&target, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            target,
            status: None,
            checked: None,
            dns: Check::Idle,
            tcp: Check::Idle,
            tls: Check::Idle,
            http: Check::Idle,
            _sub: sub,
        }
    }

    /// Fill the target field.
    pub fn set_target(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.target
            .update(cx, |t, cx| t.set_value(text.to_owned(), window, cx));
    }

    /// DNS result.
    pub fn dns(&self) -> &Check<DnsResult> {
        &self.dns
    }
    /// TCP result.
    pub fn tcp(&self) -> &Check<TcpResult> {
        &self.tcp
    }
    /// TLS result.
    pub fn tls(&self) -> &Check<TlsResult> {
        &self.tls
    }
    /// HTTP result.
    pub fn http(&self) -> &Check<HealthResult> {
        &self.http
    }
    /// True while any probe is in flight.
    pub fn busy(&self) -> bool {
        self.dns.running() || self.tcp.running() || self.tls.running() || self.http.running()
    }
    /// Last status line.
    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// Run all four checks against the target in the field.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let target = match parse_target(self.target.read(cx).value().as_ref()) {
            Ok(t) => t,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        self.status = None;
        self.checked = Some(target.clone());
        self.tcp = Check::Running;
        self.tls = Check::Running;
        self.http = Check::Running;
        self.dns = if target.is_ip {
            Check::Skipped("The target is an IP address; there is nothing to resolve.".into())
        } else {
            Check::Running
        };

        if !target.is_ip {
            let name = target.host.clone();
            let job = runtime()
                .spawn(async move { rigel_engine::checks::dns(&name, "A", None, TIMEOUT).await });
            cx.spawn(async move |this, cx| {
                let r = job.await.map_err(|e| e.to_string()).and_then(|r| r);
                this.update(cx, |t, cx| {
                    t.dns = r.map_or_else(Check::Failed, Check::Done);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let (host, port) = (target.host.clone(), target.port);
        let job =
            runtime().spawn(async move { rigel_engine::checks::tcp(&host, port, TIMEOUT).await });
        cx.spawn(async move |this, cx| {
            let r = job.await;
            this.update(cx, |t, cx| {
                t.tcp = r.map_or_else(|e| Check::Failed(e.to_string()), Check::Done);
                cx.notify();
            })
            .ok();
        })
        .detach();
        let (host, port) = (target.host.clone(), target.port);
        let job = runtime().spawn(async move {
            let opts = TlsOptions {
                timeout: Some(TIMEOUT),
                ..TlsOptions::default()
            };
            rigel_engine::checks::tls(&host, port, &opts).await
        });
        cx.spawn(async move |this, cx| {
            let r = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |t, cx| {
                t.tls = r.map_or_else(Check::Failed, Check::Done);
                cx.notify();
            })
            .ok();
        })
        .detach();
        let url = target.url.clone();
        let job = runtime().spawn(async move {
            let expect = HealthExpect {
                timeout: Some(TIMEOUT),
                ..HealthExpect::default()
            };
            rigel_engine::checks::http_health(&HttpClient::new(None), &url, &expect, None).await
        });
        cx.spawn(async move |this, cx| {
            let r = job.await;
            this.update(cx, |t, cx| {
                t.http = r.map_or_else(|e| Check::Failed(e.to_string()), Check::Done);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ---- rendering -------------------------------------------------------------

    fn card(
        &self,
        icon_name: &str,
        title: &str,
        verdict: (&str, u32),
        elapsed: Option<String>,
        body: Option<gpui::AnyElement>,
        p: Palette,
    ) -> gpui::AnyElement {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .rounded(s(radius::L))
            .border_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.panel))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .h(s(38.))
                    .px(s(14.))
                    .child(icon(icon_name, 15., p.c(p.muted)))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child(title.to_owned()),
                    )
                    .child(badge(verdict.0.to_owned(), p.c(verdict.1)))
                    .child(div().flex_1())
                    .children(elapsed.map(|e| {
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .child(e)
                    })),
            )
            .children(body.map(|b| {
                div()
                    .flex()
                    .flex_col()
                    .gap(s(5.))
                    .px(s(14.))
                    .pb(s(12.))
                    .pt(s(2.))
                    .border_t_1()
                    .border_color(p.c(p.hairline))
                    .child(b)
            }))
            .into_any_element()
    }

    fn note(text: &str, p: Palette) -> gpui::AnyElement {
        div()
            .text_size(s(font::S))
            .text_color(p.c(p.muted))
            .child(text.to_owned())
            .into_any_element()
    }

    fn dns_card(&self, p: Palette) -> gpui::AnyElement {
        match &self.dns {
            Check::Idle => self.card("globe", "DNS", ("not run", p.faint), None, None, p),
            Check::Running => self.card("globe", "DNS", ("checking", p.info), None, None, p),
            Check::Skipped(why) => self.card(
                "globe",
                "DNS",
                ("skipped", p.faint),
                None,
                Some(Self::note(why, p)),
                p,
            ),
            Check::Failed(e) => self.card(
                "globe",
                "DNS",
                ("failed", p.err),
                None,
                Some(Self::note(e, p)),
                p,
            ),
            Check::Done(r) => {
                let ok = r.found && r.error.is_none();
                let mut body = div().flex().flex_col().gap(s(4.));
                body = body.child(kv("Resolver", r.resolver.clone(), p)).child(kv(
                    "Status",
                    r.status.clone(),
                    p,
                ));
                for rec in &r.records {
                    body = body.child(kv(
                        &rec.rtype,
                        format!("{}   (TTL {} s)", rec.data, rec.ttl),
                        p,
                    ));
                }
                if let Some(e) = &r.error {
                    body = body.child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.err))
                            .child(e.clone()),
                    );
                }
                self.card(
                    "globe",
                    "DNS",
                    if ok {
                        ("resolved", p.ok)
                    } else {
                        ("not found", p.err)
                    },
                    Some(format!("{} ms", r.elapsed_ms)),
                    Some(body.into_any_element()),
                    p,
                )
            }
        }
    }

    fn tcp_card(&self, p: Palette) -> gpui::AnyElement {
        match &self.tcp {
            Check::Idle => self.card("plug", "TCP connect", ("not run", p.faint), None, None, p),
            Check::Running | Check::Skipped(_) => {
                self.card("plug", "TCP connect", ("checking", p.info), None, None, p)
            }
            Check::Failed(e) => self.card(
                "plug",
                "TCP connect",
                ("failed", p.err),
                None,
                Some(Self::note(e, p)),
                p,
            ),
            Check::Done(r) => {
                let mut body = div().flex().flex_col().gap(s(4.));
                body = body
                    .child(kv("Endpoint", format!("{}:{}", r.host, r.port), p))
                    .child(kv(
                        "Address",
                        r.address.clone().unwrap_or_else(|| "-".into()),
                        p,
                    ))
                    .child(kv("State", r.status.clone(), p));
                if let Some(e) = &r.error {
                    body = body.child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.err))
                            .child(e.clone()),
                    );
                }
                self.card(
                    "plug",
                    "TCP connect",
                    if r.open {
                        ("open", p.ok)
                    } else {
                        ("closed", p.err)
                    },
                    Some(format!("{:.0} ms", r.connect_ms)),
                    Some(body.into_any_element()),
                    p,
                )
            }
        }
    }

    fn tls_card(&self, p: Palette) -> gpui::AnyElement {
        match &self.tls {
            Check::Idle => self.card(
                "lock",
                "TLS certificate",
                ("not run", p.faint),
                None,
                None,
                p,
            ),
            Check::Running | Check::Skipped(_) => self.card(
                "lock",
                "TLS certificate",
                ("checking", p.info),
                None,
                None,
                p,
            ),
            Check::Failed(e) => self.card(
                "lock",
                "TLS certificate",
                ("failed", p.err),
                None,
                Some(Self::note(
                    &format!("{e} (the target may not speak TLS on this port)"),
                    p,
                )),
                p,
            ),
            Check::Done(r) => {
                let mut body = div().flex().flex_col().gap(s(4.));
                body = body
                    .child(kv(
                        "Protocol",
                        format!("{}  ·  {}", r.protocol, r.cipher),
                        p,
                    ))
                    .child(kv(
                        "ALPN",
                        r.alpn.clone().unwrap_or_else(|| "none".into()),
                        p,
                    ))
                    .child(kv(
                        "Trust",
                        match (&r.verify_error, r.trusted) {
                            (_, true) => "chain validates against the system roots".to_owned(),
                            (Some(e), _) => format!("not trusted: {e}"),
                            _ => "not trusted".to_owned(),
                        },
                        p,
                    ))
                    .child(kv(
                        "Host name",
                        if r.hostname_match {
                            "matches the certificate"
                        } else {
                            "does NOT match the certificate"
                        },
                        p,
                    ))
                    .child(kv(
                        "OCSP",
                        if r.ocsp_stapled {
                            "stapled"
                        } else {
                            "not stapled"
                        },
                        p,
                    ));
                for (ix, c) in r.chain.iter().enumerate() {
                    let role = if ix == 0 {
                        "Leaf"
                    } else if c.self_signed {
                        "Root"
                    } else {
                        "Intermediate"
                    };
                    let expiry = if c.days_left < 0 {
                        (format!("expired {} d ago", -c.days_left), p.err)
                    } else if c.days_left <= 30 {
                        (format!("expires in {} d", c.days_left), p.warn)
                    } else {
                        (format!("{} d left", c.days_left), p.ok)
                    };
                    body = body.child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .gap(s(3.))
                            .mt(s(8.))
                            .p(s(10.))
                            .rounded(s(radius::M))
                            .bg(p.c(p.bg))
                            .border_1()
                            .border_color(p.c(p.hairline))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(s(8.))
                                    .child(section(&format!("{} {}", ix + 1, role), p))
                                    .child(badge(expiry.0, p.c(expiry.1)))
                                    .child(div().flex_1())
                                    .child(
                                        div()
                                            .text_size(s(font::XS))
                                            .text_color(p.c(p.faint))
                                            .child(format!(
                                                "{}  ·  {}",
                                                c.key_type, c.signature_algorithm
                                            )),
                                    ),
                            )
                            .child(kv("Subject", c.subject.clone(), p))
                            .child(kv("Issuer", c.issuer.clone(), p))
                            .child(kv(
                                "Valid",
                                format!("{}  to  {}", c.not_before, c.not_after),
                                p,
                            ))
                            .children(
                                (!c.sans.is_empty()).then(|| kv("SANs", c.sans.join(", "), p)),
                            )
                            .child(kv("SHA-256", c.sha256.clone(), p)),
                    );
                }
                let verdict = if !r.trusted || !r.hostname_match || r.days_left < 0 {
                    ("problem", p.err)
                } else if r.days_left <= 30 {
                    ("expires soon", p.warn)
                } else {
                    ("valid", p.ok)
                };
                self.card(
                    "lock",
                    "TLS certificate",
                    verdict,
                    Some(format!("{:.0} ms handshake", r.handshake_ms)),
                    Some(body.into_any_element()),
                    p,
                )
            }
        }
    }

    fn http_card(&self, p: Palette) -> gpui::AnyElement {
        match &self.http {
            Check::Idle => self.card(
                "zap",
                "HTTP reachability",
                ("not run", p.faint),
                None,
                None,
                p,
            ),
            Check::Running | Check::Skipped(_) => self.card(
                "zap",
                "HTTP reachability",
                ("checking", p.info),
                None,
                None,
                p,
            ),
            Check::Failed(e) => self.card(
                "zap",
                "HTTP reachability",
                ("failed", p.err),
                None,
                Some(Self::note(e, p)),
                p,
            ),
            Check::Done(r) => {
                let mut body = div().flex().flex_col().gap(s(4.));
                body = body.child(kv("URL", r.url.clone(), p)).child(kv(
                    "Status",
                    r.status
                        .map_or_else(|| "no response".to_owned(), |s| s.to_string()),
                    p,
                ));
                for f in &r.failures {
                    body = body.child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.err))
                            .child(f.clone()),
                    );
                }
                self.card(
                    "zap",
                    "HTTP reachability",
                    if r.ok {
                        ("healthy", p.ok)
                    } else {
                        ("unhealthy", p.err)
                    },
                    Some(format!("{} ms", r.time_ms)),
                    Some(body.into_any_element()),
                    p,
                )
            }
        }
    }
}

impl Render for NetCheckView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let busy = self.busy();
        let top = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .h(s(48.))
            .px(s(14.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(field_flex(&self.target, p).debug_selector(|| "net-target".into()))
            .child(
                button(
                    "net-run",
                    "Run checks",
                    Some("play"),
                    BtnKind::Primary,
                    BtnSize::Md,
                    busy,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
            );
        let status = self.status.clone().map(|e| {
            div()
                .flex_none()
                .px(s(14.))
                .py(s(6.))
                .text_size(s(font::S))
                .text_color(p.c(p.err))
                .child(e)
        });
        let body: gpui::AnyElement = if self.checked.is_none() {
            empty_state_i(
                "network",
                "Check a host",
                "Enter a host, host:port or URL to resolve its name, connect, inspect its TLS certificate chain and test HTTP reachability.",
                None,
                p,
            )
            .into_any_element()
        } else {
            let cards = div()
                .flex()
                .flex_col()
                .gap(s(10.))
                .p(s(14.))
                .child(self.dns_card(p))
                .child(self.tcp_card(p))
                .child(self.tls_card(p))
                .child(self.http_card(p))
                .child(mono("", p));
            div()
                .flex_1()
                .min_h_0()
                .child(vscroll("netcheck-cards", window, cx, cards))
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(top)
            .children(status)
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_parse() {
        let t = parse_target("api.example.com").unwrap();
        assert_eq!(
            (t.host.as_str(), t.port, t.url.as_str(), t.is_ip),
            ("api.example.com", 443, "https://api.example.com/", false)
        );
        let t = parse_target("127.0.0.1:8080").unwrap();
        assert_eq!(
            (t.port, t.url.as_str(), t.is_ip),
            (8080, "http://127.0.0.1:8080/", true)
        );
        let t = parse_target("https://x.io/health?a=1").unwrap();
        assert_eq!(
            (t.host.as_str(), t.port, t.url.as_str()),
            ("x.io", 443, "https://x.io/health?a=1")
        );
        assert!(parse_target("").is_err());
        assert!(parse_target("host:notaport").is_err());
    }
}
