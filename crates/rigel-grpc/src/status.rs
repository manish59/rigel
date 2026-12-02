use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage};
use serde::Serialize;
use tonic::Status;

/// `google.rpc.Status` wire shape, to decode `grpc-status-details-bin`.
#[derive(Clone, PartialEq, prost::Message)]
pub(crate) struct RpcStatus {
    #[prost(int32, tag = "1")]
    pub code: i32,
    #[prost(string, tag = "2")]
    pub message: String,
    #[prost(message, repeated, tag = "3")]
    pub details: Vec<prost_types::Any>,
}

/// One entry of a status's `details`.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StatusDetail {
    /// Type URL of the detail message.
    pub type_url: String,
    /// Decoded JSON when the type is known, else the raw bytes as hex.
    pub value: serde_json::Value,
}

/// A gRPC status for display.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StatusInfo {
    /// Numeric code (0 = OK).
    pub code: i32,
    /// Canonical code name, e.g. `NOT_FOUND`.
    pub code_name: String,
    /// Status message.
    pub message: String,
    /// Decoded error details.
    pub details: Vec<StatusDetail>,
}

impl StatusInfo {
    /// Whether this is `OK`.
    pub fn is_ok(&self) -> bool {
        self.code == 0
    }

    pub(crate) fn ok() -> Self {
        Self {
            code: 0,
            code_name: "OK".into(),
            message: String::new(),
            details: Vec::new(),
        }
    }

    pub(crate) fn from_status(s: &Status, pool: &prost_reflect::DescriptorPool) -> Self {
        let code = s.code();
        let mut details = Vec::new();
        if !s.details().is_empty()
            && let Ok(st) = RpcStatus::decode(s.details())
        {
            for any in st.details {
                details.push(decode_detail(any, pool));
            }
        }
        Self {
            code: code as i32,
            code_name: code_name(code),
            message: s.message().to_string(),
            details,
        }
    }
}

fn decode_detail(any: prost_types::Any, pool: &DescriptorPool) -> StatusDetail {
    let name = any.type_url.rsplit('/').next().unwrap_or("");
    let value = pool
        .get_message_by_name(name)
        .and_then(|d| DynamicMessage::decode(d, any.value.as_slice()).ok())
        .and_then(|m| serde_json::to_value(&m).ok())
        .unwrap_or_else(|| {
            let hex: String = any.value.iter().map(|b| format!("{b:02x}")).collect();
            serde_json::Value::String(hex)
        });
    StatusDetail {
        type_url: any.type_url,
        value,
    }
}

fn code_name(c: tonic::Code) -> String {
    use tonic::Code::*;
    match c {
        Ok => "OK",
        Cancelled => "CANCELLED",
        Unknown => "UNKNOWN",
        InvalidArgument => "INVALID_ARGUMENT",
        DeadlineExceeded => "DEADLINE_EXCEEDED",
        NotFound => "NOT_FOUND",
        AlreadyExists => "ALREADY_EXISTS",
        PermissionDenied => "PERMISSION_DENIED",
        ResourceExhausted => "RESOURCE_EXHAUSTED",
        FailedPrecondition => "FAILED_PRECONDITION",
        Aborted => "ABORTED",
        OutOfRange => "OUT_OF_RANGE",
        Unimplemented => "UNIMPLEMENTED",
        Internal => "INTERNAL",
        Unavailable => "UNAVAILABLE",
        DataLoss => "DATA_LOSS",
        Unauthenticated => "UNAUTHENTICATED",
    }
    .to_string()
}
