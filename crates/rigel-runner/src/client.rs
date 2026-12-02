//! HTTP clients for the control plane: [`RunnerClient`] (runner credential) and
//! [`UserClient`] (API token, used by `rigel run --remote`).

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// A plain JSON-over-HTTP client bound to one server and one bearer token.
#[derive(Clone)]
pub struct Api {
    base: String,
    token: Option<String>,
    http: reqwest::Client,
}

// Never print the token.
impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

/// An HTTP error with the server's status.
#[derive(Debug)]
pub struct HttpStatus {
    /// Status code.
    pub status: u16,
    /// Server message.
    pub message: String,
}

impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "server returned {}: {}", self.status, self.message)
    }
}

impl std::error::Error for HttpStatus {}

impl Api {
    /// Client for `base` (for example `https://rigel.example.com`) with an optional token.
    pub fn new(base: &str, token: Option<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("http client")?;
        Ok(Api {
            base: base.trim_end_matches('/').to_string(),
            token,
            http,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/{}", self.base, path.trim_start_matches('/'))
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Vec<u8>>,
        timeout: Option<Duration>,
    ) -> Result<Vec<u8>> {
        let mut rb = self.http.request(method, self.url(path));
        if let Some(t) = &self.token {
            rb = rb.bearer_auth(t);
        }
        if let Some(t) = timeout {
            rb = rb.timeout(t);
        }
        if let Some(b) = body {
            rb = rb.header("content-type", "application/json").body(b);
        }
        let resp = rb.send().await.context("request failed")?;
        let status = resp.status();
        let bytes = resp.bytes().await.context("reading response")?;
        if !status.is_success() {
            let message = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).chars().take(200).collect());
            return Err(HttpStatus {
                status: status.as_u16(),
                message,
            }
            .into());
        }
        Ok(bytes.to_vec())
    }

    /// POST JSON, parse JSON.
    pub async fn post<B: Serialize, R: DeserializeOwned>(&self, path: &str, body: &B) -> Result<R> {
        self.post_t(path, body, None).await
    }

    /// POST JSON with a custom timeout (long polls).
    pub async fn post_t<B: Serialize, R: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
        timeout: Option<Duration>,
    ) -> Result<R> {
        let b = serde_json::to_vec(body)?;
        let out = self
            .send(reqwest::Method::POST, path, Some(b), timeout)
            .await?;
        serde_json::from_slice(&out).context("bad response")
    }

    /// PUT JSON, parse JSON (or empty).
    pub async fn put<B: Serialize>(&self, path: &str, body: &B) -> Result<Vec<u8>> {
        let b = serde_json::to_vec(body)?;
        self.send(reqwest::Method::PUT, path, Some(b), None).await
    }

    /// POST raw bytes (a snapshot bundle).
    pub async fn post_raw<R: DeserializeOwned>(&self, path: &str, body: Vec<u8>) -> Result<R> {
        let out = self
            .send(
                reqwest::Method::POST,
                path,
                Some(body),
                Some(Duration::from_secs(300)),
            )
            .await?;
        serde_json::from_slice(&out).context("bad response")
    }

    /// GET, parse JSON.
    pub async fn get<R: DeserializeOwned>(&self, path: &str) -> Result<R> {
        let out = self.send(reqwest::Method::GET, path, None, None).await?;
        serde_json::from_slice(&out).context("bad response")
    }

    /// GET raw bytes.
    pub async fn get_raw(&self, path: &str) -> Result<Vec<u8>> {
        self.send(
            reqwest::Method::GET,
            path,
            None,
            Some(Duration::from_secs(300)),
        )
        .await
    }
}

/// Whether an error is a specific HTTP status.
pub fn is_status(e: &anyhow::Error, code: u16) -> bool {
    e.downcast_ref::<HttpStatus>()
        .is_some_and(|h| h.status == code)
}

/// Registration (no credential yet).
pub async fn register(
    url: &str,
    token: &str,
    name: &str,
    labels: &[String],
) -> Result<serde_json::Value> {
    let api = Api::new(url, None)?;
    let v: Value = api
        .post(
            "runner/register",
            &serde_json::json!({
                "token": token,
                "name": name,
                "labels": labels,
                "version": env!("CARGO_PKG_VERSION"),
            }),
        )
        .await?;
    if v["runner_token"].as_str().is_none() {
        bail!("server did not return a runner token");
    }
    Ok(v)
}
