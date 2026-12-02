//! Dynamic gRPC client: schemas from server reflection or `.proto` files,
//! JSON in / JSON out, all four call types, TLS and metadata.

mod call;
mod codec;
mod connect;
mod example;
mod reflection;
mod schema;
mod status;

pub use call::{CallOptions, CallOutput, call, call_with};
pub use codec::DynCodec;
pub use connect::{ConnectOptions, connect, ensure_crypto_provider};
pub use example::example_json;
pub use schema::{MethodInfo, Schema, ServiceInfo, describe_message};
pub use status::{StatusDetail, StatusInfo};

pub use prost_reflect;
pub use tonic;

/// Errors from the gRPC client (transport, schema or input problems; RPC
/// failures are reported as a [`StatusInfo`] in [`CallOutput`]).
#[derive(Debug, thiserror::Error)]
pub enum GrpcError {
    /// Could not connect or configure TLS.
    #[error("connection error: {0}")]
    Connect(String),
    /// Schema loading (reflection or `.proto`) failed.
    #[error("schema error: {0}")]
    Schema(String),
    /// Bad user input (JSON, method name, metadata).
    #[error("invalid input: {0}")]
    Input(String),
    /// Transport failure during a call.
    #[error("transport error: {0}")]
    Transport(String),
}
