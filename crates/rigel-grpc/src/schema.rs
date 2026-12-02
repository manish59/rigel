use std::path::{Path, PathBuf};

use prost_reflect::{Cardinality, DescriptorPool, Kind, MessageDescriptor, MethodDescriptor};
use serde::Serialize;
use tonic::transport::Channel;

use crate::GrpcError;

/// A set of protobuf descriptors (services and messages).
#[derive(Clone)]
pub struct Schema {
    pool: DescriptorPool,
}

/// A service and its methods.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ServiceInfo {
    /// Fully-qualified service name.
    pub name: String,
    /// Methods in declaration order.
    pub methods: Vec<MethodInfo>,
}

/// One RPC method.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MethodInfo {
    /// Short method name.
    pub name: String,
    /// `package.Service/Method`.
    pub full_name: String,
    /// Fully-qualified request type.
    pub input: String,
    /// Fully-qualified response type.
    pub output: String,
    /// Client sends a stream.
    pub client_streaming: bool,
    /// Server sends a stream.
    pub server_streaming: bool,
}

impl Schema {
    /// Wrap an existing descriptor pool.
    pub fn from_pool(pool: DescriptorPool) -> Self {
        Self { pool }
    }

    /// The underlying descriptor pool.
    pub fn pool(&self) -> &DescriptorPool {
        &self.pool
    }

    /// Compile `.proto` files (blocking file I/O; call from `spawn_blocking` in async code).
    ///
    /// `includes` are import search paths; the parent directory of each file is
    /// added automatically when the file is not under any include.
    pub fn from_proto_files(files: &[PathBuf], includes: &[PathBuf]) -> Result<Self, GrpcError> {
        if files.is_empty() {
            return Err(GrpcError::Schema("no .proto files given".into()));
        }
        let mut inc: Vec<PathBuf> = includes.to_vec();
        let mut names: Vec<PathBuf> = Vec::new();
        for f in files {
            let rel = includes.iter().find_map(|i| f.strip_prefix(i).ok());
            match rel {
                Some(r) => names.push(r.to_path_buf()),
                None => {
                    let parent = f
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                    if !inc.iter().any(|i| i == parent) {
                        inc.push(parent.to_path_buf());
                    }
                    let name = f
                        .file_name()
                        .ok_or_else(|| GrpcError::Schema(format!("bad path {}", f.display())))?;
                    names.push(PathBuf::from(name));
                }
            }
        }
        let mut compiler =
            protox::Compiler::new(&inc).map_err(|e| GrpcError::Schema(e.to_string()))?;
        compiler.include_imports(true).include_source_info(false);
        compiler
            .open_files(&names)
            .map_err(|e| GrpcError::Schema(e.to_string()))?;
        Ok(Self {
            pool: compiler.descriptor_pool(),
        })
    }

    /// Like [`Schema::from_reflection`] with an explicit overall deadline.
    pub async fn from_reflection_with_timeout(
        channel: &Channel,
        timeout: std::time::Duration,
    ) -> Result<Self, GrpcError> {
        Ok(Self::from_pool(
            crate::reflection::pool_from_reflection(channel, timeout).await?,
        ))
    }

    /// Load the schema from the server's reflection service (v1, then v1alpha).
    pub async fn from_reflection(channel: &Channel) -> Result<Self, GrpcError> {
        Ok(Self {
            pool: crate::reflection::pool_from_reflection(
                channel,
                crate::reflection::DEFAULT_TIMEOUT,
            )
            .await?,
        })
    }

    /// All services with their methods.
    pub fn services(&self) -> Vec<ServiceInfo> {
        self.pool
            .services()
            .map(|s| ServiceInfo {
                name: s.full_name().to_string(),
                methods: s.methods().map(|m| method_info(&m)).collect(),
            })
            .collect()
    }

    /// Resolve `pkg.Service/Method` (or `pkg.Service.Method`).
    pub fn find_method(&self, spec: &str) -> Result<MethodDescriptor, GrpcError> {
        let (svc, method) = spec
            .rsplit_once('/')
            .or_else(|| spec.rsplit_once('.'))
            .ok_or_else(|| {
                GrpcError::Input(format!("`{spec}` is not of the form Service/Method"))
            })?;
        let service = self
            .pool
            .get_service_by_name(svc.trim_start_matches('/'))
            .ok_or_else(|| GrpcError::Input(format!("unknown service `{svc}`")))?;
        service
            .methods()
            .find(|m| m.name() == method)
            .ok_or_else(|| GrpcError::Input(format!("unknown method `{method}` in `{svc}`")))
    }

    /// Look up a message type by full name.
    pub fn message(&self, name: &str) -> Option<MessageDescriptor> {
        self.pool.get_message_by_name(name)
    }

    /// Human-readable description of a service, method or message symbol.
    pub fn describe(&self, symbol: &str) -> Result<String, GrpcError> {
        if let Some(s) = self.pool.get_service_by_name(symbol) {
            let mut out = format!("service {} {{\n", s.full_name());
            for m in s.methods() {
                out.push_str(&format!("  {}\n", method_sig(&method_info(&m))));
            }
            out.push('}');
            return Ok(out);
        }
        if let Ok(m) = self.find_method(symbol) {
            return Ok(method_sig(&method_info(&m)));
        }
        if let Some(m) = self.pool.get_message_by_name(symbol) {
            return Ok(describe_message(&m));
        }
        Err(GrpcError::Input(format!("symbol `{symbol}` not found")))
    }
}

fn method_info(m: &MethodDescriptor) -> MethodInfo {
    MethodInfo {
        name: m.name().to_string(),
        full_name: format!("{}/{}", m.parent_service().full_name(), m.name()),
        input: m.input().full_name().to_string(),
        output: m.output().full_name().to_string(),
        client_streaming: m.is_client_streaming(),
        server_streaming: m.is_server_streaming(),
    }
}

fn method_sig(m: &MethodInfo) -> String {
    let s = |b: bool| if b { "stream " } else { "" };
    format!(
        "rpc {}({}{}) returns ({}{});",
        m.name,
        s(m.client_streaming),
        m.input,
        s(m.server_streaming),
        m.output
    )
}

/// Render a message's fields like a `.proto` definition.
pub fn describe_message(m: &MessageDescriptor) -> String {
    let mut out = format!("message {} {{\n", m.full_name());
    for f in m.fields() {
        let ty = match f.kind() {
            Kind::Message(d) if f.is_map() => {
                let kv: Vec<_> = d.fields().map(|x| kind_name(&x.kind())).collect();
                format!("map<{}>", kv.join(", "))
            }
            k => kind_name(&k),
        };
        let label = match f.cardinality() {
            Cardinality::Repeated if !f.is_map() => "repeated ",
            Cardinality::Optional if f.supports_presence() && f.containing_oneof().is_none() => {
                "optional "
            }
            _ => "",
        };
        out.push_str(&format!("  {label}{ty} {} = {};\n", f.name(), f.number()));
    }
    out.push('}');
    out
}

fn kind_name(k: &Kind) -> String {
    match k {
        Kind::Message(d) => d.full_name().to_string(),
        Kind::Enum(d) => d.full_name().to_string(),
        other => format!("{other:?}").to_lowercase(),
    }
}
