//! Saved WebSocket, Socket.IO, SSE, graphql-ws and gRPC items for `rigel run`.
//!
//! Each call connects, sends the item's messages, collects what arrives for a bounded
//! time and returns it as JSON for the item's test script (`pm.response.messages`).

use std::time::Duration;

use rigel_engine::protocol::{ProtocolCall, ProtocolFuture, ProtocolOutput, ProtocolService};
use rigel_grpc::{CallOptions, ConnectOptions, Schema};
use rigel_model::{MessageFormat, Request, RequestKind, SavedMessage, WebsocketSpec};
use rigel_realtime::gqlws::{GqlEvent, GqlWsClient, GqlWsOptions};
use rigel_realtime::socketio::{SioEvent, SioOptions, SocketIo};
use rigel_realtime::sse::{SseItem, SseOptions, SseStream};
use rigel_realtime::ws::{PayloadFormat, WsClient, WsOptions};
use rigel_realtime::{Direction, EntryKind, Payload, handshake};
use rigel_script::VariableScopes;
use serde_json::{Map, Value, json};
use tokio::time::{Instant, sleep_until};

/// The runner's backend for non-HTTP, non-database items.
#[derive(Debug, Default)]
pub struct Protocols;

impl ProtocolService for Protocols {
    fn call(&self, call: ProtocolCall) -> ProtocolFuture<'_> {
        Box::pin(async move {
            let req = &call.request;
            match req.kind {
                RequestKind::Websocket => websocket(req).await,
                RequestKind::Socketio => socketio(req).await,
                RequestKind::Sse => sse(req).await,
                RequestKind::GraphqlWs => graphql_ws(req).await,
                RequestKind::Grpc => grpc(req, &call).await,
                other => Err(format!("{} is not a protocol item", other.as_str())),
            }
        })
    }
}

fn spec(req: &Request) -> WebsocketSpec {
    let mut w = req.websocket.clone().unwrap_or_default();
    if w.url.is_empty() {
        w.url = req.url.clone();
    }
    w
}

async fn handshake_of(req: &Request, w: &WebsocketSpec) -> Result<handshake::Handshake, String> {
    if w.url.trim().is_empty() {
        return Err("no URL".into());
    }
    handshake::resolve(&w.url, &w.headers, &req.auth, &VariableScopes::default())
        .await
        .map_err(|e| e.to_string())
}

fn window(w: &WebsocketSpec) -> Instant {
    Instant::now() + Duration::from_secs(u64::from(w.collect_secs.unwrap_or(2)))
}

fn format_of(m: &SavedMessage) -> PayloadFormat {
    match m.format {
        MessageFormat::Text => PayloadFormat::Text,
        MessageFormat::Json => PayloadFormat::Json,
        MessageFormat::Base64 => PayloadFormat::Base64,
        MessageFormat::Hex => PayloadFormat::Hex,
    }
}

fn enough(w: &WebsocketSpec, n: usize) -> bool {
    w.expect_messages.is_some_and(|e| n >= e as usize)
}

fn out(items: Vec<Value>, connected: bool) -> ProtocolOutput {
    let mut extra = Map::new();
    extra.insert("connected".into(), json!(connected));
    ProtocolOutput { items, extra }
}

async fn websocket(req: &Request) -> Result<ProtocolOutput, String> {
    let w = spec(req);
    let hs = handshake_of(req, &w).await?;
    let opts = WsOptions {
        headers: hs.headers,
        subprotocols: w.subprotocols.clone(),
        insecure: w.insecure,
        ..Default::default()
    };
    let client = WsClient::connect(&hs.url, opts)
        .await
        .map_err(|e| e.to_string())?;
    let mut rx = client.subscribe();
    for m in &w.messages {
        client
            .send_input(format_of(m), &m.body)
            .await
            .map_err(|e| e.to_string())?;
    }
    let end = window(&w);
    let mut items: Vec<Value> = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_millis(25));
    loop {
        tokio::select! {
            r = rx.recv() => match r {
                Ok(e) => {
                    if e.dir == Direction::Received && matches!(e.kind, EntryKind::Text | EntryKind::Binary) {
                        items.push(match &e.payload {
                            Payload::Text(t) => message(t),
                            Payload::Binary(b) => json!({
                                "data": String::from_utf8_lossy(b),
                                "binary": true,
                                "bytes": b.len(),
                            }),
                        });
                        if enough(&w, items.len()) { break; }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => break,
            },
            _ = tick.tick() => if client.is_finished() { break; },
            _ = sleep_until(end) => break,
        }
    }
    let _ = client.close(1000, "").await;
    let _ = tokio::time::timeout(Duration::from_secs(2), client.join()).await;
    Ok(out(items, true))
}

/// `{ "data": text, "json": parsed-or-null }`.
fn message(text: &str) -> Value {
    json!({ "data": text, "json": serde_json::from_str::<Value>(text).ok() })
}

async fn socketio(req: &Request) -> Result<ProtocolOutput, String> {
    let w = spec(req);
    let hs = handshake_of(req, &w).await?;
    let c = SocketIo::connect(
        &hs.url,
        SioOptions {
            namespace: w.namespace.clone().unwrap_or_else(|| "/".into()),
            headers: hs.headers,
            insecure: w.insecure,
            ..Default::default()
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    for m in &w.messages {
        let Some(event) = &m.event else { continue };
        let args = if m.body.trim().is_empty() {
            vec![]
        } else {
            match serde_json::from_str::<Value>(&m.body)
                .map_err(|e| format!("message `{}`: {e}", m.name))?
            {
                Value::Array(v) => v,
                other => vec![other],
            }
        };
        c.emit(event, args).map_err(|e| e.to_string())?;
    }
    let end = window(&w);
    let mut items = Vec::new();
    loop {
        tokio::select! {
            ev = c.next_event() => match ev {
                Some(SioEvent::Event { name, args, .. }) => {
                    items.push(json!({ "event": name, "args": args, "json": args.first() }));
                    if enough(&w, items.len()) { break; }
                }
                Some(SioEvent::Disconnected(why)) => {
                    if items.is_empty() { return Err(format!("disconnected: {why}")); }
                    break;
                }
                None => break,
            },
            _ = sleep_until(end) => break,
        }
    }
    c.disconnect();
    Ok(out(items, true))
}

async fn sse(req: &Request) -> Result<ProtocolOutput, String> {
    let w = spec(req);
    let hs = handshake_of(req, &w).await?;
    let mut stream = SseStream::new(
        &hs.url,
        SseOptions {
            headers: hs.headers,
            insecure: w.insecure,
            reconnect: false,
            ..Default::default()
        },
    )
    .map_err(|e| e.to_string())?;
    let end = window(&w);
    let mut items = Vec::new();
    loop {
        tokio::select! {
            r = stream.next() => match r.map_err(|e| e.to_string())? {
                Some(SseItem::Event(e)) => {
                    items.push(json!({
                        "event": e.event,
                        "data": e.data,
                        "id": e.id,
                        "json": serde_json::from_str::<Value>(&e.data).ok(),
                    }));
                    if enough(&w, items.len()) { break; }
                }
                Some(SseItem::Comment(_)) => {}
                None => break,
            },
            _ = sleep_until(end) => break,
        }
    }
    Ok(out(items, true))
}

async fn graphql_ws(req: &Request) -> Result<ProtocolOutput, String> {
    let w = spec(req);
    let query = w
        .messages
        .first()
        .map(|m| m.body.clone())
        .ok_or("a graphql-ws item needs a saved query message")?;
    let hs = handshake_of(req, &w).await?;
    let c = GqlWsClient::connect(
        &hs.url,
        GqlWsOptions {
            headers: hs.headers,
            insecure: w.insecure,
            ..Default::default()
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    let mut sub = c.subscribe(&query, None, None).map_err(|e| e.to_string())?;
    let end = window(&w);
    let mut items = Vec::new();
    loop {
        tokio::select! {
            ev = sub.recv() => match ev {
                Some(GqlEvent::Next(v)) => {
                    items.push(json!({ "data": v.to_string(), "json": v }));
                    if enough(&w, items.len()) { break; }
                }
                Some(GqlEvent::Error(v)) => return Err(format!("subscription error: {v}")),
                Some(GqlEvent::Complete) | None => break,
            },
            _ = sleep_until(end) => break,
        }
    }
    sub.cancel();
    Ok(out(items, true))
}

async fn grpc(req: &Request, call: &ProtocolCall) -> Result<ProtocolOutput, String> {
    let g = req.grpc.clone().ok_or("grpc item has no [grpc] section")?;
    if g.target.is_empty() || g.method.is_empty() {
        return Err("grpc item needs a target and a method".into());
    }
    let plaintext = !g.tls && !g.target.contains("://");
    let channel = rigel_grpc::connect(
        &g.target,
        &ConnectOptions {
            insecure: g.insecure,
            plaintext,
            connect_timeout: Some(Duration::from_secs(10)),
            ..Default::default()
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    let schema = match &g.proto {
        Some(p) => {
            let path = call.base_dir.join(p);
            let inc = path
                .parent()
                .map(|d| vec![d.to_path_buf()])
                .unwrap_or_default();
            tokio::task::spawn_blocking(move || Schema::from_proto_files(&[path], &inc))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?
        }
        None => Schema::from_reflection(&channel)
            .await
            .map_err(|e| e.to_string())?,
    };
    let symbol = if g.service.is_empty() {
        g.method.clone()
    } else {
        format!("{}/{}", g.service, g.method)
    };
    let m = schema.find_method(&symbol).map_err(|e| e.to_string())?;
    let mut requests: Vec<Value> = serde_json::Deserializer::from_str(&g.message)
        .into_iter::<Value>()
        .collect::<Result<_, _>>()
        .map_err(|e| format!("request message is not valid JSON: {e}"))?;
    if m.is_client_streaming()
        && requests.len() == 1
        && requests[0].is_array()
        && let Some(Value::Array(a)) = requests.pop()
    {
        requests = a;
    }
    if requests.is_empty() && !m.is_client_streaming() {
        requests.push(Value::Object(Map::new()));
    }
    let metadata = g
        .metadata
        .iter()
        .filter(|k| k.enabled && !k.key.is_empty())
        .map(|k| (k.key.to_ascii_lowercase(), k.value.clone()))
        .collect();
    let res = rigel_grpc::call_with(
        &channel,
        &schema,
        &m,
        requests,
        &CallOptions {
            metadata,
            timeout: Some(call.timeout),
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    if !res.status.is_ok() {
        return Err(format!(
            "gRPC {} ({}): {}",
            res.status.code_name, res.status.code, res.status.message
        ));
    }
    let mut extra = Map::new();
    extra.insert(
        "status".into(),
        json!({ "code": res.status.code, "name": res.status.code_name, "message": res.status.message }),
    );
    let pairs = |v: &[(String, String)]| {
        Value::Object(
            v.iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect(),
        )
    };
    extra.insert("headers".into(), pairs(&res.headers));
    extra.insert("trailers".into(), pairs(&res.trailers));
    Ok(ProtocolOutput {
        items: res.messages,
        extra,
    })
}
