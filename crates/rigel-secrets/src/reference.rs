//! Parsing of external secret references such as `vault://secret/data/app#db_password`.

use serde_json::Value;

/// A reference scheme (the part before `://`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    /// HashiCorp Vault (`vault://<api path>`).
    Vault,
    /// AWS Secrets Manager (`aws-sm://<secret id>`).
    AwsSm,
    /// Azure Key Vault (`azure-kv://<vault>/<secret>[/<version>]`).
    AzureKv,
    /// GCP Secret Manager (`gcp-sm://projects/<p>/secrets/<s>[/versions/<v>]`).
    GcpSm,
    /// OS keychain (`keychain://<service>/<account>`).
    Keychain,
    /// Process environment (`env://<NAME>`).
    Env,
}

impl Scheme {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "vault" => Self::Vault,
            "aws-sm" => Self::AwsSm,
            "azure-kv" => Self::AzureKv,
            "gcp-sm" => Self::GcpSm,
            "keychain" => Self::Keychain,
            "env" => Self::Env,
            _ => return None,
        })
    }

    /// Human name of the provider, e.g. `Vault`.
    pub fn provider(self) -> &'static str {
        match self {
            Self::Vault => "Vault",
            Self::AwsSm => "AWS Secrets Manager",
            Self::AzureKv => "Azure Key Vault",
            Self::GcpSm => "GCP Secret Manager",
            Self::Keychain => "OS keychain",
            Self::Env => "environment",
        }
    }
}

/// A parsed reference: `scheme://body?query#key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// The original text (also the cache key).
    pub raw: String,
    /// Which provider.
    pub scheme: Scheme,
    /// Everything between `://` and the first `?` or `#`.
    pub body: String,
    /// `?k=v` options (`region`, `profile`, `namespace`, ...).
    pub query: Vec<(String, String)>,
    /// `#key`: a JSON field (dotted path) to pick from the secret.
    pub key: Option<String>,
}

/// A failure resolving one reference. The message never contains a secret value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct RefError {
    /// The message (safe to print).
    pub message: String,
}

impl RefError {
    /// Build an error from a message that holds no secret value.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl Reference {
    /// Parse `raw`; errors name the problem, not the value.
    pub fn parse(raw: &str) -> Result<Self, RefError> {
        let raw = raw.trim();
        let (scheme, rest) = raw
            .split_once("://")
            .ok_or_else(|| RefError::new("not a reference (expected scheme://...)"))?;
        let scheme = Scheme::parse(scheme)
            .ok_or_else(|| RefError::new(format!("unknown reference scheme `{scheme}`")))?;
        let (rest, key) = match rest.split_once('#') {
            Some((r, k)) if !k.is_empty() => (r, Some(k.to_owned())),
            Some((r, _)) => (r, None),
            None => (rest, None),
        };
        let (body, query) = match rest.split_once('?') {
            Some((b, q)) => (
                b,
                url::form_urlencoded::parse(q.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect(),
            ),
            None => (rest, Vec::new()),
        };
        if body.is_empty() {
            return Err(RefError::new("reference has no path"));
        }
        Ok(Self {
            raw: raw.to_owned(),
            scheme,
            body: body.to_owned(),
            query,
            key,
        })
    }

    /// A `?name=` option.
    pub fn option(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Pick the `#key` field out of a JSON secret. Without a key the text is returned as is.
///
/// A key is looked up as a literal top-level field first, then as a dotted path.
/// Strings come back unquoted; other JSON values as compact JSON. Errors name the
/// key only, never the contents.
pub fn extract_key(raw: String, key: Option<&str>) -> Result<String, RefError> {
    let Some(key) = key else { return Ok(raw) };
    let json: Value = serde_json::from_str(&raw)
        .map_err(|_| RefError::new(format!("secret is not JSON, cannot select `#{key}`")))?;
    let found = json.get(key).or_else(|| {
        key.split('.').try_fold(&json, |v, part| match v {
            Value::Array(a) => part.parse::<usize>().ok().and_then(|i| a.get(i)),
            other => other.get(part),
        })
    });
    match found {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(Value::Null) | None => {
            Err(RefError::new(format!("field `{key}` not found in secret")))
        }
        Some(other) => Ok(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_parts() {
        let r = Reference::parse("aws-sm://prod/db?region=us-east-1&profile=ci#password").unwrap();
        assert_eq!(r.scheme, Scheme::AwsSm);
        assert_eq!(r.body, "prod/db");
        assert_eq!(r.option("region"), Some("us-east-1"));
        assert_eq!(r.option("profile"), Some("ci"));
        assert_eq!(r.key.as_deref(), Some("password"));
        let r = Reference::parse("vault://secret/data/app#db_password").unwrap();
        assert_eq!(
            (r.body.as_str(), r.key.as_deref()),
            ("secret/data/app", Some("db_password"))
        );
        assert!(Reference::parse("nope://x").is_err());
        assert!(Reference::parse("vault://").is_err());
        assert!(Reference::parse("plain").is_err());
    }

    #[test]
    fn extracts_json_keys() {
        let j = r#"{"password":"p1","n":3,"a":{"b":"deep"},"x.y":"lit"}"#;
        assert_eq!(extract_key(j.into(), Some("password")).unwrap(), "p1");
        assert_eq!(extract_key(j.into(), Some("n")).unwrap(), "3");
        assert_eq!(extract_key(j.into(), Some("a.b")).unwrap(), "deep");
        assert_eq!(extract_key(j.into(), Some("x.y")).unwrap(), "lit");
        assert_eq!(extract_key(j.into(), None).unwrap(), j);
        let e = extract_key(j.into(), Some("missing")).unwrap_err().message;
        assert!(e.contains("missing") && !e.contains("p1"), "{e}");
        let e = extract_key("plain-secret-value".into(), Some("k"))
            .unwrap_err()
            .message;
        assert!(!e.contains("plain-secret-value"), "{e}");
    }
}
