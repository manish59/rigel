//! `rigel ws` and `rigel sse`: realtime clients on the command line.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use rigel_model::{Auth, KeyValue};
use rigel_realtime::gqlws::{GqlEvent, GqlWsClient, GqlWsOptions};
use rigel_realtime::model::{ConnectionKind, MessageFormat, RealtimeConnection};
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
    /// URL (`{{var}}` placeholders are resolved from --var). Optional with
    /// `rigel ws --file`.
    pub url: Option<String>,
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
    /// Trust this PEM CA bundle for `wss://` (repeatable), in addition to the system store.
    #[arg(long = "cacert", value_name = "PEM")]
    pub cacert: Vec<std::path::PathBuf>,
    /// Stop after receiving this many messages.
    #[arg(short = 'n', long)]
    pub count: Option<usize>,
    /// Stop after this long: `30`, `30s`, `500ms`, `2m`.
    #[arg(long, value_parser = crate::cmd_messaging::seconds)]
    pub duration: Option<f64>,
    /// Print one JSON object per line.
    #[arg(long)]
    pub json: bool,
    #[command(flatten)]
    pub policy: crate::cmd_policy::PolicyOpts,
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
    /// Load a saved `*.ws.toml` connection; other flags override it.
    #[arg(long)]
    pub file: Option<std::path::PathBuf>,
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
    let url = c
        .url
        .as_deref()
        .context("a URL is required (or use `rigel ws --file <connection.ws.toml>`)")?;
    Ok(handshake::resolve(url, &headers, &auth, &vars).await?)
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

/// Merge a saved connection into the arguments. Explicit flags win; the
/// file supplies the URL, handshake, protocol mode and saved messages.
pub(crate) fn apply_file(a: &mut WsArgs, conn: &RealtimeConnection) -> Result<()> {
    if a.common.url.is_none() {
        a.common.url = Some(conn.url.clone());
    }
    let mut headers: Vec<String> = conn
        .headers
        .iter()
        .filter(|h| h.enabled)
        .map(|h| format!("{}: {}", h.key, h.value))
        .collect();
    headers.append(&mut a.common.headers);
    a.common.headers = headers;
    if a.common.bearer.is_none() && a.common.basic.is_none() {
        match &conn.auth {
            Auth::Bearer { token } => a.common.bearer = Some(token.clone()),
            Auth::Basic { username, password } => {
                a.common.basic = Some(format!("{username}:{password}"));
            }
            Auth::None | Auth::Inherit => {}
            _ => bail!(
                "{}: only bearer and basic auth are supported by `rigel ws`",
                conn.name
            ),
        }
    }
    a.common.insecure |= conn.insecure;
    a.reconnect |= conn.reconnect;
    for p in &conn.subprotocols {
        if !a.protocols.contains(p) {
            a.protocols.push(p.clone());
        }
    }
    match conn.kind {
        ConnectionKind::Websocket => {
            for m in &conn.messages {
                match m.format {
                    MessageFormat::Text => a.send.push(m.body.clone()),
                    MessageFormat::Json => a.send_json.push(m.body.clone()),
                    MessageFormat::Hex => a.send_hex.push(m.body.clone()),
                    MessageFormat::Base64 => a.send_base64.push(m.body.clone()),
                }
            }
        }
        ConnectionKind::SocketIo => {
            a.socketio = true;
            if a.namespace == "/"
                && let Some(ns) = &conn.namespace
            {
                a.namespace = ns.clone();
            }
            for m in &conn.messages {
                let Some(event) = &m.event else { continue };
                if m.body.trim().is_empty() {
                    a.emit.push(event.clone());
                } else {
                    a.emit.push(format!("{event}={}", m.body));
                }
            }
        }
        ConnectionKind::GraphqlWs => {
            if a.subscribe.is_none() {
                a.subscribe = conn.messages.first().map(|m| m.body.clone());
            }
            if a.subscribe.is_none() {
                bail!(
                    "{}: a GraphQL connection needs a saved query message",
                    conn.name
                );
            }
        }
        ConnectionKind::Sse => bail!("{}: this is an SSE connection; use `rigel sse`", conn.name),
    }
    Ok(())
}

/// Run `rigel ws`.
pub async fn ws(mut a: WsArgs) -> Result<bool> {
    let mut saved = None;
    if let Some(path) = a.file.clone() {
        let conn = rigel_realtime::model::load(&path)?;
        apply_file(&mut a, &conn)?;
        saved = Some(conn.name);
    }
    let hs = resolve(&a.common).await?;
    let kind = if a.socketio { "socketio" } else { "ws" };
    let name = saved.as_deref().filter(|n| !n.is_empty()).unwrap_or(kind);
    check_policy(&a.common, a.file.as_deref(), name, &hs.url).await?;
    if a.socketio {
        return socketio(&a, hs).await;
    }
    if let Some(q) = &a.subscribe {
        return graphql(&a, hs, q).await;
    }
    let ca_pem = a
        .common
        .cacert
        .iter()
        .map(|p| std::fs::read(p).with_context(|| format!("reading --cacert {}", p.display())))
        .collect::<Result<Vec<_>>>()?;
    let opts = WsOptions {
        headers: hs.headers,
        subprotocols: a.protocols.clone(),
        insecure: a.common.insecure,
        ca_pem,
        reconnect: a.reconnect.then(Reconnect::default),
        ..Default::default()
    };
    let client = WsClient::connect(&hs.url, opts).await?;
    let mut rx = client.subscribe();
    // Entries logged before we subscribed (the "connected" notice).
    // Messages that arrived before we subscribed count toward `-n` too, or a fast
    // server's first frame would be printed but never counted and `-n` would wait forever.
    let mut next_seq = 0;
    let mut received = 0usize;
    for e in client.log().snapshot() {
        print_entry(&e, a.common.json);
        next_seq = e.seq + 1;
        if e.dir == Direction::Received && matches!(e.kind, EntryKind::Text | EntryKind::Binary) {
            received += 1;
        }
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
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    while !a.common.count.is_some_and(|n| received >= n) {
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

/// Refuse the connection when the governance policy refuses the URL, as `rigel run` does
/// (RIGEL-AUDIT-094). A trusted `.rigel/policy.toml` is looked for in the saved connection's
/// collection (`--file`), else the current directory.
async fn check_policy(
    c: &CommonArgs,
    file: Option<&std::path::Path>,
    name: &str,
    url: &str,
) -> Result<()> {
    let dir = file
        .and_then(std::path::Path::parent)
        .map(|d| {
            if d.as_os_str().is_empty() {
                std::path::Path::new(".")
            } else {
                d
            }
        })
        .and_then(crate::cmd_send::find_collection_root)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    crate::cmd_policy::check_direct_url(&c.policy, &dir, name, url, !c.insecure).await
}

/// Run `rigel sse`.
pub async fn sse(a: SseArgs) -> Result<bool> {
    let hs = resolve(&a.common).await?;
    check_policy(&a.common, None, "sse", &hs.url).await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use rigel_realtime::model::SavedMessage;

    #[derive(Parser)]
    struct Wrap {
        #[command(flatten)]
        ws: WsArgs,
    }

    fn args(extra: &[&str]) -> WsArgs {
        let mut v = vec!["x"];
        v.extend_from_slice(extra);
        Wrap::parse_from(v).ws
    }

    fn msg(format: MessageFormat, body: &str, event: Option<&str>) -> SavedMessage {
        SavedMessage {
            name: "m".into(),
            format,
            body: body.into(),
            event: event.map(str::to_owned),
        }
    }

    #[test]
    fn file_fills_url_headers_auth_and_messages() {
        let mut conn = RealtimeConnection::new("chat", ConnectionKind::Websocket, "wss://h/chat");
        conn.headers = vec![KeyValue::new("X-A", "1")];
        conn.auth = Auth::Bearer { token: "t".into() };
        conn.reconnect = true;
        conn.subprotocols = vec!["v1".into()];
        conn.messages = vec![
            msg(MessageFormat::Text, "hi", None),
            msg(MessageFormat::Json, "{}", None),
        ];
        let mut a = args(&["--file", "chat.ws.toml", "-H", "X-B: 2"]);
        apply_file(&mut a, &conn).unwrap();
        assert_eq!(a.common.url.as_deref(), Some("wss://h/chat"));
        assert_eq!(a.common.headers, ["X-A: 1", "X-B: 2"]);
        assert_eq!(a.common.bearer.as_deref(), Some("t"));
        assert!(a.reconnect);
        assert_eq!(a.protocols, ["v1"]);
        assert_eq!(a.send, ["hi"]);
        assert_eq!(a.send_json, ["{}"]);
    }

    #[test]
    fn explicit_url_and_auth_win() {
        let mut conn = RealtimeConnection::new("c", ConnectionKind::Websocket, "wss://file");
        conn.auth = Auth::Bearer {
            token: "file".into(),
        };
        let mut a = args(&["wss://cli", "--bearer", "cli"]);
        apply_file(&mut a, &conn).unwrap();
        assert_eq!(a.common.url.as_deref(), Some("wss://cli"));
        assert_eq!(a.common.bearer.as_deref(), Some("cli"));
    }

    #[test]
    fn socketio_and_graphql_kinds() {
        let mut conn = RealtimeConnection::new("s", ConnectionKind::SocketIo, "https://h");
        conn.namespace = Some("/chat".into());
        conn.messages = vec![
            msg(MessageFormat::Json, "[1]", Some("join")),
            msg(MessageFormat::Json, "", Some("ping")),
        ];
        let mut a = args(&[]);
        apply_file(&mut a, &conn).unwrap();
        assert!(a.socketio);
        assert_eq!(a.namespace, "/chat");
        assert_eq!(a.emit, ["join=[1]", "ping"]);

        let mut g = RealtimeConnection::new("g", ConnectionKind::GraphqlWs, "wss://h/graphql");
        g.messages = vec![msg(MessageFormat::Text, "subscription { a }", None)];
        let mut a = args(&[]);
        apply_file(&mut a, &g).unwrap();
        assert_eq!(a.subscribe.as_deref(), Some("subscription { a }"));
        g.messages.clear();
        assert!(apply_file(&mut args(&[]), &g).is_err());
    }

    #[test]
    fn sse_file_is_rejected_and_real_file_loads() {
        let conn = RealtimeConnection::new("e", ConnectionKind::Sse, "https://h/events");
        assert!(apply_file(&mut args(&[]), &conn).is_err());

        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("chat.ws.toml");
        let saved = RealtimeConnection::new("chat", ConnectionKind::Websocket, "wss://h");
        rigel_realtime::model::save(&p, &saved).unwrap();
        let mut a = args(&["--file", p.to_str().unwrap()]);
        let loaded = rigel_realtime::model::load(&p).unwrap();
        apply_file(&mut a, &loaded).unwrap();
        assert_eq!(a.common.url.as_deref(), Some("wss://h"));
    }
}
