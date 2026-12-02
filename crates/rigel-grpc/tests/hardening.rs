//! Hostile-server regression tests: reflection resource limits and
//! deadlines, example generation budget, secret redaction.

use std::pin::Pin;
use std::time::Duration;

use prost::Message;
use prost_types::FileDescriptorProto;
use rigel_grpc::{ConnectOptions, GrpcError, Schema, connect, example_json};
use serde_json::Value;
use tokio_stream::wrappers::TcpListenerStream;
use tokio_stream::{Stream, StreamExt};
use tonic::{Request, Response, Status, Streaming};
use tonic_reflection::pb::v1::server_reflection_request::MessageRequest;
use tonic_reflection::pb::v1::server_reflection_response::MessageResponse;
use tonic_reflection::pb::v1::server_reflection_server::{
    ServerReflection, ServerReflectionServer,
};
use tonic_reflection::pb::v1::{
    FileDescriptorResponse, ListServiceResponse, ServerReflectionRequest, ServerReflectionResponse,
    ServiceResponse,
};

/// Length of the (fake) dependency chain a hostile server advertises.
const CHAIN: usize = 50_000;

type Out = Pin<Box<dyn Stream<Item = Result<ServerReflectionResponse, Status>> + Send>>;

struct Hostile {
    /// Never answer anything.
    stall: bool,
}

#[tonic::async_trait]
impl ServerReflection for Hostile {
    type ServerReflectionInfoStream = Out;

    async fn server_reflection_info(
        &self,
        request: Request<Streaming<ServerReflectionRequest>>,
    ) -> Result<Response<Out>, Status> {
        if self.stall {
            return Ok(Response::new(Box::pin(tokio_stream::pending())));
        }
        let s = request.into_inner().map(|r| {
            let req = r?;
            let file = |n: usize| {
                let fd = FileDescriptorProto {
                    name: Some(format!("f{n}")),
                    dependency: if n + 1 < CHAIN {
                        vec![format!("f{}", n + 1)]
                    } else {
                        vec![]
                    },
                    ..Default::default()
                };
                MessageResponse::FileDescriptorResponse(FileDescriptorResponse {
                    file_descriptor_proto: vec![fd.encode_to_vec()],
                })
            };
            let resp = match req.message_request.clone() {
                Some(MessageRequest::ListServices(_)) => {
                    MessageResponse::ListServicesResponse(ListServiceResponse {
                        service: vec![ServiceResponse {
                            name: "chain.S".into(),
                        }],
                    })
                }
                Some(MessageRequest::FileByFilename(f)) => {
                    file(f.trim_start_matches('f').parse().unwrap_or(0))
                }
                _ => file(0),
            };
            Ok(ServerReflectionResponse {
                valid_host: String::new(),
                original_request: Some(req),
                message_response: Some(resp),
            })
        });
        Ok(Response::new(Box::pin(s)))
    }
}

async fn serve(stall: bool) -> tonic::transport::Channel {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(ServerReflectionServer::new(Hostile { stall }))
            .serve_with_incoming(TcpListenerStream::new(l)),
    );
    connect(&format!("http://{addr}"), &ConnectOptions::default())
        .await
        .unwrap()
}

// A5: an endless dependency chain must be cut off, not followed (or recursed into).
#[tokio::test]
async fn reflection_dependency_chain_is_capped() {
    let ch = serve(false).await;
    let r = tokio::time::timeout(Duration::from_secs(120), Schema::from_reflection(&ch))
        .await
        .expect("reflection did not terminate");
    match r {
        Err(GrpcError::Schema(m)) => assert!(m.contains("too many"), "{m}"),
        other => panic!("expected a schema error, got {:?}", other.map(|_| ())),
    }
}

// A6: reflection has an overall deadline.
#[tokio::test]
async fn reflection_stall_hits_deadline() {
    let ch = serve(true).await;
    let t0 = std::time::Instant::now();
    let r = tokio::time::timeout(
        Duration::from_secs(20),
        Schema::from_reflection_with_timeout(&ch, Duration::from_millis(500)),
    )
    .await
    .expect("deadline not enforced");
    assert!(matches!(r, Err(GrpcError::Schema(_))));
    assert!(t0.elapsed() < Duration::from_secs(10));
}

fn count(v: &Value) -> usize {
    1 + match v {
        Value::Array(a) => a.iter().map(count).sum(),
        Value::Object(o) => o.values().map(count).sum(),
        _ => 0,
    }
}

// A5: example generation has a node budget (wide recursive messages).
#[test]
fn example_json_is_budgeted() {
    let dir = tempfile::tempdir().unwrap();
    let mut proto = String::from("syntax = \"proto3\";\npackage w;\nmessage M {\n");
    for i in 1..=120 {
        proto.push_str(&format!("  M f{i} = {i};\n"));
    }
    proto.push_str("}\n");
    let path = dir.path().join("w.proto");
    std::fs::write(&path, proto).unwrap();
    let schema = Schema::from_proto_files(&[path], &[]).unwrap();
    let desc = schema.message("w.M").unwrap();
    let ex = example_json(&desc);
    let n = count(&ex);
    assert!(n <= 50_000, "example has {n} nodes");
    assert!(ex.is_object());
}

// A7: private keys must not appear in Debug output.
#[test]
fn connect_options_debug_hides_key() {
    let key = b"-----BEGIN PRIVATE KEY-----".to_vec();
    let o = ConnectOptions {
        client_key_pem: Some(key.clone()),
        ..Default::default()
    };
    let s = format!("{o:?}");
    assert!(!s.contains(&format!("{key:?}")), "{s}");
    assert!(!s.contains("PRIVATE"), "{s}");
}
