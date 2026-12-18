//! Signed client assertions (RFC 7523, ADR 0044): `private_key_jwt` client
//! authentication (§2.2) and the `jwt_bearer` grant (§2.1).
//!
//! The key never lives in a file: `client_key_var` names a secret (a secret
//! variable of the environment, a vault reference, or `RIGEL_SECRET_<NAME>`).
//! [`resolve_key`] copies its value into the runtime-only
//! [`OAuth2Auth::resolved_key`] when variables are resolved; [`load`] parses it
//! (PEM PKCS#8 / PKCS#1 / SEC1, optionally with the certificate, or a base64
//! PKCS#12 bundle) for each token request, and a fresh assertion is signed per
//! request. Errors name the variable, never the value.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use rigel_model::{OAuth2AssertionAlg, OAuth2Auth, OAuth2ClientAuth, OAuth2ClientKey, OAuth2Grant};
use rigel_script::VariableScopes;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::{DecodePrivateKey, EncodePublicKey};
use rsa::signature::{SignatureEncoding, Signer};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::AuthError;

/// `client_assertion_type` of a JWT client assertion (RFC 7523 §2.2).
pub const CLIENT_ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
/// `grant_type` of the JWT bearer grant (RFC 7523 §2.1).
pub const JWT_BEARER_GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
/// Lifetime of an assertion (`exp - iat`), in seconds: at most 5 minutes.
pub const ASSERTION_LIFETIME_SECS: u64 = 300;

/// True when `cfg` signs with a private key (client auth or grant).
pub fn uses_key(cfg: &OAuth2Auth) -> bool {
    cfg.client_auth == OAuth2ClientAuth::PrivateKeyJwt || cfg.grant == OAuth2Grant::JwtBearer
}

/// The named secret's value: the run's variables (secret variables are filled from the
/// keychain or vault before a run), then the process variable `RIGEL_SECRET_<NAME>`.
/// Never a bare process variable: a shared file must not name `GITHUB_TOKEN` as its key.
fn lookup(name: &str, vars: &VariableScopes) -> Option<String> {
    if let Some(v) = vars.resolve(name).filter(|v| !v.trim().is_empty()) {
        return Some(crate::vars::interpolate(v, vars));
    }
    std::env::var(format!("RIGEL_SECRET_{name}"))
        .ok()
        .filter(|v| !v.trim().is_empty())
}

fn var_name(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|n| !n.is_empty())
}

/// Fill `cfg.resolved_key` from `client_key_var` / `client_key_password_var` (no-op when
/// `cfg` does not sign with a key or the secret is not set; [`load`] reports that).
pub fn resolve_key(cfg: &mut OAuth2Auth, vars: &VariableScopes) {
    if !uses_key(cfg) {
        return;
    }
    let Some(key) = var_name(&cfg.client_key_var).and_then(|n| lookup(n, vars)) else {
        return;
    };
    let password = var_name(&cfg.client_key_password_var).and_then(|n| lookup(n, vars));
    cfg.resolved_key = Some(OAuth2ClientKey { key, password });
}

enum Key {
    Rsa(Box<rsa::PrivateKey>),
    P256(p256::SecretKey),
}

/// A parsed signing key with its certificate (if any) and public key.
pub struct LoadedKey {
    key: Key,
    cert_der: Option<Vec<u8>>,
    spki_der: Vec<u8>,
}

impl std::fmt::Debug for LoadedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedKey")
            .field("thumbprint", &self.thumbprint())
            .finish_non_exhaustive()
    }
}

impl LoadedKey {
    /// `x5t#S256:<b64url>` of the certificate, else `spki#S256:<b64url>` of the public key.
    pub fn thumbprint(&self) -> String {
        match &self.cert_der {
            Some(c) => format!("x5t#S256:{}", b64(&Sha256::digest(c))),
            None => format!("spki#S256:{}", b64(&Sha256::digest(&self.spki_der))),
        }
    }

    fn default_alg(&self) -> OAuth2AssertionAlg {
        match self.key {
            Key::Rsa(_) => OAuth2AssertionAlg::RS256,
            Key::P256(_) => OAuth2AssertionAlg::ES256,
        }
    }
}

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn key_err(name: &str, what: impl std::fmt::Display) -> AuthError {
    AuthError::Config(format!("oauth2: the key in secret `{name}` {what}"))
}

/// Parse the key named by `client_key_var` (already in `cfg.resolved_key`).
pub fn load(cfg: &OAuth2Auth) -> Result<LoadedKey, AuthError> {
    let Some(name) = var_name(&cfg.client_key_var) else {
        return Err(AuthError::Config(
            "oauth2: private_key_jwt and jwt_bearer need `client_key_var` (the name of the \
             secret holding the private key or PKCS#12 bundle)"
                .into(),
        ));
    };
    let Some(material) = &cfg.resolved_key else {
        return Err(AuthError::Config(format!(
            "oauth2: secret `{name}` (client_key_var) is not set: make it a secret variable of \
             the environment (value in the keychain or a vault reference), or set \
             RIGEL_SECRET_{name}"
        )));
    };
    let text = material.key.trim();
    if text.contains("-----BEGIN") {
        load_pem(name, text)
    } else {
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let der = STANDARD.decode(compact.as_bytes()).map_err(|_| {
            key_err(
                name,
                "is neither a PEM private key nor a base64 PKCS#12 bundle",
            )
        })?;
        load_pkcs12(name, &der, material.password.as_deref().unwrap_or(""))
    }
}

fn load_pem(name: &str, text: &str) -> Result<LoadedKey, AuthError> {
    // Variables often carry the PEM on one line with literal `\n` escapes.
    let owned;
    let text = if !text.contains('\n') && text.contains("\\n") {
        owned = text.replace("\\n", "\n");
        owned.as_str()
    } else {
        text
    };
    if text.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----") {
        return Err(key_err(
            name,
            "is an encrypted PEM; decrypt it, or use a PKCS#12 bundle with \
             client_key_password_var",
        ));
    }
    let der = PrivateKeyDer::from_pem_slice(text.as_bytes())
        .map_err(|_| key_err(name, "has no PEM private key (BEGIN PRIVATE KEY, BEGIN RSA PRIVATE KEY or BEGIN EC PRIVATE KEY)"))?;
    let cert_der = CertificateDer::pem_slice_iter(text.as_bytes())
        .next()
        .transpose()
        .map_err(|_| key_err(name, "has an unreadable certificate"))?
        .map(|c| c.as_ref().to_vec());
    let key = match &der {
        PrivateKeyDer::Pkcs8(k) => pkcs8_key(name, k.secret_pkcs8_der())?,
        PrivateKeyDer::Pkcs1(k) => Key::Rsa(Box::new(
            rsa::PrivateKey::from_pkcs1_der(k.secret_pkcs1_der())
                .map_err(|_| key_err(name, "is not a valid RSA private key"))?,
        )),
        PrivateKeyDer::Sec1(k) => Key::P256(
            p256::SecretKey::from_sec1_der(k.secret_sec1_der())
                .map_err(|_| key_err(name, "is not a P-256 EC private key"))?,
        ),
        _ => return Err(key_err(name, "has an unsupported key format")),
    };
    finish(name, key, cert_der)
}

/// Whether the certificate `cert` (DER) carries the public key `spki` (DER).
fn certificate_matches(cert: &[u8], spki: &[u8]) -> bool {
    use x509_parser::prelude::{FromDer, SubjectPublicKeyInfo, X509Certificate};
    let (Ok((_, c)), Ok((_, k))) = (
        X509Certificate::from_der(cert),
        SubjectPublicKeyInfo::from_der(spki),
    ) else {
        return false;
    };
    let ours = &c.tbs_certificate.subject_pki;
    ours.algorithm.algorithm == k.algorithm.algorithm
        && ours.algorithm.parameters == k.algorithm.parameters
        && ours.subject_public_key.data == k.subject_public_key.data
}

fn pkcs8_key(name: &str, der: &[u8]) -> Result<Key, AuthError> {
    if let Ok(k) = rsa::PrivateKey::from_pkcs8_der(der) {
        return Ok(Key::Rsa(Box::new(k)));
    }
    p256::SecretKey::from_pkcs8_der(der)
        .map(Key::P256)
        .map_err(|_| key_err(name, "is not an RSA or P-256 private key"))
}

fn load_pkcs12(name: &str, der: &[u8], password: &str) -> Result<LoadedKey, AuthError> {
    use p12_keystore::{KeyStore, Pkcs12ImportPolicy};
    let store = KeyStore::from_pkcs12(der, password, Pkcs12ImportPolicy::Strict).map_err(|_| {
        key_err(
            name,
            "is not a readable PKCS#12 bundle (wrong client_key_password_var?)",
        )
    })?;
    let (_, chain) = store
        .private_key_chain()
        .ok_or_else(|| key_err(name, "is a PKCS#12 bundle without a private key"))?;
    let key = pkcs8_key(name, chain.key().as_der())?;
    let cert_der = chain.certs().first().map(|c| c.as_der().to_vec());
    finish(name, key, cert_der)
}

fn finish(name: &str, key: Key, cert_der: Option<Vec<u8>>) -> Result<LoadedKey, AuthError> {
    let spki = match &key {
        Key::Rsa(k) => k.to_public_key().to_public_key_der().map(|d| d.into_vec()),
        Key::P256(k) => k.public_key().to_public_key_der().map(|d| d.into_vec()),
    }
    .map_err(|_| key_err(name, "has no encodable public key"))?;
    // The headers (x5t) and the evidence name the certificate: it must be this key's.
    if let Some(cert) = &cert_der
        && !certificate_matches(cert, &spki)
    {
        return Err(key_err(
            name,
            "has a certificate whose public key is not the private key's: bundle the \
             certificate issued for this key",
        ));
    }
    Ok(LoadedKey {
        key,
        cert_der,
        spki_der: spki,
    })
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `aud` of an assertion: `assertion_audience`, else the token URL.
fn audience(cfg: &OAuth2Auth) -> &str {
    cfg.assertion_audience
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .unwrap_or(&cfg.token_url)
}

fn base_claims(cfg: &OAuth2Auth, sub: &str) -> Map<String, Value> {
    let now = now_secs();
    let mut m = Map::new();
    m.insert("iss".into(), json!(cfg.client_id));
    m.insert("sub".into(), json!(sub));
    m.insert("aud".into(), json!(audience(cfg)));
    m.insert("jti".into(), json!(uuid::Uuid::new_v4().to_string()));
    m.insert("iat".into(), json!(now));
    m.insert("nbf".into(), json!(now));
    m.insert("exp".into(), json!(now + ASSERTION_LIFETIME_SECS));
    m
}

/// A fresh `client_assertion` (RFC 7523 §2.2): `iss` = `sub` = the client id.
pub fn client_assertion(cfg: &OAuth2Auth, key: &LoadedKey) -> Result<String, AuthError> {
    sign(cfg, key, base_claims(cfg, &cfg.client_id))
}

/// A fresh `assertion` for the JWT bearer grant (RFC 7523 §2.1): `sub` is `subject` (or the
/// client id) and the scope is in the claims too (Google service accounts read it there).
pub fn grant_assertion(cfg: &OAuth2Auth, key: &LoadedKey) -> Result<String, AuthError> {
    let sub = cfg
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&cfg.client_id);
    let mut claims = base_claims(cfg, sub);
    if let Some(s) = cfg.scope.as_deref().filter(|s| !s.trim().is_empty()) {
        claims.insert("scope".into(), json!(s));
    }
    sign(cfg, key, claims)
}

fn alg_name(a: OAuth2AssertionAlg) -> &'static str {
    match a {
        OAuth2AssertionAlg::RS256 => "RS256",
        OAuth2AssertionAlg::PS256 => "PS256",
        OAuth2AssertionAlg::ES256 => "ES256",
    }
}

fn sign(
    cfg: &OAuth2Auth,
    key: &LoadedKey,
    claims: Map<String, Value>,
) -> Result<String, AuthError> {
    if cfg.client_id.trim().is_empty() {
        return Err(AuthError::Config(
            "oauth2: a signed assertion needs client_id (its iss)".into(),
        ));
    }
    let alg = cfg.assertion_alg.unwrap_or_else(|| key.default_alg());
    let mut header = Map::new();
    header.insert("alg".into(), json!(alg_name(alg)));
    header.insert("typ".into(), json!("JWT"));
    if let Some(cert) = &key.cert_der {
        header.insert("x5t#S256".into(), json!(b64(&Sha256::digest(cert))));
        // Entra ID matches the certificate by its SHA-1 thumbprint.
        header.insert("x5t".into(), json!(b64(&sha1::Sha1::digest(cert))));
    }
    let header = serde_json::to_vec(&header).map_err(|e| AuthError::Config(e.to_string()))?;
    let payload = serde_json::to_vec(&claims).map_err(|e| AuthError::Config(e.to_string()))?;
    let mut token = String::with_capacity(header.len() * 2 + payload.len() * 2 + 400);
    URL_SAFE_NO_PAD.encode_string(&header, &mut token);
    token.push('.');
    URL_SAFE_NO_PAD.encode_string(&payload, &mut token);
    let fail = |e: rsa::signature::Error| AuthError::Config(format!("oauth2: signing failed: {e}"));
    let sig = match (&key.key, alg) {
        (Key::Rsa(k), OAuth2AssertionAlg::RS256) => {
            rsa::pkcs1v15::SigningKey::<Sha256>::new((**k).clone())
                .try_sign(token.as_bytes())
                .map_err(fail)?
                .to_vec()
        }
        (Key::Rsa(k), OAuth2AssertionAlg::PS256) => {
            rsa::pss::SigningKey::<Sha256>::new((**k).clone())
                .try_sign(token.as_bytes())
                .map_err(fail)?
                .to_vec()
        }
        (Key::P256(k), OAuth2AssertionAlg::ES256) => {
            let sig: p256::ecdsa::Signature = p256::ecdsa::SigningKey::from(k)
                .try_sign(token.as_bytes())
                .map_err(fail)?;
            sig.to_bytes().to_vec()
        }
        (Key::Rsa(_), OAuth2AssertionAlg::ES256) => {
            return Err(AuthError::Config(
                "oauth2: assertion_alg ES256 needs an EC P-256 key; this key is RSA".into(),
            ));
        }
        (Key::P256(_), a) => {
            return Err(AuthError::Config(format!(
                "oauth2: assertion_alg {} needs an RSA key; this key is EC P-256",
                alg_name(a)
            )));
        }
    };
    token.push('.');
    URL_SAFE_NO_PAD.encode_string(sig, &mut token);
    Ok(token)
}

/// Bytes of the key material for the token-cache identity hash (never stored).
pub(super) fn material_parts(cfg: &OAuth2Auth) -> [&str; 2] {
    match &cfg.resolved_key {
        Some(k) => [k.key.as_str(), k.password.as_deref().unwrap_or("")],
        None => ["", ""],
    }
}

/// The identity a token was obtained with by a key: what run results and protocol evidence
/// record (never the key or the token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenIdentity {
    /// The OAuth 2.0 client id.
    pub client_id: String,
    /// `x5t#S256:<b64url>` of the certificate, else `spki#S256:<b64url>` of the public key.
    pub key_thumbprint: String,
    /// The scope requested (empty when none).
    #[serde(default)]
    pub scope: String,
}

/// Step kind and name a token identity is recorded under in a request's steps.
pub const STEP_KIND: &str = "auth";
/// See [`STEP_KIND`].
pub const STEP_NAME: &str = "oauth2_token";

impl TokenIdentity {
    /// The identity of `key` as used by `cfg`.
    pub fn of(cfg: &OAuth2Auth, key: &LoadedKey) -> Self {
        Self {
            client_id: cfg.client_id.clone(),
            key_thumbprint: key.thumbprint(),
            scope: cfg.scope.clone().unwrap_or_default(),
        }
    }

    /// The step outcome text: `key <thumbprint>; scope <scope>`.
    pub fn outcome(&self) -> String {
        format!("key {}; scope {}", self.key_thumbprint, self.scope)
    }

    /// Read an identity back from a recorded step (`None` for other steps).
    pub fn from_step(step: &crate::steps::Step) -> Option<Self> {
        if step.kind != STEP_KIND || step.name != STEP_NAME {
            return None;
        }
        let rest = step.outcome.strip_prefix("key ")?;
        let (thumb, scope) = rest.split_once("; scope ").unwrap_or((rest, ""));
        Some(Self {
            client_id: step.target.clone(),
            key_thumbprint: thumb.to_owned(),
            scope: scope.to_owned(),
        })
    }
}

/// Throwaway test keys (test-only; generated, never used anywhere real).
#[cfg(test)]
pub(crate) mod testkeys {
    pub use crate::auth::pem::testkeys::{EC256_PKCS8, EC256_SEC1, RSA_PKCS1, RSA_PKCS8};
}

#[cfg(test)]
mod tests {
    use super::testkeys::*;
    use super::*;
    use rsa::signature::Verifier;

    fn cfg_with(key: &str) -> OAuth2Auth {
        OAuth2Auth {
            token_url: "https://idp.test/token".into(),
            client_id: "app-1".into(),
            client_auth: OAuth2ClientAuth::PrivateKeyJwt,
            client_key_var: Some("APP_KEY".into()),
            scope: Some("api.read".into()),
            resolved_key: Some(OAuth2ClientKey {
                key: key.into(),
                password: None,
            }),
            ..Default::default()
        }
    }

    fn parts(jwt: &str) -> (Value, Value, Vec<u8>, String) {
        let mut it = jwt.split('.');
        let h = it.next().unwrap();
        let p = it.next().unwrap();
        let s = it.next().unwrap();
        (
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(h).unwrap()).unwrap(),
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p).unwrap()).unwrap(),
            URL_SAFE_NO_PAD.decode(s).unwrap(),
            format!("{h}.{p}"),
        )
    }

    #[test]
    fn client_assertion_claims_and_rs256_signature() {
        let cfg = cfg_with(RSA_PKCS8);
        let key = load(&cfg).unwrap();
        let jwt = client_assertion(&cfg, &key).unwrap();
        let (h, c, sig, input) = parts(&jwt);
        assert_eq!(h["alg"], "RS256");
        assert_eq!(h["typ"], "JWT");
        assert!(h.get("x5t").is_none(), "no certificate, no x5t");
        assert_eq!(c["iss"], "app-1");
        assert_eq!(c["sub"], "app-1");
        assert_eq!(c["aud"], "https://idp.test/token");
        let (iat, exp) = (c["iat"].as_u64().unwrap(), c["exp"].as_u64().unwrap());
        assert_eq!(c["nbf"], c["iat"]);
        assert!(exp > iat && exp - iat <= 300);
        assert!(c["scope"].is_null(), "client auth carries no scope");
        // Fresh jti per assertion.
        let again = client_assertion(&cfg, &key).unwrap();
        assert_ne!(parts(&again).1["jti"], c["jti"]);
        let public = rsa::PrivateKey::from_pkcs8_pem(RSA_PKCS8)
            .unwrap()
            .to_public_key();
        let sig = rsa::pkcs1v15::Signature::try_from(sig.as_slice()).unwrap();
        rsa::pkcs1v15::VerifyingKey::<Sha256>::new(public)
            .verify(input.as_bytes(), &sig)
            .unwrap();
        assert!(key.thumbprint().starts_with("spki#S256:"));
        assert!(!format!("{key:?}").contains("MII"));
    }

    #[test]
    fn ps256_es256_and_pkcs1_sec1_keys() {
        let mut cfg = cfg_with(RSA_PKCS1);
        cfg.assertion_alg = Some(OAuth2AssertionAlg::PS256);
        cfg.assertion_audience = Some("https://login.example/".into());
        let key = load(&cfg).unwrap();
        let (h, c, sig, input) = parts(&client_assertion(&cfg, &key).unwrap());
        assert_eq!(h["alg"], "PS256");
        assert_eq!(c["aud"], "https://login.example/");
        let public = rsa::PrivateKey::from_pkcs1_pem(RSA_PKCS1)
            .unwrap()
            .to_public_key();
        let sig = rsa::pss::Signature::try_from(sig.as_slice()).unwrap();
        rsa::pss::VerifyingKey::<Sha256>::new(public)
            .verify(input.as_bytes(), &sig)
            .unwrap();

        for pem in [EC256_SEC1, EC256_PKCS8] {
            let cfg = cfg_with(pem);
            let key = load(&cfg).unwrap();
            let (h, _, sig, input) = parts(&client_assertion(&cfg, &key).unwrap());
            assert_eq!(h["alg"], "ES256", "EC keys default to ES256");
            let sk = p256::SecretKey::from_sec1_pem(EC256_SEC1).unwrap();
            let vk = p256::ecdsa::VerifyingKey::from(&p256::ecdsa::SigningKey::from(&sk));
            let sig = p256::ecdsa::Signature::from_slice(&sig).unwrap();
            vk.verify(input.as_bytes(), &sig).unwrap();
        }
        // Key type and algorithm must agree.
        let mut cfg = cfg_with(EC256_PKCS8);
        cfg.assertion_alg = Some(OAuth2AssertionAlg::RS256);
        let key = load(&cfg).unwrap();
        assert!(client_assertion(&cfg, &key).is_err());
    }

    #[test]
    fn grant_assertion_has_subject_and_scope() {
        let mut cfg = cfg_with(RSA_PKCS8);
        cfg.grant = OAuth2Grant::JwtBearer;
        cfg.subject = Some("alice@example.test".into());
        let key = load(&cfg).unwrap();
        let (_, c, _, _) = parts(&grant_assertion(&cfg, &key).unwrap());
        assert_eq!(c["iss"], "app-1");
        assert_eq!(c["sub"], "alice@example.test");
        assert_eq!(c["scope"], "api.read");
    }

    #[test]
    fn certificate_adds_x5t_headers_and_thumbprint() {
        let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let cert = rcgen::CertificateParams::new(vec!["app-1".into()])
            .unwrap()
            .self_signed(&kp)
            .unwrap();
        let pem = format!("{}{}", kp.serialize_pem(), cert.pem());
        let cfg = cfg_with(&pem);
        let key = load(&cfg).unwrap();
        let (h, _, _, _) = parts(&client_assertion(&cfg, &key).unwrap());
        let der = cert.der().as_ref();
        assert_eq!(h["x5t#S256"], b64(&Sha256::digest(der)));
        assert_eq!(h["x5t"], b64(&sha1::Sha1::digest(der)));
        assert_eq!(
            key.thumbprint(),
            format!("x5t#S256:{}", b64(&Sha256::digest(der)))
        );
    }

    #[test]
    fn a_certificate_for_another_key_is_refused() {
        let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let other = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let cert = rcgen::CertificateParams::new(vec!["app-1".into()])
            .unwrap()
            .self_signed(&other)
            .unwrap();
        let pem = format!("{}{}", kp.serialize_pem(), cert.pem());
        let e = load(&cfg_with(&pem)).unwrap_err().to_string();
        assert!(e.contains("not the private key's"), "{e}");
        assert!(!e.contains("BEGIN"), "no key material in the error: {e}");
    }

    #[test]
    fn pkcs12_bundle_with_password() {
        let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_RSA_SHA256)
            .or_else(|_| rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256))
            .unwrap();
        let cert = rcgen::CertificateParams::new(vec!["app-1".into()])
            .unwrap()
            .self_signed(&kp)
            .unwrap();
        let p12 = test_pkcs12(&kp.serialize_der(), cert.der().as_ref(), "pw-1");
        let mut cfg = cfg_with(&STANDARD.encode(&p12));
        cfg.resolved_key.as_mut().unwrap().password = Some("pw-1".into());
        let key = load(&cfg).unwrap();
        assert!(key.thumbprint().starts_with("x5t#S256:"));
        assert!(client_assertion(&cfg, &key).is_ok());
        // Wrong password: the error names the variable, not the value.
        cfg.resolved_key.as_mut().unwrap().password = Some("nope".into());
        let e = load(&cfg).unwrap_err().to_string();
        assert!(e.contains("APP_KEY") && !e.contains("nope"), "{e}");
    }

    /// A PKCS#12 bundle for tests (PBES2/AES, as `openssl pkcs12 -export` writes).
    pub(crate) fn test_pkcs12(key_pkcs8: &[u8], cert: &[u8], password: &str) -> Vec<u8> {
        use p12_keystore::{Certificate, KeyStore, KeyStoreEntry, PrivateKey, PrivateKeyChain};
        let cert = Certificate::from_der(cert).unwrap();
        let key = PrivateKey::from_der(key_pkcs8).unwrap();
        let chain = PrivateKeyChain::new(vec![1u8; 20], key, [cert]);
        let mut ks = KeyStore::new();
        ks.add_entry("app", KeyStoreEntry::PrivateKeyChain(chain));
        ks.writer(password).write().unwrap()
    }

    #[test]
    fn missing_or_bad_material_names_the_variable() {
        let mut cfg = cfg_with(RSA_PKCS8);
        cfg.resolved_key = None;
        let e = load(&cfg).unwrap_err().to_string();
        assert!(
            e.contains("APP_KEY") && e.contains("RIGEL_SECRET_APP_KEY"),
            "{e}"
        );
        cfg.client_key_var = None;
        assert!(
            load(&cfg)
                .unwrap_err()
                .to_string()
                .contains("client_key_var")
        );
        for bad in [
            "not a key at all!",
            "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----",
        ] {
            let cfg = cfg_with(bad);
            let e = load(&cfg).unwrap_err().to_string();
            assert!(e.contains("APP_KEY") && !e.contains("AAAA"), "{e}");
        }
    }

    #[test]
    fn escaped_newlines_and_resolve_from_variables() {
        let one_line = RSA_PKCS8.trim().replace('\n', "\\n");
        assert!(load(&cfg_with(&one_line)).is_ok());

        let mut vars = VariableScopes::default();
        vars.environment.insert("APP_KEY".into(), RSA_PKCS8.into());
        let mut cfg = cfg_with("");
        cfg.resolved_key = None;
        resolve_key(&mut cfg, &vars);
        assert_eq!(cfg.resolved_key.as_ref().unwrap().key, RSA_PKCS8);
        // Not a key-signing config: nothing is resolved.
        let mut plain = cfg.clone();
        plain.resolved_key = None;
        plain.client_auth = OAuth2ClientAuth::BasicHeader;
        resolve_key(&mut plain, &vars);
        assert!(plain.resolved_key.is_none());
    }

    #[test]
    fn identity_step_round_trip() {
        let id = TokenIdentity {
            client_id: "app-1".into(),
            key_thumbprint: "x5t#S256:abc".into(),
            scope: "https://graph.microsoft.com/.default openid".into(),
        };
        let step = crate::steps::Step {
            kind: STEP_KIND.into(),
            name: STEP_NAME.into(),
            target: id.client_id.clone(),
            at_ms: 0,
            duration_ms: 0,
            ok: true,
            outcome: id.outcome(),
            artifact: None,
        };
        assert_eq!(TokenIdentity::from_step(&step), Some(id));
    }
}
