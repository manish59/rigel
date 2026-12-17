//! Pure form model for the auth panel: which fields each scheme has and how
//! to read and write them on an [`Auth`] value. No gpui here, so it is unit
//! tested directly.
//!
//! Fields are addressed by their serialized (serde) name. Reading and writing
//! goes through `serde_json::Value`, so every scheme and any field added to
//! the model later round-trips without per-scheme getter/setter code.

use rigel_model::{
    AkamaiAuth, ApiKeyLocation, AsapAuth, Auth, AwsSigV4Auth, DigestAuth, HawkAuth, JwtAuth,
    NtlmAuth, OAuth1Auth, OAuth2Auth, OAuth2Grant,
};
use serde_json::Value;

/// The auth type picker entries, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Inherit,
    None,
    Basic,
    Bearer,
    ApiKey,
    Digest,
    OAuth2,
    AwsSigV4,
    Jwt,
    OAuth1,
    Ntlm,
    Hawk,
    Akamai,
    Asap,
}

/// Every kind, in picker order.
pub const KINDS: [Kind; 14] = [
    Kind::Inherit,
    Kind::None,
    Kind::Basic,
    Kind::Bearer,
    Kind::ApiKey,
    Kind::Digest,
    Kind::OAuth2,
    Kind::AwsSigV4,
    Kind::Jwt,
    Kind::OAuth1,
    Kind::Ntlm,
    Kind::Hawk,
    Kind::Akamai,
    Kind::Asap,
];

impl Kind {
    /// The kind of an existing auth value.
    pub fn of(a: &Auth) -> Self {
        match a {
            Auth::Inherit => Kind::Inherit,
            Auth::None => Kind::None,
            Auth::Basic { .. } => Kind::Basic,
            Auth::Bearer { .. } => Kind::Bearer,
            Auth::ApiKey { .. } => Kind::ApiKey,
            Auth::Digest(_) => Kind::Digest,
            Auth::OAuth2(_) => Kind::OAuth2,
            Auth::AwsSigV4(_) => Kind::AwsSigV4,
            Auth::Jwt(_) => Kind::Jwt,
            Auth::OAuth1(_) => Kind::OAuth1,
            Auth::Ntlm(_) => Kind::Ntlm,
            Auth::Hawk(_) => Kind::Hawk,
            Auth::Akamai(_) => Kind::Akamai,
            Auth::Asap(_) => Kind::Asap,
        }
    }

    /// Human label.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Inherit => "Inherit",
            Kind::None => "None",
            Kind::Basic => "Basic",
            Kind::Bearer => "Bearer",
            Kind::ApiKey => "API Key",
            Kind::Digest => "Digest",
            Kind::OAuth2 => "OAuth 2.0",
            Kind::AwsSigV4 => "AWS SigV4",
            Kind::Jwt => "JWT",
            Kind::OAuth1 => "OAuth 1.0",
            Kind::Ntlm => "NTLM",
            Kind::Hawk => "Hawk",
            Kind::Akamai => "Akamai EdgeGrid",
            Kind::Asap => "ASAP",
        }
    }

    /// An empty auth of this kind.
    pub fn blank(self) -> Auth {
        match self {
            Kind::Inherit => Auth::Inherit,
            Kind::None => Auth::None,
            Kind::Basic => Auth::Basic {
                username: String::new(),
                password: String::new(),
            },
            Kind::Bearer => Auth::Bearer {
                token: String::new(),
            },
            Kind::ApiKey => Auth::ApiKey {
                key: String::new(),
                value: String::new(),
                location: ApiKeyLocation::Header,
            },
            Kind::Digest => Auth::Digest(DigestAuth::default()),
            Kind::OAuth2 => Auth::OAuth2(OAuth2Auth::default()),
            Kind::AwsSigV4 => Auth::AwsSigV4(AwsSigV4Auth::default()),
            Kind::Jwt => Auth::Jwt(JwtAuth::default()),
            Kind::OAuth1 => Auth::OAuth1(OAuth1Auth::default()),
            Kind::Ntlm => Auth::Ntlm(NtlmAuth::default()),
            Kind::Hawk => Auth::Hawk(HawkAuth::default()),
            Kind::Akamai => Auth::Akamai(AkamaiAuth::default()),
            Kind::Asap => Auth::Asap(AsapAuth::default()),
        }
    }
}

/// How a field is edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// Single-line text.
    Text,
    /// Masked text with a reveal toggle.
    Secret,
    /// One of `(serde value, label)`.
    Choice(&'static [(&'static str, &'static str)]),
    /// On/off.
    Bool,
    /// Unsigned integer (empty clears it).
    Number,
    /// Comma-separated list of strings.
    List,
}

/// One form field.
#[derive(Debug, Clone, Copy)]
pub struct FieldSpec {
    /// Serialized field name on the auth value.
    pub id: &'static str,
    /// Label shown above the field.
    pub label: &'static str,
    /// Editor kind.
    pub kind: FieldKind,
    /// Placeholder text.
    pub hint: &'static str,
}

use FieldKind::{Bool, Choice, List, Number, Secret, Text};

const fn f(
    id: &'static str,
    label: &'static str,
    kind: FieldKind,
    hint: &'static str,
) -> FieldSpec {
    FieldSpec {
        id,
        label,
        kind,
        hint,
    }
}

const LOCATION: FieldKind = Choice(&[("header", "Header"), ("query", "Query")]);
const GRANTS: FieldKind = Choice(&[
    ("client_credentials", "Client credentials"),
    ("password", "Password"),
    ("authorization_code", "Authorization code"),
    ("implicit", "Implicit"),
    ("device_code", "Device code"),
    ("jwt_bearer", "JWT bearer (signed assertion)"),
]);
const CLIENT_AUTH: FieldKind = Choice(&[
    ("basic_header", "Basic header"),
    ("body", "Body"),
    ("private_key_jwt", "Private key / certificate"),
]);
const ASSERTION_ALGS: FieldKind =
    Choice(&[("RS256", "RS256"), ("PS256", "PS256"), ("ES256", "ES256")]);
const JWT_ALGS: FieldKind = Choice(&[
    ("HS256", "HS256"),
    ("HS384", "HS384"),
    ("HS512", "HS512"),
    ("RS256", "RS256"),
    ("RS384", "RS384"),
    ("RS512", "RS512"),
    ("PS256", "PS256"),
    ("PS384", "PS384"),
    ("PS512", "PS512"),
    ("ES256", "ES256"),
    ("ES384", "ES384"),
]);
const ASAP_ALGS: FieldKind = Choice(&[
    ("RS256", "RS256"),
    ("RS384", "RS384"),
    ("RS512", "RS512"),
    ("PS256", "PS256"),
    ("PS384", "PS384"),
    ("PS512", "PS512"),
    ("ES256", "ES256"),
    ("ES384", "ES384"),
]);
const OAUTH1_SIG: FieldKind = Choice(&[
    ("HMAC-SHA1", "HMAC-SHA1"),
    ("HMAC-SHA256", "HMAC-SHA256"),
    ("HMAC-SHA512", "HMAC-SHA512"),
    ("RSA-SHA1", "RSA-SHA1"),
    ("RSA-SHA256", "RSA-SHA256"),
    ("RSA-SHA512", "RSA-SHA512"),
    ("PLAINTEXT", "PLAINTEXT"),
]);
const OAUTH1_PLACE: FieldKind =
    Choice(&[("header", "Header"), ("query", "Query"), ("body", "Body")]);
const HAWK_ALG: FieldKind = Choice(&[("sha256", "SHA-256"), ("sha1", "SHA-1")]);

/// The fields to show for `auth`. Depends on the value for OAuth 2.0, whose
/// visible fields follow the chosen grant.
pub fn fields(auth: &Auth) -> Vec<FieldSpec> {
    match auth {
        Auth::Inherit | Auth::None => vec![],
        Auth::Basic { .. } | Auth::Digest(_) => vec![
            f("username", "Username", Text, ""),
            f("password", "Password", Secret, ""),
        ],
        Auth::Bearer { .. } => vec![f("token", "Token", Secret, "{{token}}")],
        Auth::ApiKey { .. } => vec![
            f("key", "Key", Text, "X-API-Key"),
            f("value", "Value", Secret, ""),
            f("location", "Add to", LOCATION, ""),
        ],
        Auth::OAuth2(c) => {
            let mut v = vec![
                f("grant", "Grant type", GRANTS, ""),
                f(
                    "token_url",
                    "Token URL",
                    Text,
                    "https://auth.example.com/token",
                ),
                f("client_id", "Client ID", Text, ""),
                f("client_secret", "Client secret", Secret, ""),
            ];
            match c.grant {
                OAuth2Grant::Password => {
                    v.push(f("username", "Username", Text, ""));
                    v.push(f("password", "Password", Secret, ""));
                }
                OAuth2Grant::AuthorizationCode | OAuth2Grant::Implicit => {
                    v.push(f("auth_url", "Authorization URL", Text, ""));
                    v.push(f(
                        "redirect_uri",
                        "Redirect URI",
                        Text,
                        "http://127.0.0.1:port/callback",
                    ));
                }
                OAuth2Grant::DeviceCode => {
                    v.push(f("device_auth_url", "Device authorization URL", Text, ""));
                }
                OAuth2Grant::ClientCredentials => {}
                OAuth2Grant::JwtBearer => {
                    v.push(f("subject", "Subject (impersonate)", Text, ""));
                }
            }
            v.push(f("scope", "Scope", Text, "read write"));
            v.push(f("audience", "Audience", Text, ""));
            v.push(f("client_auth", "Client authentication", CLIENT_AUTH, ""));
            if c.client_auth == rigel_model::OAuth2ClientAuth::PrivateKeyJwt
                || c.grant == OAuth2Grant::JwtBearer
            {
                // Names of secrets, never the key itself (ADR 0044).
                v.push(f("client_key_var", "Key secret name", Text, "APP_CERT"));
                v.push(f(
                    "client_key_password_var",
                    "PKCS#12 password secret name",
                    Text,
                    "APP_CERT_PASSWORD",
                ));
                v.push(f(
                    "assertion_alg",
                    "Assertion algorithm",
                    ASSERTION_ALGS,
                    "",
                ));
                v.push(f(
                    "assertion_audience",
                    "Assertion audience",
                    Text,
                    "token URL",
                ));
            }
            if c.grant == OAuth2Grant::AuthorizationCode {
                v.push(f("disable_pkce", "Disable PKCE", Bool, ""));
            }
            v.push(f("refresh_token", "Refresh token", Secret, ""));
            v
        }
        Auth::AwsSigV4(_) => vec![
            f("access_key", "Access key", Text, ""),
            f("secret_key", "Secret key", Secret, ""),
            f("region", "Region", Text, "us-east-1"),
            f("service", "Service", Text, "execute-api"),
            f("session_token", "Session token", Secret, ""),
        ],
        Auth::Jwt(_) => vec![
            f("algorithm", "Algorithm", JWT_ALGS, ""),
            f("secret", "Secret or private key", Secret, ""),
            f("header", "Extra header (JSON)", Text, "{\"kid\":\"k1\"}"),
            f("payload", "Payload (JSON)", Text, "{\"sub\":\"{{user}}\"}"),
            f("header_prefix", "Header prefix", Text, "Bearer"),
            f("location", "Add to", LOCATION, ""),
            f("query_param", "Query parameter", Text, "token"),
        ],
        Auth::OAuth1(_) => vec![
            f("signature_method", "Signature method", OAUTH1_SIG, ""),
            f("consumer_key", "Consumer key", Text, ""),
            f("consumer_secret", "Consumer secret", Secret, ""),
            f("token", "Token", Text, ""),
            f("token_secret", "Token secret", Secret, ""),
            f("realm", "Realm", Text, ""),
            f("callback", "Callback URL", Text, ""),
            f("verifier", "Verifier", Text, ""),
            f("timestamp", "Timestamp", Text, "auto"),
            f("nonce", "Nonce", Text, "auto"),
            f("placement", "Add to", OAUTH1_PLACE, ""),
            f("include_body_hash", "Include body hash", Bool, ""),
        ],
        Auth::Ntlm(_) => vec![
            f("username", "Username", Text, ""),
            f("password", "Password", Secret, ""),
            f("domain", "Domain", Text, ""),
            f("workstation", "Workstation", Text, ""),
        ],
        Auth::Hawk(_) => vec![
            f("id", "Hawk ID", Text, ""),
            f("key", "Hawk key", Secret, ""),
            f("algorithm", "Algorithm", HAWK_ALG, ""),
            f("user", "User", Text, ""),
            f("ext", "Ext", Text, ""),
            f("app", "App", Text, ""),
            f("dlg", "Delegation", Text, ""),
            f("nonce", "Nonce", Text, "auto"),
            f("timestamp", "Timestamp", Text, "auto"),
            f("include_payload_hash", "Include payload hash", Bool, ""),
        ],
        Auth::Akamai(_) => vec![
            f("access_token", "Access token", Secret, ""),
            f("client_token", "Client token", Text, ""),
            f("client_secret", "Client secret", Secret, ""),
            f(
                "headers_to_sign",
                "Headers to sign",
                List,
                "comma separated",
            ),
            f("max_body", "Max body bytes", Number, "131072"),
            f("nonce", "Nonce", Text, "auto"),
            f("timestamp", "Timestamp", Text, "auto"),
        ],
        Auth::Asap(_) => vec![
            f("algorithm", "Algorithm", ASAP_ALGS, ""),
            f("issuer", "Issuer", Text, ""),
            f("audience", "Audience", Text, ""),
            f("key_id", "Key ID", Text, ""),
            f("private_key", "Private key (PEM)", Secret, ""),
            f("subject", "Subject", Text, ""),
            f("claims", "Extra claims (JSON)", Text, ""),
            f("expiry_secs", "Expiry (seconds)", Number, "3600"),
        ],
    }
}

/// Current value of field `id` as editable text. Missing or null is empty;
/// booleans are `"true"`/`"false"`; lists are comma separated.
pub fn get(auth: &Auth, id: &str) -> String {
    let Ok(Value::Object(m)) = serde_json::to_value(auth) else {
        return String::new();
    };
    match m.get(id) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
}

/// Write `text` into field `spec` of `auth`. Returns `false` (leaving `auth`
/// untouched) when the text is not valid for the field, e.g. a non-numeric
/// number or a choice the model does not know.
pub fn set(auth: &mut Auth, spec: &FieldSpec, text: &str) -> bool {
    let Ok(Value::Object(mut m)) = serde_json::to_value(&*auth) else {
        return false;
    };
    let t = text.trim();
    let v = match spec.kind {
        // Secrets and free text keep their exact bytes; an empty optional is removed.
        Text | Secret => (!(text.is_empty() && is_optional(auth, spec.id)))
            .then(|| Value::String(text.to_owned())),
        Choice(_) => Some(Value::String(t.to_owned())),
        Bool => Some(Value::Bool(t == "true")),
        Number => {
            if t.is_empty() {
                None
            } else {
                match t.parse::<u64>() {
                    Ok(n) => Some(Value::from(n)),
                    Err(_) => return false,
                }
            }
        }
        List => Some(Value::Array(
            t.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Value::String(s.to_owned()))
                .collect(),
        )),
    };
    match v {
        Some(v) => {
            m.insert(spec.id.to_owned(), v);
        }
        None => {
            m.remove(spec.id);
        }
    }
    match serde_json::from_value::<Auth>(Value::Object(m)) {
        Ok(a) => {
            *auth = a;
            true
        }
        Err(_) => false,
    }
}

/// Fields that may be absent: `Option`s and skip-when-empty strings. Detected by
/// probing the blank value of the same kind, which omits them.
pub fn is_optional(auth: &Auth, id: &str) -> bool {
    let Ok(Value::Object(blank)) = serde_json::to_value(Kind::of(auth).blank()) else {
        return false;
    };
    !blank.contains_key(id)
}

/// True when the scheme has secret fields and all of them are empty.
pub fn secrets_blank(auth: &Auth) -> bool {
    let secrets: Vec<_> = fields(auth)
        .into_iter()
        .filter(|s| matches!(s.kind, Secret))
        .collect();
    !secrets.is_empty() && secrets.iter().all(|s| get(auth, s.id).is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec_of(auth: &Auth, id: &str) -> FieldSpec {
        *fields(auth)
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("no field {id}"))
    }

    fn sample(kind: FieldKind) -> &'static str {
        match kind {
            Choice(c) => c.last().map(|c| c.0).unwrap_or(""),
            Bool => "true",
            Number => "42",
            List => "host, date",
            _ => "v1",
        }
    }

    fn norm(kind: FieldKind, s: &str) -> String {
        if kind == List {
            s.split(',').map(str::trim).collect::<Vec<_>>().join(", ")
        } else {
            s.to_owned()
        }
    }

    #[test]
    fn every_kind_roundtrips_every_field() {
        for k in KINDS {
            let mut a = k.blank();
            assert_eq!(Kind::of(&a), k);
            // Re-query after every write: OAuth 2.0 fields follow the grant.
            let mut written = Vec::new();
            let mut i = 0;
            while let Some(spec) = fields(&a).get(i).copied() {
                i += 1;
                let text = sample(spec.kind);
                assert!(
                    set(&mut a, &spec, text),
                    "{k:?}.{} rejected {text}",
                    spec.id
                );
                written.push((spec, text));
            }
            for (spec, text) in written {
                assert_eq!(get(&a, spec.id), norm(spec.kind, text), "{k:?}.{}", spec.id);
            }
            // Survives the on-disk form.
            let json = serde_json::to_string(&a).unwrap();
            assert_eq!(serde_json::from_str::<Auth>(&json).unwrap(), a, "{k:?}");
        }
    }

    #[test]
    fn simple_kinds_have_expected_fields() {
        assert!(fields(&Auth::Inherit).is_empty());
        assert!(fields(&Auth::None).is_empty());
        assert_eq!(fields(&Kind::Basic.blank()).len(), 2);
        assert_eq!(fields(&Kind::Bearer.blank()).len(), 1);
        assert_eq!(fields(&Kind::ApiKey.blank()).len(), 3);
    }

    #[test]
    fn existing_values_are_read() {
        let a = Auth::ApiKey {
            key: "X-Key".into(),
            value: "s3".into(),
            location: ApiKeyLocation::Query,
        };
        assert_eq!(get(&a, "key"), "X-Key");
        assert_eq!(get(&a, "location"), "query");
        let j = Auth::Jwt(JwtAuth {
            header_prefix: Some("Token".into()),
            ..Default::default()
        });
        assert_eq!(get(&j, "header_prefix"), "Token");
        assert_eq!(get(&j, "header"), "");
    }

    #[test]
    fn empty_optional_clears_and_number_validates() {
        let mut a = Kind::Asap.blank();
        let exp = spec_of(&a, "expiry_secs");
        assert!(set(&mut a, &exp, "60"));
        assert!(!set(&mut a, &exp, "abc"));
        assert_eq!(get(&a, "expiry_secs"), "60");
        assert!(set(&mut a, &exp, ""));
        let Auth::Asap(c) = &a else { panic!() };
        assert_eq!(c.expiry_secs, None);
        let subj = spec_of(&a, "subject");
        assert!(set(&mut a, &subj, "me"));
        assert!(set(&mut a, &subj, ""));
        let Auth::Asap(c) = &a else { panic!() };
        assert_eq!(c.subject, None);
    }

    #[test]
    fn required_empty_string_stays_a_string() {
        let mut a = Kind::Bearer.blank();
        let t = spec_of(&a, "token");
        assert!(set(&mut a, &t, "abc"));
        assert!(set(&mut a, &t, ""));
        assert_eq!(
            a,
            Auth::Bearer {
                token: String::new()
            }
        );
    }

    #[test]
    fn secrets_keep_whitespace() {
        let mut a = Kind::Bearer.blank();
        let t = spec_of(&a, "token");
        assert!(set(&mut a, &t, " a b "));
        assert_eq!(get(&a, "token"), " a b ");
    }

    #[test]
    fn oauth2_fields_follow_grant() {
        let mut a = Kind::OAuth2.blank();
        let ids = |a: &Auth| fields(a).iter().map(|s| s.id).collect::<Vec<_>>();
        assert!(!ids(&a).contains(&"auth_url"));
        let g = spec_of(&a, "grant");
        assert!(set(&mut a, &g, "authorization_code"));
        assert!(ids(&a).contains(&"auth_url") && ids(&a).contains(&"disable_pkce"));
        assert!(set(&mut a, &g, "password"));
        assert!(ids(&a).contains(&"username") && !ids(&a).contains(&"auth_url"));
        assert!(!set(&mut a, &g, "bogus"));
    }

    #[test]
    fn blank_secret_detection() {
        assert!(secrets_blank(&Kind::Bearer.blank()));
        assert!(!secrets_blank(&Auth::Bearer { token: "x".into() }));
        assert!(!secrets_blank(&Auth::None));
    }
}
