//! `rigel ws` and `rigel sse`: realtime clients on the command line.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use rigel_model::{Auth, KeyValue};
use rigel_realtime::gqlws::{GqlEvent, GqlWsClient, GqlWsOptions};
use rigel_realtime::socketio::{SioEvent, SioOptions, SocketIo};
use rigel_realtime::sse::{SseItem, SseOptions, SseStream};
use rigel_realtime::ws::{PayloadFormat, Reconnect, WsClient, WsOptions};
use rigel_realtime::{Direction, EntryKind, LogEntry, Payload, handshake};
use rigel_script::VariableScopes;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep_until};

/// Arguments shared by realtime commands.
#[derive(clap::Args)]
pub struct CommonArgs {
    /// URL (`{{var}}` placeholders are resolved from --var).
    pub url: String,
    /// Header: `Name: value` (repeatable).
    #[arg(short = 'H', long = "header")]
    pub headers: Vec<String>,
    /// Bearer token.
    #[arg(long)]
    pub bearer: Option<String>,
    /// Basic auth as `user:password`.
    #[arg(long)]
    pub basic: Option<String>,
    /// Variable for `{{name}}` placeholders: KEY=VALUE (repeatable).
    #[arg(long = "var", value_name = "KEY=VALUE")]
    pub vars: Vec<String>,
    /// Do not verify TLS certificates.
    #[arg(short = 'k', long)]
    pub insecure: bool,
    /// Stop after receiving this many messages.
    #[arg(short = 'n', long)]
    pub count: Option<usize>,
    /// Stop after this many seconds.
    #[arg(long)]
    pub duration: Option<f64>,
    /// Print one JSON object per line.
    #[arg(long)]
    pub json: bool,
}

/// `rigel ws` arguments.
#[derive(clap::Args)]
pub struct WsArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Send a text message after connecting (repeatable).
    #[arg(long = "send")]
    pub send: Vec<String>,
    /// Send a JSON message (validated; repeatable).
    #[arg(long = "send-json")]
    pub send_json: Vec<String>,
    /// Send a binary message given as hex (repeatable).
    #[arg(long = "send-hex")]
    pub send_hex: Vec<String>,
    /// Send a binary message given as base64 (repeatable).
    #[arg(long = "send-base64")]
    pub send_base64: Vec<String>,
    /// Requested subprotocol (repeatable).
    #[arg(long = "protocol")]
    pub protocols: Vec<String>,
    /// Reconnect after abnormal disconnects.
    #[arg(long)]
    pub reconnect: bool,
    /// Speak Socket.IO v4 instead of plain WebSocket.
    #[arg(long, conflicts_with = "subscribe")]
    pub socketio: bool,
    /// Socket.IO namespace.
    #[arg(long, default_value = "/")]
    pub namespace: String,
    /// Socket.IO emit: `event` or `event=<json args array>` (repeatable).
    #[arg(long = "emit")]
    pub emit: Vec<String>,
    /// GraphQL subscription query (graphql-transport-ws).
    #[arg(long)]
    pub subscribe: Option<String>,
    /// GraphQL variables as JSON.
    #[arg(long = "variables")]
    pub variables: Option<String>,
}

/// `rigel sse` arguments.
#[derive(clap::Args)]
pub struct SseArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Do not reconnect when the stream ends.
    #[arg(long)]
    pub no_reconnect: bool,
    /// Initial Last-Event-ID.
    #[arg(long)]
    pub last_event_id: Option<String>,
}

fn split_kv(s: &str, sep: char) -> Result<(String, String)> {
    let (k, v) = s
        .split_once(sep)
        .with_context(|| format!("expected `{sep}` in {s:?}"))?;
    Ok((k.trim().to_owned(), v.trim().to_owned()))
}

async fn resolve(c: &CommonArgs) -> Result<handshake::Handshake> {
    let mut vars = VariableScopes::default();
    for v in &c.vars {
        let (k, val) = v
            .split_once('=')
            .with_context(|| format!("--var expects KEY=VALUE, got {v:?}"))?;
        vars.environment.insert(k.to_owned(), val.to_owned());
    }
    let headers = c
        .headers
        .iter()
        .map(|h| split_kv(h, ':').map(|(k, v)| KeyValue::new(k, v)))
        .collect::<Result<Vec<_>>>()?;
    let auth = match (&c.bearer, &c.basic) {
        (Some(_), Some(_)) => bail!("use only one of --bearer and --basic"),
        (Some(t), None) => Auth::Bearer { token: t.clone() },
        (None, Some(b)) => {
            let (u, p) = split_kv(b, ':')?;
            Auth::Basic {
                username: u,
                password: p,
            }
        }
        _ => Auth::None,
    };
    Ok(handshake::resolve(&c.url, &headers, &auth, &vars).await?)
}

fn deadline(c: &CommonArgs) -> Instant {
    Instant::now()
        + c.duration.filter(|d| d.is_finite() && *d >= 0.0).map_or(
            Duration::from_secs(60 * 60 * 24 * 365),
            Duration::from_secs_f64,
        )
}

fn render(e: &LogEntry, json_out: bool) -> String {
    let (data, binary) = match &e.payload {
        Payload::Text(t) => (t.clone(), false),
        Payload::Binary(b) => (hex_str(b), true),
    };
    if json_out {
        let dir = match e.dir {
            Direction::Sent => "sent",
            Direction::Received => "received",
            Direction::Info => "info",
        };
        return json!({"seq": e.seq, "ts": e.ts_ms, "dir": dir, "kind": format!("{:?}", e.kind).to_lowercase(),
                       "binary": binary, "data": data})
        .to_string();
    }
    let arrow = match e.dir {
        Direction::Sent => ">",
        Direction::Received => "<",
        Direction::Info => "*",
    };
    match e.kind {
        EntryKind::Binary => format!("{arrow} [binary {} bytes] {data}", data.len() / 2),
        EntryKind::Ping | EntryKind::Pong | EntryKind::Close => {
            format!("{arrow} [{:?}] {data}", e.kind)
        }
        _ => format!("{arrow} {data}"),
    }
}

fn hex_str(b: &[u8]) -> String {
    use std::fmt::Write as _;
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

fn print_entry(e: &LogEntry, json_out: bool) {
    let line = render(e, json_out);
    if e.dir == Direction::Info && !json_out {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}

/// Run `rigel ws`.
pub async fn ws(a: WsArgs) -> Result<bool> {
    let hs = resolve(&a.common).await?;
    if a.socketio {
        return socketio(&a, hs).await;
    }
    if let Some(q) = &a.subscribe {
        return graphql(&a, hs, q).await;
    }
    let opts = WsOptions {
        headers: hs.headers,
        subprotocols: a.protocols.clone(),
        insecure: a.common.insecure,
        reconnect: a.reconnect.then(Reconnect::default),
        ..Default::default()
    };
    let client = WsClient::connect(&hs.url, opts).await?;
    let mut rx = client.subscribe();
    // Entries logged before we subscribed (the "connected" notice).
    let mut next_seq = 0;
    for e in client.log().snapshot() {
        print_entry(&e, a.common.json);
        next_seq = e.seq + 1;
    }
    for (fmt, items) in [
        (PayloadFormat::Text, &a.send),
        (PayloadFormat::Json, &a.send_json),
        (PayloadFormat::Hex, &a.send_hex),
        (PayloadFormat::Base64, &a.send_base64),
    ] {
        for m in items {
            client.send_input(fmt, m).await?;
        }
    }
    let end = deadline(&a.common);
    let mut received = 0usize;
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    loop {
        tokio::select! {
            r = rx.recv() => match r {
                Ok(e) => {
                    if e.seq < next_seq { continue; }
                    print_entry(&e, a.common.json);
                    if e.dir == Direction::Received && matches!(e.kind, EntryKind::Text | EntryKind::Binary) {
                        received += 1;
                        if a.common.count.is_some_and(|n| received >= n) { break; }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => break,
            },
            _ = tick.tick() => if client.is_finished() {
                while let Ok(e) = rx.try_recv() {
                    if e.seq >= next_seq { print_entry(&e, a.common.json); }
                }
                break;
            },
            _ = sleep_until(end) => break,
        }
    }
    let _ = client.close(1000, "").await;
    let info = tokio::time::timeout(Duration::from_secs(3), client.join())
        .await
        .ok();
    if let Some(i) = info.filter(|i| i.code != 1000 && i.code != 1005) {
        eprintln!("closed: {} {}", i.code, i.reason);
    }
    Ok(true)
}

async fn socketio(a: &WsArgs, hs: handshake::Handshake) -> Result<bool> {
    let c = SocketIo::connect(
        &hs.url,
        SioOptions {
            namespace: a.namespace.clone(),
            headers: hs.headers,
            insecure: a.common.insecure,
            ..Default::default()
        },
    )
    .await?;
    eprintln!("* connected, sid {}", c.sid());
    for e in &a.emit {
        let (name, args) = match e.split_once('=') {
            Some((n, j)) => match serde_json::from_str::<Value>(j)? {
                Value::Array(v) => (n, v),
                other => (n, vec![other]),
            },
            None => (e.as_str(), vec![]),
        };
        c.emit(name, args)?;
        if !a.common.json {
            println!("> {e}");
        }
    }
    let end = deadline(&a.common);
    let mut received = 0usize;
    loop {
        tokio::select! {
            ev = c.next_event() => match ev {
                Some(SioEvent::Event { name, args, ack_id }) => {
                    if a.common.json {
                        println!("{}", json!({"event": name, "args": args, "ack_id": ack_id}));
                    } else {
                        println!("< {name} {}", Value::Array(args));
                    }
                    received += 1;
                    if a.common.count.is_some_and(|n| received >= n) { break; }
                }
                Some(SioEvent::Disconnected(why)) => { eprintln!("* disconnected: {why}"); break; }
                None => break,
            },
            _ = sleep_until(end) => break,
        }
    }
    c.disconnect();
    Ok(true)
}

async fn graphql(a: &WsArgs, hs: handshake::Handshake, query: &str) -> Result<bool> {
    let vars = a
        .variables
        .as_deref()
        .map(serde_json::from_str::<Value>)
        .transpose()
        .context("--variables is not valid JSON")?;
    let c = GqlWsClient::connect(
        &hs.url,
        GqlWsOptions {
            headers: hs.headers,
            insecure: a.common.insecure,
            ..Default::default()
        },
    )
    .await?;
    let mut sub = c.subscribe(query, vars, None)?;
    let end = deadline(&a.common);
    let mut received = 0usize;
    let mut ok = true;
    loop {
        tokio::select! {
            ev = sub.recv() => match ev {
                Some(GqlEvent::Next(v)) => {
                    println!("{v}");
                    received += 1;
                    if a.common.count.is_some_and(|n| received >= n) { break; }
                }
                Some(GqlEvent::Error(v)) => { eprintln!("error: {v}"); ok = false; break; }
                Some(GqlEvent::Complete) | None => break,
            },
            _ = sleep_until(end) => break,
        }
    }
    sub.cancel();
    Ok(ok)
}

/// Run `rigel sse`.
pub async fn sse(a: SseArgs) -> Result<bool> {
    let hs = resolve(&a.common).await?;
    let mut stream = SseStream::new(
        &hs.url,
        SseOptions {
            headers: hs.headers,
            insecure: a.common.insecure,
            reconnect: !a.no_reconnect,
            last_event_id: a.last_event_id.clone(),
            ..Default::default()
        },
    )?;
    let end = deadline(&a.common);
    let mut received = 0usize;
    loop {
        tokio::select! {
            r = stream.next() => match r? {
                Some(SseItem::Event(e)) => {
                    if a.common.json {
                        println!("{}", json!({"event": e.event, "data": e.data, "id": e.id, "retry": e.retry}));
                    } else {
                        match &e.id {
                            Some(id) => println!("[{}#{id}] {}", e.event, e.data),
                            None => println!("[{}] {}", e.event, e.data),
                        }
                    }
                    received += 1;
                    if a.common.count.is_some_and(|n| received >= n) { break; }
                }
                Some(SseItem::Comment(c)) => if !a.common.json { eprintln!(": {c}") },
                None => break,
            },
            _ = sleep_until(end) => break,
        }
    }
    Ok(true)
}
