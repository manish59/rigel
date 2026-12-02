//! Secret delivery to runners and scrubbing of everything runners send back.
//!
//! Secret values are resolved at claim time, handed to the claiming runner in the claim
//! response only, and never stored on the job row. Whatever the runner uploads (logs,
//! summary, artifacts) is scrubbed against the same values before it is persisted.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use serde_json::Value;
use uuid::Uuid;

use crate::app::Shared;
use crate::crypto;
use crate::error::AppError;

/// Future returned by a [`SecretResolver`].
pub type SecretFuture<'a> =
    Pin<Box<dyn Future<Output = Result<BTreeMap<String, String>, String>> + Send + 'a>>;

/// Resolves secret names of one workspace to values. The secrets lane (S6) replaces the
/// built-in database resolver through [`set_resolver`].
pub trait SecretResolver: Send + Sync {
    /// Values for `names` in `(org, ws)`; an unknown name is an error.
    fn resolve<'a>(&'a self, org: Uuid, ws: Uuid, names: &'a [String]) -> SecretFuture<'a>;
}

static CUSTOM: RwLock<Option<Arc<dyn SecretResolver>>> = RwLock::new(None);

/// Install a process-wide resolver (for example a vault); `None` restores the built-in one.
pub fn set_resolver(r: Option<Arc<dyn SecretResolver>>) {
    if let Ok(mut g) = CUSTOM.write() {
        *g = r;
    }
}

/// AAD binding a stored runner secret to its org, workspace and name.
pub fn aad(org: Uuid, ws: Uuid, name: &str) -> Vec<u8> {
    format!("runner-secret|{org}|{ws}|{name}").into_bytes()
}

/// Resolve `names` for a job, through the installed resolver or the built-in table.
pub async fn resolve(
    st: &Shared,
    org: Uuid,
    ws: Uuid,
    names: &[String],
) -> Result<BTreeMap<String, String>, String> {
    if names.is_empty() {
        return Ok(BTreeMap::new());
    }
    let custom = CUSTOM.read().ok().and_then(|g| g.clone());
    if let Some(r) = custom {
        return r.resolve(org, ws, names).await;
    }
    let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT name, ciphertext FROM runner_secrets
         WHERE org_id = $1 AND workspace_id = $2 AND name = ANY($3)",
    )
    .bind(org)
    .bind(ws)
    .bind(names)
    .fetch_all(&st.db)
    .await
    .map_err(|e| format!("secret store unavailable: {e}"))?;
    let mut out = BTreeMap::new();
    for (name, ct) in rows {
        let v = crypto::decrypt(&st.cfg.secret_key, &aad(org, ws, &name), &ct)
            .map_err(|_: AppError| format!("secret {name} cannot be decrypted"))?;
        out.insert(name, v);
    }
    for n in names {
        if !out.contains_key(n) {
            return Err(format!("secret {n} is not defined for this workspace"));
        }
    }
    Ok(out)
}

/// Replaces secret values (raw and JSON-escaped) with `***`.
pub struct Scrubber {
    needles: Vec<String>,
}

impl Scrubber {
    /// Build from resolved values; longest first so overlapping secrets are fully masked.
    pub fn new<'a>(values: impl IntoIterator<Item = &'a String>) -> Self {
        let mut needles: Vec<String> = Vec::new();
        for v in values.into_iter().filter(|v| !v.is_empty()) {
            needles.push(v.clone());
            if let Ok(j) = serde_json::to_string(v) {
                let inner = j[1..j.len() - 1].to_string();
                if inner != *v {
                    needles.push(inner);
                }
            }
        }
        needles.sort_by_key(|n| std::cmp::Reverse(n.len()));
        needles.dedup();
        Scrubber { needles }
    }

    /// Whether there is nothing to scrub.
    pub fn is_empty(&self) -> bool {
        self.needles.is_empty()
    }

    /// Scrub text.
    pub fn text(&self, s: &str) -> String {
        let mut out = s.to_string();
        for n in &self.needles {
            if out.contains(n.as_str()) {
                out = out.replace(n.as_str(), "***");
            }
        }
        out
    }

    /// Scrub every string (and object key) in a JSON value.
    pub fn json(&self, v: &mut Value) {
        match v {
            Value::String(s) => *s = self.text(s),
            Value::Array(a) => a.iter_mut().for_each(|x| self.json(x)),
            Value::Object(m) => {
                let old = std::mem::take(m);
                for (k, mut x) in old {
                    self.json(&mut x);
                    m.insert(self.text(&k), x);
                }
            }
            _ => {}
        }
    }

    /// Scrub raw bytes (text artifacts); non-UTF-8 content is scrubbed byte-wise.
    pub fn bytes(&self, b: &[u8]) -> Vec<u8> {
        match std::str::from_utf8(b) {
            Ok(s) => self.text(s).into_bytes(),
            Err(_) => {
                let mut out = b.to_vec();
                for n in &self.needles {
                    let n = n.as_bytes();
                    let mut i = 0;
                    while i + n.len() <= out.len() {
                        if &out[i..i + n.len()] == n {
                            out.splice(i..i + n.len(), *b"***");
                            i += 3;
                        } else {
                            i += 1;
                        }
                    }
                }
                out
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_raw_escaped_and_nested() {
        let secret = "pa\"ss-word".to_string();
        let s = Scrubber::new([&secret]);
        assert_eq!(s.text("x pa\"ss-word y"), "x *** y");
        let mut v = serde_json::json!({"a": ["pa\"ss-word"], "pa\"ss-word": 1});
        s.json(&mut v);
        assert_eq!(v, serde_json::json!({"a": ["***"], "***": 1}));
        let doc = serde_json::json!({"k": "pa\"ss-word"}).to_string();
        assert!(
            !String::from_utf8(s.bytes(doc.as_bytes()))
                .unwrap()
                .contains("ss-word")
        );
        assert_eq!(s.bytes(&[0xff, b'a', b'b']), vec![0xff, b'a', b'b']);
    }

    #[test]
    fn empty_secrets_scrub_nothing() {
        let e = String::new();
        let s = Scrubber::new([&e]);
        assert!(s.is_empty());
        assert_eq!(s.text("abc"), "abc");
    }
}
