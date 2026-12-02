//! AWS Secrets Manager (`GetSecretValue`, SigV4-signed with the engine's signer).
//!
//! `aws-sm://<secret id or ARN>[?region=..&profile=..][#json_key]`. Credentials come from
//! `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY` (or the shared credentials profile).

use base64::Engine as _;
use bytes::Bytes;
use rigel_engine::auth::cloud::{AwsCredentials, region_from_env};
use rigel_engine::http::{PreparedBody, PreparedRequest};
use rigel_model::AwsSigV4Auth;
use rigel_script::Header;
use serde_json::json;

use super::{Ctx, http_err, json_body, net_err};
use crate::reference::{RefError, Reference, extract_key};

const P: &str = "AWS Secrets Manager";

/// AWS settings. `Debug` hides the secret key (via [`AwsCredentials`]).
#[derive(Debug, Clone, Default)]
pub struct AwsConfig {
    /// Endpoint override (emulators such as LocalStack); default
    /// `https://secretsmanager.<region>.amazonaws.com`.
    pub endpoint: Option<String>,
    /// Default region when the reference has none (else `AWS_REGION`).
    pub region: Option<String>,
    /// Fixed credentials; when `None` they are read from the environment/profile.
    pub credentials: Option<AwsCredentials>,
}

impl AwsConfig {
    /// Region from `AWS_REGION`/`AWS_DEFAULT_REGION`; credentials resolved lazily.
    pub fn from_env() -> Self {
        Self {
            endpoint: None,
            region: region_from_env(),
            credentials: None,
        }
    }
}

pub(crate) async fn fetch(
    cfg: &AwsConfig,
    cx: &Ctx<'_>,
    r: &Reference,
) -> Result<String, RefError> {
    let region = r
        .option("region")
        .map(str::to_owned)
        .or_else(|| cfg.region.clone())
        .ok_or_else(|| RefError::new("AWS region not set (use ?region= or AWS_REGION)"))?;
    let creds = match &cfg.credentials {
        Some(c) => c.clone(),
        None => AwsCredentials::resolve(r.option("profile"))
            .map_err(|_| RefError::new("AWS credentials not found (env or shared profile)"))?,
    };
    let url = match &cfg.endpoint {
        Some(e) => format!("{}/", e.trim_end_matches('/')),
        None => format!("https://secretsmanager.{region}.amazonaws.com/"),
    };
    let body = Bytes::from(json!({"SecretId": r.body}).to_string());
    let mut req = PreparedRequest {
        method: "POST".into(),
        url: url.clone(),
        headers: vec![
            Header {
                key: "Content-Type".into(),
                value: "application/x-amz-json-1.1".into(),
            },
            Header {
                key: "X-Amz-Target".into(),
                value: "secretsmanager.GetSecretValue".into(),
            },
        ],
        body: PreparedBody::Bytes(body.clone()),
    };
    let cfg_sig = AwsSigV4Auth {
        access_key: creds.access_key.clone(),
        secret_key: creds.secret_key.clone(),
        region,
        service: "secretsmanager".into(),
        session_token: creds.session_token.clone(),
    };
    rigel_engine::auth::sigv4::sign(&cfg_sig, &mut req, (cx.now)())
        .map_err(|_| RefError::new("AWS Secrets Manager: could not sign the request"))?;
    let mut rb = cx.http.post(&url).body(body);
    // `Host` is set by the HTTP client from the URL.
    for h in req
        .headers
        .iter()
        .filter(|h| !h.key.eq_ignore_ascii_case("host"))
    {
        rb = rb.header(&h.key, &h.value);
    }
    let resp = rb
        .send()
        .await
        .map_err(|e| net_err(P, "GetSecretValue", &e))?;
    let status = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| net_err(P, "GetSecretValue", &e))?;
    let v = json_body(P, "GetSecretValue", &bytes).unwrap_or_default();
    if status != 200 {
        let code = v["__type"]
            .as_str()
            .map(|t| t.rsplit('#').next().unwrap_or(t));
        return Err(http_err(P, "GetSecretValue", status, code));
    }
    let raw = if let Some(s) = v["SecretString"].as_str() {
        s.to_owned()
    } else if let Some(b) = v["SecretBinary"].as_str() {
        let dec = base64::engine::general_purpose::STANDARD
            .decode(b)
            .map_err(|_| RefError::new("AWS Secrets Manager: SecretBinary is not base64"))?;
        String::from_utf8(dec)
            .map_err(|_| RefError::new("AWS Secrets Manager: SecretBinary is not UTF-8 text"))?
    } else {
        return Err(RefError::new("AWS Secrets Manager: response has no secret"));
    };
    extract_key(raw, r.key.as_deref())
}
