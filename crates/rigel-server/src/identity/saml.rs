//! SAML 2.0 service provider (one IdP per org): SP metadata, SP-initiated SSO (HTTP-Redirect
//! request, HTTP-POST response) and optional IdP-initiated SSO (off by default).
//!
//! Trust rules:
//! * the assertion must be covered by a valid XML signature from a configured IdP key
//!   ([`super::xmldsig`]); exactly one assertion is accepted, taken from the verified tree;
//! * issuer, audience, recipient, `NotBefore`/`NotOnOrAfter` (with a small clock skew) and
//!   `InResponseTo` (single-use, bound to the browser that started the flow) are enforced;
//! * assertion ids are remembered until they expire (replay cache in Postgres);
//! * accounts are keyed by (org, IdP entity id, NameID) and are **never** linked by email.

use std::collections::HashMap;

use axum::extract::{Form, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use super::groups;
use super::xmldsig::{Doc, DsigError, NS_DS, TrustedKey, cert_der, verify_all};
use crate::app::{AuditSlot, ClientIp, Shared};
use crate::auth::{self, AuthCtx, build_cookie, cookie_value};
use crate::crypto;
use crate::error::{ApiResult, AppError};
use crate::rbac::{self, Action, OrgRole, ResourceRef};

const NS_SAML: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
const NS_SAMLP: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
const NS_MD: &str = "urn:oasis:names:tc:SAML:2.0:metadata";
const BINDING_COOKIE: &str = "rigel_saml";
const REQUEST_TTL_SECS: f64 = 600.0;
const MAX_LIVE_REQUESTS_PER_ORG: i64 = 500;
/// Allowed clock difference between the IdP and this server.
pub const CLOCK_SKEW_SECS: i64 = 120;

/// What a response must satisfy.
pub struct Expect<'a> {
    /// The IdP's entity id (assertion `Issuer`).
    pub idp_entity_id: &'a str,
    /// This SP's entity id (the required `Audience`).
    pub sp_entity_id: &'a str,
    /// This SP's assertion consumer service URL (`Recipient`).
    pub acs_url: &'a str,
    /// Trusted IdP signing keys.
    pub keys: &'a [TrustedKey],
    /// Current time.
    pub now: DateTime<Utc>,
}

/// A validated assertion.
#[derive(Debug)]
pub struct Validated {
    /// Assertion id (replay cache key).
    pub id: String,
    /// `NameID` value.
    pub name_id: String,
    /// `InResponseTo` of the bearer confirmation.
    pub in_response_to: Option<String>,
    /// Latest moment the replay cache must remember the assertion.
    pub remember_until: DateTime<Utc>,
    /// Attribute name -> values.
    pub attrs: HashMap<String, Vec<String>>,
}

fn bad<T>(m: &str) -> Result<T, DsigError> {
    Err(DsigError(m.to_string()))
}

fn time(s: &str) -> Result<DateTime<Utc>, DsigError> {
    DateTime::parse_from_rfc3339(s.trim())
        .map(|d| d.with_timezone(&Utc))
        .map_err(|_| DsigError("bad timestamp".into()))
}

fn only(doc: &Doc, at: usize, ns: &str, local: &str) -> Result<usize, DsigError> {
    let v = doc.kids(at, ns, local);
    if v.len() == 1 {
        Ok(v[0])
    } else {
        Err(DsigError(format!("expected exactly one {local}")))
    }
}

/// Validate a SAML `Response` document. Pure: no I/O, time is injected.
pub fn validate_response(xml: &str, ex: &Expect<'_>) -> Result<Validated, DsigError> {
    let doc = Doc::parse(xml)?;
    if doc.elems[0].ns != NS_SAMLP || doc.elems[0].local != "Response" {
        return bad("root is not a SAML Response");
    }
    if !doc.all(NS_SAML, "EncryptedAssertion").is_empty()
        || !doc.all(NS_SAML, "EncryptedID").is_empty()
    {
        return bad("encrypted assertions are not supported");
    }
    let asserts = doc.all(NS_SAML, "Assertion");
    if asserts.len() != 1 {
        return bad("exactly one assertion is required");
    }
    let a = asserts[0];
    if doc.elems[a].parent != Some(0) {
        return bad("assertion must be a direct child of the response");
    }
    let covered = verify_all(&doc, ex.keys)?;
    if !covered.iter().any(|&c| c == a || c == 0) {
        return bad("the assertion is not signed");
    }

    // Response level (only used to refuse, never to grant).
    let status = only(&doc, 0, NS_SAMLP, "Status")?;
    let code = only(&doc, status, NS_SAMLP, "StatusCode")?;
    if doc.attr(code, "Value") != Some("urn:oasis:names:tc:SAML:2.0:status:Success") {
        return bad("IdP reported a failure");
    }
    if let Some(d) = doc.attr(0, "Destination")
        && d != ex.acs_url
    {
        return bad("wrong Destination");
    }

    // Assertion level: everything below is read from the verified tree.
    if doc.attr(a, "Version") != Some("2.0") {
        return bad("bad assertion version");
    }
    let id = doc.attr(a, "ID").unwrap_or("").to_string();
    if id.is_empty() || id.len() > 256 {
        return bad("bad assertion id");
    }
    let issued = time(doc.attr(a, "IssueInstant").unwrap_or(""))?;
    if issued > ex.now + Duration::seconds(CLOCK_SKEW_SECS) {
        return bad("assertion issued in the future");
    }
    let issuer = only(&doc, a, NS_SAML, "Issuer")?;
    if doc.text_only(issuer).as_deref().map(str::trim) != Some(ex.idp_entity_id) {
        return bad("wrong issuer");
    }
    let skew = Duration::seconds(CLOCK_SKEW_SECS);

    let cond = only(&doc, a, NS_SAML, "Conditions")?;
    if let Some(nb) = doc.attr(cond, "NotBefore")
        && ex.now + skew < time(nb)?
    {
        return bad("assertion not yet valid");
    }
    let nooa = time(
        doc.attr(cond, "NotOnOrAfter")
            .ok_or_else(|| DsigError("Conditions/NotOnOrAfter required".into()))?,
    )?;
    if ex.now - skew >= nooa {
        return bad("assertion expired");
    }
    let mut restrictions = 0;
    for k in doc.child_elems(cond) {
        let e = &doc.elems[k];
        if e.ns != NS_SAML {
            return bad("unknown condition");
        }
        match e.local.as_str() {
            "AudienceRestriction" => {
                restrictions += 1;
                let ok = doc
                    .kids(k, NS_SAML, "Audience")
                    .into_iter()
                    .any(|au| doc.text_only(au).as_deref().map(str::trim) == Some(ex.sp_entity_id));
                if !ok {
                    return bad("wrong audience");
                }
            }
            "OneTimeUse" | "ProxyRestriction" => {}
            _ => return bad("unknown condition"),
        }
    }
    if restrictions == 0 {
        return bad("an audience restriction is required");
    }

    let subject = only(&doc, a, NS_SAML, "Subject")?;
    let nid = only(&doc, subject, NS_SAML, "NameID")?;
    let name_id = doc
        .text_only(nid)
        .ok_or_else(|| DsigError("NameID must be plain text".into()))?;
    if name_id.is_empty() || name_id.len() > 512 {
        return bad("bad NameID");
    }
    let mut confirmed: Option<Option<String>> = None;
    let mut remember = nooa;
    for sc in doc.kids(subject, NS_SAML, "SubjectConfirmation") {
        if doc.attr(sc, "Method") != Some("urn:oasis:names:tc:SAML:2.0:cm:bearer") {
            continue;
        }
        let Ok(scd) = only(&doc, sc, NS_SAML, "SubjectConfirmationData") else {
            continue;
        };
        if doc.attr(scd, "Recipient") != Some(ex.acs_url) || doc.attr(scd, "NotBefore").is_some() {
            continue;
        }
        let Some(Ok(end)) = doc.attr(scd, "NotOnOrAfter").map(time) else {
            continue;
        };
        if ex.now - skew >= end {
            continue;
        }
        remember = remember.min(end);
        confirmed = Some(doc.attr(scd, "InResponseTo").map(str::to_string));
        break;
    }
    let Some(in_response_to) = confirmed else {
        return bad("no valid bearer subject confirmation");
    };
    if let (Some(r), Some(i)) = (doc.attr(0, "InResponseTo"), in_response_to.as_deref())
        && r != i
    {
        return bad("InResponseTo mismatch");
    }

    let mut attrs: HashMap<String, Vec<String>> = HashMap::new();
    for st in doc.kids(a, NS_SAML, "AttributeStatement") {
        for at in doc.kids(st, NS_SAML, "Attribute") {
            let Some(name) = doc.attr(at, "Name") else {
                continue;
            };
            let vals = doc
                .kids(at, NS_SAML, "AttributeValue")
                .into_iter()
                .filter_map(|v| doc.text_only(v))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            attrs.entry(name.to_string()).or_default().extend(vals);
        }
    }
    Ok(Validated {
        id,
        name_id,
        in_response_to,
        remember_until: remember + skew,
        attrs,
    })
}

// ------------------------------------------------------------- configuration

struct SamlCfg {
    org: Uuid,
    slug: String,
    idp_entity_id: String,
    sso_url: String,
    keys: Vec<TrustedKey>,
    allow_idp_initiated: bool,
    jit_enabled: bool,
    jit_role: OrgRole,
    email_attribute: String,
    name_attribute: String,
    groups_attribute: String,
}

fn sp_base(st: &Shared, slug: &str) -> String {
    format!(
        "{}/api/v1/saml/{slug}",
        st.cfg.public_url.trim_end_matches('/')
    )
}

fn sp_entity_id(st: &Shared, slug: &str) -> String {
    format!("{}/metadata", sp_base(st, slug))
}

fn acs_url(st: &Shared, slug: &str) -> String {
    format!("{}/acs", sp_base(st, slug))
}

async fn org_by_slug(st: &Shared, slug: &str) -> ApiResult<Uuid> {
    sqlx::query_scalar("SELECT id FROM orgs WHERE slug = $1")
        .bind(slug)
        .fetch_optional(&st.db)
        .await?
        .ok_or(AppError::NotFound)
}

async fn load_cfg(st: &Shared, slug: &str) -> ApiResult<SamlCfg> {
    let org = org_by_slug(st, slug).await?;
    let r = sqlx::query("SELECT * FROM org_saml WHERE org_id = $1")
        .bind(org)
        .fetch_optional(&st.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let certs: Vec<String> = r.try_get("idp_certs")?;
    let keys = certs
        .iter()
        .filter_map(|c| TrustedKey::from_cert_text(c).ok())
        .collect();
    Ok(SamlCfg {
        org,
        slug: slug.to_string(),
        idp_entity_id: r.try_get("idp_entity_id")?,
        sso_url: r.try_get("sso_url")?,
        keys,
        allow_idp_initiated: r.try_get("allow_idp_initiated")?,
        jit_enabled: r.try_get("jit_enabled")?,
        jit_role: OrgRole::parse(&r.try_get::<String, _>("jit_role")?).unwrap_or(OrgRole::Viewer),
        email_attribute: r.try_get("email_attribute")?,
        name_attribute: r.try_get("name_attribute")?,
        groups_attribute: r.try_get("groups_attribute")?,
    })
}

fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// SP metadata for an org (public; derived only from the slug and the public URL).
pub async fn metadata(State(st): State<Shared>, Path(slug): Path<String>) -> ApiResult<Response> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    org_by_slug(&st, &slug).await?;
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<md:EntityDescriptor xmlns:md=\"{NS_MD}\" entityID=\"{eid}\">\
<md:SPSSODescriptor AuthnRequestsSigned=\"false\" WantAssertionsSigned=\"true\" \
protocolSupportEnumeration=\"{NS_SAMLP}\">\
<md:NameIDFormat>urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress</md:NameIDFormat>\
<md:NameIDFormat>urn:oasis:names:tc:SAML:2.0:nameid-format:persistent</md:NameIDFormat>\
<md:AssertionConsumerService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" \
Location=\"{acs}\" index=\"0\" isDefault=\"true\"/>\
</md:SPSSODescriptor></md:EntityDescriptor>",
        eid = xml_esc(&sp_entity_id(&st, &slug)),
        acs = xml_esc(&acs_url(&st, &slug)),
    );
    let mut resp = xml.into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/samlmetadata+xml"),
    );
    Ok(resp)
}

/// A DEFLATE stream made of stored blocks (valid, uncompressed): enough for a small
/// `AuthnRequest` and free of a compression dependency.
fn deflate_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 8);
    let chunks: Vec<&[u8]> = if data.is_empty() {
        vec![&[][..]]
    } else {
        data.chunks(65_535).collect()
    };
    let n = chunks.len();
    for (i, c) in chunks.into_iter().enumerate() {
        out.push(u8::from(i + 1 == n));
        // chunks() bounds the length to u16::MAX.
        let len = u16::try_from(c.len()).unwrap_or(u16::MAX);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(c);
    }
    out
}

fn binding_cookie(st: &Shared, value: &str) -> HeaderValue {
    // The IdP posts back cross-site, so the cookie must travel on that POST.
    let same_site = if st.cfg.cookie_secure { "None" } else { "Lax" };
    build_cookie(
        BINDING_COOKIE,
        value,
        600,
        st.cfg.cookie_secure,
        same_site,
        "/api/v1/saml",
    )
}

/// SP-initiated login: redirect the browser to the IdP with a fresh `AuthnRequest`.
pub async fn login(
    State(st): State<Shared>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Path(slug): Path<String>,
) -> ApiResult<Response> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    if !st.sso_throttle.allow(&format!("ip:{ip}")) {
        return Err(AppError::TooManyRequests);
    }
    let cfg = load_cfg(&st, &slug).await?;
    sqlx::query("DELETE FROM saml_requests WHERE expires_at < now()")
        .execute(&st.db)
        .await?;
    let live: i64 = sqlx::query_scalar("SELECT count(*) FROM saml_requests WHERE org_id = $1")
        .bind(cfg.org)
        .fetch_one(&st.db)
        .await?;
    if live >= MAX_LIVE_REQUESTS_PER_ORG {
        return Err(AppError::TooManyRequests);
    }
    let request_id = format!("_{}", hex::encode(rand::random::<[u8; 16]>()));
    let binding = crypto::random_token(32);
    sqlx::query(
        "INSERT INTO saml_requests (request_id, org_id, binding_hash, expires_at)
         VALUES ($1,$2,$3, now() + make_interval(secs => $4))",
    )
    .bind(&request_id)
    .bind(cfg.org)
    .bind(crypto::sha256(&binding))
    .bind(REQUEST_TTL_SECS)
    .execute(&st.db)
    .await?;
    let authn = format!(
        "<samlp:AuthnRequest xmlns:samlp=\"{NS_SAMLP}\" xmlns:saml=\"{NS_SAML}\" ID=\"{request_id}\" \
Version=\"2.0\" IssueInstant=\"{now}\" Destination=\"{dest}\" \
ProtocolBinding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" \
AssertionConsumerServiceURL=\"{acs}\"><saml:Issuer>{sp}</saml:Issuer>\
<samlp:NameIDPolicy AllowCreate=\"true\"/></samlp:AuthnRequest>",
        now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
        dest = xml_esc(&cfg.sso_url),
        acs = xml_esc(&acs_url(&st, &cfg.slug)),
        sp = xml_esc(&sp_entity_id(&st, &cfg.slug)),
    );
    let mut url =
        url::Url::parse(&cfg.sso_url).map_err(|_| AppError::Internal("bad sso url".into()))?;
    url.query_pairs_mut()
        .append_pair("SAMLRequest", &B64.encode(deflate_stored(authn.as_bytes())));
    let mut resp = StatusCode::FOUND.into_response();
    resp.headers_mut().insert(
        header::LOCATION,
        HeaderValue::from_str(url.as_str())
            .map_err(|_| AppError::Internal("bad redirect".into()))?,
    );
    resp.headers_mut()
        .append(header::SET_COOKIE, binding_cookie(&st, &binding));
    Ok(resp)
}

/// Fields the IdP posts to the assertion consumer service.
#[derive(Deserialize)]
pub struct AcsForm {
    /// Base64 `Response` document.
    #[serde(rename = "SAMLResponse")]
    saml_response: String,
}

fn deny(slot: &AuditSlot, reason: &str, forbidden: bool) -> AppError {
    tracing::warn!(reason, "saml login denied");
    slot.update(|a| a.detail = Some(serde_json::json!({ "reason": reason })));
    if forbidden {
        AppError::forbidden("SSO login is not permitted for this account")
    } else {
        AppError::Unauthorized
    }
}

fn email_domain(email: &str) -> &str {
    email.rsplit('@').next().unwrap_or_default()
}

/// Assertion consumer service: validate the posted response and start a session.
pub async fn acs(
    State(st): State<Shared>,
    Extension(slot): Extension<AuditSlot>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Form(form): Form<AcsForm>,
) -> ApiResult<Response> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    slot.update(|a| {
        a.force = true;
        a.action = Some("auth.login.saml.failed".into());
    });
    if !st.sso_throttle.allow(&format!("ip:{ip}")) {
        return Err(AppError::TooManyRequests);
    }
    let cfg = load_cfg(&st, &slug).await?;
    slot.update(|a| a.chains = vec![cfg.org]);
    let raw = B64
        .decode(form.saml_response.split_whitespace().collect::<String>())
        .map_err(|_| deny(&slot, "bad_base64", false))?;
    let xml = String::from_utf8(raw).map_err(|_| deny(&slot, "bad_utf8", false))?;
    let sp = sp_entity_id(&st, &slug);
    let acs = acs_url(&st, &slug);
    let v = validate_response(
        &xml,
        &Expect {
            idp_entity_id: &cfg.idp_entity_id,
            sp_entity_id: &sp,
            acs_url: &acs,
            keys: &cfg.keys,
            now: Utc::now(),
        },
    )
    .map_err(|e| {
        tracing::debug!(error = %e, "saml validation failed");
        deny(&slot, "invalid_response", false)
    })?;

    sqlx::query("DELETE FROM saml_seen_assertions WHERE expires_at < now()")
        .execute(&st.db)
        .await?;
    let fresh = sqlx::query(
        "INSERT INTO saml_seen_assertions (org_id, assertion_hash, expires_at) VALUES ($1,$2,$3)
         ON CONFLICT DO NOTHING",
    )
    .bind(cfg.org)
    .bind(crypto::sha256(&v.id))
    .bind(v.remember_until)
    .execute(&st.db)
    .await?;
    if fresh.rows_affected() == 0 {
        return Err(deny(&slot, "replayed_assertion", false));
    }
    match &v.in_response_to {
        Some(req) => {
            let row = sqlx::query(
                "DELETE FROM saml_requests WHERE request_id = $1 AND org_id = $2
                 RETURNING binding_hash, (expires_at > now()) AS live",
            )
            .bind(req)
            .bind(cfg.org)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(|| deny(&slot, "unknown_in_response_to", false))?;
            if !row.try_get::<bool, _>("live")? {
                return Err(deny(&slot, "request_expired", false));
            }
            let binding = cookie_value(&headers, BINDING_COOKIE)
                .ok_or_else(|| deny(&slot, "missing_binding_cookie", false))?;
            let expected: Vec<u8> = row.try_get("binding_hash")?;
            if !crypto::ct_eq(
                &hex::encode(crypto::sha256(&binding)),
                &hex::encode(expected),
            ) {
                return Err(deny(&slot, "binding_mismatch", false));
            }
        }
        None if cfg.allow_idp_initiated => {}
        None => return Err(deny(&slot, "idp_initiated_disabled", true)),
    }

    let uid = provision(&st, &slot, &cfg, &v).await?;
    let groups: Vec<String> = v
        .attrs
        .get(&cfg.groups_attribute)
        .cloned()
        .unwrap_or_default();
    groups::sync_external(&st.db, cfg.org, uid, "saml", &groups).await?;

    let issuer = format!("saml:{}", cfg.idp_entity_id);
    let (sid, _csrf) =
        auth::create_session_for(&st, uid, "saml", Some(&issuer), Some(cfg.org)).await?;
    slot.update(|a| {
        a.actor_id = Some(uid);
        a.action = Some("auth.login.saml".into());
        a.detail = Some(serde_json::json!({ "idp": cfg.idp_entity_id }));
    });
    let mut resp = StatusCode::FOUND.into_response();
    resp.headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static("/"));
    resp.headers_mut()
        .append(header::SET_COOKIE, auth::session_cookie(&st, &sid));
    resp.headers_mut().append(
        header::SET_COOKIE,
        build_cookie(
            BINDING_COOKIE,
            "",
            0,
            st.cfg.cookie_secure,
            if st.cfg.cookie_secure { "None" } else { "Lax" },
            "/api/v1/saml",
        ),
    );
    Ok(resp)
}

async fn provision(st: &Shared, slot: &AuditSlot, cfg: &SamlCfg, v: &Validated) -> ApiResult<Uuid> {
    let provider = format!("saml:{}:{}", cfg.org, cfg.idp_entity_id);
    let first = |name: &str| v.attrs.get(name).and_then(|x| x.first()).cloned();
    // 1. Known identity.
    let known = sqlx::query(
        "SELECT u.id, u.disabled FROM identities i JOIN users u ON u.id = i.user_id
         WHERE i.provider = $1 AND i.subject = $2",
    )
    .bind(&provider)
    .bind(&v.name_id)
    .fetch_optional(&st.db)
    .await?;
    let email = first(&cfg.email_attribute)
        .or_else(|| v.name_id.contains('@').then(|| v.name_id.clone()))
        .and_then(|e| auth::normalize_email(&e).ok());
    let verified_domain = if let Some(e) = &email {
        sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM org_domains WHERE org_id = $1 AND domain = $2 AND verified_at IS NOT NULL",
        )
        .bind(cfg.org)
        .bind(email_domain(e))
        .fetch_optional(&st.db)
        .await?
        .is_some()
    } else {
        false
    };
    let uid = if let Some(r) = known {
        if r.try_get::<bool, _>("disabled")? {
            return Err(deny(slot, "user_disabled", true));
        }
        r.try_get::<Uuid, _>("id")?
    } else {
        // 2. A user the org's own SCIM provisioned for exactly this NameID (the account
        //    was created for this org, so no pre-existing account can be taken over).
        let scim = sqlx::query(
            "SELECT s.user_id, u.disabled FROM scim_users s JOIN users u ON u.id = s.user_id
             WHERE s.org_id = $1 AND s.created_user AND s.active
               AND (lower(s.user_name) = lower($2) OR s.external_id = $2)
               AND NOT EXISTS (SELECT 1 FROM identities i WHERE i.user_id = s.user_id AND i.provider = $3)",
        )
        .bind(cfg.org)
        .bind(&v.name_id)
        .bind(&provider)
        .fetch_optional(&st.db)
        .await?;
        if let Some(r) = scim {
            if r.try_get::<bool, _>("disabled")? {
                return Err(deny(slot, "user_disabled", true));
            }
            let uid: Uuid = r.try_get("user_id")?;
            link_identity(st, uid, &provider, &v.name_id, email.as_deref()).await?;
            uid
        } else {
            // 3. Just-in-time provisioning (verified domain only, never linking by email).
            let Some(email) = email else {
                return Err(deny(slot, "no_email", true));
            };
            let exists: Option<i32> = sqlx::query_scalar("SELECT 1 FROM users WHERE email = $1")
                .bind(&email)
                .fetch_optional(&st.db)
                .await?;
            if exists.is_some() {
                return Err(deny(slot, "account_exists_not_linked", true));
            }
            if !cfg.jit_enabled || !verified_domain {
                return Err(deny(slot, "jit_not_permitted", true));
            }
            let domains: Vec<String> =
                sqlx::query_scalar("SELECT allowed_domains FROM orgs WHERE id = $1")
                    .bind(cfg.org)
                    .fetch_one(&st.db)
                    .await?;
            if !domains.is_empty() && !domains.iter().any(|d| d == email_domain(&email)) {
                return Err(deny(slot, "domain_not_allowed", true));
            }
            let uid = Uuid::new_v4();
            let name = first(&cfg.name_attribute).unwrap_or_else(|| email.clone());
            let mut tx = st.db.begin().await?;
            sqlx::query(
                "INSERT INTO users (id, email, name, email_verified) VALUES ($1,$2,$3,true)",
            )
            .bind(uid)
            .bind(&email)
            .bind(name.chars().take(100).collect::<String>())
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO identities (id, user_id, provider, subject, login, email, email_verified)
                 VALUES ($1,$2,$3,$4,$5,$6,true)",
            )
            .bind(Uuid::new_v4())
            .bind(uid)
            .bind(&provider)
            .bind(&v.name_id)
            .bind(&v.name_id)
            .bind(&email)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO org_members (org_id, user_id, role, source) VALUES ($1,$2,$3,'saml')",
            )
            .bind(cfg.org)
            .bind(uid)
            .bind(cfg.jit_role.as_str())
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            uid
        }
    };
    // Membership must exist (JIT for a known identity that was removed needs a verified domain).
    let member: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM org_members WHERE org_id = $1 AND user_id = $2")
            .bind(cfg.org)
            .bind(uid)
            .fetch_optional(&st.db)
            .await?;
    if member.is_none() {
        // Group grants (applied after the login) may create one; otherwise JIT rules apply.
        let in_scim: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM scim_users WHERE org_id = $1 AND user_id = $2")
                .bind(cfg.org)
                .bind(uid)
                .fetch_optional(&st.db)
                .await?;
        if in_scim.is_some() {
            return Err(deny(slot, "deprovisioned", true));
        }
        if !cfg.jit_enabled || !verified_domain {
            return Err(deny(slot, "jit_not_permitted", true));
        }
        sqlx::query(
            "INSERT INTO org_members (org_id, user_id, role, source) VALUES ($1,$2,$3,'saml')
             ON CONFLICT DO NOTHING",
        )
        .bind(cfg.org)
        .bind(uid)
        .bind(cfg.jit_role.as_str())
        .execute(&st.db)
        .await?;
    }
    Ok(uid)
}

async fn link_identity(
    st: &Shared,
    uid: Uuid,
    provider: &str,
    subject: &str,
    email: Option<&str>,
) -> ApiResult<()> {
    sqlx::query(
        "INSERT INTO identities (id, user_id, provider, subject, login, email, email_verified)
         VALUES ($1,$2,$3,$4,$4,$5,true) ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(uid)
    .bind(provider)
    .bind(subject)
    .bind(email)
    .execute(&st.db)
    .await?;
    Ok(())
}

// ------------------------------------------------------------- admin API

/// SAML configuration request.
#[derive(Debug, Deserialize)]
pub struct PutSaml {
    /// IdP metadata XML (alternative to the explicit fields below).
    pub idp_metadata_xml: Option<String>,
    /// IdP entity id.
    pub idp_entity_id: Option<String>,
    /// IdP single sign-on URL (HTTP-Redirect binding).
    pub sso_url: Option<String>,
    /// IdP signing certificates (PEM or base64 DER).
    pub certificates: Option<Vec<String>>,
    /// Accept unsolicited (IdP-initiated) responses; default false.
    pub allow_idp_initiated: Option<bool>,
    /// Create users on first login (verified domains only); default true.
    pub jit_enabled: Option<bool>,
    /// JIT role (admin, member or viewer; default viewer).
    pub jit_role: Option<OrgRole>,
    /// Attribute carrying the email (default `email`).
    pub email_attribute: Option<String>,
    /// Attribute carrying the display name (default `name`).
    pub name_attribute: Option<String>,
    /// Attribute carrying group names (default `groups`).
    pub groups_attribute: Option<String>,
}

/// SAML configuration as returned (public data only).
#[derive(Debug, Serialize)]
pub struct SamlOut {
    /// IdP entity id.
    pub idp_entity_id: String,
    /// IdP SSO URL.
    pub sso_url: String,
    /// SHA-256 fingerprints of the trusted signing certificates.
    pub certificate_fingerprints: Vec<String>,
    /// IdP-initiated SSO accepted.
    pub allow_idp_initiated: bool,
    /// JIT enabled.
    pub jit_enabled: bool,
    /// JIT role.
    pub jit_role: String,
    /// SP entity id to register with the IdP.
    pub sp_entity_id: String,
    /// ACS URL to register with the IdP.
    pub acs_url: String,
    /// SP metadata URL.
    pub metadata_url: String,
}

fn fingerprint(b64: &str) -> String {
    cert_der(b64).map_or_else(
        |_| "invalid".into(),
        |d| hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&d)),
    )
}

async fn out(st: &Shared, org: Uuid) -> ApiResult<SamlOut> {
    let slug: String = sqlx::query_scalar("SELECT slug FROM orgs WHERE id = $1")
        .bind(org)
        .fetch_one(&st.db)
        .await?;
    let r = sqlx::query("SELECT * FROM org_saml WHERE org_id = $1")
        .bind(org)
        .fetch_optional(&st.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let certs: Vec<String> = r.try_get("idp_certs")?;
    Ok(SamlOut {
        idp_entity_id: r.try_get("idp_entity_id")?,
        sso_url: r.try_get("sso_url")?,
        certificate_fingerprints: certs.iter().map(|c| fingerprint(c)).collect(),
        allow_idp_initiated: r.try_get("allow_idp_initiated")?,
        jit_enabled: r.try_get("jit_enabled")?,
        jit_role: r.try_get("jit_role")?,
        sp_entity_id: sp_entity_id(st, &slug),
        acs_url: acs_url(st, &slug),
        metadata_url: format!("{}/metadata", sp_base(st, &slug)),
    })
}

/// Entity id, SSO URL and signing certificates from IdP metadata.
fn parse_idp_metadata(xml: &str) -> Result<(String, String, Vec<String>), AppError> {
    let bad = |m: &str| AppError::bad(format!("IdP metadata: {m}"));
    let doc = Doc::parse(xml).map_err(|e| bad(&e.0))?;
    let root = &doc.elems[0];
    if root.ns != NS_MD || root.local != "EntityDescriptor" {
        return Err(bad("root must be an EntityDescriptor"));
    }
    let entity = doc.attr(0, "entityID").ok_or_else(|| bad("no entityID"))?;
    let idp = doc.kids(0, NS_MD, "IDPSSODescriptor");
    let [idp] = idp[..] else {
        return Err(bad("exactly one IDPSSODescriptor required"));
    };
    let sso = doc
        .kids(idp, NS_MD, "SingleSignOnService")
        .into_iter()
        .find(|&s| {
            doc.attr(s, "Binding") == Some("urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect")
        })
        .and_then(|s| doc.attr(s, "Location"))
        .ok_or_else(|| bad("no HTTP-Redirect SingleSignOnService"))?;
    let mut certs = vec![];
    for kd in doc.kids(idp, NS_MD, "KeyDescriptor") {
        if matches!(doc.attr(kd, "use"), Some("encryption")) {
            continue;
        }
        for c in doc.all(NS_DS, "X509Certificate") {
            if doc.is_within(c, kd)
                && let Some(t) = doc.text_only(c)
            {
                certs.push(t);
            }
        }
    }
    Ok((entity.to_string(), sso.to_string(), certs))
}

fn sso_url_ok(st: &Shared, s: &str) -> bool {
    url::Url::parse(s).is_ok_and(|u| {
        u.username().is_empty()
            && u.password().is_none()
            && u.fragment().is_none()
            && u.host_str().is_some()
            && (u.scheme() == "https" || (u.scheme() == "http" && st.cfg.allow_insecure_idp))
    })
}

fn attr_name(s: Option<String>, default: &str) -> Result<String, AppError> {
    let s = s.unwrap_or_else(|| default.to_string());
    if s.is_empty() || s.len() > 300 {
        return Err(AppError::bad("attribute names must be 1 to 300 characters"));
    }
    Ok(s)
}

/// Read the org's SAML configuration (owner only).
pub async fn get_config(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<SamlOut>> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    Ok(Json(out(&st, org).await?))
}

/// Create or replace the org's SAML configuration (owner only, interactive session).
pub async fn put_config(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<PutSaml>,
) -> ApiResult<Json<SamlOut>> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    ctx.require_session()?;
    let (entity, sso, certs) = if let Some(xml) = &req.idp_metadata_xml {
        parse_idp_metadata(xml)?
    } else {
        (
            req.idp_entity_id.clone().unwrap_or_default(),
            req.sso_url.clone().unwrap_or_default(),
            req.certificates.clone().unwrap_or_default(),
        )
    };
    if entity.is_empty() || entity.len() > 1024 {
        return Err(AppError::bad("idp_entity_id is required"));
    }
    if !sso_url_ok(&st, &sso) {
        return Err(AppError::bad("sso_url must be an https URL"));
    }
    if certs.is_empty() || certs.len() > 5 {
        return Err(AppError::bad(
            "1 to 5 IdP signing certificates are required",
        ));
    }
    let mut stored = vec![];
    for c in &certs {
        let der = cert_der(c).map_err(|e| AppError::bad(e.0))?;
        TrustedKey::from_cert_der(&der).map_err(|e| AppError::bad(e.0))?;
        stored.push(B64.encode(der));
    }
    let jit_role = req.jit_role.unwrap_or(OrgRole::Viewer);
    if matches!(jit_role, OrgRole::Owner | OrgRole::ServiceAccount) {
        return Err(AppError::bad("jit_role cannot be owner"));
    }
    sqlx::query(
        "INSERT INTO org_saml (org_id, idp_entity_id, sso_url, idp_certs, allow_idp_initiated,
            jit_enabled, jit_role, email_attribute, name_attribute, groups_attribute)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
         ON CONFLICT (org_id) DO UPDATE SET idp_entity_id = EXCLUDED.idp_entity_id,
            sso_url = EXCLUDED.sso_url, idp_certs = EXCLUDED.idp_certs,
            allow_idp_initiated = EXCLUDED.allow_idp_initiated, jit_enabled = EXCLUDED.jit_enabled,
            jit_role = EXCLUDED.jit_role, email_attribute = EXCLUDED.email_attribute,
            name_attribute = EXCLUDED.name_attribute, groups_attribute = EXCLUDED.groups_attribute,
            updated_at = now()",
    )
    .bind(org)
    .bind(&entity)
    .bind(&sso)
    .bind(&stored)
    .bind(req.allow_idp_initiated.unwrap_or(false))
    .bind(req.jit_enabled.unwrap_or(true))
    .bind(jit_role.as_str())
    .bind(attr_name(req.email_attribute, "email")?)
    .bind(attr_name(req.name_attribute, "name")?)
    .bind(attr_name(req.groups_attribute, "groups")?)
    .execute(&st.db)
    .await?;
    ctx.slot.update(|a| {
        a.action = Some("saml.config.put".into());
        a.detail = Some(serde_json::json!({
            "idp": entity,
            "fingerprints": stored.iter().map(|c| fingerprint(c)).collect::<Vec<_>>(),
        }));
    });
    Ok(Json(out(&st, org).await?))
}

/// Remove the org's SAML configuration (owner only).
pub async fn delete_config(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<StatusCode> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    ctx.require_session()?;
    let r = sqlx::query("DELETE FROM org_saml WHERE org_id = $1")
        .bind(org)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    ctx.slot
        .update(|a| a.action = Some("saml.config.delete".into()));
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_deflate_roundtrips_structure() {
        let d = deflate_stored(b"hello");
        assert_eq!(d[0], 1);
        assert_eq!(u16::from_le_bytes([d[1], d[2]]), 5);
        assert_eq!(u16::from_le_bytes([d[3], d[4]]), !5u16);
        assert_eq!(&d[5..], b"hello");
        let big = deflate_stored(&vec![0u8; 70_000]);
        assert_eq!(big[0], 0);
        assert_eq!(big.len(), 70_000 + 10);
    }
}
