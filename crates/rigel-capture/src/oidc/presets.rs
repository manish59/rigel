//! Provider presets: the endpoint names and claim shapes of real identity
//! providers, served under one path prefix each (`/google`, `/entra/...`).
//!
//! An app written against a provider's library keeps working when only the
//! issuer (or base URL) changes. No provider branding is used anywhere.

use serde_json::{Map, Value, json};

use super::UserCfg;

/// Which provider's shape to imitate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Preset {
    /// Google Identity (OIDC).
    Google,
    /// Microsoft Entra ID v2.0 (OIDC).
    Entra,
    /// GitHub OAuth apps (OAuth2, no OIDC).
    Github,
    /// Auth0 (OIDC).
    Auth0,
    /// Okta custom authorization server `default` (OIDC).
    Okta,
    /// Keycloak realm `rigel` (OIDC).
    Keycloak,
    /// Amazon Cognito user pool (OIDC).
    Cognito,
    /// A plain OpenID Connect provider.
    Generic,
}

/// Fixed test tenant of the Entra preset.
pub const ENTRA_TENANT: &str = "00000000-0000-4000-8000-00000000a11c";
/// Fixed user pool id of the Cognito preset.
pub const COGNITO_POOL: &str = "us-east-1_RigelTest";

/// Server paths of one preset (absolute, starting with `/`).
#[derive(Debug, Clone)]
pub struct Endpoints {
    /// Path of the issuer (`iss` is the server base plus this).
    pub issuer: String,
    /// Authorization endpoint.
    pub authorize: String,
    /// Token endpoint.
    pub token: String,
    /// UserInfo endpoint (GitHub: `/user`).
    pub userinfo: String,
    /// JWK Set (none for GitHub).
    pub jwks: Option<String>,
    /// Revocation endpoint, when the real provider has one.
    pub revoke: Option<String>,
    /// RP-initiated logout, when the real provider has one.
    pub end_session: Option<String>,
    /// Token introspection, when the real provider has one.
    pub introspect: Option<String>,
}

impl Preset {
    /// Every preset.
    pub const ALL: [Preset; 8] = [
        Preset::Google,
        Preset::Entra,
        Preset::Github,
        Preset::Auth0,
        Preset::Okta,
        Preset::Keycloak,
        Preset::Cognito,
        Preset::Generic,
    ];

    /// Short name used in paths, config and scripts.
    pub fn slug(self) -> &'static str {
        match self {
            Preset::Google => "google",
            Preset::Entra => "entra",
            Preset::Github => "github",
            Preset::Auth0 => "auth0",
            Preset::Okta => "okta",
            Preset::Keycloak => "keycloak",
            Preset::Cognito => "cognito",
            Preset::Generic => "generic",
        }
    }

    /// Display name ("compatible with ..."; never a logo or brand page).
    pub fn label(self) -> &'static str {
        match self {
            Preset::Google => "Google",
            Preset::Entra => "Microsoft Entra ID",
            Preset::Github => "GitHub",
            Preset::Auth0 => "Auth0",
            Preset::Okta => "Okta",
            Preset::Keycloak => "Keycloak",
            Preset::Cognito => "Amazon Cognito",
            Preset::Generic => "Generic OIDC",
        }
    }

    /// Parse a slug (`google`, `microsoft`/`azure` for Entra, ...).
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "google" => Preset::Google,
            "entra" | "microsoft" | "azure" | "azuread" => Preset::Entra,
            "github" => Preset::Github,
            "auth0" => Preset::Auth0,
            "okta" => Preset::Okta,
            "keycloak" => Preset::Keycloak,
            "cognito" => Preset::Cognito,
            "generic" | "oidc" => Preset::Generic,
            _ => return None,
        })
    }

    /// True for OpenID Connect presets (all but GitHub).
    pub fn is_oidc(self) -> bool {
        self != Preset::Github
    }

    /// The preset's paths on the server.
    pub fn endpoints(self) -> Endpoints {
        let s = |v: &str| v.to_owned();
        match self {
            Preset::Google => Endpoints {
                issuer: s("/google"),
                authorize: s("/google/o/oauth2/v2/auth"),
                token: s("/google/token"),
                userinfo: s("/google/v1/userinfo"),
                jwks: Some(s("/google/oauth2/v3/certs")),
                revoke: Some(s("/google/revoke")),
                end_session: None,
                introspect: None,
            },
            Preset::Entra => {
                let b = format!("/entra/{ENTRA_TENANT}");
                Endpoints {
                    issuer: format!("{b}/v2.0"),
                    authorize: format!("{b}/oauth2/v2.0/authorize"),
                    token: format!("{b}/oauth2/v2.0/token"),
                    userinfo: s("/entra/oidc/userinfo"),
                    jwks: Some(format!("{b}/discovery/v2.0/keys")),
                    revoke: None,
                    end_session: Some(format!("{b}/oauth2/v2.0/logout")),
                    introspect: None,
                }
            }
            Preset::Github => Endpoints {
                issuer: s("/github"),
                authorize: s("/github/login/oauth/authorize"),
                token: s("/github/login/oauth/access_token"),
                userinfo: s("/github/user"),
                jwks: None,
                revoke: None,
                end_session: None,
                introspect: None,
            },
            Preset::Auth0 => Endpoints {
                issuer: s("/auth0/"),
                authorize: s("/auth0/authorize"),
                token: s("/auth0/oauth/token"),
                userinfo: s("/auth0/userinfo"),
                jwks: Some(s("/auth0/.well-known/jwks.json")),
                revoke: Some(s("/auth0/oauth/revoke")),
                end_session: Some(s("/auth0/oidc/logout")),
                introspect: None,
            },
            Preset::Okta => {
                let b = "/okta/oauth2/default";
                Endpoints {
                    issuer: s(b),
                    authorize: format!("{b}/v1/authorize"),
                    token: format!("{b}/v1/token"),
                    userinfo: format!("{b}/v1/userinfo"),
                    jwks: Some(format!("{b}/v1/keys")),
                    revoke: Some(format!("{b}/v1/revoke")),
                    end_session: Some(format!("{b}/v1/logout")),
                    introspect: Some(format!("{b}/v1/introspect")),
                }
            }
            Preset::Keycloak => {
                let r = "/keycloak/realms/rigel";
                let b = format!("{r}/protocol/openid-connect");
                Endpoints {
                    issuer: s(r),
                    authorize: format!("{b}/auth"),
                    token: format!("{b}/token"),
                    userinfo: format!("{b}/userinfo"),
                    jwks: Some(format!("{b}/certs")),
                    revoke: Some(format!("{b}/revoke")),
                    end_session: Some(format!("{b}/logout")),
                    introspect: Some(format!("{b}/token/introspect")),
                }
            }
            Preset::Cognito => Endpoints {
                issuer: format!("/cognito/{COGNITO_POOL}"),
                authorize: s("/cognito/oauth2/authorize"),
                token: s("/cognito/oauth2/token"),
                userinfo: s("/cognito/oauth2/userInfo"),
                jwks: Some(format!("/cognito/{COGNITO_POOL}/.well-known/jwks.json")),
                revoke: Some(s("/cognito/oauth2/revoke")),
                end_session: Some(s("/cognito/logout")),
                introspect: None,
            },
            Preset::Generic => Endpoints {
                issuer: s("/generic"),
                authorize: s("/generic/authorize"),
                token: s("/generic/token"),
                userinfo: s("/generic/userinfo"),
                jwks: Some(s("/generic/jwks")),
                revoke: Some(s("/generic/revoke")),
                end_session: Some(s("/generic/logout")),
                introspect: Some(s("/generic/introspect")),
            },
        }
    }

    /// Path of the discovery document (none for GitHub).
    pub fn discovery_path(self) -> Option<String> {
        self.is_oidc().then(|| {
            let iss = self.endpoints().issuer;
            format!(
                "{}/.well-known/openid-configuration",
                iss.trim_end_matches('/')
            )
        })
    }

    /// Google and GitHub hand out opaque access tokens; the others JWTs.
    pub fn jwt_access_token(self) -> bool {
        !matches!(self, Preset::Google | Preset::Github)
    }

    /// The ID token claims for `user` beyond `iss`, `aud`, `iat`, `exp`, `nonce`.
    pub fn user_claims(
        self,
        user: &UserCfg,
        client_id: &str,
        hd: Option<&str>,
    ) -> Map<String, Value> {
        let mut c = Map::new();
        let mut put = |k: &str, v: Value| {
            if !v.is_null() {
                c.insert(k.to_owned(), v);
            }
        };
        let email = || user.email.clone().map_or(Value::Null, Value::from);
        let verified = || {
            if user.email.is_some() {
                json!(user.email_verified)
            } else {
                Value::Null
            }
        };
        let opt = |v: &Option<String>| v.clone().map_or(Value::Null, Value::from);
        let list = |v: &[String]| {
            if v.is_empty() { Value::Null } else { json!(v) }
        };
        match self {
            Preset::Google => {
                put("sub", json!(user.sub()));
                put("azp", json!(client_id));
                put("email", email());
                put("email_verified", verified());
                put("name", opt(&user.name));
                put("given_name", opt(&user.given_name));
                put("family_name", opt(&user.family_name));
                put("picture", opt(&user.picture));
                put("locale", opt(&user.locale));
                put(
                    "hd",
                    user.hd
                        .clone()
                        .or_else(|| hd.map(str::to_owned))
                        .map_or(Value::Null, Value::from),
                );
            }
            Preset::Entra => {
                let oid = user.oid.clone().unwrap_or_else(|| stable_guid(&user.id));
                put("sub", json!(user.sub()));
                put("oid", json!(oid));
                put("tid", json!(ENTRA_TENANT));
                put("ver", json!("2.0"));
                put(
                    "preferred_username",
                    json!(user.email.clone().unwrap_or_else(|| user.id.clone())),
                );
                put("name", opt(&user.name));
                put("email", email());
                put("roles", list(&user.roles));
            }
            Preset::Github => {}
            Preset::Auth0 => {
                put(
                    "sub",
                    json!(
                        user.sub
                            .clone()
                            .unwrap_or_else(|| format!("auth0|{}", user.id))
                    ),
                );
                put("nickname", json!(user.id));
                put("name", opt(&user.name));
                put("picture", opt(&user.picture));
                put("email", email());
                put("email_verified", verified());
            }
            Preset::Okta => {
                put("sub", json!(user.sub()));
                put("ver", json!(1));
                put("name", opt(&user.name));
                put("email", email());
                put(
                    "preferred_username",
                    json!(user.email.clone().unwrap_or_else(|| user.id.clone())),
                );
                put("amr", json!(["pwd"]));
                put("groups", list(&user.groups));
            }
            Preset::Keycloak => {
                put("sub", json!(user.sub()));
                put("typ", json!("ID"));
                put("azp", json!(client_id));
                put("preferred_username", json!(user.id));
                put("email", email());
                put("email_verified", verified());
                put("name", opt(&user.name));
                put("given_name", opt(&user.given_name));
                put("family_name", opt(&user.family_name));
                put("realm_access", json!({ "roles": user.roles }));
                put(
                    "resource_access",
                    json!({ client_id: { "roles": user.roles } }),
                );
                put("groups", list(&user.groups));
            }
            Preset::Cognito => {
                let groups = if user.groups.is_empty() {
                    &user.roles
                } else {
                    &user.groups
                };
                put(
                    "sub",
                    json!(user.sub.clone().unwrap_or_else(|| stable_guid(&user.id))),
                );
                put("cognito:username", json!(user.id));
                put("cognito:groups", list(groups));
                put("email", email());
                put("email_verified", verified());
                put("token_use", json!("id"));
            }
            Preset::Generic => {
                put("sub", json!(user.sub()));
                put("preferred_username", json!(user.id));
                put("email", email());
                put("email_verified", verified());
                put("name", opt(&user.name));
                put("given_name", opt(&user.given_name));
                put("family_name", opt(&user.family_name));
                put("picture", opt(&user.picture));
                put("locale", opt(&user.locale));
                put("roles", list(&user.roles));
                put("groups", list(&user.groups));
            }
        }
        for (k, v) in &user.claims {
            c.insert(k.clone(), v.clone());
        }
        c
    }

    /// The GitHub `/user` resource for `user`.
    pub fn github_user(user: &UserCfg, base: &str) -> Value {
        json!({
            "login": user.id,
            "id": numeric_id(&user.id),
            "node_id": format!("U_rigel{}", numeric_id(&user.id)),
            "avatar_url": user.picture,
            "html_url": format!("{base}/github/{}", user.id),
            "type": "User",
            "site_admin": user.roles.iter().any(|r| r == "admin"),
            "name": user.name,
            "email": user.email,
        })
    }
}

/// A GUID-shaped id that is stable for `seed` (Entra `oid`, Cognito `sub`).
pub fn stable_guid(seed: &str) -> String {
    let d = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, seed.as_bytes());
    let h: String = d.as_ref()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!(
        "{}-{}-4{}-8{}-{}",
        &h[..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..32]
    )
}

/// A stable positive number for `seed` (GitHub user ids).
pub fn numeric_id(seed: &str) -> u64 {
    let d = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, seed.as_bytes());
    let mut b = [0u8; 8];
    b.copy_from_slice(&d.as_ref()[..8]);
    (u64::from_be_bytes(b) % 90_000_000) + 10_000_000
}
