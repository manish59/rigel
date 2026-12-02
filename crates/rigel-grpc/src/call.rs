use std::str::FromStr;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use prost_reflect::{DynamicMessage, MethodDescriptor, SerializeOptions};
use serde_json::Value;
use tokio::time::Instant;
use tonic::client::Grpc;
use tonic::metadata::{Ascii, Binary, KeyAndValueRef, MetadataKey, MetadataMap, MetadataValue};
use tonic::transport::Channel;
use tonic::{Request, Status};

use crate::GrpcError;
use crate::codec::DynCodec;
use crate::schema::Schema;
use crate::status::StatusInfo;

/// Per-call settings.
#[derive(Debug, Clone, Default)]
pub struct CallOptions {
    /// Request metadata; keys ending in `-bin` take base64 values.
    pub metadata: Vec<(String, String)>,
    /// Deadline (sent as `grpc-timeout`).
    pub timeout: Option<Duration>,
}

/// Result of a call. RPC failures appear in `status`, not as `Err`.
#[derive(Debug, Clone)]
pub struct CallOutput {
    /// Response headers (for unary calls this includes trailers).
    pub headers: Vec<(String, String)>,
    /// Response messages as JSON, in arrival order (retention is capped at
    /// 10 000 messages for streaming calls; later ones still reach `on_message`).
    pub messages: Vec<Value>,
    /// Trailing metadata (streaming calls).
    pub trailers: Vec<(String, String)>,
    /// Final status.
    pub status: StatusInfo,
}

/// Most streamed responses retained in [`CallOutput::messages`].
const MAX_RETAINED: usize = 10_000;

/// Run `f` until `deadline`; `None` means the deadline passed first.
async fn within<T>(
    deadline: Option<Instant>,
    f: impl std::future::Future<Output = T>,
) -> Option<T> {
    match deadline {
        Some(d) => tokio::time::timeout_at(d, f).await.ok(),
        None => Some(f.await),
    }
}

fn expired() -> Status {
    Status::deadline_exceeded("deadline exceeded")
}

fn md_to_vec(m: &MetadataMap) -> Vec<(String, String)> {
    m.iter()
        .map(|kv| match kv {
            KeyAndValueRef::Ascii(k, v) => (
                k.as_str().to_string(),
                v.to_str().unwrap_or_default().to_string(),
            ),
            KeyAndValueRef::Binary(k, v) => (
                k.as_str().to_string(),
                v.to_bytes().map(|b| STANDARD.encode(b)).unwrap_or_default(),
            ),
        })
        .collect()
}

fn apply_metadata<T>(req: &mut Request<T>, md: &[(String, String)]) -> Result<(), GrpcError> {
    for (k, v) in md {
        let bad = |e: &dyn std::fmt::Display| GrpcError::Input(format!("metadata `{k}`: {e}"));
        if k.ends_with("-bin") {
            let key = MetadataKey::<Binary>::from_bytes(k.as_bytes()).map_err(|e| bad(&e))?;
            let bytes = STANDARD.decode(v).map_err(|e| bad(&e))?;
            req.metadata_mut()
                .append_bin(key, MetadataValue::from_bytes(&bytes));
        } else {
            let key = MetadataKey::<Ascii>::from_bytes(k.as_bytes()).map_err(|e| bad(&e))?;
            let val = MetadataValue::<Ascii>::try_from(v.as_str()).map_err(|e| bad(&e))?;
            req.metadata_mut().append(key, val);
        }
    }
    Ok(())
}

fn to_json(m: &DynamicMessage) -> Result<Value, GrpcError> {
    let opts = SerializeOptions::new().skip_default_fields(false);
    m.serialize_with_options(serde_json::value::Serializer, &opts)
        .map_err(|e| GrpcError::Transport(format!("response to JSON: {e}")))
}

/// Make a call and collect all responses.
pub async fn call(
    channel: &Channel,
    schema: &Schema,
    method: &MethodDescriptor,
    requests: Vec<Value>,
    opts: &CallOptions,
) -> Result<CallOutput, GrpcError> {
    call_with(channel, schema, method, requests, opts, |_| {}).await
}

/// Like [`call`], invoking `on_message` for each response as it arrives.
pub async fn call_with(
    channel: &Channel,
    schema: &Schema,
    method: &MethodDescriptor,
    requests: Vec<Value>,
    opts: &CallOptions,
    mut on_message: impl FnMut(&Value),
) -> Result<CallOutput, GrpcError> {
    let client_streaming = method.is_client_streaming();
    let server_streaming = method.is_server_streaming();
    if !client_streaming && requests.len() != 1 {
        return Err(GrpcError::Input(format!(
            "{} takes exactly one request message, got {}",
            method.name(),
            requests.len()
        )));
    }

    let input = method.input();
    let msgs = requests
        .into_iter()
        .map(|v| {
            DynamicMessage::deserialize(input.clone(), v)
                .map_err(|e| GrpcError::Input(format!("request JSON: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let path = format!("/{}/{}", method.parent_service().full_name(), method.name());
    let path = http_path(&path)?;
    let codec = DynCodec::new(method.output());
    let mut grpc = Grpc::new(channel.clone());
    let deadline = opts.timeout.and_then(|t| Instant::now().checked_add(t));
    match within(deadline, grpc.ready()).await {
        Some(r) => r.map_err(|e| GrpcError::Transport(e.to_string()))?,
        None => {
            return Ok(CallOutput {
                headers: Vec::new(),
                messages: Vec::new(),
                trailers: Vec::new(),
                status: StatusInfo::from_status(&expired(), schema.pool()),
            });
        }
    }
    let pool = schema.pool();

    macro_rules! mk {
        ($body:expr) => {{
            let mut r = Request::new($body);
            apply_metadata(&mut r, &opts.metadata)?;
            if let Some(t) = opts.timeout {
                r.set_timeout(t);
            }
            r
        }};
    }

    let fail = |s: Status| CallOutput {
        headers: md_to_vec(s.metadata()),
        messages: Vec::new(),
        trailers: Vec::new(),
        status: StatusInfo::from_status(&s, pool),
    };

    // Unary shapes (single response).
    if !server_streaming {
        let result = if client_streaming {
            within(
                deadline,
                grpc.client_streaming(mk!(tokio_stream::iter(msgs)), path, codec),
            )
            .await
        } else {
            let one = msgs
                .into_iter()
                .next()
                .unwrap_or_else(|| DynamicMessage::new(input.clone()));
            within(deadline, grpc.unary(mk!(one), path, codec)).await
        }
        .unwrap_or_else(|| Err(expired()));
        return match result {
            Ok(resp) => {
                let headers = md_to_vec(resp.metadata());
                let json = to_json(resp.get_ref())?;
                on_message(&json);
                Ok(CallOutput {
                    headers,
                    messages: vec![json],
                    trailers: Vec::new(),
                    status: StatusInfo::ok(),
                })
            }
            Err(s) => Ok(fail(s)),
        };
    }

    // Streaming responses.
    let result = if client_streaming {
        within(
            deadline,
            grpc.streaming(mk!(tokio_stream::iter(msgs)), path, codec),
        )
        .await
    } else {
        let one = msgs
            .into_iter()
            .next()
            .unwrap_or_else(|| DynamicMessage::new(input.clone()));
        within(deadline, grpc.server_streaming(mk!(one), path, codec)).await
    }
    .unwrap_or_else(|| Err(expired()));
    let resp = match result {
        Ok(r) => r,
        Err(s) => return Ok(fail(s)),
    };
    let headers = md_to_vec(resp.metadata());
    let mut stream = resp.into_inner();
    let mut messages = Vec::new();
    let mut status = StatusInfo::ok();
    loop {
        match within(deadline, stream.message())
            .await
            .unwrap_or_else(|| Err(expired()))
        {
            Ok(Some(m)) => {
                let json = to_json(&m)?;
                on_message(&json);
                if messages.len() < MAX_RETAINED {
                    messages.push(json);
                }
            }
            Ok(None) => break,
            Err(s) => {
                status = StatusInfo::from_status(&s, pool);
                break;
            }
        }
    }
    let trailers = match within(deadline, stream.trailers()).await {
        Some(Ok(Some(t))) => md_to_vec(&t),
        _ => Vec::new(),
    };
    Ok(CallOutput {
        headers,
        messages,
        trailers,
        status,
    })
}

fn http_path(p: &str) -> Result<tonic::codegen::http::uri::PathAndQuery, GrpcError> {
    tonic::codegen::http::uri::PathAndQuery::from_str(p)
        .map_err(|e| GrpcError::Input(format!("bad method path: {e}")))
}
