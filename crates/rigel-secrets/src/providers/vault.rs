//! HashiCorp Vault (KV v1 and v2) over the HTTP API.
//!
//! `vault://<api path>[?namespace=ns]#<field>`: the path is the API path after `/v1/`, so
//! KV v2 is written `vault://secret/data/app#password` and KV v1 `vault://kv/app#password`.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::{Ctx, TokenSlot, http_err, json_body, net_err};
use crate::reference::{RefError, Reference, extract_key};

const P: &str = "Vault";
const K8S_JWT: &str = "/var/run/secrets/kubernetes.io/serviceaccount/token";

/// How to log in when no static token is available.
#[derive(Clone, PartialEq, Eq)]
pub enum VaultLogin {
    /// AppRole (`auth/<mount>/login`, default mount `approle`).
    AppRole {
        /// Role id.
        role_id: String,
        /// Secret id.
        secret_id: String,
        /// Auth mount path.
        mount: String,
    },
    /// Kubernetes service-account auth (default mount `kubernetes`).
    Kubernetes {
        /// Vault role.
        role: String,
        /// File holding the service-account JWT.
        jwt_path: PathBuf,
        /// Auth mount path.
        mount: String,
    },
}

/// Vault connection settings. `Debug` hides the token and AppRole secret.
#[derive(Clone, Default)]
pub struct VaultConfig {
    /// Server address, e.g. `https://vault.example.com:8200` (also the endpoint override).
    pub addr: Option<String>,
    /// Static token.
    pub token: Option<String>,
    /// Token file (the `vault login` helper writes `~/.vault-token`).
    pub token_file: Option<PathBuf>,
    /// Default namespace (`X-Vault-Namespace`).
    pub namespace: Option<String>,
    /// PEM file with a custom CA certificate (read when the resolver is built).
    pub ca_cert: Option<PathBuf>,
    /// Login method used when there is no token.
    pub login: Option<VaultLogin>,
}

impl std::fmt::Debug for VaultConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultConfig")
            .field("addr", &self.addr)
            .field("token", &self.token.as_ref().map(|_| "***"))
            .field("token_file", &self.token_file)
            .field("namespace", &self.namespace)
            .field("ca_cert", &self.ca_cert)
            .field("login", &self.login.as_ref().map(|_| "***"))
            .finish()
    }
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

impl VaultConfig {
    /// `VAULT_ADDR`, `VAULT_TOKEN`, `~/.vault-token`, `VAULT_NAMESPACE`, `VAULT_CACERT`,
    /// AppRole (`VAULT_ROLE_ID` + `VAULT_SECRET_ID`, `VAULT_APPROLE_MOUNT`) and Kubernetes
    /// (`VAULT_K8S_ROLE`, `VAULT_K8S_JWT_PATH`, `VAULT_K8S_MOUNT`).
    pub fn from_env() -> Self {
        let login = match (
            env("VAULT_ROLE_ID"),
            env("VAULT_SECRET_ID"),
            env("VAULT_K8S_ROLE"),
        ) {
            (Some(role_id), Some(secret_id), _) => Some(VaultLogin::AppRole {
                role_id,
                secret_id,
                mount: env("VAULT_APPROLE_MOUNT").unwrap_or_else(|| "approle".into()),
            }),
            (_, _, Some(role)) => Some(VaultLogin::Kubernetes {
                role,
                jwt_path: env("VAULT_K8S_JWT_PATH").map_or_else(|| K8S_JWT.into(), PathBuf::from),
                mount: env("VAULT_K8S_MOUNT").unwrap_or_else(|| "kubernetes".into()),
            }),
            _ => None,
        };
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        Self {
            addr: env("VAULT_ADDR"),
            token: env("VAULT_TOKEN"),
            token_file: home.map(|h| PathBuf::from(h).join(".vault-token")),
            namespace: env("VAULT_NAMESPACE"),
            ca_cert: env("VAULT_CACERT").map(PathBuf::from),
            login,
        }
    }
}

/// The Vault client; caches a login token for the run.
#[derive(Default)]
pub(crate) struct Vault {
    login_token: TokenSlot,
}

impl Vault {
    pub async fn fetch(
        &self,
        cfg: &VaultConfig,
        cx: &Ctx<'_>,
        r: &Reference,
    ) -> Result<String, RefError> {
        let addr = cfg
            .addr
            .as_deref()
            .ok_or_else(|| RefError::new("Vault address not set (VAULT_ADDR)"))?
            .trim_end_matches('/');
        let ns = r.option("namespace").or(cfg.namespace.as_deref());
        let token = self.token(cfg, cx, addr, ns).await?;
        let url = format!("{addr}/v1/{}", r.body.trim_start_matches('/'));
        let mut rb = cx.http.get(&url).header("X-Vault-Token", token);
        if let Some(ns) = ns {
            rb = rb.header("X-Vault-Namespace", ns);
        }
        let resp = rb.send().await.map_err(|e| net_err(P, "read", &e))?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(|e| net_err(P, "read", &e))?;
        if status != 200 {
            return Err(http_err(P, "read", status, None));
        }
        let body = json_body(P, "read", &bytes)?;
        let payload =
            payload_of(&body).ok_or_else(|| RefError::new("Vault read: no secret data"))?;
        extract_key(payload.to_string(), r.key.as_deref())
    }

    async fn token(
        &self,
        cfg: &VaultConfig,
        cx: &Ctx<'_>,
        addr: &str,
        ns: Option<&str>,
    ) -> Result<String, RefError> {
        if let Some(t) = &cfg.token {
            return Ok(t.clone());
        }
        if let Some(t) = cfg
            .token_file
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
        {
            return Ok(t);
        }
        if let Some(t) = self.login_token.get(cx.now_secs()) {
            return Ok(t);
        }
        let (mount, body) = match &cfg.login {
            Some(VaultLogin::AppRole {
                role_id,
                secret_id,
                mount,
            }) => (
                mount.clone(),
                json!({"role_id": role_id, "secret_id": secret_id}),
            ),
            Some(VaultLogin::Kubernetes {
                role,
                jwt_path,
                mount,
            }) => {
                let jwt = std::fs::read_to_string(jwt_path).map_err(|_| {
                    RefError::new("Vault Kubernetes login: cannot read service-account token")
                })?;
                (mount.clone(), json!({"role": role, "jwt": jwt.trim()}))
            }
            None => {
                return Err(RefError::new(
                    "no Vault credentials: set VAULT_TOKEN, run `vault login`, or configure AppRole/Kubernetes",
                ));
            }
        };
        let mut rb = cx
            .http
            .post(format!("{addr}/v1/auth/{}/login", mount.trim_matches('/')))
            .header("Content-Type", "application/json")
            .body(body.to_string());
        if let Some(ns) = ns {
            rb = rb.header("X-Vault-Namespace", ns);
        }
        let resp = rb.send().await.map_err(|e| net_err(P, "login", &e))?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(|e| net_err(P, "login", &e))?;
        if status != 200 {
            return Err(http_err(P, "login", status, None));
        }
        let v = json_body(P, "login", &bytes)?;
        let token = v["auth"]["client_token"]
            .as_str()
            .ok_or_else(|| RefError::new("Vault login: response has no client_token"))?
            .to_owned();
        let ttl = v["auth"]["lease_duration"].as_u64().unwrap_or(0);
        self.login_token
            .put(token.clone(), cx.now_secs() + ttl.max(120));
        Ok(token)
    }
}

/// The key/value object of a read response: KV v2 nests it under `data.data` (with
/// `data.metadata`), KV v1 puts it directly under `data`.
fn payload_of(body: &Value) -> Option<&Value> {
    let data = body.get("data")?;
    match (data.get("data"), data.get("metadata")) {
        (Some(inner), Some(meta)) if inner.is_object() && meta.is_object() => Some(inner),
        _ => data.is_object().then_some(data),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kv_v2_and_v1_payloads() {
        let v2 = json!({"data": {"data": {"a": "1"}, "metadata": {"version": 3}}});
        assert_eq!(payload_of(&v2).unwrap()["a"], "1");
        let v1 = json!({"data": {"a": "1"}});
        assert_eq!(payload_of(&v1).unwrap()["a"], "1");
        // A KV v1 secret that happens to have a field called `data`.
        let v1d = json!({"data": {"data": "x", "b": "2"}});
        assert_eq!(payload_of(&v1d).unwrap()["b"], "2");
    }

    #[test]
    fn debug_hides_credentials() {
        let c = VaultConfig {
            token: Some("s.supersecret".into()),
            login: Some(VaultLogin::AppRole {
                role_id: "r".into(),
                secret_id: "sid-secret".into(),
                mount: "approle".into(),
            }),
            ..Default::default()
        };
        let d = format!("{c:?}");
        assert!(
            !d.contains("supersecret") && !d.contains("sid-secret"),
            "{d}"
        );
    }
}
