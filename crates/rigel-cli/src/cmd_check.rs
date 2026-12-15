//! `rigel check dns|tcp|tls|http` and `rigel test auth`.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use rigel_engine::HttpClient;
use rigel_engine::checks::authsec::{AuthTestOptions, VariantKind, run_auth_tests};
use rigel_engine::checks::{self, HealthExpect, TlsOptions};
use rigel_engine::single::SendOptions;
use rigel_model::Environment;
use rigel_model::fs::{load_collection, load_environment};
use rigel_script::{Engines, Limits};
use serde::Serialize;

use crate::{Reporter, json_out, report, report_html, report_md};

/// Arguments of `rigel check`.
#[derive(Args)]
pub struct CheckArgs {
    #[command(subcommand)]
    pub what: Check,
}

/// What to check.
#[derive(Subcommand)]
pub enum Check {
    /// Resolve a DNS name and show records with TTLs.
    Dns {
        /// Name to resolve.
        name: String,
        /// Record type: A, AAAA, CNAME, MX, TXT, NS, SRV, CAA.
        #[arg(short = 't', long = "type", default_value = "A")]
        rtype: String,
        /// Resolver as IP or IP:port (default: the system resolver).
        #[arg(long)]
        resolver: Option<String>,
        /// Fail unless this value is among the records (repeatable).
        #[arg(long = "expect", value_name = "VALUE")]
        expect: Vec<String>,
        /// Fail when the smallest TTL is below this many seconds.
        #[arg(long, value_name = "SECONDS")]
        min_ttl: Option<u32>,
        /// Timeout in milliseconds.
        #[arg(long, default_value_t = 5000)]
        timeout: u64,
    },
    /// Check that a TCP port accepts connections.
    Tcp {
        /// Host name or IP.
        host: String,
        /// Port.
        port: u16,
        /// Expected state: `open` (default) or `closed`.
        #[arg(long, default_value = "open")]
        expect: String,
        /// Fail when connecting took longer than this many milliseconds.
        #[arg(long, value_name = "MS")]
        max_ms: Option<f64>,
        /// Timeout in milliseconds.
        #[arg(long, default_value_t = 5000)]
        timeout: u64,
    },
    /// Inspect a server's TLS certificate chain and negotiated parameters.
    Tls {
        /// Host name or IP.
        host: String,
        /// Port.
        #[arg(default_value_t = 443)]
        port: u16,
        /// Server name to send (default: the host).
        #[arg(long)]
        sni: Option<String>,
        /// Fail when the certificate expires in fewer than this many days.
        #[arg(long, value_name = "DAYS")]
        min_days: Option<i64>,
        /// Extra trusted CA certificate (PEM file).
        #[arg(long, value_name = "PEM")]
        ca: Option<PathBuf>,
        /// Do not fail on an untrusted chain or a host name mismatch; just report.
        #[arg(long)]
        insecure: bool,
        /// Fail unless the server staples an OCSP response.
        #[arg(long)]
        require_ocsp: bool,
        /// Timeout in milliseconds.
        #[arg(long, default_value_t = 10000)]
        timeout: u64,
    },
    /// GET a URL and check status, latency and body.
    Http {
        /// URL to request.
        url: String,
        /// Accepted status codes, comma separated (default: any 2xx).
        #[arg(long, value_delimiter = ',')]
        status: Vec<u16>,
        /// Fail when the response took longer than this many milliseconds.
        #[arg(long, value_name = "MS")]
        max_ms: Option<u64>,
        /// Fail unless the body contains this text.
        #[arg(long, value_name = "TEXT")]
        contains: Option<String>,
        /// Timeout in milliseconds.
        #[arg(long, default_value_t = 10000)]
        timeout: u64,
    },
}

#[derive(Serialize)]
struct CheckOut {
    check: &'static str,
    ok: bool,
    failures: Vec<String>,
    result: serde_json::Value,
}

fn io_error(msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(std::io::Error::other(msg.into()))
}

fn finish(out: CheckOut, json: bool, human: impl FnOnce()) -> Result<bool> {
    if json {
        json_out::emit("check", out.ok, &out, &[]);
    } else {
        human();
        for f in &out.failures {
            eprintln!("FAIL: {f}");
        }
        if out.ok {
            println!("ok");
        }
    }
    Ok(out.ok)
}

/// Run `rigel check`; the bool is false when an expectation failed.
pub async fn run(args: CheckArgs, json: bool) -> Result<bool> {
    match args.what {
        Check::Dns {
            name,
            rtype,
            resolver,
            expect,
            min_ttl,
            timeout,
        } => {
            let r = checks::dns(
                &name,
                &rtype,
                resolver.as_deref(),
                Duration::from_millis(timeout),
            )
            .await
            .map_err(anyhow::Error::msg)?;
            if r.status == "error" {
                return Err(io_error(format!(
                    "dns error: {}",
                    r.error.clone().unwrap_or_default()
                )));
            }
            let mut failures = Vec::new();
            if !r.found {
                failures.push(format!("no {} records for {name} ({})", r.rtype, r.status));
            }
            for e in &expect {
                let want = e.trim_end_matches('.');
                if !r
                    .records
                    .iter()
                    .any(|x| x.data.trim_end_matches('.').eq_ignore_ascii_case(want))
                {
                    failures.push(format!("expected record {e:?} not found"));
                }
            }
            if let (Some(min), Some(have)) = (min_ttl, r.min_ttl)
                && have < min
            {
                failures.push(format!("TTL {have}s is below the minimum {min}s"));
            }
            let out = CheckOut {
                check: "dns",
                ok: failures.is_empty(),
                failures,
                result: serde_json::to_value(&r)?,
            };
            finish(out, json, || {
                println!(
                    "{} {} via {} ({} ms)",
                    r.name, r.rtype, r.resolver, r.elapsed_ms
                );
                for x in &r.records {
                    let pri = x.priority.map(|p| format!(" pri={p}")).unwrap_or_default();
                    println!("  {:<6} ttl={:<6}{pri} {}", x.rtype, x.ttl, x.data);
                }
                if r.records.is_empty() {
                    println!("  ({})", r.status);
                }
            })
        }
        Check::Tcp {
            host,
            port,
            expect,
            max_ms,
            timeout,
        } => {
            if expect != "open" && expect != "closed" {
                bail!("--expect must be `open` or `closed`");
            }
            let r = checks::tcp(&host, port, Duration::from_millis(timeout)).await;
            let mut failures = Vec::new();
            let want_open = expect == "open";
            if r.open != want_open {
                failures.push(format!("{host}:{port} is {} (expected {expect})", r.status));
            }
            if let Some(max) = max_ms
                && r.open
                && r.connect_ms > max
            {
                failures.push(format!(
                    "connect took {:.1} ms (max {max} ms)",
                    r.connect_ms
                ));
            }
            let out = CheckOut {
                check: "tcp",
                ok: failures.is_empty(),
                failures,
                result: serde_json::to_value(&r)?,
            };
            finish(out, json, || {
                println!("{host}:{port} {} ({:.1} ms)", r.status, r.connect_ms)
            })
        }
        Check::Tls {
            host,
            port,
            sni,
            min_days,
            ca,
            insecure,
            require_ocsp,
            timeout,
        } => {
            let extra_roots = match ca {
                Some(p) => {
                    let pem =
                        std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?;
                    let roots = checks::tls::pem_certificates(&pem)
                        .map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
                    if roots.is_empty() {
                        bail!("{} contains no certificates", p.display());
                    }
                    roots
                }
                None => vec![],
            };
            let r = checks::tls(
                &host,
                port,
                &TlsOptions {
                    sni,
                    timeout: Some(Duration::from_millis(timeout)),
                    extra_roots,
                },
            )
            .await
            .map_err(io_error)?;
            let mut failures = Vec::new();
            if !insecure {
                if !r.trusted {
                    failures.push(format!(
                        "certificate chain is not trusted: {}",
                        r.verify_error.clone().unwrap_or_default()
                    ));
                }
                if !r.hostname_match {
                    failures.push(format!("certificate does not cover {}", r.sni));
                }
            }
            if let Some(min) = min_days
                && r.days_left < min
            {
                failures.push(format!(
                    "certificate expires in {} days (minimum {min})",
                    r.days_left
                ));
            }
            if require_ocsp && !r.ocsp_stapled {
                failures.push("no OCSP response stapled".into());
            }
            let out = CheckOut {
                check: "tls",
                ok: failures.is_empty(),
                failures,
                result: serde_json::to_value(&r)?,
            };
            finish(out, json, || {
                println!(
                    "{host}:{port} {} {} alpn={} trusted={} hostname_match={} ocsp_stapled={}",
                    r.protocol,
                    r.cipher,
                    r.alpn.as_deref().unwrap_or("-"),
                    r.trusted,
                    r.hostname_match,
                    r.ocsp_stapled
                );
                for (i, c) in r.chain.iter().enumerate() {
                    println!(
                        "  [{i}] {}\n      issuer {}\n      {} to {} ({} days left)\n      {} / {}",
                        c.subject,
                        c.issuer,
                        c.not_before,
                        c.not_after,
                        c.days_left,
                        c.key_type,
                        c.signature_algorithm
                    );
                    if !c.sans.is_empty() {
                        println!("      SANs: {}", c.sans.join(", "));
                    }
                }
            })
        }
        Check::Http {
            url,
            status,
            max_ms,
            contains,
            timeout,
        } => {
            let r = checks::http_health(
                &HttpClient::default(),
                &url,
                &HealthExpect {
                    status,
                    max_ms,
                    body_contains: contains,
                    timeout: Some(Duration::from_millis(timeout)),
                },
                None,
            )
            .await;
            if r.status.is_none() {
                return Err(io_error(
                    r.failures
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "request failed".into()),
                ));
            }
            let out = CheckOut {
                check: "http",
                ok: r.ok,
                failures: r.failures.clone(),
                result: serde_json::to_value(&r)?,
            };
            finish(out, json, || {
                println!("{url} -> {} in {} ms", r.status.unwrap_or(0), r.time_ms)
            })
        }
    }
}

// ---------------------------------------------------------------------------
// rigel test auth
// ---------------------------------------------------------------------------

/// Arguments of `rigel test`.
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct TestArgs {
    #[command(subcommand)]
    pub what: Option<TestKind>,
    #[command(flatten)]
    pub files: crate::cmd_test::FilesArgs,
}

/// Kinds of generated tests.
#[derive(Subcommand)]
pub enum TestKind {
    /// Send negative auth variants (no credentials, malformed or expired token,
    /// wrong scope, another user's credentials) and expect them to be refused.
    Auth(Box<AuthArgs>),
}

/// Arguments of `rigel test auth`.
#[derive(Args)]
pub struct AuthArgs {
    /// Collection directory (contains rigel.toml).
    #[arg(default_value = ".")]
    collection: PathBuf,
    /// Environment of the legitimate user (user A): name or file path.
    #[arg(long = "as", value_name = "ENV")]
    as_user: Option<String>,
    /// Environment of a second user (user B) for the cross-user (IDOR) variant.
    #[arg(long, value_name = "ENV")]
    other: Option<String>,
    /// Test only this folder or request (path or name).
    #[arg(long)]
    folder: Option<String>,
    /// Statuses that count as refused, comma separated.
    #[arg(long, value_delimiter = ',', default_values_t = [401u16, 403, 404])]
    expect: Vec<u16>,
    /// Override the expected statuses of one variant: KIND=401,403 (repeatable).
    #[arg(long = "expect-for", value_name = "KIND=CODES")]
    expect_for: Vec<String>,
    /// Variants to run, comma separated (default: all). One of no_credentials,
    /// malformed_token, expired_jwt, wrong_scope, idor.
    #[arg(long, value_delimiter = ',')]
    variants: Vec<String>,
    /// A token that is valid but lacks the required scope (enables `wrong_scope`).
    #[arg(long, value_name = "TOKEN")]
    wrong_scope_token: Option<String>,
    /// HMAC key to re-sign expired bearer JWTs (default: unsigned expired token).
    #[arg(long, value_name = "KEY")]
    jwt_secret: Option<String>,
    /// Request timeout, in milliseconds.
    #[arg(long = "timeout-request", value_name = "MS")]
    timeout_request: Option<u64>,
    /// Reporters to use (repeatable).
    #[arg(short, long, value_enum, default_values_t = [Reporter::Cli])]
    reporters: Vec<Reporter>,
    /// Where to write the JSON report.
    #[arg(long, value_name = "PATH", default_value = "rigel-auth-report.json")]
    report_json: PathBuf,
    /// Where to write the JUnit XML report.
    #[arg(long, value_name = "PATH", default_value = "rigel-auth-report.xml")]
    report_junit: PathBuf,
    /// Where to write the markdown report.
    #[arg(long, value_name = "PATH", default_value = "rigel-auth-report.md")]
    report_markdown: PathBuf,
    /// Where to write the HTML report.
    #[arg(long, value_name = "PATH", default_value = "rigel-auth-report.html")]
    report_html: PathBuf,
    /// Trust the collection for this invocation only (also `RIGEL_TRUST=1`). Untrusted
    /// collections run without their request-level proxy/TLS overrides, `[hosts]` aliases
    /// and file reads.
    #[arg(long)]
    trust: bool,
    #[command(flatten)]
    policy: crate::cmd_policy::PolicyOpts,
}

pub(crate) fn secret_env_name(prefix: Option<&str>, key: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect()
    };
    match prefix {
        Some(p) => format!("RIGEL_SECRET_{}_{}", clean(p), clean(key)),
        None => format!("RIGEL_SECRET_{}", clean(key)),
    }
}

/// Fill blank secret values from `RIGEL_SECRET_<ENV>_<KEY>` (and, for the
/// first user, `RIGEL_SECRET_<KEY>`).
pub(crate) fn fill_secrets(env: &mut Environment, allow_plain: bool) {
    let name = env.name.clone();
    for v in env
        .variables
        .iter_mut()
        .filter(|v| v.secret && v.value.is_empty())
    {
        let found = std::env::var(secret_env_name(Some(&name), &v.key))
            .ok()
            .or_else(|| {
                allow_plain
                    .then(|| std::env::var(secret_env_name(None, &v.key)).ok())
                    .flatten()
            });
        if let Some(val) = found {
            v.value = val;
        }
    }
}

pub(crate) fn pick_env(c: &rigel_model::Collection, sel: &str) -> Result<Environment> {
    if Path::new(sel).is_file() {
        return Ok(load_environment(Path::new(sel))?);
    }
    match c.environment(sel) {
        Some(e) => Ok(e.clone()),
        None => bail!(
            "no environment named {sel:?} (available: {})",
            c.environments
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Run `rigel test auth`; false when a variant was accepted.
pub async fn test(args: TestArgs, json: bool) -> Result<bool> {
    let Some(TestKind::Auth(args)) = args.what else {
        return crate::cmd_test::run(args.files, json).await;
    };
    let collection = load_collection(&args.collection)?;
    let mut env_a = match &args.as_user {
        Some(s) => Some(pick_env(&collection, s)?),
        None => None,
    };
    if let Some(e) = env_a.as_mut() {
        fill_secrets(e, true);
    }
    let mut env_b = match &args.other {
        Some(s) => Some(pick_env(&collection, s)?),
        None => None,
    };
    if let Some(e) = env_b.as_mut() {
        fill_secrets(e, false);
    }
    // The same workspace trust as `rigel run`: a cloned collection must not route the
    // user's real tokens through its own proxy or turn TLS checks off (RIGEL-AUDIT-019).
    let trust = crate::cmd_trust::decide(&args.collection, args.trust);
    if trust == rigel_engine::Trust::Restricted {
        eprintln!("warning: {}", crate::cmd_trust::notice(&args.collection));
    }
    // The same policy as `rigel run` (RIGEL-AUDIT-090): host rules apply to every probe.
    let guard = crate::cmd_policy::load(&args.policy, &args.collection)?.map(|p| {
        crate::cmd_policy::guard(
            &std::sync::Arc::new(p),
            env_a.as_ref().map(|e| e.name.as_str()),
            &collection.meta.name,
            args.policy.policy_approve,
        ) as std::sync::Arc<dyn rigel_engine::single::SendGuard>
    });
    let base = SendOptions {
        environment: env_a.clone(),
        base_dir: args.collection.clone(),
        script_limits: Limits::default(),
        interactive: false,
        run_scripts: false,
        trust,
        guard,
        ..Default::default()
    };
    let mut opts = AuthTestOptions::new(base);
    opts.other = env_b;
    opts.only = args.folder.clone();
    opts.expect = args.expect.clone();
    opts.wrong_scope_token = args.wrong_scope_token.clone();
    opts.jwt_secret = args.jwt_secret.clone();
    for item in &args.expect_for {
        let (k, codes) = item
            .split_once('=')
            .with_context(|| format!("expected KIND=CODES, got {item:?}"))?;
        let kind = VariantKind::parse(k).with_context(|| format!("unknown variant {k:?}"))?;
        let codes = codes
            .split(',')
            .map(|c| c.trim().parse::<u16>())
            .collect::<Result<Vec<_>, _>>()
            .with_context(|| format!("invalid status list in {item:?}"))?;
        opts.expect_by_kind.insert(kind, codes);
    }
    if !args.variants.is_empty() {
        opts.kinds = args
            .variants
            .iter()
            .map(|v| VariantKind::parse(v).with_context(|| format!("unknown variant {v:?}")))
            .collect::<Result<_>>()?;
    }

    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let printer = report::CliPrinter {
        color,
        verbose: false,
    };
    let show_cli = !json && args.reporters.contains(&Reporter::Cli);
    if show_cli {
        printer.header(
            &collection.meta.name,
            &args.collection,
            env_a.as_ref().map(|e| e.name.as_str()),
        );
    }
    let http = HttpClient::new(args.timeout_request.map(Duration::from_millis));
    let rep = run_auth_tests(&http, &Arc::new(Engines::default()), &collection, &opts).await;
    if show_cli {
        for r in &rep.summary.results {
            printer.result(r);
        }
        printer.summary(&rep.summary);
        if rep.unauthenticated_requests > 0 {
            println!(
                "{} request(s) without auth were not tested",
                rep.unauthenticated_requests
            );
        }
    }
    let summary = &rep.summary;
    if args.reporters.contains(&Reporter::Json) {
        std::fs::write(&args.report_json, serde_json::to_string_pretty(summary)?)
            .with_context(|| format!("writing {}", args.report_json.display()))?;
    }
    if args.reporters.contains(&Reporter::Junit) {
        std::fs::write(&args.report_junit, report::junit(summary)?)
            .with_context(|| format!("writing {}", args.report_junit.display()))?;
    }
    if args.reporters.contains(&Reporter::Markdown) {
        std::fs::write(&args.report_markdown, report_md::markdown(summary))
            .with_context(|| format!("writing {}", args.report_markdown.display()))?;
    }
    if args.reporters.contains(&Reporter::Html) {
        std::fs::write(&args.report_html, report_html::html(summary))
            .with_context(|| format!("writing {}", args.report_html.display()))?;
    }
    if json {
        json_out::emit(
            "test",
            rep.success(),
            &serde_json::json!({
                "kind": "auth",
                "variants": rep.variants,
                "unauthenticated_requests": rep.unauthenticated_requests,
                "summary": summary,
            }),
            &[],
        );
    }
    Ok(rep.success())
}
