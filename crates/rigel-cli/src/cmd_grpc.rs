//! `rigel grpc list|describe|call`.

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use rigel_grpc::{CallOptions, ConnectOptions, Schema};
use serde_json::Value;

/// Arguments of `rigel grpc`.
#[derive(Args)]
pub struct GrpcArgs {
    #[command(subcommand)]
    cmd: GrpcCmd,
    #[command(flatten)]
    policy: crate::cmd_policy::PolicyOpts,
}

#[derive(Subcommand)]
enum GrpcCmd {
    /// List services and methods.
    List {
        addr: String,
        #[command(flatten)]
        conn: Conn,
    },
    /// Describe a service, method or message (and print an example request).
    Describe {
        addr: String,
        /// Service, `Service/Method` or message full name.
        symbol: String,
        #[command(flatten)]
        conn: Conn,
    },
    /// Call a method.
    Call {
        addr: String,
        /// `package.Service/Method`.
        method: String,
        /// Request JSON, `@file`, or `-` for stdin. Repeat or pass an array for
        /// client-streaming calls.
        #[arg(short, long)]
        data: Vec<String>,
        /// Metadata, `key: value` (repeatable).
        #[arg(short = 'H', long = "header")]
        header: Vec<String>,
        /// Deadline in seconds.
        #[arg(long)]
        timeout: Option<f64>,
        #[command(flatten)]
        conn: Conn,
    },
}

#[derive(Args)]
struct Conn {
    /// `.proto` file(s) to use instead of server reflection.
    #[arg(long)]
    proto: Vec<PathBuf>,
    /// Import search path for `.proto` files.
    #[arg(long = "import-path")]
    import_path: Vec<PathBuf>,
    /// Use plaintext HTTP/2 (h2c) for a bare host:port address.
    #[arg(long)]
    plaintext: bool,
    /// PEM CA certificate.
    #[arg(long)]
    ca: Option<PathBuf>,
    /// PEM client certificate (mTLS).
    #[arg(long)]
    cert: Option<PathBuf>,
    /// PEM client key (mTLS).
    #[arg(long)]
    key: Option<PathBuf>,
    /// Skip server certificate verification (INSECURE).
    #[arg(long)]
    insecure: bool,
    /// TLS server name override.
    #[arg(long)]
    domain: Option<String>,
}

async fn read(p: &Option<PathBuf>) -> Result<Option<Vec<u8>>> {
    match p {
        Some(p) => Ok(Some(
            tokio::fs::read(p)
                .await
                .with_context(|| format!("reading {}", p.display()))?,
        )),
        None => Ok(None),
    }
}

async fn open(
    addr: &str,
    c: &Conn,
    policy: &crate::cmd_policy::PolicyOpts,
) -> Result<(tonic_channel::Channel, Schema)> {
    // The governance policy, as `rigel run` applies it (RIGEL-AUDIT-094): the URL dialed,
    // read as `rigel_grpc::connect` reads the address. A trusted `.rigel/policy.toml` is
    // looked for in the current directory.
    let url = if addr.starts_with("http://") || addr.starts_with("https://") {
        addr.to_owned()
    } else if c.plaintext {
        format!("http://{addr}")
    } else {
        format!("https://{addr}")
    };
    crate::cmd_policy::check_direct_url(
        policy,
        std::path::Path::new("."),
        "grpc",
        &url,
        !c.insecure,
    )
    .await?;
    if c.insecure {
        eprintln!(
            "WARNING: --insecure disables TLS server certificate verification; \
             the connection is open to man-in-the-middle attacks."
        );
    }
    let opts = ConnectOptions {
        insecure: c.insecure,
        plaintext: c.plaintext,
        ca_pem: read(&c.ca).await?,
        client_cert_pem: read(&c.cert).await?,
        client_key_pem: read(&c.key).await?,
        domain: c.domain.clone(),
        connect_timeout: Some(Duration::from_secs(10)),
    };
    let channel = rigel_grpc::connect(addr, &opts).await?;
    let schema = load_schema(Some(&channel), c).await?;
    Ok((channel, schema))
}

async fn load_schema(channel: Option<&tonic_channel::Channel>, c: &Conn) -> Result<Schema> {
    if !c.proto.is_empty() {
        let (files, inc) = (c.proto.clone(), c.import_path.clone());
        return tokio::task::spawn_blocking(move || Schema::from_proto_files(&files, &inc))
            .await?
            .map_err(Into::into);
    }
    match channel {
        Some(ch) => Ok(Schema::from_reflection(ch).await?),
        None => bail!("no schema source"),
    }
}

fn parse_values(raw: &str) -> Result<Vec<Value>> {
    serde_json::Deserializer::from_str(raw)
        .into_iter::<Value>()
        .collect::<Result<_, _>>()
        .context("invalid JSON request")
}

async fn collect_requests(data: &[String], client_streaming: bool) -> Result<Vec<Value>> {
    let mut vals = Vec::new();
    for d in data {
        let raw = if d == "-" {
            tokio::task::spawn_blocking(|| {
                let mut s = String::new();
                std::io::stdin().read_to_string(&mut s).map(|_| s)
            })
            .await??
        } else if let Some(path) = d.strip_prefix('@') {
            tokio::fs::read_to_string(path)
                .await
                .with_context(|| format!("reading {path}"))?
        } else {
            d.clone()
        };
        vals.extend(parse_values(&raw)?);
    }
    if client_streaming
        && vals.len() == 1
        && vals[0].is_array()
        && let Some(Value::Array(a)) = vals.pop()
    {
        vals = a;
    }
    Ok(vals)
}

/// Run a `rigel grpc` subcommand; returns whether it succeeded (RPC status OK).
pub async fn run(args: GrpcArgs) -> Result<bool> {
    match args.cmd {
        GrpcCmd::List { addr, conn } => {
            let (_, schema) = open(&addr, &conn, &args.policy).await?;
            for s in schema.services() {
                println!("{}", s.name);
                for m in s.methods {
                    println!("  {}", m.full_name);
                }
            }
            Ok(true)
        }
        GrpcCmd::Describe { addr, symbol, conn } => {
            let (_, schema) = open(&addr, &conn, &args.policy).await?;
            println!("{}", schema.describe(&symbol)?);
            let msg = match schema.find_method(&symbol) {
                Ok(m) => Some(m.input()),
                Err(_) => schema.message(&symbol),
            };
            if let Some(m) = msg {
                println!(
                    "\nexample request:\n{}",
                    serde_json::to_string_pretty(&rigel_grpc::example_json(&m))?
                );
            }
            Ok(true)
        }
        GrpcCmd::Call {
            addr,
            method,
            data,
            header,
            timeout,
            conn,
        } => {
            let timeout = parse_timeout(timeout)?;
            let (channel, schema) = open(&addr, &conn, &args.policy).await?;
            let m = schema.find_method(&method)?;
            let mut requests = collect_requests(&data, m.is_client_streaming()).await?;
            if requests.is_empty() && !m.is_client_streaming() {
                requests.push(Value::Object(Default::default()));
            }
            let mut metadata = Vec::new();
            for h in &header {
                let (k, v) = h
                    .split_once(':')
                    .with_context(|| format!("header `{h}` must be `key: value`"))?;
                metadata.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
            let opts = CallOptions { metadata, timeout };
            let out = rigel_grpc::call_with(&channel, &schema, &m, requests, &opts, |v| {
                println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
            })
            .await?;
            for (k, v) in out.headers.iter().chain(&out.trailers) {
                eprintln!("{k}: {v}");
            }
            if !out.status.is_ok() {
                eprintln!(
                    "ERROR: code = {} ({}), message = {}",
                    out.status.code, out.status.code_name, out.status.message
                );
                for d in &out.status.details {
                    eprintln!("  detail {}: {}", d.type_url, d.value);
                }
            }
            Ok(out.status.is_ok())
        }
    }
}

/// Validate `--timeout` (seconds): finite, positive and representable.
fn parse_timeout(t: Option<f64>) -> Result<Option<Duration>> {
    t.map(|t| {
        if t > 0.0 {
            Duration::try_from_secs_f64(t).ok()
        } else {
            None
        }
        .with_context(|| format!("--timeout `{t}` must be a positive number of seconds"))
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_validation() {
        assert_eq!(parse_timeout(None).unwrap(), None);
        assert_eq!(
            parse_timeout(Some(1.5)).unwrap(),
            Some(Duration::from_millis(1500))
        );
        for bad in [-1.0, 0.0, f64::NAN, f64::INFINITY, 1e300] {
            assert!(parse_timeout(Some(bad)).is_err(), "{bad}");
        }
    }
}

mod tonic_channel {
    pub use rigel_grpc::tonic::transport::Channel;
}
