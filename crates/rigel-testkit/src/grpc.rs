//! A loopback gRPC server (`test.Echo`: unary, server-, client- and
//! bidirectional streaming, a failing method with a status, metadata echo and
//! server reflection) serving a dynamic schema.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::{Stream, StreamExt};
use rigel_grpc::prost_reflect::{DescriptorPool, DynamicMessage, Value as PV};
use rigel_grpc::tonic::codegen::{Service, http};
use rigel_grpc::tonic::server::{
    ClientStreamingService, Grpc, NamedService, ServerStreamingService, StreamingService,
    UnaryService,
};
use rigel_grpc::tonic::transport::server::TcpIncoming;
use rigel_grpc::tonic::{Code, Request, Response, Status, Streaming};
use rigel_grpc::{DynCodec, Schema};

use crate::Serve;

/// The service definition.
pub const PROTO: &str = r#"
syntax = "proto3";
package test;
message Req { string name = 1; int32 n = 2; }
message Rep { string msg = 1; int32 n = 2; }
service Echo {
  rpc Unary(Req) returns (Rep);
  rpc ServerStream(Req) returns (stream Rep);
  rpc ClientStream(stream Req) returns (Rep);
  rpc Bidi(stream Req) returns (stream Rep);
  rpc Fail(Req) returns (Rep);
}
"#;

type Fut<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type RepStream = Pin<Box<dyn Stream<Item = Result<DynamicMessage, Status>> + Send>>;

#[derive(Clone)]
struct Echo {
    pool: DescriptorPool,
    method: String,
}

impl Echo {
    fn rep(&self, msg: String, n: i32) -> DynamicMessage {
        let mut m = DynamicMessage::new(self.pool.get_message_by_name("test.Rep").unwrap());
        m.set_field_by_name("msg", PV::String(msg));
        m.set_field_by_name("n", PV::I32(n));
        m
    }
}

fn get(m: &DynamicMessage) -> (String, i32) {
    let name = m
        .get_field_by_name("name")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let n = m
        .get_field_by_name("n")
        .and_then(|v| v.as_i32())
        .unwrap_or_default();
    (name, n)
}

impl UnaryService<DynamicMessage> for Echo {
    type Response = DynamicMessage;
    type Future = Fut<Result<Response<DynamicMessage>, Status>>;
    fn call(&mut self, req: Request<DynamicMessage>) -> Self::Future {
        let this = self.clone();
        Box::pin(async move {
            let token = req
                .metadata()
                .get("x-token")
                .and_then(|v| v.to_str().ok().map(str::to_owned));
            let (name, n) = get(req.get_ref());
            if this.method == "Fail" {
                return Err(Status::new(Code::NotFound, "no such user"));
            }
            let mut resp = Response::new(this.rep(format!("hello {name}"), n));
            if let Some(t) = token.and_then(|t| t.parse().ok()) {
                resp.metadata_mut().insert("x-echo", t);
            }
            Ok(resp)
        })
    }
}

impl ServerStreamingService<DynamicMessage> for Echo {
    type Response = DynamicMessage;
    type ResponseStream = RepStream;
    type Future = Fut<Result<Response<RepStream>, Status>>;
    fn call(&mut self, req: Request<DynamicMessage>) -> Self::Future {
        let this = self.clone();
        Box::pin(async move {
            let (name, n) = get(req.get_ref());
            let items: Vec<_> = (0..n).map(|i| (name.clone(), i)).collect();
            let s = futures_util::stream::iter(items).then(move |(name, i)| {
                let m = this.rep(format!("{name}-{i}"), i);
                async move {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    Ok(m)
                }
            });
            Ok(Response::new(Box::pin(s) as RepStream))
        })
    }
}

impl ClientStreamingService<DynamicMessage> for Echo {
    type Response = DynamicMessage;
    type Future = Fut<Result<Response<DynamicMessage>, Status>>;
    fn call(&mut self, req: Request<Streaming<DynamicMessage>>) -> Self::Future {
        let this = self.clone();
        Box::pin(async move {
            let mut s = req.into_inner();
            let (mut sum, mut count) = (0, 0);
            while let Some(m) = s.message().await? {
                sum += get(&m).1;
                count += 1;
            }
            Ok(Response::new(this.rep(format!("got {count}"), sum)))
        })
    }
}

impl StreamingService<DynamicMessage> for Echo {
    type Response = DynamicMessage;
    type ResponseStream = RepStream;
    type Future = Fut<Result<Response<RepStream>, Status>>;
    fn call(&mut self, req: Request<Streaming<DynamicMessage>>) -> Self::Future {
        let this = self.clone();
        Box::pin(async move {
            let s = req.into_inner().map(move |r| {
                r.map(|m| {
                    let (name, n) = get(&m);
                    this.rep(format!("echo {name}"), n * 2)
                })
            });
            Ok(Response::new(Box::pin(s) as RepStream))
        })
    }
}

#[derive(Clone)]
struct EchoServer {
    pool: DescriptorPool,
}

impl NamedService for EchoServer {
    const NAME: &'static str = "test.Echo";
}

impl Service<http::Request<rigel_grpc::tonic::body::Body>> for EchoServer {
    type Response = http::Response<rigel_grpc::tonic::body::Body>;
    type Error = Infallible;
    type Future = Fut<Result<Self::Response, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<rigel_grpc::tonic::body::Body>) -> Self::Future {
        let pool = self.pool.clone();
        Box::pin(async move {
            let method = req
                .uri()
                .path()
                .trim_start_matches("/test.Echo/")
                .to_string();
            let h = Echo {
                pool: pool.clone(),
                method: method.clone(),
            };
            let input = pool.get_message_by_name("test.Req").unwrap();
            let mut g = Grpc::new(DynCodec::new(input));
            Ok(match method.as_str() {
                "Unary" | "Fail" => g.unary(h, req).await,
                "ServerStream" => g.server_streaming(h, req).await,
                "ClientStream" => g.client_streaming(h, req).await,
                "Bidi" => g.streaming(h, req).await,
                _ => Status::unimplemented("no such method").into_http(),
            })
        })
    }
}

/// A running gRPC server.
pub struct GrpcServer {
    _server: Serve,
    /// Address (`host:port`).
    pub addr: SocketAddr,
    /// The `.proto` describing the service.
    pub proto: PathBuf,
    _dir: tempfile::TempDir,
}

impl GrpcServer {
    /// Start the server; with `reflection` it also serves gRPC reflection v1.
    pub fn start(reflection: bool) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let proto = dir.path().join("echo.proto");
        std::fs::write(&proto, PROTO).expect("write proto");
        let schema = Schema::from_proto_files(std::slice::from_ref(&proto), &[]).expect("schema");
        let mut compiler = protox::Compiler::new([dir.path()]).expect("protox");
        compiler.include_imports(true).include_source_info(true);
        compiler.open_file("echo.proto").expect("open");
        let fds = compiler.encode_file_descriptor_set();
        let svc = EchoServer {
            pool: schema.pool().clone(),
        };
        let server = crate::spawn_listener(move |listener| async move {
            let incoming = TcpIncoming::from(listener);
            let router = rigel_grpc::tonic::transport::Server::builder().add_service(svc);
            if reflection {
                let r = tonic_reflection::server::Builder::configure()
                    .register_encoded_file_descriptor_set(&fds)
                    .build_v1()
                    .expect("reflection");
                let _ = router.add_service(r).serve_with_incoming(incoming).await;
            } else {
                let _ = router.serve_with_incoming(incoming).await;
            }
        });
        Self {
            addr: server.addr,
            _server: server,
            proto,
            _dir: dir,
        }
    }
    /// `http://host:port`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}
