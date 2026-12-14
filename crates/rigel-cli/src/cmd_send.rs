//! `rigel send`: one request from the command line, curl-like but with the
//! engine's variables, auth, cookies, redirects and scripts, and assertions.

use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use rigel_engine::single::SendOptions;
use rigel_engine::{FullResponse, HttpClient, send_one};
use rigel_model::fs::load_collection;
use rigel_model::{ApiKeyLocation, Auth, Body, Collection, KeyValue, Request};
use rigel_script::{Engines, Limits, TestStatus, VarMap};
use serde::Serialize;

use crate::cmd_check::{fill_secrets, pick_env};
use crate::{cmd_policy, cmd_secrets, cmd_trust, json_out};

/// Arguments of `rigel send`.
#[derive(Args)]
pub struct SendArgs {
    /// `[METHOD] URL`, or the path of a request file (`<collection>/<path>.req.toml`).
    #[arg(required = true, num_args = 1..=2, value_name = "TARGET")]
    target: Vec<String>,
    /// Add a header: `Name: value` (repeatable).
    #[arg(short = 'H', long = "header", value_name = "NAME:VALUE")]
    headers: Vec<String>,
    /// Check the exchange against an OpenAPI/Swagger spec (adds a `contract:` test).
    #[arg(long, value_name = "SPEC")]
    contract: Option<PathBuf>,
    /// Request body: text, `@file` or `-` for stdin. JSON text is sent as JSON.
    #[arg(short = 'd', long = "data", value_name = "BODY")]
    data: Option<String>,
    /// Environment name (from `environments/`) or path to an environment file.
    #[arg(short = 'e', long = "env")]
    env: Option<String>,
    /// Collection directory (default: the nearest `rigel.toml` above the request
    /// file or the current directory).
    #[arg(long, value_name = "DIR")]
    collection: Option<PathBuf>,
    /// Set an environment variable: KEY=VALUE (repeatable).
    #[arg(long = "env-var", value_name = "KEY=VALUE")]
    env_vars: Vec<String>,
    /// Authentication: `bearer:TOKEN`, `basic:USER:PASS` or
    /// `apikey:NAME:VALUE[:header|query]`; `{{variables}}` are expanded.
    #[arg(long, value_name = "SCHEME:...")]
    auth: Option<String>,
    /// Assertion (repeatable): `status=200`, `status=2xx`, `time<500`,
    /// `json $.id exists`, `json $.name = "ada"`, `header content-type contains json`,
    /// `body contains ok`. Exit code 1 when one fails.
    #[arg(long = "expect", value_name = "EXPR")]
    expect: Vec<String>,
    /// Request timeout, in milliseconds.
    #[arg(long = "timeout-request", value_name = "MS")]
    timeout_request: Option<u64>,
    /// Script timeout, in milliseconds.
    #[arg(long = "timeout-script", value_name = "MS", default_value_t = 5000)]
    timeout_script: u64,
    /// Skip the request's pre-request and test scripts.
    #[arg(long = "no-scripts")]
    no_scripts: bool,
    /// Print response headers too.
    #[arg(short, long)]
    verbose: bool,
    /// Trust the collection of a request file for this invocation only (also
    /// `RIGEL_TRUST=1`); otherwise the trust store decides and untrusted
    /// collections run restricted (no scripts). Ad-hoc URLs need no trust.
    #[arg(long)]
    trust: bool,
    #[command(flatten)]
    policy: crate::cmd_policy::PolicyOpts,
    #[command(flatten)]
    e2e: crate::e2e_db::E2eArgs,
}

// ---------------------------------------------------------------------------
// Assertions
// ---------------------------------------------------------------------------

/// A parsed `--expect` expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expect {
    /// `status=200`, `status=2xx`, `status!=500`.
    Status {
        class: bool,
        code: u16,
        negate: bool,
    },
    /// `time<500` (milliseconds).
    Time { op: Cmp, ms: f64 },
    /// `json $.path <check>`.
    Json { path: Vec<Seg>, check: Check },
    /// `header name <check>`.
    Header { name: String, check: Check },
    /// `body <check>`.
    Body { check: Check },
}

/// Numeric comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
}

/// What to check about a value.
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    Exists,
    Missing,
    Eq(serde_json::Value),
    Ne(serde_json::Value),
    Contains(serde_json::Value),
    Matches(String),
    Num(Cmp, f64),
}

/// One step of a JSON path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seg {
    Key(String),
    Index(usize),
}

fn parse_value(s: &str) -> serde_json::Value {
    let s = s.trim();
    serde_json::from_str(s).unwrap_or_else(|_| serde_json::Value::String(s.to_owned()))
}

/// Parse `$.a.b[0]['c']` (the leading `$` is optional).
pub fn parse_path(p: &str) -> Result<Vec<Seg>> {
    let p = p.strip_prefix('$').unwrap_or(p);
    let b = p.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'.' => {
                let start = i + 1;
                let mut end = start;
                while end < b.len() && b[end] != b'.' && b[end] != b'[' {
                    end += 1;
                }
                if end == start {
                    bail!("bad JSON path {p:?}");
                }
                out.push(Seg::Key(p[start..end].to_owned()));
                i = end;
            }
            b'[' => {
                let close = p[i..]
                    .find(']')
                    .map(|n| i + n)
                    .ok_or_else(|| anyhow!("unclosed [ in JSON path {p:?}"))?;
                let inner = p[i + 1..close].trim();
                if let Ok(n) = inner.parse::<usize>() {
                    out.push(Seg::Index(n));
                } else {
                    out.push(Seg::Key(inner.trim_matches(['\'', '"']).to_owned()));
                }
                i = close + 1;
            }
            _ => {
                // `a.b` without the leading dot.
                let mut end = i;
                while end < b.len() && b[end] != b'.' && b[end] != b'[' {
                    end += 1;
                }
                out.push(Seg::Key(p[i..end].to_owned()));
                i = end;
            }
        }
    }
    Ok(out)
}

fn eval_path<'a>(v: &'a serde_json::Value, path: &[Seg]) -> Option<&'a serde_json::Value> {
    path.iter().try_fold(v, |cur, seg| match seg {
        Seg::Key(k) => cur.get(k),
        Seg::Index(i) => cur.get(*i),
    })
}

fn parse_check(rest: &str) -> Result<Check> {
    let rest = rest.trim();
    match rest {
        "exists" => return Ok(Check::Exists),
        "!exists" | "missing" => return Ok(Check::Missing),
        _ => {}
    }
    let (op, val) = rest
        .split_once(char::is_whitespace)
        .map_or((rest, ""), |(a, b)| (a, b.trim()));
    // `=value` / `!=value` written without a space.
    let (op, val) = match (op.strip_prefix("!="), op.strip_prefix('=')) {
        (Some(v), _) if !v.is_empty() => ("!=", v),
        (_, Some(v)) if !v.is_empty() => ("=", v),
        _ => (op, val),
    };
    let num = |v: &str| {
        v.trim()
            .parse::<f64>()
            .map_err(|_| anyhow!("expected a number, got {v:?}"))
    };
    Ok(match op {
        "=" | "==" | "equals" => Check::Eq(parse_value(val)),
        "!=" => Check::Ne(parse_value(val)),
        "contains" => Check::Contains(parse_value(val)),
        "matches" => {
            regex::Regex::new(val).with_context(|| format!("bad regex {val:?}"))?;
            Check::Matches(val.to_owned())
        }
        ">" => Check::Num(Cmp::Gt, num(val)?),
        ">=" => Check::Num(Cmp::Ge, num(val)?),
        "<" => Check::Num(Cmp::Lt, num(val)?),
        "<=" => Check::Num(Cmp::Le, num(val)?),
        _ => bail!("unknown check {rest:?} (use exists, =, !=, contains, matches, <, >)"),
    })
}

/// Parse one `--expect` expression.
pub fn parse_expect(s: &str) -> Result<Expect> {
    let s = s.trim();
    let bad = || anyhow!("cannot parse --expect {s:?}");
    if let Some(rest) = s.strip_prefix("status") {
        let rest = rest.trim();
        let (negate, v) = match (rest.strip_prefix("!="), rest.strip_prefix('=')) {
            (Some(v), _) => (true, v),
            (_, Some(v)) => (false, v.trim_start_matches('=')),
            _ => return Err(bad()),
        };
        let v = v.trim().to_ascii_lowercase();
        return if let Some(c) = v.strip_suffix("xx") {
            let d: u16 = c.parse().map_err(|_| bad())?;
            Ok(Expect::Status {
                class: true,
                code: d,
                negate,
            })
        } else {
            Ok(Expect::Status {
                class: false,
                code: v.parse().map_err(|_| bad())?,
                negate,
            })
        };
    }
    if let Some(rest) = s.strip_prefix("time") {
        let rest = rest.trim();
        for (tok, op) in [
            ("<=", Cmp::Le),
            (">=", Cmp::Ge),
            ("<", Cmp::Lt),
            (">", Cmp::Gt),
        ] {
            if let Some(v) = rest.strip_prefix(tok) {
                let ms = v
                    .trim()
                    .trim_end_matches("ms")
                    .trim()
                    .parse()
                    .map_err(|_| bad())?;
                return Ok(Expect::Time { op, ms });
            }
        }
        return Err(bad());
    }
    if let Some(rest) = s.strip_prefix("json ") {
        let rest = rest.trim();
        // `$.id=5` has no space after the path: split at the first operator.
        let cut = rest
            .find(|c: char| c.is_whitespace() || c == '=' || c == '!' && rest.contains("!="))
            .unwrap_or(rest.len());
        let (path, check) = rest.split_at(cut);
        return Ok(Expect::Json {
            path: parse_path(path)?,
            check: if check.trim().is_empty() {
                Check::Exists
            } else {
                parse_check(check)?
            },
        });
    }
    if let Some(rest) = s.strip_prefix("header ") {
        let rest = rest.trim();
        let (name, check) = rest.split_once(char::is_whitespace).ok_or_else(bad)?;
        return Ok(Expect::Header {
            name: name.to_ascii_lowercase(),
            check: parse_check(check)?,
        });
    }
    if let Some(rest) = s.strip_prefix("body ") {
        return Ok(Expect::Body {
            check: parse_check(rest)?,
        });
    }
    Err(bad())
}

fn json_eq(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

fn run_check(
    check: &Check,
    actual: Option<&serde_json::Value>,
    what: &str,
) -> std::result::Result<(), String> {
    let show = |v: Option<&serde_json::Value>| v.map_or("<missing>".to_owned(), |v| v.to_string());
    let fail = |m: String| Err(format!("{what}: {m}"));
    match (check, actual) {
        (Check::Exists, Some(_)) | (Check::Missing, None) => Ok(()),
        (Check::Exists, None) => fail("expected to exist".into()),
        (Check::Missing, Some(v)) => fail(format!("expected to be missing, got {v}")),
        (Check::Eq(e), Some(v)) if json_eq(v, e) => Ok(()),
        (Check::Eq(e), a) => fail(format!("expected {e}, got {}", show(a))),
        (Check::Ne(e), a) if !a.is_some_and(|v| json_eq(v, e)) => Ok(()),
        (Check::Ne(e), _) => fail(format!("expected not {e}")),
        (Check::Contains(e), Some(serde_json::Value::String(s)))
            if s.contains(e.as_str().unwrap_or(&e.to_string())) =>
        {
            Ok(())
        }
        (Check::Contains(e), Some(serde_json::Value::Array(items)))
            if items.iter().any(|i| json_eq(i, e)) =>
        {
            Ok(())
        }
        (Check::Contains(e), a) => fail(format!("expected to contain {e}, got {}", show(a))),
        (Check::Matches(re), Some(v)) => {
            let text = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
            match regex::Regex::new(re) {
                Ok(r) if r.is_match(&text) => Ok(()),
                _ => fail(format!("expected to match /{re}/, got {text}")),
            }
        }
        (Check::Matches(re), None) => fail(format!("expected to match /{re}/, got <missing>")),
        (Check::Num(op, n), Some(v)) => match v.as_f64() {
            Some(x)
                if match op {
                    Cmp::Lt => x < *n,
                    Cmp::Le => x <= *n,
                    Cmp::Gt => x > *n,
                    Cmp::Ge => x >= *n,
                } =>
            {
                Ok(())
            }
            _ => fail(format!("expected {op:?} {n}, got {v}")),
        },
        (Check::Num(..), None) => fail("expected a number, got <missing>".into()),
    }
}

/// One evaluated assertion.
#[derive(Debug, Serialize)]
pub struct ExpectOutcome {
    /// The expression as given.
    pub expect: String,
    /// Whether it held.
    pub ok: bool,
    /// Why it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Evaluate `expect` against a response.
pub fn evaluate(expect: &Expect, res: &FullResponse) -> std::result::Result<(), String> {
    match expect {
        Expect::Status {
            class,
            code,
            negate,
        } => {
            let hit = if *class {
                res.status / 100 == *code
            } else {
                res.status == *code
            };
            let want = if *class {
                format!("{code}xx")
            } else {
                code.to_string()
            };
            match (hit, negate) {
                (true, false) | (false, true) => Ok(()),
                (false, false) => Err(format!("status: expected {want}, got {}", res.status)),
                (true, true) => Err(format!("status: expected not {want}")),
            }
        }
        Expect::Time { op, ms } => {
            let x = res.time_ms as f64;
            let ok = match op {
                Cmp::Lt => x < *ms,
                Cmp::Le => x <= *ms,
                Cmp::Gt => x > *ms,
                Cmp::Ge => x >= *ms,
            };
            if ok {
                Ok(())
            } else {
                Err(format!(
                    "time: expected {op:?} {ms} ms, got {} ms",
                    res.time_ms
                ))
            }
        }
        Expect::Json { path, check } => {
            let parsed: Option<serde_json::Value> = serde_json::from_slice(&res.body).ok();
            let Some(doc) = parsed else {
                return Err("json: the response body is not JSON".into());
            };
            run_check(check, eval_path(&doc, path), "json")
        }
        Expect::Header { name, check } => {
            let v = res
                .headers
                .iter()
                .find(|h| h.key.eq_ignore_ascii_case(name))
                .map(|h| serde_json::Value::String(h.value.clone()));
            run_check(check, v.as_ref(), &format!("header {name}"))
        }
        Expect::Body { check } => {
            let v = serde_json::Value::String(String::from_utf8_lossy(&res.body).into_owned());
            run_check(check, Some(&v), "body")
        }
    }
}

// ---------------------------------------------------------------------------
// Building the request
// ---------------------------------------------------------------------------

/// Parse `--auth`.
pub fn parse_auth(s: &str) -> Result<Auth> {
    let (scheme, rest) = s
        .split_once(':')
        .ok_or_else(|| anyhow!("--auth expects SCHEME:..., got {s:?}"))?;
    Ok(match scheme.to_ascii_lowercase().as_str() {
        "bearer" => Auth::Bearer { token: rest.into() },
        "basic" => {
            let (u, p) = rest.split_once(':').unwrap_or((rest, ""));
            Auth::Basic {
                username: u.into(),
                password: p.into(),
            }
        }
        "apikey" => {
            let mut parts = rest.splitn(3, ':');
            let key = parts.next().unwrap_or_default();
            let value = parts
                .next()
                .ok_or_else(|| anyhow!("--auth apikey expects apikey:NAME:VALUE[:header|query]"))?;
            let location = match parts.next() {
                None | Some("header") => ApiKeyLocation::Header,
                Some("query") => ApiKeyLocation::Query,
                Some(o) => bail!("unknown api key location {o:?} (header or query)"),
            };
            Auth::ApiKey {
                key: key.into(),
                value: value.into(),
                location,
            }
        }
        other => bail!("unknown auth scheme {other:?} (bearer, basic, apikey)"),
    })
}

fn read_body(data: &str) -> Result<String> {
    if data == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        Ok(s)
    } else if let Some(p) = data.strip_prefix('@') {
        std::fs::read_to_string(p).with_context(|| format!("reading {p}"))
    } else {
        Ok(data.to_owned())
    }
}

/// Nearest directory at or above `start` that holds `rigel.toml`.
pub fn find_collection_root(start: &Path) -> Option<PathBuf> {
    let abs = std::fs::canonicalize(start).ok()?;
    abs.ancestors()
        .find(|d| d.join(rigel_model::fs::COLLECTION_FILE).is_file())
        .map(Path::to_path_buf)
}

const METHODS: &[&str] = &[
    "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE", "CONNECT",
];

/// Request built from the command line, and where it lives.
pub struct Built {
    /// Collection root for variables and auth.
    pub collection_dir: Option<PathBuf>,
    /// Request path inside the collection (empty for ad-hoc requests).
    pub path: String,
    /// The request.
    pub request: Request,
}

/// Build the request from `target` (`[METHOD] URL` or a request file) and flags.
pub fn build_request(args: &SendArgs) -> Result<Built> {
    let first = &args.target[0];
    let is_file = args.target.len() == 1
        && (first.ends_with(".req.toml") || (!first.contains("://") && Path::new(first).is_file()));
    let (collection_dir, path, mut request) = if is_file {
        let file = Path::new(first);
        let dir = match &args.collection {
            Some(d) => d.clone(),
            None => find_collection_root(file.parent().unwrap_or(Path::new(".")))
                .ok_or_else(|| anyhow!("no rigel.toml above {first}; pass --collection"))?,
        };
        let abs = std::fs::canonicalize(file).with_context(|| format!("reading {first}"))?;
        let rel = abs
            .strip_prefix(std::fs::canonicalize(&dir)?)
            .map_err(|_| anyhow!("{first} is not inside the collection {}", dir.display()))?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let collection = load_collection(&dir)?;
        let item = collection
            .flatten()
            .into_iter()
            .find(|(_, i)| i.path == rel)
            .map(|(_, i)| i.request.clone())
            .ok_or_else(|| anyhow!("{rel} is not a request of the collection"))?;
        (Some(dir), rel, item)
    } else {
        let (method, url) = match args.target.as_slice() {
            [url] => (None, url.clone()),
            [m, url] => {
                let up = m.to_ascii_uppercase();
                if !METHODS.contains(&up.as_str()) {
                    bail!("unknown method {m:?}");
                }
                (Some(up), url.clone())
            }
            _ => unreachable!("clap limits TARGET to 1..=2 values"),
        };
        let method = method.unwrap_or_else(|| {
            if args.data.is_some() {
                "POST".into()
            } else {
                "GET".into()
            }
        });
        let dir = args
            .collection
            .clone()
            .or_else(|| find_collection_root(Path::new(".")));
        (dir, String::new(), Request::new("send", method, url))
    };
    for h in &args.headers {
        let (k, v) = h
            .split_once(':')
            .ok_or_else(|| anyhow!("expected `Name: value` for -H, got {h:?}"))?;
        let k = k.trim();
        request.headers.retain(|x| !x.key.eq_ignore_ascii_case(k));
        request.headers.push(KeyValue::new(k, v.trim()));
    }
    if let Some(d) = &args.data {
        let text = read_body(d)?;
        let is_json = serde_json::from_str::<serde_json::Value>(&text)
            .is_ok_and(|v| v.is_object() || v.is_array());
        request.body = if is_json {
            Body::Json { text }
        } else {
            Body::Raw {
                text,
                content_type: None,
            }
        };
    }
    if let Some(a) = &args.auth {
        request.auth = parse_auth(a)?;
    }
    Ok(Built {
        collection_dir,
        path,
        request,
    })
}

// ---------------------------------------------------------------------------
// Running it
// ---------------------------------------------------------------------------

/// What `--json` prints.
#[derive(Serialize)]
struct SendOut {
    ok: bool,
    method: String,
    url: String,
    status: u16,
    status_text: String,
    time_ms: u64,
    size: u64,
    headers: Vec<(String, String)>,
    body: String,
    json: Option<serde_json::Value>,
    tests: Vec<rigel_script::TestResult>,
    expectations: Vec<ExpectOutcome>,
    /// `<project> / <environment>` when the request belongs to a collection.
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
}

fn human(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
    }
}

/// Run `rigel send`; false when an expectation or test failed.
pub async fn run(args: SendArgs, json: bool) -> Result<bool> {
    let expects: Vec<(String, Expect)> = args
        .expect
        .iter()
        .map(|e| parse_expect(e).map(|p| (e.clone(), p)))
        .collect::<Result<_>>()?;
    let built = build_request(&args)?;
    let collection: Collection = match &built.collection_dir {
        Some(d) => load_collection(d)?,
        None => rigel_engine::codefirst::empty_collection(),
    };
    // `--env`, else the environment selected in the collection's project (ADR 0030).
    let selected = match &built.collection_dir {
        Some(d) => crate::cmd_env::selected(d, args.env.as_deref()),
        None => args.env.clone(),
    };
    let mut environment = match &selected {
        Some(sel) => {
            let e = pick_env(&collection, sel)?;
            match &built.collection_dir {
                Some(d) if !std::path::Path::new(sel).is_file() => {
                    Some(crate::cmd_env::with_overlay(d, e)?)
                }
                _ => Some(e),
            }
        }
        None => None,
    };
    if let Some(e) = environment.as_mut() {
        fill_secrets(e, true);
    }
    // `<project> / <env>` for a request of a collection (ADR 0030).
    let scope = built.collection_dir.as_deref().map(|d| {
        rigel_engine::scope::label(
            &rigel_engine::scope::project_name(d),
            environment.as_ref().map(|e| e.name.as_str()),
        )
    });
    let mut overrides = VarMap::new();
    for kv in &args.env_vars {
        let (k, v) = kv
            .split_once('=')
            .with_context(|| format!("expected KEY=VALUE, got {kv:?}"))?;
        overrides.insert(k.to_owned(), v.to_owned());
    }
    let trust_dir = built
        .collection_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    // A request built from flags with no collection around has nothing untrusted in it. Inside
    // a collection it still takes that collection's environment, `[network]` and `[hosts]`,
    // so the collection's trust applies (a cloned repo must not proxy the user's token).
    let trust = if built.path.is_empty() && built.collection_dir.is_none() {
        rigel_engine::Trust::Full
    } else {
        cmd_trust::decide(&trust_dir, args.trust)
    };
    let mut notices: Vec<String> = Vec::new();
    if trust == rigel_engine::Trust::Restricted {
        let n = cmd_trust::notice(&trust_dir);
        if !json {
            eprintln!("warning: {n}");
        }
        notices.push(n);
    }
    let policy = cmd_policy::load(&args.policy, &trust_dir)?.map(std::sync::Arc::new);
    let env_name = environment.as_ref().map(|e| e.name.clone());
    let mut limits = rigel_policy::Limits::default();
    let mut policy_guard = None;
    if let Some(p) = &policy {
        limits = p.limits(env_name.as_deref(), Some(&collection.meta.name));
        policy_guard = Some(cmd_policy::guard(
            p,
            env_name.as_deref(),
            &collection.meta.name,
            args.policy.policy_approve,
        ));
    }
    let timeout = match (args.timeout_request, limits.max_timeout_ms) {
        (Some(t), Some(m)) => Some(t.min(m)),
        (t, m) => t.or(m),
    };
    let http = HttpClient::new(timeout.map(Duration::from_millis));
    if let Some(b) = limits.max_response_bytes {
        http.set_max_response_bytes(b);
    }
    let engines = Arc::new(Engines::default());
    // Secret variables holding vault://, env://, ... references resolve like `rigel run`
    // does; an untrusted collection is refused by the engine.
    let secret_resolver = cmd_secrets::resolver_for(environment.as_ref())?;
    // `pm.db` / `pm.messages` for a request file whose collection has them.
    let globals = VarMap::new();
    let (db_hub, msg_hub) = match (&built.collection_dir, built.path.is_empty()) {
        (Some(dir), false) => crate::e2e_db::build_hubs(&crate::e2e_db::HubInputs {
            dir,
            environment: environment.as_ref(),
            overrides: &overrides,
            run_values: &globals,
            e2e: &args.e2e,
            guard: policy_guard
                .clone()
                .map(|g| g as std::sync::Arc<dyn rigel_engine::single::SendGuard>),
        }),
        _ => (None, None),
    };
    let integ_hub = match (&built.collection_dir, built.path.is_empty()) {
        (Some(dir), false) => crate::e2e_db::build_integrations(
            &crate::e2e_db::HubInputs {
                dir,
                environment: environment.as_ref(),
                overrides: &overrides,
                run_values: &globals,
                e2e: &args.e2e,
                guard: policy_guard
                    .clone()
                    .map(|g| g as std::sync::Arc<dyn rigel_engine::single::SendGuard>),
            },
            &rigel_capture::new_run_id(),
        ),
        _ => None,
    };
    let opts = SendOptions {
        integrations: integ_hub
            .clone()
            .map(|h| h as std::sync::Arc<dyn rigel_script::IntegrationService>),
        environment,
        environment_overrides: overrides,
        run_values: VarMap::new(),
        base_dir: built
            .collection_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(".")),
        allow_outside_files: false,
        allowed_outside_files: Default::default(),
        script_limits: Limits {
            timeout: Duration::from_millis(args.timeout_script),
            ..Default::default()
        },
        interactive: std::io::stdin().is_terminal(),
        run_scripts: !args.no_scripts,
        trust,
        secret_resolver: secret_resolver
            .clone()
            .map(|r| r as std::sync::Arc<dyn rigel_engine::SecretResolver>),
        network: None,
        tokens: None,
        guard: policy_guard
            .clone()
            .map(|g| g as std::sync::Arc<dyn rigel_engine::single::SendGuard>),
        capture: None,
        protocols: Some(std::sync::Arc::new(rigel_assure::protocols::Protocols)),
        db: db_hub
            .clone()
            .map(|h| h as std::sync::Arc<dyn rigel_script::DbService>),
        messages: msg_hub
            .clone()
            .map(|h| h as std::sync::Arc<dyn rigel_script::MessageService>),
        contract: args
            .contract
            .as_deref()
            .map(crate::cmd_spec::load_contract)
            .transpose()?,
        seed: None,
    };
    let out = send_one(
        &http,
        &engines,
        &collection,
        &built.path,
        &built.request,
        &opts,
    )
    .await;
    if let Some(h) = &db_hub {
        h.close_all().await;
    }
    if let Some(h) = &msg_hub {
        h.close_all().await;
    }
    if let Some(h) = &integ_hub {
        h.close_all().await;
    }
    let out = out?;
    if let Some(g) = &policy_guard {
        let denied = g.denials();
        if !denied.is_empty() {
            let mut msg = String::from("policy refused this send");
            for d in &denied {
                msg.push_str(&format!(
                    "\n  {} {}: {}",
                    d.method,
                    d.url,
                    d.reason.as_deref().unwrap_or(&d.decision)
                ));
            }
            return Err(cmd_policy::PolicyViolation(msg).into());
        }
    }
    let Some(res) = out.response else {
        // Transport failures exit with the network/IO code.
        let msg = out.result.error.unwrap_or_else(|| "request failed".into());
        return Err(anyhow::Error::new(std::io::Error::other(msg)));
    };

    let expectations: Vec<ExpectOutcome> = expects
        .iter()
        .map(|(text, e)| {
            let r = evaluate(e, &res);
            ExpectOutcome {
                expect: text.clone(),
                ok: r.is_ok(),
                message: r.err(),
            }
        })
        .collect();
    let tests = out.result.tests.clone();
    let ok =
        expectations.iter().all(|e| e.ok) && tests.iter().all(|t| t.status != TestStatus::Failed);
    // Resolved secret values never reach the output.
    let red = (secret_resolver.is_some() || !out.runtime.secrets.is_empty())
        .then(|| cmd_secrets::redactor(secret_resolver.as_deref(), &out.runtime.secrets));
    let mask = |s: &str| -> String {
        match &red {
            Some(r) => r.mask(s).into_owned(),
            None => s.to_owned(),
        }
    };
    let body_text = mask(&String::from_utf8_lossy(&res.body));
    let res_headers: Vec<(String, String)> = res
        .headers
        .iter()
        .map(|h| (h.key.clone(), mask(&h.value)))
        .collect();
    let expectations: Vec<ExpectOutcome> = expectations
        .into_iter()
        .map(|e| ExpectOutcome {
            message: e.message.map(|m| mask(&m)),
            ..e
        })
        .collect();
    let tests: Vec<rigel_script::TestResult> = tests
        .into_iter()
        .map(|mut t| {
            t.name = mask(&t.name);
            t.error = t.error.map(|e| mask(&e));
            t
        })
        .collect();

    if json {
        let data = SendOut {
            ok,
            method: out.result.method.clone(),
            url: mask(&res.final_url),
            status: res.status,
            status_text: res.status_text.clone(),
            time_ms: res.time_ms,
            size: res.size,
            headers: res_headers,
            json: serde_json::from_str(&body_text).ok(),
            body: body_text,
            tests,
            expectations,
            scope,
        };
        json_out::emit("send", ok, &data, &notices);
        return Ok(ok);
    }

    let tty = std::io::stdout().is_terminal();
    let status = format!("{} {}", res.status, res.status_text);
    let mut line = format!("{status} · {} ms · {}", res.time_ms, human(res.size));
    if let Some(sc) = &scope {
        line.push_str(&format!(" · {sc}"));
    }
    let line = if tty {
        let c = if res.status < 400 { "32" } else { "31" };
        format!("\x1b[{c}m{line}\x1b[0m")
    } else {
        line
    };
    // Status goes to stderr when piped so stdout carries only the body.
    if tty {
        println!("{line}");
    } else {
        eprintln!("{line}");
    }
    if args.verbose {
        for (k, v) in &res_headers {
            let l = format!("{k}: {v}");
            if tty {
                println!("{l}");
            } else {
                eprintln!("{l}");
            }
        }
    }
    let shown = if tty {
        serde_json::from_slice::<serde_json::Value>(&res.body)
            .ok()
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or(body_text)
    } else {
        body_text
    };
    if !shown.is_empty() {
        println!("{shown}");
    }
    for t in &tests {
        let mark = match t.status {
            TestStatus::Passed => "ok",
            TestStatus::Failed => "FAIL",
            TestStatus::Skipped => "skip",
        };
        eprintln!("test {mark}: {}", t.name);
    }
    for e in &expectations {
        match &e.message {
            None => eprintln!("expect ok: {}", e.expect),
            Some(m) => eprintln!("expect FAIL: {} ({m})", e.expect),
        }
    }
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_paths() {
        assert_eq!(
            parse_path("$.a.b[0]['c d']").unwrap(),
            vec![
                Seg::Key("a".into()),
                Seg::Key("b".into()),
                Seg::Index(0),
                Seg::Key("c d".into())
            ]
        );
        assert!(parse_path("$.").is_err());
    }

    #[test]
    fn parses_expectations() {
        assert_eq!(
            parse_expect("status=200").unwrap(),
            Expect::Status {
                class: false,
                code: 200,
                negate: false
            }
        );
        assert_eq!(
            parse_expect("status=2xx").unwrap(),
            Expect::Status {
                class: true,
                code: 2,
                negate: false
            }
        );
        assert!(matches!(
            parse_expect("json $.id exists").unwrap(),
            Expect::Json {
                check: Check::Exists,
                ..
            }
        ));
        assert!(matches!(
            parse_expect("json $.name = \"ada\"").unwrap(),
            Expect::Json {
                check: Check::Eq(_),
                ..
            }
        ));
        assert!(matches!(
            parse_expect("json $.n=5").unwrap(),
            Expect::Json {
                check: Check::Eq(_),
                ..
            }
        ));
        assert!(matches!(
            parse_expect("header content-type contains json").unwrap(),
            Expect::Header { .. }
        ));
        assert_eq!(
            parse_expect("time<500").unwrap(),
            Expect::Time {
                op: Cmp::Lt,
                ms: 500.0
            }
        );
        assert!(parse_expect("nonsense").is_err());
        assert!(parse_expect("status=abc").is_err());
    }

    #[test]
    fn parses_auth() {
        assert_eq!(
            parse_auth("bearer:{{token}}").unwrap(),
            Auth::Bearer {
                token: "{{token}}".into()
            }
        );
        assert!(matches!(
            parse_auth("basic:ada:pw").unwrap(),
            Auth::Basic { .. }
        ));
        assert!(matches!(
            parse_auth("apikey:X-Key:abc:query").unwrap(),
            Auth::ApiKey {
                location: ApiKeyLocation::Query,
                ..
            }
        ));
        assert!(parse_auth("magic:x").is_err());
        assert!(parse_auth("nocolon").is_err());
    }
}
