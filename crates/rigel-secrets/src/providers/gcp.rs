//! GCP Secret Manager (`projects/*/secrets/*/versions/*:access`).
//!
//! `gcp-sm://projects/<p>/secrets/<s>[/versions/<v>][#json_key]` (version defaults to
//! `latest`). Authentication: a service-account key (JWT-bearer exchange, from
//! `GOOGLE_APPLICATION_CREDENTIALS`) or a ready token in `GCP_ACCESS_TOKEN`.

use base64::Engine as _;
use rigel_engine::auth::cloud::ServiceAccount;

use super::{Ctx, TokenSlot, http_err, json_body, net_err};
use crate::reference::{RefError, Reference, extract_key};

const P: &str = "GCP Secret Manager";
/// OAuth2 scope for the access token.
pub const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

/// GCP settings. `Debug` hides the key and token.
#[derive(Clone, Default)]
pub struct GcpConfig {
    /// API endpoint override (default `https://secretmanager.googleapis.com`).
    pub endpoint: Option<String>,
    /// Service-account key; its `token_uri` is the exchange endpoint.
    pub service_account: Option<ServiceAccount>,
    /// A ready bearer token (skips the exchange).
    pub access_token: Option<String>,
}

impl std::fmt::Debug for GcpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GcpConfig")
            .field("endpoint", &self.endpoint)
            .field("service_account", &self.service_account)
            .field("access_token", &self.access_token.as_ref().map(|_| "***"))
            .finish()
    }
}

impl GcpConfig {
    /// `GCP_ACCESS_TOKEN` and the key file named by `GOOGLE_APPLICATION_CREDENTIALS`
    /// (an unreadable or non-service-account file is reported when a secret is fetched).
    pub fn from_env() -> Self {
        let service_account = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS")
            .and_then(|p| ServiceAccount::from_file(std::path::Path::new(&p)).ok());
        Self {
            endpoint: None,
            service_account,
            access_token: std::env::var("GCP_ACCESS_TOKEN")
                .ok()
                .filter(|v| !v.is_empty()),
        }
    }
}

/// GCP client; caches the exchanged token for the run.
#[derive(Default)]
pub(crate) struct Gcp {
    token: TokenSlot,
}

impl Gcp {
    pub async fn fetch(
        &self,
        cfg: &GcpConfig,
        cx: &Ctx<'_>,
        r: &Reference,
    ) -> Result<String, RefError> {
        if !r.body.starts_with("projects/") || !r.body.contains("/secrets/") {
            return Err(RefError::new(
                "GCP reference must be gcp-sm://projects/<p>/secrets/<s>[/versions/<v>]",
            ));
        }
        let name = if r.body.contains("/versions/") {
            r.body.clone()
        } else {
            format!("{}/versions/latest", r.body.trim_end_matches('/'))
        };
        let base = cfg
            .endpoint
            .as_deref()
            .unwrap_or("https://secretmanager.googleapis.com")
            .trim_end_matches('/');
        let token = self.token(cfg, cx).await?;
        let resp = cx
            .http
            .get(format!("{base}/v1/{name}:access"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| net_err(P, "access", &e))?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(|e| net_err(P, "access", &e))?;
        let v = json_body(P, "access", &bytes).unwrap_or_default();
        if status != 200 {
            return Err(http_err(P, "access", status, v["error"]["status"].as_str()));
        }
        let data = v["payload"]["data"]
            .as_str()
            .ok_or_else(|| RefError::new("GCP Secret Manager: response has no payload"))?;
        let dec = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| RefError::new("GCP Secret Manager: payload is not base64"))?;
        let raw = String::from_utf8(dec)
            .map_err(|_| RefError::new("GCP Secret Manager: payload is not UTF-8 text"))?;
        extract_key(raw, r.key.as_deref())
    }

    async fn token(&self, cfg: &GcpConfig, cx: &Ctx<'_>) -> Result<String, RefError> {
        if let Some(t) = &cfg.access_token {
            return Ok(t.clone());
        }
        let now = cx.now_secs();
        if let Some(t) = self.token.get(now) {
            return Ok(t);
        }
        let sa = cfg.service_account.as_ref().ok_or_else(|| {
            RefError::new(
                "GCP credentials not set (GOOGLE_APPLICATION_CREDENTIALS or GCP_ACCESS_TOKEN)",
            )
        })?;
        let assertion = sa
            .assertion(SCOPE, now)
            .map_err(|_| RefError::new("GCP: could not sign the service-account JWT"))?;
        let resp = super::post_form(
            cx.http,
            sa.token_uri(),
            &[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", assertion.as_str()),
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
            .ok_or_else(|| RefError::new("GCP token response has no access_token"))?
            .to_owned();
        self.token.put(
            token.clone(),
            now + v["expires_in"].as_u64().unwrap_or(3600),
        );
        Ok(token)
    }
}
