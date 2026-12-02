//! AWS credentials (environment or shared credentials file) and signed requests, built on
//! the engine's SigV4 signer.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use rigel_engine::http::{PreparedBody, PreparedRequest};
use rigel_model::AwsSigV4Auth;
use rigel_script::Header;

/// Static AWS credentials. `Debug` never prints the secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct AwsCredentials {
    /// Access key id.
    pub access_key: String,
    /// Secret access key.
    pub secret_key: String,
    /// Session token (temporary credentials).
    pub session_token: Option<String>,
}

impl std::fmt::Debug for AwsCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsCredentials")
            .field("access_key", &self.access_key)
            .field("secret_key", &"***")
            .field("session_token", &crate::redact(&self.session_token))
            .finish()
    }
}

impl AwsCredentials {
    /// `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, optional `AWS_SESSION_TOKEN`.
    pub fn from_env() -> Result<Self> {
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        match (get("AWS_ACCESS_KEY_ID"), get("AWS_SECRET_ACCESS_KEY")) {
            (Some(access_key), Some(secret_key)) => Ok(Self {
                access_key,
                secret_key,
                session_token: get("AWS_SESSION_TOKEN"),
            }),
            _ => bail!("AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY are not set"),
        }
    }

    /// A profile from a shared credentials file (`~/.aws/credentials` or
    /// `AWS_SHARED_CREDENTIALS_FILE`). Static keys only; role assumption and SSO are not
    /// supported.
    pub fn from_profile(profile: &str, file: Option<&Path>) -> Result<Self> {
        let path = match file {
            Some(p) => p.to_path_buf(),
            None => default_credentials_file()?,
        };
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        parse_profile(&text, profile)
            .with_context(|| format!("profile `{profile}` in {}", path.display()))
    }

    /// Environment first (unless a profile is named), then the profile named by
    /// `AWS_PROFILE` (default `default`).
    pub fn resolve(profile: Option<&str>) -> Result<Self> {
        if profile.is_none()
            && let Ok(c) = Self::from_env()
        {
            return Ok(c);
        }
        let name = profile
            .map(str::to_owned)
            .or_else(|| std::env::var("AWS_PROFILE").ok())
            .unwrap_or_else(|| "default".into());
        Self::from_profile(&name, None)
    }
}

/// The region from `AWS_REGION` / `AWS_DEFAULT_REGION`.
pub fn region_from_env() -> Option<String> {
    ["AWS_REGION", "AWS_DEFAULT_REGION"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}

fn default_credentials_file() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("AWS_SHARED_CREDENTIALS_FILE") {
        return Ok(p.into());
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .context("cannot find the home directory for ~/.aws/credentials")?;
    Ok(PathBuf::from(home).join(".aws").join("credentials"))
}

fn parse_profile(text: &str, profile: &str) -> Result<AwsCredentials> {
    let (mut in_profile, mut found) = (false, false);
    let (mut ak, mut sk, mut st) = (None, None, None);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(h) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let h = h.trim();
            in_profile = h == profile || h.strip_prefix("profile ").map(str::trim) == Some(profile);
            found |= in_profile;
            continue;
        }
        if !in_profile {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim().to_owned();
            match k.trim().to_ascii_lowercase().as_str() {
                "aws_access_key_id" => ak = Some(v),
                "aws_secret_access_key" => sk = Some(v),
                "aws_session_token" => st = Some(v),
                _ => {}
            }
        }
    }
    if !found {
        bail!("profile not found");
    }
    match (ak, sk) {
        (Some(access_key), Some(secret_key)) => Ok(AwsCredentials {
            access_key,
            secret_key,
            session_token: st,
        }),
        _ => bail!("profile has no static aws_access_key_id / aws_secret_access_key"),
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_debug_hides_secrets() {
        let c = AwsCredentials {
            access_key: "AKIDEXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI".into(),
            session_token: Some("tok-secret".into()),
        };
        let d = format!("{c:?}");
        assert!(!d.contains("wJalr") && !d.contains("tok-secret"), "{d}");
        assert!(d.contains("AKIDEXAMPLE"));
    }

    #[test]
    fn parses_shared_credentials_profiles() {
        let t = "[default]\naws_access_key_id = A1\naws_secret_access_key = S1\n\n# c\n[profile dev]\naws_access_key_id=A2\naws_secret_access_key=S2\naws_session_token=T2\n[sso]\nsso_start_url = x\n";
        let d = parse_profile(t, "default").unwrap();
        assert_eq!(
            (d.access_key.as_str(), d.session_token.as_deref()),
            ("A1", None)
        );
        let dev = parse_profile(t, "dev").unwrap();
        assert_eq!(dev.secret_key, "S2");
        assert_eq!(dev.session_token.as_deref(), Some("T2"));
        assert!(parse_profile(t, "sso").is_err());
        assert!(parse_profile(t, "nope").is_err());
    }

    #[test]
    fn reads_profile_from_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("credentials");
        std::fs::write(&p, "[work]\naws_access_key_id=K\naws_secret_access_key=V\n").unwrap();
        let c = AwsCredentials::from_profile("work", Some(&p)).unwrap();
        assert_eq!(c.access_key, "K");
    }
}
