//! gRPC view-model: the connection form, the method list, request parsing and
//! status rendering. Pure logic, unit tested.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rigel_grpc::{MethodInfo, Schema, StatusInfo, example_json};
use serde_json::Value;

use crate::panels::protocols::model::{parse_num, parse_pairs};

/// How the channel is secured.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Security {
    /// Plaintext HTTP/2 (h2c).
    #[default]
    Plaintext,
    /// TLS with the system roots (or the CA below).
    Tls,
    /// TLS without certificate verification (insecure).
    TlsInsecure,
}

/// Where the schema comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SchemaSource {
    /// Server reflection.
    #[default]
    Reflection,
    /// `.proto` files.
    Proto,
}

/// A snapshot of the connection form.
#[derive(Clone, Debug, Default)]
pub struct Form {
    /// `host:port` or a URL.
    pub addr: String,
    /// Channel security.
    pub security: Security,
    /// PEM CA file.
    pub ca: String,
    /// PEM client certificate.
    pub cert: String,
    /// PEM client key.
    pub key: String,
    /// TLS server name override.
    pub domain: String,
    /// Schema source.
    pub source: SchemaSource,
    /// `.proto` files, one per line.
    pub protos: String,
    /// Import directories, one per line.
    pub includes: String,
    /// `name: value` metadata lines.
    pub metadata: String,
    /// Deadline in seconds (empty for none).
    pub timeout: String,
}

/// Validated connection settings.
#[derive(Clone, Debug)]
pub struct Plan {
    /// Address as typed.
    pub addr: String,
    /// Plaintext h2c.
    pub plaintext: bool,
    /// Skip certificate verification.
    pub insecure: bool,
    /// CA file.
    pub ca: Option<PathBuf>,
    /// Client certificate file.
    pub cert: Option<PathBuf>,
    /// Client key file.
    pub key: Option<PathBuf>,
    /// Server name override.
    pub domain: Option<String>,
    /// `.proto` files (reflection when empty).
    pub protos: Vec<PathBuf>,
    /// Import directories.
    pub includes: Vec<PathBuf>,
}

impl Plan {
    /// Resolve relative file paths against the collection `root` (as `rigel run` does).
    /// Untrusted, every file must stay inside the collection, so a shared item cannot
    /// read files from elsewhere on disk.
    pub fn anchor(&mut self, root: Option<&Path>, trusted: bool) -> Result<(), String> {
        let files = self
            .protos
            .iter_mut()
            .chain(self.includes.iter_mut())
            .chain(self.ca.iter_mut())
            .chain(self.cert.iter_mut())
            .chain(self.key.iter_mut());
        for f in files {
            if let Some(r) = root
                && f.is_relative()
            {
                *f = r.join(&*f);
            }
            if !trusted && !root.is_some_and(|r| rigel_model::portable::is_within(f, r)) {
                return Err(format!(
                    "{} is outside the collection; the workspace is not trusted, so only \
                     files inside it are read",
                    f.display()
                ));
            }
        }
        Ok(())
    }
}

fn paths(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn opt(s: &str) -> Option<PathBuf> {
    let s = s.trim();
    (!s.is_empty()).then(|| PathBuf::from(s))
}

impl Form {
    /// Validate the form into connection settings.
    pub fn plan(&self) -> Result<Plan, String> {
        let addr = self.addr.trim();
        if addr.is_empty() {
            return Err("Enter a server address, e.g. localhost:50051".into());
        }
        let protos = if self.source == SchemaSource::Proto {
            let p = paths(&self.protos);
            if p.is_empty() {
                return Err("Add at least one .proto file".into());
            }
            p
        } else {
            Vec::new()
        };
        if opt(&self.cert).is_some() != opt(&self.key).is_some() {
            return Err("mTLS needs both a client certificate and a key".into());
        }
        Ok(Plan {
            addr: addr.to_owned(),
            plaintext: self.security == Security::Plaintext,
            insecure: self.security == Security::TlsInsecure,
            ca: opt(&self.ca),
            cert: opt(&self.cert),
            key: opt(&self.key),
            domain: Some(self.domain.trim().to_owned()).filter(|d| !d.is_empty()),
            protos,
            includes: paths(&self.includes),
        })
    }

    /// Request metadata pairs.
    pub fn metadata(&self) -> Result<Vec<(String, String)>, String> {
        parse_pairs(&self.metadata)
    }

    /// The call deadline.
    pub fn timeout(&self) -> Result<Option<Duration>, String> {
        let t = self.timeout.trim();
        if t.is_empty() {
            return Ok(None);
        }
        let secs: f64 = parse_num(t, "Timeout")?;
        if !(secs.is_finite() && secs > 0.0 && secs <= 3600.0) {
            return Err("Timeout must be between 0 and 3600 seconds".into());
        }
        Ok(Some(Duration::from_secs_f64(secs)))
    }

    /// Secret values (metadata such as tokens) to mask in the log.
    pub fn secrets(&self) -> Vec<String> {
        let mut out =
            crate::panels::protocols::model::header_secrets(&self.metadata().unwrap_or_default());
        out.retain(|s| s.len() >= 4);
        out
    }
}

/// One method in the picker.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// `package.Service`.
    pub service: String,
    /// Method name.
    pub name: String,
    /// `package.Service/Method`.
    pub spec: String,
    /// Request message type.
    pub input: String,
    /// Response message type.
    pub output: String,
    /// Client sends a stream.
    pub client_streaming: bool,
    /// Server sends a stream.
    pub server_streaming: bool,
}

impl Item {
    /// Call shape name.
    pub fn shape(&self) -> &'static str {
        match (self.client_streaming, self.server_streaming) {
            (false, false) => "unary",
            (false, true) => "server stream",
            (true, false) => "client stream",
            (true, true) => "bidi stream",
        }
    }
}

fn item(service: &str, m: &MethodInfo) -> Item {
    Item {
        service: service.to_owned(),
        name: m.name.clone(),
        spec: format!("{service}/{}", m.name),
        input: m.input.clone(),
        output: m.output.clone(),
        client_streaming: m.client_streaming,
        server_streaming: m.server_streaming,
    }
}

/// Every method of the schema (internal reflection services hidden).
pub fn items(schema: &Schema) -> Vec<Item> {
    schema
        .services()
        .iter()
        .filter(|s| !s.name.starts_with("grpc.reflection."))
        .flat_map(|s| s.methods.iter().map(|m| item(&s.name, m)))
        .collect()
}

/// A pretty example request for `method` (`{}` when the type is unknown).
pub fn request_stub(schema: &Schema, method: &Item) -> String {
    let v = schema
        .message(&method.input)
        .map(|d| example_json(&d))
        .unwrap_or_else(|| Value::Object(Default::default()));
    let one = serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into());
    if method.client_streaming {
        // Streaming calls take several messages: show an array.
        serde_json::to_string_pretty(&Value::Array(vec![v.clone(), v])).unwrap_or(one)
    } else {
        one
    }
}

/// Parse the editor text into request messages. Client-streaming calls take a
/// JSON array or several concatenated JSON values; unary and server-streaming
/// take exactly one value.
pub fn parse_requests(method: &Item, text: &str) -> Result<Vec<Value>, String> {
    let values: Vec<Value> = serde_json::Deserializer::from_str(text)
        .into_iter::<Value>()
        .collect::<Result<_, _>>()
        .map_err(|e| format!("request is not valid JSON: {e}"))?;
    if method.client_streaming {
        let mut out = Vec::new();
        for v in values {
            match v {
                Value::Array(a) => out.extend(a),
                other => out.push(other),
            }
        }
        if out.is_empty() {
            return Err("Add at least one message".into());
        }
        Ok(out)
    } else {
        match <[Value; 1]>::try_from(values) {
            Ok([one]) => Ok(vec![one]),
            Err(v) if v.is_empty() => Err("Write the request message as JSON".into()),
            Err(_) => Err(format!("{} takes exactly one message", method.name)),
        }
    }
}

/// The status as a log body (code, message and decoded details).
pub fn status_text(s: &StatusInfo) -> String {
    let mut t = format!("{} ({})", s.code_name, s.code);
    if !s.message.is_empty() {
        t.push_str(": ");
        t.push_str(&s.message);
    }
    for d in &s.details {
        t.push_str(&format!("\n{} {}", d.type_url, d.value));
    }
    t
}

/// Metadata pairs as a log body.
pub fn pairs_text(p: &[(String, String)]) -> String {
    p.iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_plans_read_files_only_inside_the_collection() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("col");
        std::fs::create_dir_all(root.join("protos")).unwrap();
        std::fs::write(root.join("protos/a.proto"), "").unwrap();
        std::fs::write(dir.path().join("secret.pem"), "").unwrap();
        let plan = |protos: &str, ca: &str| {
            Form {
                addr: "x:1".into(),
                source: SchemaSource::Proto,
                protos: protos.into(),
                ca: ca.into(),
                ..Form::default()
            }
            .plan()
            .unwrap()
        };

        // Relative paths resolve against the collection.
        let mut p = plan("protos/a.proto", "");
        p.anchor(Some(&root), false).unwrap();
        assert_eq!(p.protos, [root.join("protos/a.proto")]);

        for (protos, ca) in [
            ("../secret.pem", ""),
            (dir.path().join("secret.pem").to_str().unwrap(), ""),
            ("protos/a.proto", "../secret.pem"),
        ] {
            let mut p = plan(protos, ca);
            assert!(p.anchor(Some(&root), false).is_err(), "{protos} {ca}");
            // Trusted, the same files are read.
            assert!(plan(protos, ca).anchor(Some(&root), true).is_ok());
        }
        // No collection and untrusted: nothing to read from.
        assert!(plan("protos/a.proto", "").anchor(None, false).is_err());
    }

    const PROTO: &str = r#"syntax="proto3"; package t;
        message Req { string name = 1; int32 n = 2; }
        message Rep { string msg = 1; }
        service S { rpc U(Req) returns (Rep); rpc C(stream Req) returns (Rep); rpc B(stream Req) returns (stream Rep); }"#;

    fn schema() -> Schema {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.proto");
        std::fs::write(&p, PROTO).unwrap();
        Schema::from_proto_files(&[p], &[]).unwrap()
    }

    #[test]
    fn plan_validates_the_form() {
        assert!(Form::default().plan().is_err());
        let mut f = Form {
            addr: " localhost:1 ".into(),
            ..Form::default()
        };
        let p = f.plan().unwrap();
        assert_eq!(p.addr, "localhost:1");
        assert!(p.plaintext && !p.insecure);
        f.source = SchemaSource::Proto;
        assert!(f.plan().is_err());
        f.protos = "a.proto\n\n b.proto ".into();
        assert_eq!(f.plan().unwrap().protos.len(), 2);
        f.security = Security::TlsInsecure;
        let p = f.plan().unwrap();
        assert!(p.insecure && !p.plaintext);
        f.cert = "c.pem".into();
        assert!(f.plan().is_err(), "a cert without a key is rejected");
    }

    #[test]
    fn metadata_timeout_and_secrets() {
        let f = Form {
            metadata: "x-trace: 1\nauthorization: Bearer tok-1234".into(),
            timeout: "2.5".into(),
            ..Form::default()
        };
        assert_eq!(f.metadata().unwrap().len(), 2);
        assert_eq!(f.timeout().unwrap(), Some(Duration::from_millis(2500)));
        assert!(f.secrets().contains(&"tok-1234".to_owned()));
        let bad = Form {
            timeout: "-1".into(),
            ..Form::default()
        };
        assert!(bad.timeout().is_err());
        assert_eq!(Form::default().timeout().unwrap(), None);
    }

    #[test]
    fn methods_stubs_and_shapes() {
        let s = schema();
        let it = items(&s);
        assert_eq!(it.len(), 3);
        assert_eq!(it[0].spec, "t.S/U");
        assert_eq!(it[0].shape(), "unary");
        assert_eq!(it[1].shape(), "client stream");
        assert_eq!(it[2].shape(), "bidi stream");
        let stub = request_stub(&s, &it[0]);
        let v: Value = serde_json::from_str(&stub).unwrap();
        assert!(v.get("name").is_some() && v.get("n").is_some());
        let v: Value = serde_json::from_str(&request_stub(&s, &it[1])).unwrap();
        assert_eq!(v.as_array().unwrap().len(), 2);
    }

    #[test]
    fn requests_parse_per_call_shape() {
        let s = schema();
        let it = items(&s);
        assert_eq!(parse_requests(&it[0], "{\"n\":1}").unwrap().len(), 1);
        assert!(parse_requests(&it[0], "").is_err());
        assert!(parse_requests(&it[0], "{} {}").is_err());
        assert!(parse_requests(&it[0], "{bad").is_err());
        assert_eq!(
            parse_requests(&it[1], "[{\"n\":1},{\"n\":2}]")
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            parse_requests(&it[2], "{\"n\":1}\n{\"n\":2}")
                .unwrap()
                .len(),
            2
        );
        assert!(parse_requests(&it[1], "[]").is_err());
    }

    #[test]
    fn status_text_names_the_code() {
        let st = StatusInfo {
            code: 5,
            code_name: "NOT_FOUND".into(),
            message: "nope".into(),
            details: vec![],
        };
        assert_eq!(status_text(&st), "NOT_FOUND (5): nope");
    }
}
