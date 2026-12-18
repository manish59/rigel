//! `rigel record`: record local HTTP traffic through a loopback proxy and export a
//! clean, secret-redacted, chained Rigel flow folder (`folder.toml` + numbered `*.req.toml`).

use std::collections::HashSet;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use anyhow::{Context, Result};
use rigel_capture::flow_export::{
    ExportOptions, ExportedFlow, RecordedExchange, exchanges_to_flow, write_flow,
};
use rigel_capture::proxy::{Entry, Kind, Proxy};
use serde::Serialize;

use crate::json_out;

/// Arguments of `rigel record`.
#[derive(clap::Args, Debug, Clone)]
pub struct RecordArgs {
    /// Output folder to write `folder.toml` and numbered `*.req.toml` files into.
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,
    /// Loopback port to listen on (0 picks a free ephemeral port).
    #[arg(long, value_name = "PORT", default_value_t = 8888)]
    pub port: u16,
    /// Only record requests whose host matches this glob (e.g. `api.example.com`,
    /// `*.example.com`, `127.0.0.1`). Repeatable.
    #[arg(long = "host", value_name = "GLOB")]
    pub hosts: Vec<String>,
    /// Stop recording automatically once this many HTTP exchanges complete.
    #[arg(long, value_name = "N")]
    pub max: Option<usize>,
}

#[derive(Debug, Serialize)]
struct RecordOutput {
    out: String,
    proxy: String,
    exchanges: usize,
    files: Vec<String>,
    env_vars: std::collections::BTreeMap<String, String>,
    secret_vars: Vec<String>,
}

struct CaptureOutcome {
    exchanges: Vec<RecordedExchange>,
    skipped_tunnels: usize,
}

/// Run `rigel record`.
pub async fn run(args: RecordArgs, json: bool) -> Result<bool> {
    let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), args.port);
    let proxy = Proxy::start(bind, vec![], false)
        .await
        .with_context(|| format!("starting record proxy on {bind}"))?;
    let proxy_url = format!("http://{}", proxy.addr);

    if !json {
        eprintln!("Recording HTTP traffic on {proxy_url}");
        eprintln!("  export HTTP_PROXY={proxy_url}");
        if !args.hosts.is_empty() {
            eprintln!("  host filter: {}", args.hosts.join(", "));
        }
        match args.max {
            Some(n) => {
                eprintln!("Press Ctrl-C to stop early, or wait for {n} exchange(s) to complete...")
            }
            None => eprintln!(
                "Press Ctrl-C to stop and write flow to {}...",
                args.out.display()
            ),
        }
    }

    let stop = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let outcome = collect_exchanges(&proxy, &args.hosts, args.max, stop, !json).await;

    let mut warnings = Vec::new();
    if outcome.skipped_tunnels > 0 {
        let msg = format!(
            "skipped {} HTTPS CONNECT tunnel(s): `rigel record` inspects plain HTTP only (no MITM CA); point your app at a local HTTP endpoint to record bodies",
            outcome.skipped_tunnels
        );
        if !json {
            eprintln!("warning: {msg}");
        }
        warnings.push(msg);
    }

    if outcome.exchanges.is_empty() {
        if json {
            json_out::emit(
                "record",
                true,
                &RecordOutput {
                    out: args.out.display().to_string(),
                    proxy: proxy_url,
                    exchanges: 0,
                    files: Vec::new(),
                    env_vars: Default::default(),
                    secret_vars: Vec::new(),
                },
                &warnings,
            );
        } else {
            println!("No HTTP exchanges were recorded; nothing written.");
        }
        return Ok(true);
    }

    let (flow, written) = export_and_write(&args.out, &outcome.exchanges)?;

    if json {
        json_out::emit(
            "record",
            true,
            &RecordOutput {
                out: args.out.display().to_string(),
                proxy: proxy_url,
                exchanges: outcome.exchanges.len(),
                files: written.iter().map(|p| p.display().to_string()).collect(),
                env_vars: flow.env_vars,
                secret_vars: flow.secret_vars.into_iter().collect(),
            },
            &warnings,
        );
    } else {
        println!(
            "\nRecorded {} exchange(s) -> {}",
            outcome.exchanges.len(),
            args.out.display()
        );
        for path in &written {
            println!("  wrote {}", path.display());
        }
        if !flow.env_vars.is_empty() {
            println!("\nEnvironment variables:");
            for (k, v) in &flow.env_vars {
                println!("  {k} = {v}");
            }
        }
        if !flow.secret_vars.is_empty() {
            println!("\nRequired secret variables (redacted from files — set before running):");
            for var in &flow.secret_vars {
                println!("  {{{{{var}}}}}");
            }
        }
    }

    Ok(true)
}

fn export_and_write(
    out: &std::path::Path,
    exchanges: &[RecordedExchange],
) -> Result<(ExportedFlow, Vec<PathBuf>)> {
    let folder_name = out
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let opts = ExportOptions {
        folder_name,
        ..ExportOptions::default()
    };
    let flow = exchanges_to_flow(exchanges, &opts);
    let written = write_flow(out, &flow)
        .with_context(|| format!("writing recorded flow to {}", out.display()))?;
    Ok((flow, written))
}

async fn collect_exchanges<F>(
    proxy: &Proxy,
    hosts: &[String],
    max: Option<usize>,
    stop: F,
    progress: bool,
) -> CaptureOutcome
where
    F: Future<Output = ()>,
{
    if max == Some(0) {
        return CaptureOutcome {
            exchanges: Vec::new(),
            skipped_tunnels: 0,
        };
    }

    let mut rx = proxy.state.subscribe();
    let mut seen_http: HashSet<u64> = HashSet::new();
    let mut seen_tunnels: HashSet<u64> = HashSet::new();
    let mut count = 0usize;

    tokio::pin!(stop);

    loop {
        let reached = scan_entries(
            &proxy.state.entries(),
            hosts,
            max,
            progress,
            &mut seen_http,
            &mut seen_tunnels,
            &mut count,
        );
        if reached {
            break;
        }
        tokio::select! {
            _ = &mut stop => break,
            recv = rx.recv() => match recv {
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    }

    // Final snapshot in start order, filtered and capped to `max`.
    let entries = proxy.state.entries();
    let mut exchanges = Vec::new();
    let mut skipped_tunnels = 0usize;
    for entry in &entries {
        if entry.pending {
            continue;
        }
        if entry.kind == Kind::Tunnel {
            if host_allowed(hosts, &entry.host) {
                skipped_tunnels += 1;
            }
            continue;
        }
        if !host_allowed(hosts, &entry.host) {
            continue;
        }
        if let Some(ex) = RecordedExchange::from_proxy_entry(entry) {
            exchanges.push(ex);
            if max.is_some_and(|limit| exchanges.len() >= limit) {
                break;
            }
        }
    }

    CaptureOutcome {
        exchanges,
        skipped_tunnels,
    }
}

fn scan_entries(
    entries: &[Entry],
    hosts: &[String],
    max: Option<usize>,
    progress: bool,
    seen_http: &mut HashSet<u64>,
    seen_tunnels: &mut HashSet<u64>,
    count: &mut usize,
) -> bool {
    for entry in entries {
        if entry.pending {
            continue;
        }
        if entry.kind == Kind::Tunnel {
            if host_allowed(hosts, &entry.host) && seen_tunnels.insert(entry.id) && progress {
                eprintln!(
                    "  [skip] CONNECT {} (HTTPS tunnel — plain HTTP only)",
                    entry.url
                );
            }
            continue;
        }
        if !host_allowed(hosts, &entry.host) {
            continue;
        }
        if seen_http.insert(entry.id) {
            *count += 1;
            if progress {
                eprintln!(
                    "  [{count}] {} {} -> {}",
                    entry.method, entry.url, entry.status
                );
            }
            if max.is_some_and(|limit| *count >= limit) {
                return true;
            }
        }
    }
    false
}

fn host_allowed(patterns: &[String], host: &str) -> bool {
    if patterns.is_empty() {
        return true;
    }
    patterns.iter().any(|p| host_matches_glob(p, host))
}

/// Case-insensitive glob match (`*` = any sequence, `?` = single char) on a hostname.
pub fn host_matches_glob(pattern: &str, host: &str) -> bool {
    let pat = pattern.trim().to_ascii_lowercase();
    let host_no_port = host
        .split(':')
        .next()
        .unwrap_or(host)
        .trim()
        .to_ascii_lowercase();
    glob_match(pat.as_bytes(), host_no_port.as_bytes())
}

fn glob_match(pat: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);

    while t < text.len() {
        if p < pat.len() && (pat[p] == b'?' || pat[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == b'*' {
            star_p = Some(p);
            p += 1;
            star_t = t;
        } else if let Some(sp) = star_p {
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn host_glob_matching() {
        assert!(host_matches_glob("api.example.com", "api.example.com"));
        assert!(host_matches_glob("api.example.com", "API.EXAMPLE.COM:8080"));
        assert!(host_matches_glob("*.example.com", "api.example.com"));
        assert!(host_matches_glob("*.example.com", "a.b.example.com"));
        assert!(!host_matches_glob("*.example.com", "example.com"));
        assert!(host_matches_glob("api-?.local", "api-1.local"));
        assert!(!host_matches_glob("api-?.local", "api-12.local"));
        assert!(host_matches_glob("*", "anything.test"));
    }

    async fn send_via_proxy(proxy_addr: SocketAddr, raw_req: &str) -> String {
        let mut stream = TcpStream::connect(proxy_addr).await.unwrap();
        stream.write_all(raw_req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn record_captures_chains_redacts_and_writes_flow() {
        let origin = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/orders"))
            .respond_with(
                ResponseTemplate::new(201)
                    .insert_header("content-type", "application/json")
                    .set_body_string(r#"{"order_id":"ord_live_4242"}"#),
            )
            .mount(&origin)
            .await;
        Mock::given(method("GET"))
            .and(path("/orders/ord_live_4242"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_string(r#"{"order_id":"ord_live_4242","status":"created"}"#),
            )
            .mount(&origin)
            .await;

        let proxy = Proxy::start("127.0.0.1:0".parse().unwrap(), vec![], false)
            .await
            .unwrap();
        let proxy_addr = proxy.addr;
        let base_uri = origin.uri();

        let recorder = tokio::spawn(async move {
            let outcome = collect_exchanges(
                &proxy,
                &["127.0.0.1".to_owned()],
                Some(2),
                std::future::pending::<()>(),
                false,
            )
            .await;
            outcome.exchanges
        });

        // Step 1: POST /orders with a literal Bearer secret.
        let body = r#"{"item":"book"}"#;
        let req1 = format!(
            "POST {base_uri}/orders HTTP/1.1\r\n\
             Host: 127.0.0.1\r\n\
             Authorization: Bearer super_secret_token_987654\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {body}",
            body.len()
        );
        let resp1 = send_via_proxy(proxy_addr, &req1).await;
        assert!(resp1.contains("201"), "{resp1}");

        // Step 2: GET /orders/ord_live_4242 using the ID returned in Step 1.
        let req2 = format!(
            "GET {base_uri}/orders/ord_live_4242 HTTP/1.1\r\n\
             Host: 127.0.0.1\r\n\
             Authorization: Bearer super_secret_token_987654\r\n\
             Connection: close\r\n\r\n"
        );
        let resp2 = send_via_proxy(proxy_addr, &req2).await;
        assert!(resp2.contains("200"), "{resp2}");

        let exchanges = tokio::time::timeout(std::time::Duration::from_secs(5), recorder)
            .await
            .expect("recorder timed out")
            .unwrap();
        assert_eq!(exchanges.len(), 2);

        let dir = tempfile::tempdir().unwrap();
        let out_dir = dir.path().join("checkout-flow");
        let (flow, written) = export_and_write(&out_dir, &exchanges).unwrap();

        assert_eq!(written.len(), 3);
        assert!(out_dir.join("folder.toml").is_file());
        assert!(out_dir.join("01-post-orders.req.toml").is_file());
        assert!(out_dir.join("02-get-orders.req.toml").is_file());
        assert!(flow.secret_vars.contains("auth_token"));
        assert_eq!(
            flow.env_vars.get("base_url").map(String::as_str),
            Some(base_uri.as_str())
        );

        let step1_toml = std::fs::read_to_string(out_dir.join("01-post-orders.req.toml")).unwrap();
        let step2_toml = std::fs::read_to_string(out_dir.join("02-get-orders.req.toml")).unwrap();
        assert!(!step1_toml.contains("super_secret_token_987654"));
        assert!(!step2_toml.contains("super_secret_token_987654"));
        assert!(
            step1_toml
                .contains(r#"rigel.environment.set("order_id", rigel.response.json().order_id);"#)
        );
        assert!(step2_toml.contains("{{base_url}}/orders/{{order_id}}"));
    }
}
