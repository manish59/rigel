//! AWS credentials (environment or shared credentials file) and signed requests, built on
//! the engine's SigV4 signer.

use std::time::SystemTime;

use anyhow::{Context, Result};
use bytes::Bytes;
pub use rigel_engine::auth::cloud::{AwsCredentials, region_from_env};
use rigel_engine::http::{PreparedBody, PreparedRequest};
use rigel_model::AwsSigV4Auth;
use rigel_script::Header;

/// A signing identity: credentials, region and the SigV4 service name.
#[derive(Clone, Debug)]
pub struct Signer {
    /// Credentials.
    pub creds: AwsCredentials,
    /// Region, e.g. `us-east-1`.
    pub region: String,
    /// SigV4 service name (`sqs`, `sns`).
    pub service: &'static str,
}

impl Signer {
    /// Sign a POST of `body` to `url` as of `now`; returns the headers to send (including
    /// `Host`, `X-Amz-Date`, optional token and `Authorization`).
    pub fn sign_post(
        &self,
        url: &str,
        headers: Vec<Header>,
        body: Bytes,
        now: SystemTime,
    ) -> Result<Vec<Header>> {
        let mut req = PreparedRequest {
            method: "POST".into(),
            url: url.to_owned(),
            headers,
            body: PreparedBody::Bytes(body),
        };
        let cfg = AwsSigV4Auth {
            access_key: self.creds.access_key.clone(),
            secret_key: self.creds.secret_key.clone(),
            region: self.region.clone(),
            service: self.service.to_owned(),
            session_token: self.creds.session_token.clone(),
        };
        rigel_engine::auth::sigv4::sign(&cfg, &mut req, now)
            .map_err(|e| anyhow::anyhow!("signing request: {e}"))?;
        Ok(req.headers)
    }
}

/// Send a signed POST. `Host` is set by the HTTP client from the URL, so it is skipped.
pub(crate) async fn send_signed(
    http: &reqwest::Client,
    signer: &Signer,
    url: &str,
    headers: Vec<Header>,
    body: Bytes,
    now: SystemTime,
) -> Result<(u16, Bytes)> {
    let signed = signer.sign_post(url, headers, body.clone(), now)?;
    let mut rb = http.post(url).body(body);
    for h in signed
        .iter()
        .filter(|h| !h.key.eq_ignore_ascii_case("host"))
    {
        rb = rb.header(&h.key, &h.value);
    }
    let resp = rb.send().await.with_context(|| format!("POST {url}"))?;
    let status = resp.status().as_u16();
    Ok((status, resp.bytes().await?))
}

#[cfg(test)]
pub(crate) mod testutil {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::{Digest, Sha256};

    fn hmac(key: &[u8], data: &str) -> Vec<u8> {
        let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).unwrap();
        m.update(data.as_bytes());
        m.finalize().into_bytes().to_vec()
    }

    /// Independent SigV4 check for a POST to path `/` with no query: recomputes the
    /// signature from the received request and compares it with `Authorization`.
    pub fn verify_post(
        req: &wiremock::Request,
        secret: &str,
        region: &str,
        service: &str,
    ) -> Result<(), String> {
        let auth = req
            .headers
            .get("authorization")
            .ok_or("no Authorization")?
            .to_str()
            .unwrap();
        let signed = auth
            .split("SignedHeaders=")
            .nth(1)
            .and_then(|s| s.split(',').next())
            .ok_or("no SignedHeaders")?;
        let sig = auth.split("Signature=").nth(1).ok_or("no Signature")?;
        let amz_date = req
            .headers
            .get("x-amz-date")
            .ok_or("no x-amz-date")?
            .to_str()
            .unwrap();
        let mut canon = String::from("POST\n/\n\n");
        for name in signed.split(';') {
            let v = if name == "host" {
                req.headers
                    .get("host")
                    .ok_or("no Host")?
                    .to_str()
                    .unwrap()
                    .to_owned()
            } else {
                req.headers
                    .get(name)
                    .ok_or(format!("missing signed header {name}"))?
                    .to_str()
                    .unwrap()
                    .trim()
                    .to_owned()
            };
            canon.push_str(&format!("{name}:{v}\n"));
        }
        canon.push_str(&format!(
            "\n{signed}\n{}",
            hex::encode(Sha256::digest(&req.body))
        ));
        let date = &amz_date[..8];
        let scope = format!("{date}/{region}/{service}/aws4_request");
        let sts = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex::encode(Sha256::digest(canon.as_bytes()))
        );
        let k = hmac(format!("AWS4{secret}").as_bytes(), date);
        let k = hmac(&k, region);
        let k = hmac(&k, service);
        let k = hmac(&k, "aws4_request");
        let want = hex::encode(hmac(&k, &sts));
        if want == sig {
            Ok(())
        } else {
            Err(format!(
                "signature mismatch: want {want}, got {sig}; canon={canon:?}"
            ))
        }
    }
}
