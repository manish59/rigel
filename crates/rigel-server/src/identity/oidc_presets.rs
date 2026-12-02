//! OIDC provider presets (Okta, Entra ID, Keycloak, Auth0, generic) and group-claim mapping.
//!
//! A preset turns a few provider-specific parameters into the issuer URL and records which
//! claim carries group names. [`extract_groups`] reads that claim from verified ID-token
//! claims; the caller feeds the result to [`super::groups::sync_external`] with provider
//! `oidc`.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::app::Shared;
use crate::auth::AuthCtx;
use crate::crypto;
use crate::error::{ApiResult, AppError};
use crate::oidc::issuer_ok_with;
use crate::rbac::{self, Action, OrgRole, ResourceRef};

/// A known provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Preset {
    /// Preset id.
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// Parameters the preset needs.
    pub params: &'static [&'static str],
    /// Claim that carries group names unless overridden.
    pub groups_claim: &'static str,
    /// What to configure at the provider.
    pub note: &'static str,
}

/// All presets.
pub const PRESETS: &[Preset] = &[
    Preset {
        id: "okta",
        name: "Okta",
        params: &["domain", "authorization_server"],
        groups_claim: "groups",
        note: "Add a `groups` claim to the authorization server (filter: matches regex .*). \
               authorization_server defaults to `default`; use `org` for the org server.",
    },
    Preset {
        id: "entra",
        name: "Microsoft Entra ID",
        params: &["tenant"],
        groups_claim: "groups",
        note: "Use the tenant id or domain, never `common`. Add the `groups` optional claim \
               (group object ids); users in more than 200 groups get an overage marker and \
               no group list.",
    },
    Preset {
        id: "keycloak",
        name: "Keycloak",
        params: &["host", "realm"],
        groups_claim: "groups",
        note: "Add a `Group Membership` mapper to the client scope with token claim name `groups`.",
    },
    Preset {
        id: "auth0",
        name: "Auth0",
        params: &["domain"],
        groups_claim: "https://rigel/groups",
        note: "Auth0 only passes namespaced custom claims: add a post-login Action that sets \
               the namespaced groups claim on the ID token.",
    },
    Preset {
        id: "generic",
        name: "Generic OIDC",
        params: &["issuer"],
        groups_claim: "groups",
        note: "Any OpenID Connect provider with discovery.",
    },
];

/// Look up a preset by id.
pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

fn host_ok(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 253
        && h.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        })
}

fn simple_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Resolve the issuer URL of a preset from its parameters.
pub fn resolve_issuer(p: &Preset, params: &HashMap<String, String>) -> Result<String, String> {
    let get = |k: &str| params.get(k).map(|s| s.trim()).unwrap_or("");
    let need = |k: &str| -> Result<String, String> {
        let v = get(k);
        if v.is_empty() {
            Err(format!("parameter `{k}` is required"))
        } else {
            Ok(v.to_string())
        }
    };
    match p.id {
        "okta" => {
            let d = need("domain")?.to_ascii_lowercase();
            if !host_ok(&d) {
                return Err("domain must be a host name".into());
            }
            let org_server = get("authorization_server");
            Ok(match org_server {
                "org" => format!("https://{d}"),
                "" => format!("https://{d}/oauth2/default"),
                s if simple_ok(s) => format!("https://{d}/oauth2/{s}"),
                _ => return Err("invalid authorization_server".into()),
            })
        }
        "entra" => {
            let t = need("tenant")?.to_ascii_lowercase();
            if matches!(t.as_str(), "common" | "organizations" | "consumers") {
                return Err(
                    "use your own tenant id or domain: multi-tenant endpoints cannot be validated"
                        .into(),
                );
            }
            if !simple_ok(&t) {
                return Err("invalid tenant".into());
            }
            Ok(format!("https://login.microsoftonline.com/{t}/v2.0"))
        }
        "keycloak" => {
            let h = need("host")?.to_ascii_lowercase();
            let r = need("realm")?;
            if !host_ok(h.split(':').next().unwrap_or("")) || !simple_ok(&r) {
                return Err("invalid host or realm".into());
            }
            Ok(format!("https://{h}/realms/{r}"))
        }
        "auth0" => {
            let d = need("domain")?.to_ascii_lowercase();
            if !host_ok(&d) {
                return Err("domain must be a host name".into());
            }
            // Auth0's issuer carries a trailing slash.
            Ok(format!("https://{d}/"))
        }
        "generic" => need("issuer"),
        _ => Err("unknown preset".into()),
    }
}

/// Group names from verified ID-token claims. `path` is a claim name, or a dotted path
/// into nested objects (`realm_access.roles`); a claim whose name contains dots is tried
/// verbatim first (Auth0 namespaces are URLs). Values may be an array or one string.
pub fn extract_groups(claims: &Value, path: &str) -> Vec<String> {
    let mut cur = claims.get(path);
    if cur.is_none() {
        let mut node = Some(claims);
        for seg in path.split('.') {
            node = node.and_then(|n| n.get(seg));
        }
        cur = node;
    }
    let mut out: Vec<String> = match cur {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => vec![],
    };
    out.retain(|s| !s.is_empty() && s.len() <= 500);
    out.sort();
    out.dedup();
    out.truncate(1000);
    out
}

/// List presets (public).
pub async fn list_presets() -> Json<&'static [Preset]> {
    Json(PRESETS)
}

/// Apply-preset request.
#[derive(Debug, Deserialize)]
pub struct ApplyPreset {
    /// Preset id.
    pub preset: String,
    /// Preset parameters.
    #[serde(default)]
    pub params: HashMap<String, String>,
    /// OAuth client id.
    pub client_id: String,
    /// OAuth client secret (stored encrypted, never returned).
    pub client_secret: String,
    /// JIT role (default viewer).
    pub jit_role: Option<OrgRole>,
    /// Claim carrying group names (default: the preset's).
    pub groups_claim: Option<String>,
}

/// Result of applying a preset.
#[derive(Debug, Serialize)]
pub struct AppliedPreset {
    /// Issuer that was configured.
    pub issuer: String,
    /// Claim that carries group names.
    pub groups_claim: String,
}

/// Configure the org's OIDC from a preset (owner only, interactive session).
pub async fn apply(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<ApplyPreset>,
) -> ApiResult<Json<AppliedPreset>> {
    if !st.cfg.enterprise_org_sso {
        return Err(AppError::NotFound);
    }
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    ctx.require_session()?;
    let p = preset(&req.preset).ok_or_else(|| AppError::bad("unknown preset"))?;
    let issuer = resolve_issuer(p, &req.params).map_err(AppError::bad)?;
    if !issuer_ok_with(&issuer, st.cfg.allow_insecure_idp, &st.cfg.outbound_allow) {
        return Err(AppError::bad(
            "issuer must be an https URL on a public host, without query or credentials",
        ));
    }
    if req.client_id.trim().is_empty()
        || req.client_id.len() > 512
        || req.client_secret.is_empty()
        || req.client_secret.len() > 2048
    {
        return Err(AppError::bad("client_id and client_secret are required"));
    }
    let jit_role = req.jit_role.unwrap_or(OrgRole::Viewer);
    if matches!(jit_role, OrgRole::Owner | OrgRole::ServiceAccount) {
        return Err(AppError::bad("jit_role cannot be owner"));
    }
    let claim = req
        .groups_claim
        .clone()
        .unwrap_or_else(|| p.groups_claim.to_string());
    if claim.is_empty() || claim.len() > 300 {
        return Err(AppError::bad("groups_claim must be 1 to 300 characters"));
    }
    let enc = crypto::encrypt(&st.cfg.secret_key, org.as_bytes(), &req.client_secret)?;
    let mut tx = st.db.begin().await?;
    sqlx::query(
        "INSERT INTO org_oidc (org_id, issuer, client_id, client_secret_enc, jit_role, jit_enabled)
         VALUES ($1,$2,$3,$4,$5,true)
         ON CONFLICT (org_id) DO UPDATE SET issuer = EXCLUDED.issuer, client_id = EXCLUDED.client_id,
           client_secret_enc = EXCLUDED.client_secret_enc, jit_role = EXCLUDED.jit_role",
    )
    .bind(org)
    .bind(&issuer)
    .bind(req.client_id.trim())
    .bind(&enc)
    .bind(jit_role.as_str())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO org_oidc_groups (org_id, preset, groups_claim) VALUES ($1,$2,$3)
         ON CONFLICT (org_id) DO UPDATE SET preset = EXCLUDED.preset, groups_claim = EXCLUDED.groups_claim",
    )
    .bind(org)
    .bind(p.id)
    .bind(&claim)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    st.idp_cache.invalidate(org);
    ctx.slot.update(|a| {
        a.action = Some("oidc.preset.apply".into());
        a.detail = Some(serde_json::json!({ "preset": p.id, "issuer": issuer }));
    });
    Ok(Json(AppliedPreset {
        issuer,
        groups_claim: claim,
    }))
}

/// The claim that carries group names for an org (None when not configured).
pub async fn groups_claim(st: &Shared, org: Uuid) -> ApiResult<Option<String>> {
    Ok(
        sqlx::query("SELECT groups_claim FROM org_oidc_groups WHERE org_id = $1")
            .bind(org)
            .fetch_optional(&st.db)
            .await?
            .map(|r| r.try_get("groups_claim"))
            .transpose()?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn issuers() {
        let r = |id, m| resolve_issuer(preset(id).unwrap(), &m);
        assert_eq!(
            r("okta", p(&[("domain", "dev-1.okta.com")])).unwrap(),
            "https://dev-1.okta.com/oauth2/default"
        );
        assert_eq!(
            r(
                "okta",
                p(&[
                    ("domain", "dev-1.okta.com"),
                    ("authorization_server", "org")
                ])
            )
            .unwrap(),
            "https://dev-1.okta.com"
        );
        assert_eq!(
            r(
                "entra",
                p(&[("tenant", "72f988bf-86f1-41af-91ab-2d7cd011db47")])
            )
            .unwrap(),
            "https://login.microsoftonline.com/72f988bf-86f1-41af-91ab-2d7cd011db47/v2.0"
        );
        assert!(r("entra", p(&[("tenant", "common")])).is_err());
        assert_eq!(
            r(
                "keycloak",
                p(&[("host", "sso.example.com:8443"), ("realm", "acme")])
            )
            .unwrap(),
            "https://sso.example.com:8443/realms/acme"
        );
        assert_eq!(
            r("auth0", p(&[("domain", "acme.eu.auth0.com")])).unwrap(),
            "https://acme.eu.auth0.com/"
        );
        assert!(r("okta", p(&[("domain", "evil.com/../x")])).is_err());
        assert!(r("okta", p(&[])).is_err());
        assert_eq!(
            r("generic", p(&[("issuer", "https://i.example")])).unwrap(),
            "https://i.example"
        );
    }

    #[test]
    fn group_claims() {
        let c = json!({
            "groups": ["b", "a", "a"],
            "realm_access": { "roles": ["admin"] },
            "https://rigel/groups": ["x"],
            "one": "solo",
        });
        assert_eq!(extract_groups(&c, "groups"), ["a", "b"]);
        assert_eq!(extract_groups(&c, "realm_access.roles"), ["admin"]);
        assert_eq!(extract_groups(&c, "https://rigel/groups"), ["x"]);
        assert_eq!(extract_groups(&c, "one"), ["solo"]);
        assert!(extract_groups(&c, "missing").is_empty());
    }
}
