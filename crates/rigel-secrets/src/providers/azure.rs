//! Azure Key Vault secrets (`GET /secrets/{name}?api-version=7.4`).
//!
//! `azure-kv://<vault>/<secret>[/<version>][#json_key]`; `<vault>` is the vault name
//! (`https://<vault>.vault.azure.net`) or a full host name. Authentication is the
//! client-credentials OAuth2 flow (`AZURE_TENANT_ID`, `AZURE_CLIENT_ID`,
//! `AZURE_CLIENT_SECRET`) or a ready token in `AZURE_ACCESS_TOKEN`.

use super::{Ctx, TokenSlot, http_err, json_body, net_err};
use crate::reference::{RefError, Reference, extract_key};

const P: &str = "Azure Key Vault";
const API_VERSION: &str = "7.4";

/// Azure settings. `Debug` hides the client secret and token.
#[derive(Clone, Default)]
pub struct AzureConfig {
    /// Tenant id.
    pub tenant_id: Option<String>,
    /// App registration client id.
    pub client_id: Option<String>,
    /// Client secret.
    pub client_secret: Option<String>,
    /// A ready bearer token (skips the token exchange).
    pub access_token: Option<String>,
    /// Authority override (default `https://login.microsoftonline.com`).
    pub authority: Option<String>,
    /// Key Vault base URL override for emulators; replaces `https://<vault>.vault.azure.net`.
    pub vault_endpoint: Option<String>,
}

impl std::fmt::Debug for AzureConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AzureConfig")
            .field("tenant_id", &self.tenant_id)
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map(|_| "***"))
            .field("access_token", &self.access_token.as_ref().map(|_| "***"))
            .field("authority", &self.authority)
            .field("vault_endpoint", &self.vault_endpoint)
            .finish()
    }
}

impl AzureConfig {
    /// `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `AZURE_ACCESS_TOKEN`,
    /// `AZURE_AUTHORITY_HOST`.
    pub fn from_env() -> Self {
        let e = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Self {
            tenant_id: e("AZURE_TENANT_ID"),
            client_id: e("AZURE_CLIENT_ID"),
            client_secret: e("AZURE_CLIENT_SECRET"),
            access_token: e("AZURE_ACCESS_TOKEN"),
            authority: e("AZURE_AUTHORITY_HOST"),
            vault_endpoint: None,
        }
    }
}

/// Azure client; caches the exchanged token for the run.
#[derive(Default)]
pub(crate) struct Azure {
    token: TokenSlot,
}

impl Azure {
    pub async fn fetch(
        &self,
        cfg: &AzureConfig,
        cx: &Ctx<'_>,
        r: &Reference,
    ) -> Result<String, RefError> {
        let mut parts = r.body.splitn(3, '/');
        let (vault, name, version) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
            parts.next(),
        );
        if vault.is_empty() || name.is_empty() {
            return Err(RefError::new(
                "Azure reference must be azure-kv://<vault>/<secret>[/<version>]",
            ));
        }
        let base = match &cfg.vault_endpoint {
            Some(e) => e.trim_end_matches('/').to_owned(),
            None if vault.contains('.') => format!("https://{vault}"),
            None => format!("https://{vault}.vault.azure.net"),
        };
        let mut url = format!("{base}/secrets/{name}");
        if let Some(v) = version.filter(|v| !v.is_empty()) {
            url.push('/');
            url.push_str(v);
        }
        url.push_str(&format!("?api-version={API_VERSION}"));
        let token = self.token(cfg, cx).await?;
        let resp = cx
            .http
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| net_err(P, "get secret", &e))?;
        let status = resp.status().as_u16();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| net_err(P, "get secret", &e))?;
        let v = json_body(P, "get secret", &bytes).unwrap_or_default();
        if status != 200 {
            return Err(http_err(
                P,
                "get secret",
                status,
                v["error"]["code"].as_str(),
            ));
        }
        let raw = v["value"]
            .as_str()
            .ok_or_else(|| RefError::new("Azure Key Vault: response has no value"))?
            .to_owned();
        extract_key(raw, r.key.as_deref())
    }

    async fn token(&self, cfg: &AzureConfig, cx: &Ctx<'_>) -> Result<String, RefError> {
        if let Some(t) = &cfg.access_token {
            return Ok(t.clone());
        }
        let now = cx.now_secs();
        if let Some(t) = self.token.get(now) {
            return Ok(t);
        }
        let (Some(tenant), Some(id), Some(secret)) =
            (&cfg.tenant_id, &cfg.client_id, &cfg.client_secret)
        else {
            return Err(RefError::new(
                "Azure credentials not set (AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET)",
            ));
        };
        let authority = cfg
            .authority
            .as_deref()
            .unwrap_or("https://login.microsoftonline.com")
            .trim_end_matches('/');
        let resp = super::post_form(
            cx.http,
            &format!("{authority}/{tenant}/oauth2/v2.0/token"),
            &[
                ("grant_type", "client_credentials"),
                ("client_id", id.as_str()),
                ("client_secret", secret.as_str()),
                ("scope", "https://vault.azure.net/.default"),
            ],
        )
        .send()
        .await
        .map_err(|e| net_err(P, "token request", &e))?;
        let status = resp.status().as_u16();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| net_err(P, "token request", &e))?;
        let v = json_body(P, "token request", &bytes).unwrap_or_default();
        if status != 200 {
            return Err(http_err(P, "token request", status, v["error"].as_str()));
        }
        let token = v["access_token"]
            .as_str()
            .ok_or_else(|| RefError::new("Azure token response has no access_token"))?
            .to_owned();
        let ttl = v["expires_in"].as_u64().unwrap_or(300);
        self.token.put(token.clone(), now + ttl);
        Ok(token)
    }
}
