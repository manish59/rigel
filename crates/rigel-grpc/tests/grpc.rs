//! In-process gRPC server (dynamic service built from a test `.proto`) exercised
//! through the public client API: all four call types, reflection, metadata,
//! error status with details, `.proto` loading and example generation.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage, ReflectMessage, Value as PV};
use rigel_grpc::{CallOptions, ConnectOptions, DynCodec, Schema, call, connect, example_json};
use serde_json::{Value, json};
use tokio_stream::{Stream, StreamExt, wrappers::TcpListenerStream};
use tonic::codegen::{Bytes, Service, http};
use tonic::server::{
    ClientStreamingService, Grpc, NamedService, ServerStreamingService, StreamingService,
    UnaryService,
};
use tonic::{Code, Request, Response, Status, Streaming};

const PROTO: &str = r#"
syntax = "proto3";
package test;
import "google/protobuf/timestamp.proto";
message Req { string name = 1; int32 n = 2; }
message Rep {
  string msg = 1;
  int32 n = 2;
  repeated string tags = 3;
  map<string, int64> counts = 4;
  google.protobuf.Timestamp at = 5;
  oneof pick { string a = 6; int32 b = 7; }
  Rep child = 8;
}
service Echo {
  rpc Unary(Req) returns (Rep);
  rpc ServerStream(Req) returns (stream Rep);
  rpc ClientStream(stream Req) returns (Rep);
  rpc Bidi(stream Req) returns (stream Rep);
  rpc Fail(Req) returns (Rep);
  rpc Stall(Req) returns (stream Rep);
}
"#;

#[derive(Clone, PartialEq, prost::Message)]
struct RpcStatus {
    #[prost(int32, tag = "1")]
    code: i32,
    #[prost(string, tag = "2")]
    message: String,
    #[prost(message, repeated, tag = "3")]
    details: Vec<prost_types::Any>,
}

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
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    let n = m.get_field_by_name("n").unwrap().as_i32().unwrap();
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
                .map(|v| v.to_str().unwrap().to_string());
            let (name, n) = get(req.get_ref());
            if this.method == "Fail" {
                let any = prost_types::Any {
                    type_url: "type.googleapis.com/test.Req".into(),
                    value: req.get_ref().encode_to_vec(),
                };
                let st = RpcStatus {
                    code: Code::NotFound as i32,
                    message: "nope".into(),
                    details: vec![any],
                };
                return Err(Status::with_details(
                    Code::NotFound,
                    "nope",
                    Bytes::from(st.encode_to_vec()),
                ));
            }
            let mut resp = Response::new(this.rep(format!("hello {name}"), n));
            if let Some(t) = token {
                resp.metadata_mut().insert("x-echo", t.parse().unwrap());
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
            if this.method == "Stall" {
                // One message, then the stream never yields or ends.
                let first = tokio_stream::iter([Ok(this.rep(name, 1))]);
                return Ok(Response::new(
                    Box::pin(first.chain(tokio_stream::pending())) as RepStream,
                ));
            }
            let items: Vec<_> = (0..n)
                .map(|i| Ok(this.rep(format!("{name}-{i}"), i)))
                .collect();
            Ok(Response::new(
                Box::pin(tokio_stream::iter(items)) as RepStream
            ))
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

impl Service<http::Request<tonic::body::Body>> for EchoServer {
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = Fut<Result<Self::Response, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<tonic::body::Body>) -> Self::Future {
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
                "ServerStream" | "Stall" => g.server_streaming(h, req).await,
                "ClientStream" => g.client_streaming(h, req).await,
                "Bidi" => g.streaming(h, req).await,
                _ => Status::unimplemented("no such method").into_http(),
            })
        })
    }
}

struct Fixture {
    addr: String,
    schema: Schema,
    _dir: tempfile::TempDir,
}

async fn start(reflection: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("echo.proto");
    std::fs::write(&path, PROTO).unwrap();
    let schema = Schema::from_proto_files(std::slice::from_ref(&path), &[]).unwrap();

    let mut compiler = protox::Compiler::new([dir.path()]).unwrap();
    compiler.include_imports(true).include_source_info(true);
    compiler.open_file("echo.proto").unwrap();
    let fds = compiler.encode_file_descriptor_set();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let svc = EchoServer {
        pool: schema.pool().clone(),
    };
    let router = tonic::transport::Server::builder().add_service(svc);
    let b = || {
        tonic_reflection::server::Builder::configure().register_encoded_file_descriptor_set(&fds)
    };
    let incoming = TcpListenerStream::new(listener);
    match reflection {
        "v1" => {
            let r = b().build_v1().unwrap();
            tokio::spawn(router.add_service(r).serve_with_incoming(incoming));
        }
        "v1alpha" => {
            let r = b().build_v1alpha().unwrap();
            tokio::spawn(router.add_service(r).serve_with_incoming(incoming));
        }
        _ => {
            tokio::spawn(router.serve_with_incoming(incoming));
        }
    }
    Fixture {
        addr: format!("http://{addr}"),
        schema,
        _dir: dir,
    }
}

async fn chan(f: &Fixture) -> tonic::transport::Channel {
    connect(&f.addr, &ConnectOptions::default()).await.unwrap()
}

#[tokio::test]
async fn unary_with_metadata() {
    let f = start("").await;
    let ch = chan(&f).await;
    let m = f.schema.find_method("test.Echo/Unary").unwrap();
    let opts = CallOptions {
        metadata: vec![("x-token".into(), "abc".into())],
        ..Default::default()
    };
    let out = call(
        &ch,
        &f.schema,
        &m,
        vec![json!({"name": "bob", "n": 3})],
        &opts,
    )
    .await
    .unwrap();
    assert!(out.status.is_ok());
    assert_eq!(out.messages[0]["msg"], "hello bob");
    assert_eq!(out.messages[0]["n"], 3);
    assert!(out.headers.iter().any(|(k, v)| k == "x-echo" && v == "abc"));
}

#[tokio::test]
async fn server_streaming() {
    let f = start("").await;
    let ch = chan(&f).await;
    let m = f.schema.find_method("test.Echo.ServerStream").unwrap();
    let mut seen = 0;
    let out = rigel_grpc::call_with(
        &ch,
        &f.schema,
        &m,
        vec![json!({"name": "s", "n": 3})],
        &CallOptions::default(),
        |_| seen += 1,
    )
    .await
    .unwrap();
    assert_eq!(seen, 3);
    let msgs: Vec<_> = out
        .messages
        .iter()
        .map(|m| m["msg"].as_str().unwrap())
        .collect();
    assert_eq!(msgs, ["s-0", "s-1", "s-2"]);
    assert!(out.status.is_ok());
}

#[tokio::test]
async fn client_streaming() {
    let f = start("").await;
    let ch = chan(&f).await;
    let m = f.schema.find_method("test.Echo/ClientStream").unwrap();
    let reqs = vec![json!({"n": 1}), json!({"n": 2}), json!({"n": 4})];
    let out = call(&ch, &f.schema, &m, reqs, &CallOptions::default())
        .await
        .unwrap();
    assert_eq!(out.messages.len(), 1);
    assert_eq!(out.messages[0]["msg"], "got 3");
    assert_eq!(out.messages[0]["n"], 7);
}

#[tokio::test]
async fn bidi_streaming() {
    let f = start("").await;
    let ch = chan(&f).await;
    let m = f.schema.find_method("test.Echo/Bidi").unwrap();
    let reqs = vec![json!({"name": "a", "n": 1}), json!({"name": "b", "n": 5})];
    let out = call(&ch, &f.schema, &m, reqs, &CallOptions::default())
        .await
        .unwrap();
    assert_eq!(out.messages[0]["msg"], "echo a");
    assert_eq!(out.messages[1]["msg"], "echo b");
    assert_eq!(out.messages[1]["n"], 10);
}

#[tokio::test]
async fn error_status_with_details() {
    let f = start("").await;
    let ch = chan(&f).await;
    let m = f.schema.find_method("test.Echo/Fail").unwrap();
    let out = call(
        &ch,
        &f.schema,
        &m,
        vec![json!({"name": "x"})],
        &CallOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(out.status.code, Code::NotFound as i32);
    assert_eq!(out.status.code_name, "NOT_FOUND");
    assert_eq!(out.status.message, "nope");
    assert!(out.messages.is_empty());
    assert_eq!(out.status.details.len(), 1);
    assert_eq!(
        out.status.details[0].type_url,
        "type.googleapis.com/test.Req"
    );
    assert_eq!(out.status.details[0].value["name"], "x");
}

#[tokio::test]
async fn unary_arity_and_bad_json_are_errors() {
    let f = start("").await;
    let ch = chan(&f).await;
    let m = f.schema.find_method("test.Echo/Unary").unwrap();
    let o = CallOptions::default();
    assert!(call(&ch, &f.schema, &m, vec![], &o).await.is_err());
    assert!(
        call(&ch, &f.schema, &m, vec![json!({"nope": 1})], &o)
            .await
            .is_err()
    );
}

async fn check_reflection(version: &str) {
    let f = start(version).await;
    let ch = chan(&f).await;
    let schema = Schema::from_reflection(&ch).await.unwrap();
    let svcs = schema.services();
    let echo = svcs.iter().find(|s| s.name == "test.Echo").unwrap();
    assert_eq!(echo.methods.len(), 6);
    let bidi = echo.methods.iter().find(|m| m.name == "Bidi").unwrap();
    assert!(bidi.client_streaming && bidi.server_streaming);
    // Call using the reflected schema.
    let m = schema.find_method("test.Echo/Unary").unwrap();
    let out = call(
        &ch,
        &schema,
        &m,
        vec![json!({"name": "r"})],
        &CallOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(out.messages[0]["msg"], "hello r");
    // Imported well-known type was resolved through reflection.
    assert!(schema.message("google.protobuf.Timestamp").is_some());
}

#[tokio::test]
async fn reflection_v1() {
    check_reflection("v1").await;
}

#[tokio::test]
async fn reflection_v1alpha() {
    check_reflection("v1alpha").await;
}

#[tokio::test]
async fn reflection_absent_is_schema_error() {
    let f = start("").await;
    let ch = chan(&f).await;
    assert!(Schema::from_reflection(&ch).await.is_err());
}

#[tokio::test]
async fn describe_and_example() {
    let f = start("").await;
    let d = f.schema.describe("test.Echo").unwrap();
    assert!(d.contains("rpc Bidi(stream test.Req) returns (stream test.Rep);"));
    let d = f.schema.describe("test.Req").unwrap();
    assert!(d.contains("string name = 1;"));
    assert!(f.schema.describe("test.Nope").is_err());

    let ex = example_json(&f.schema.message("test.Rep").unwrap());
    assert_eq!(ex["msg"], "");
    assert_eq!(ex["tags"], json!([""]));
    assert_eq!(ex["counts"], json!({"key": "0"}));
    assert_eq!(ex["at"], "1970-01-01T00:00:00Z");
    // Only the first oneof member is shown.
    assert!(ex.get("a").is_some() && ex.get("b").is_none());
    // Recursion terminates.
    assert!(ex["child"]["child"]["child"].is_null() || ex["child"]["child"].is_object());
    // The example is a valid request body.
    let rep = f.schema.message("test.Rep").unwrap();
    DynamicMessage::deserialize(rep, ex).unwrap();
}

#[tokio::test]
async fn bad_method_specs() {
    let f = start("").await;
    assert!(f.schema.find_method("Echo").is_err());
    assert!(f.schema.find_method("test.Echo/Nope").is_err());
    assert!(f.schema.find_method("test.Missing/Unary").is_err());
}

#[test]
fn proto_compile_error_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bad.proto");
    std::fs::write(&p, "syntax = \"proto3\"; message {").unwrap();
    assert!(Schema::from_proto_files(&[p], &[]).is_err());
}

#[tokio::test]
async fn connect_failure_is_error() {
    let r = connect("http://127.0.0.1:1", &ConnectOptions::default()).await;
    assert!(r.is_err());
    let _ = Value::Null;
    let _ = <DynamicMessage as ReflectMessage>::descriptor;
}

#[tokio::test]
async fn stalled_stream_hits_call_deadline() {
    let f = start("none").await;
    let ch = chan(&f).await;
    let m = f.schema.find_method("test.Echo/Stall").unwrap();
    let opts = CallOptions {
        timeout: Some(std::time::Duration::from_millis(500)),
        ..Default::default()
    };
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        call(&ch, &f.schema, &m, vec![json!({"name": "a"})], &opts),
    )
    .await
    .expect("call ignored its deadline")
    .unwrap();
    assert_eq!(out.status.code_name, "DEADLINE_EXCEEDED");
    assert_eq!(out.messages.len(), 1, "partial results are kept");
}
