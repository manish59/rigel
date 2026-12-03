//! Keeps secret values out of audit detail and SIEM payloads.

use serde_json::Value;

const SENSITIVE: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "authorization",
    "api_key",
    "apikey",
    "private_key",
    "credential",
    "access_token",
    "refresh_token",
    "id_token",
    "bearer",
    "cookie",
    "hmac",
    "signature",
];

fn sensitive_key(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    l == "token" || l == "key" || l == "code" || SENSITIVE.iter().any(|s| l.contains(s))
}

/// Redact sensitive keys and any secret-looking string values, recursively.
pub fn detail(v: Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.into_iter()
                .map(|(k, v)| {
                    if sensitive_key(&k) && !v.is_null() && !v.is_boolean() {
                        (k, Value::String("[redacted]".into()))
                    } else {
                        (k, detail(v))
                    }
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.into_iter().map(detail).collect()),
        Value::String(s) => Value::String(rigel_secretscan::redact_text(&s)),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_keys_and_embedded_secrets() {
        let ghp = format!("ghp_{}", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6");
        let v = detail(json!({
            "client_secret": "hunter2-hunter2",
            "issuer": "https://idp.example",
            "note": format!("token is {ghp}"),
            "nested": {"Authorization": "Bearer abc", "token_id": "7"},
            "list": [{"password": "x"}],
            "enabled": true
        }));
        let s = v.to_string();
        assert!(!s.contains("hunter2") && !s.contains(&ghp) && !s.contains("Bearer abc"));
        assert_eq!(v["issuer"], "https://idp.example");
        assert_eq!(v["nested"]["token_id"], "7");
        assert_eq!(v["enabled"], true);
    }
}
