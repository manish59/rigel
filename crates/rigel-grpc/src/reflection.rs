//! gRPC server reflection client (v1, falling back to v1alpha).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use prost::Message;
use prost_reflect::DescriptorPool;
use prost_types::FileDescriptorProto;
use tonic::transport::Channel;

use crate::GrpcError;

/// Raw reflection transport, independent of the v1 / v1alpha message types.
enum Req {
    ListServices,
    Symbol(String),
    File(String),
}

enum Resp {
    Services(Vec<String>),
    Files(Vec<Vec<u8>>),
}

macro_rules! reflection_impl {
    ($fname:ident, $module:ident) => {
        async fn $fname(channel: &Channel, req: Req) -> Result<Resp, tonic::Status> {
            use tonic_reflection::pb::$module::ServerReflectionRequest;
            use tonic_reflection::pb::$module::server_reflection_client::ServerReflectionClient;
            use tonic_reflection::pb::$module::server_reflection_request::MessageRequest;
            use tonic_reflection::pb::$module::server_reflection_response::MessageResponse;

            let message_request = Some(match req {
                Req::ListServices => MessageRequest::ListServices(String::new()),
                Req::Symbol(s) => MessageRequest::FileContainingSymbol(s),
                Req::File(f) => MessageRequest::FileByFilename(f),
            });
            let request = ServerReflectionRequest {
                host: String::new(),
                message_request,
            };
            let mut client = ServerReflectionClient::new(channel.clone());
            let mut stream = client
                .server_reflection_info(tokio_stream::once(request))
                .await?
                .into_inner();
            let msg = stream
                .message()
                .await?
                .ok_or_else(|| tonic::Status::internal("empty reflection response"))?;
            match msg.message_response {
                Some(MessageResponse::ListServicesResponse(l)) => Ok(Resp::Services(
                    l.service.into_iter().map(|s| s.name).collect(),
                )),
                Some(MessageResponse::FileDescriptorResponse(f)) => {
                    Ok(Resp::Files(f.file_descriptor_proto))
                }
                Some(MessageResponse::ErrorResponse(e)) => Err(tonic::Status::new(
                    tonic::Code::from_i32(e.error_code),
                    e.error_message,
                )),
                _ => Err(tonic::Status::internal("unexpected reflection response")),
            }
        }
    };
}

reflection_impl!(query_v1, v1);
reflection_impl!(query_v1alpha, v1alpha);

#[derive(Clone, Copy)]
enum Version {
    V1,
    V1Alpha,
}

async fn query(channel: &Channel, v: Version, req: Req) -> Result<Resp, tonic::Status> {
    match v {
        Version::V1 => query_v1(channel, req).await,
        Version::V1Alpha => query_v1alpha(channel, req).await,
    }
}

fn st(e: tonic::Status) -> GrpcError {
    GrpcError::Schema(format!("reflection: {} ({:?})", e.message(), e.code()))
}

/// Most descriptor files accepted from a server.
const MAX_FILES: usize = 1000;
/// Most reflection requests issued for one schema.
const MAX_REQUESTS: usize = 2000;
/// Default overall deadline for loading a schema by reflection.
pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Build a descriptor pool from the server's reflection service, within `timeout`.
pub(crate) async fn pool_from_reflection(
    channel: &Channel,
    timeout: Duration,
) -> Result<DescriptorPool, GrpcError> {
    tokio::time::timeout(timeout, fetch_pool(channel))
        .await
        .map_err(|_| {
            GrpcError::Schema(format!(
                "reflection: timed out after {:.1}s",
                timeout.as_secs_f64()
            ))
        })?
}

async fn fetch_pool(channel: &Channel) -> Result<DescriptorPool, GrpcError> {
    // Detect which version the server speaks.
    let (version, services) = match query(channel, Version::V1, Req::ListServices).await {
        Ok(Resp::Services(s)) => (Version::V1, s),
        Ok(_) => return Err(GrpcError::Schema("reflection: bad list response".into())),
        Err(e) if e.code() == tonic::Code::Unimplemented => {
            match query(channel, Version::V1Alpha, Req::ListServices)
                .await
                .map_err(st)?
            {
                Resp::Services(s) => (Version::V1Alpha, s),
                _ => return Err(GrpcError::Schema("reflection: bad list response".into())),
            }
        }
        Err(e) => return Err(st(e)),
    };

    let mut files: HashMap<String, FileDescriptorProto> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut requested: HashSet<String> = HashSet::new();
    let mut requests = 0usize;
    let mut pending: Vec<Req> = services.into_iter().map(Req::Symbol).collect();

    while let Some(req) = pending.pop() {
        requests += 1;
        if requests > MAX_REQUESTS {
            return Err(GrpcError::Schema(format!(
                "reflection: too many requests (limit {MAX_REQUESTS})"
            )));
        }
        let Resp::Files(raw) = query(channel, version, req).await.map_err(st)? else {
            return Err(GrpcError::Schema("reflection: bad file response".into()));
        };
        for bytes in raw {
            let fd = FileDescriptorProto::decode(bytes.as_slice())
                .map_err(|e| GrpcError::Schema(format!("reflection: bad descriptor: {e}")))?;
            let name = fd.name().to_string();
            if files.contains_key(&name) {
                continue;
            }
            if files.len() >= MAX_FILES {
                return Err(GrpcError::Schema(format!(
                    "reflection: too many files (limit {MAX_FILES})"
                )));
            }
            for dep in &fd.dependency {
                if !files.contains_key(dep) && requested.insert(dep.clone()) {
                    pending.push(Req::File(dep.clone()));
                }
            }
            order.push(name.clone());
            files.insert(name, fd);
        }
    }

    // Add in dependency order (iterative post-order walk; no recursion).
    let mut pool = DescriptorPool::new();
    let mut done = HashSet::new();
    for root in &order {
        let mut stack = vec![(root.as_str(), false)];
        while let Some((name, expanded)) = stack.pop() {
            if expanded {
                if let Some(fd) = files.get(name) {
                    pool.add_file_descriptor_proto(fd.clone())
                        .map_err(|e| GrpcError::Schema(format!("descriptor `{name}`: {e}")))?;
                }
                continue;
            }
            if !done.insert(name) {
                continue;
            }
            // Well-known imports may be absent from the server; the pool has them built in.
            let Some(fd) = files.get(name) else { continue };
            stack.push((name, true));
            for dep in fd.dependency.iter().rev() {
                stack.push((dep.as_str(), false));
            }
        }
    }
    Ok(pool)
}
