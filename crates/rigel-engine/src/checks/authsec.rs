//! Auth-security tests: for every request that needs credentials, send
//! negative variants and expect the API to refuse them.
//!
//! Variants: no credentials, a malformed token, an expired JWT, a token
//! without the needed scope, and cross-user access (IDOR: user B's
//! credentials against user A's resource ids). Results are ordinary
//! [`RequestResult`]s in a [`RunSummary`], so every reporter works unchanged.
//! User scripts are not run (a pre-request script could re-add credentials).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use rigel_model::{ApiKeyLocation, Auth, Collection, Environment, Request};
use rigel_script::{Engines, TestResult, TestStatus, VarMap};
use serde::Serialize;

use super::jwt;
use crate::auth;
use crate::http::HttpClient;
use crate::runner::{RequestResult, RunStats, RunSummary};
use crate::single::{SendOptions, initial_scopes, send_one};

/// Status codes that count as "refused" unless configured otherwise.
pub const DEFAULT_EXPECT: [u16; 3] = [401, 403, 404];

/// A kind of negative variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VariantKind {
    /// Credentials removed.
    NoCredentials,
    /// Garbage in place of the credential.
    MalformedToken,
    /// A JWT whose `exp` is in the past.
    ExpiredJwt,
    /// A valid-looking token that lacks the needed scope.
    WrongScope,
    /// Another user's credentials against this user's resources.
    Idor,
}

impl VariantKind {
    /// Every kind, in report order.
    pub const ALL: [VariantKind; 5] = [
        VariantKind::NoCredentials,
        VariantKind::MalformedToken,
        VariantKind::ExpiredJwt,
        VariantKind::WrongScope,
        VariantKind::Idor,
    ];

    /// Stable snake_case name.
    pub fn as_str(self) -> &'static str {
        match self {
            VariantKind::NoCredentials => "no_credentials",
            VariantKind::MalformedToken => "malformed_token",
            VariantKind::ExpiredJwt => "expired_jwt",
            VariantKind::WrongScope => "wrong_scope",
            VariantKind::Idor => "idor",
        }
    }

    /// Parse a snake_case (or kebab-case) name.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().replace('-', "_");
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// Settings for [`run_auth_tests`].
#[derive(Debug, Clone)]
pub struct AuthTestOptions {
    /// How to send (user A's environment, run values, limits, guard, ...). Scripts are never run.
    pub base: SendOptions,
    /// User B, for the IDOR variant. Without it the variant is skipped.
    pub other: Option<Environment>,
    /// Run only this folder or request (path or name).
    pub only: Option<String>,
    /// Accepted statuses for a refused variant (default 401, 403, 404).
    pub expect: Vec<u16>,
    /// Per-kind override of `expect`.
    pub expect_by_kind: BTreeMap<VariantKind, Vec<u16>>,
    /// Token that is valid but lacks the required scope (variables allowed).
    pub wrong_scope_token: Option<String>,
    /// HMAC key to re-sign expired bearer JWTs; without it they are unsigned.
    pub jwt_secret: Option<String>,
    /// Variants to run (default: all).
    pub kinds: Vec<VariantKind>,
}

impl AuthTestOptions {
    /// Defaults around `base`.
    pub fn new(base: SendOptions) -> Self {
        Self {
            base,
            other: None,
            only: None,
            expect: DEFAULT_EXPECT.to_vec(),
            expect_by_kind: BTreeMap::new(),
            wrong_scope_token: None,
            jwt_secret: None,
            kinds: VariantKind::ALL.to_vec(),
        }
    }

    fn expected(&self, kind: VariantKind) -> &[u16] {
        self.expect_by_kind
            .get(&kind)
            .map(Vec::as_slice)
            .unwrap_or(&self.expect)
    }
}

/// One planned send, or the reason it cannot be made.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum Planned {
    /// A request to send.
    Run(Variant),
    /// A variant that does not apply.
    Skip {
        /// Which variant.
        kind: VariantKind,
        /// Why it was skipped.
        reason: String,
    },
}

/// A negative variant of a request.
#[derive(Debug, Clone)]
pub struct Variant {
    /// Which variant.
    pub kind: VariantKind,
    /// The modified request.
    pub request: Request,
    /// Environment values to override for this send (the other user's credentials).
    pub overrides: VarMap,
    /// What was changed, for the report.
    pub note: String,
}

/// Outcome of one variant, for programmatic consumers.
#[derive(Debug, Clone, Serialize)]
pub struct VariantOutcome {
    /// Request path in the collection.
    pub path: String,
    /// Request name.
    pub name: String,
    /// Variant kind.
    pub kind: VariantKind,
    /// Status received.
    pub status: Option<u16>,
    /// Statuses that would have passed.
    pub expected: Vec<u16>,
    /// True when the API refused the variant as expected.
    pub passed: bool,
    /// Set when the variant was not sent.
    pub skipped: Option<String>,
    /// Transport or configuration error.
    pub error: Option<String>,
    /// What was changed.
    pub note: String,
}

/// Everything an auth-security run produced.
#[derive(Debug, Clone)]
pub struct AuthTestReport {
    /// Normal run summary (one result per variant) for the standard reporters.
    pub summary: RunSummary,
    /// Per-variant outcomes.
    pub variants: Vec<VariantOutcome>,
    /// Requests that have no auth and were not tested.
    pub unauthenticated_requests: usize,
}

impl AuthTestReport {
    /// True when no variant was accepted and none errored.
    pub fn success(&self) -> bool {
        self.summary.success()
    }
}

fn references(auth: &Auth) -> Vec<String> {
    let text = serde_json::to_string(auth).unwrap_or_default();
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("{{") {
        let Some(j) = rest[i + 2..].find("}}") else {
            break;
        };
        let name = rest[i + 2..i + 2 + j].trim();
        if !name.is_empty() && !name.starts_with('$') && !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
        rest = &rest[i + 2 + j + 2..];
    }
    out
}

fn strip_credentials(req: &mut Request, auth: &Auth) {
    let drop_header = |req: &mut Request, name: &str| {
        req.headers.retain(|h| !h.key.eq_ignore_ascii_case(name));
    };
    drop_header(req, "authorization");
    match auth {
        Auth::ApiKey { key, location, .. } => match location {
            ApiKeyLocation::Header => drop_header(req, key),
            ApiKeyLocation::Query => req.params.retain(|p| p.key != *key),
        },
        Auth::Jwt(c) if c.location == ApiKeyLocation::Query => {
            let name = c.query_param.clone().unwrap_or_else(|| "token".into());
            req.params.retain(|p| p.key != name);
        }
        _ => {}
    }
}

fn with_auth(base: &Request, original: &Auth, auth: Auth) -> Request {
    let mut r = base.clone();
    strip_credentials(&mut r, original);
    r.auth = auth;
    r
}

/// Plan the variants of `request` whose effective, variable-resolved auth is `resolved`
/// (`effective` is the same auth before resolution).
pub fn plan(
    request: &Request,
    effective: &Auth,
    resolved: &Auth,
    opts: &AuthTestOptions,
    now: i64,
) -> Vec<Planned> {
    let skip = |kind: VariantKind, reason: &str| Planned::Skip {
        kind,
        reason: reason.to_owned(),
    };
    let run = |kind: VariantKind, request: Request, overrides: VarMap, note: &str| {
        Planned::Run(Variant {
            kind,
            request,
            overrides,
            note: note.to_owned(),
        })
    };
    let scheme = match resolved {
        Auth::Basic { .. } => "basic",
        Auth::Bearer { .. } => "bearer",
        Auth::ApiKey { .. } => "api_key",
        Auth::Jwt(_) => "jwt",
        Auth::OAuth2(_) => "oauth2",
        _ => "other",
    };
    let mut out = Vec::new();
    for &kind in VariantKind::ALL.iter().filter(|k| opts.kinds.contains(k)) {
        out.push(match kind {
            VariantKind::NoCredentials => run(
                kind,
                with_auth(request, effective, Auth::None),
                VarMap::new(),
                "credentials removed",
            ),
            VariantKind::MalformedToken => {
                let replacement = match resolved {
                    Auth::Bearer { .. } | Auth::Jwt(_) | Auth::OAuth2(_) => Some(Auth::Bearer {
                        token: "malformed.token.value".into(),
                    }),
                    Auth::ApiKey { key, location, .. } => Some(Auth::ApiKey {
                        key: key.clone(),
                        value: "invalid-key-rigel".into(),
                        location: *location,
                    }),
                    Auth::Basic { username, .. } => Some(Auth::Basic {
                        username: username.clone(),
                        password: "wrong-password-rigel".into(),
                    }),
                    _ => None,
                };
                match replacement {
                    Some(a) => run(
                        kind,
                        with_auth(request, effective, a),
                        VarMap::new(),
                        "credential replaced with an invalid value",
                    ),
                    None => skip(kind, &format!("not applicable to {scheme} auth")),
                }
            }
            VariantKind::ExpiredJwt => expired(request, effective, resolved, opts, now),
            VariantKind::WrongScope => match (&opts.wrong_scope_token, resolved) {
                (None, _) => skip(kind, "no wrong-scope token configured"),
                (Some(t), Auth::Bearer { .. } | Auth::Jwt(_) | Auth::OAuth2(_)) => run(
                    kind,
                    with_auth(request, effective, Auth::Bearer { token: t.clone() }),
                    VarMap::new(),
                    "token without the required scope",
                ),
                (Some(t), Auth::ApiKey { key, location, .. }) => run(
                    kind,
                    with_auth(
                        request,
                        effective,
                        Auth::ApiKey {
                            key: key.clone(),
                            value: t.clone(),
                            location: *location,
                        },
                    ),
                    VarMap::new(),
                    "key without the required scope",
                ),
                _ => skip(kind, &format!("not applicable to {scheme} auth")),
            },
            VariantKind::Idor => match &opts.other {
                None => skip(kind, "no second user configured (--other)"),
                Some(env) => {
                    let mut overrides = VarMap::new();
                    for name in references(effective) {
                        if let Some(v) = env.variables.iter().find(|v| v.enabled && v.key == name) {
                            overrides.insert(name, v.value.clone());
                        }
                    }
                    if overrides.is_empty() {
                        skip(
                            kind,
                            &format!(
                                "auth uses no variable defined in environment {:?}",
                                env.name
                            ),
                        )
                    } else {
                        run(
                            kind,
                            request.clone(),
                            overrides,
                            &format!("credentials of {:?}, resources of the first user", env.name),
                        )
                    }
                }
            },
        });
    }
    out
}

fn expired(
    request: &Request,
    effective: &Auth,
    resolved: &Auth,
    opts: &AuthTestOptions,
    now: i64,
) -> Planned {
    let kind = VariantKind::ExpiredJwt;
    let skip = |reason: &str| Planned::Skip {
        kind,
        reason: reason.to_owned(),
    };
    let ok = |auth: Auth, note: String| {
        Planned::Run(Variant {
            kind,
            request: with_auth(request, effective, auth),
            overrides: VarMap::new(),
            note,
        })
    };
    match resolved {
        Auth::Jwt(cfg) => {
            let mut claims: serde_json::Value = if cfg.payload.trim().is_empty() {
                serde_json::json!({})
            } else {
                match serde_json::from_str(&cfg.payload) {
                    Ok(v) => v,
                    Err(e) => return skip(&format!("jwt payload is not JSON: {e}")),
                }
            };
            jwt::expire(&mut claims, now);
            let mut c = cfg.clone();
            c.payload = claims.to_string();
            ok(
                Auth::Jwt(c),
                "exp set in the past, re-signed with the configured key".into(),
            )
        }
        Auth::Bearer { token } => match jwt::decode(token) {
            Ok(d) => {
                let (t, signed) = jwt::expired_resigned(&d, opts.jwt_secret.as_deref(), now);
                ok(
                    Auth::Bearer { token: t },
                    if signed {
                        "exp set in the past, re-signed with --jwt-secret".into()
                    } else {
                        "exp set in the past, unsigned (no --jwt-secret for this token)".into()
                    },
                )
            }
            Err(_) => skip("bearer token is not a JWT"),
        },
        Auth::OAuth2(_) => ok(
            Auth::Bearer {
                token: jwt::expired_unsigned(None, now),
            },
            "unsigned expired token (the real token is fetched at run time)".into(),
        ),
        _ => skip("not applicable to this auth scheme"),
    }
}

fn expectation(expected: &[u16]) -> String {
    expected
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join("/")
}

/// Run the auth-security variants for every authenticated request of `collection`.
pub async fn run_auth_tests(
    http: &HttpClient,
    engines: &Arc<Engines>,
    collection: &Collection,
    opts: &AuthTestOptions,
) -> AuthTestReport {
    let started = Instant::now();
    let now = super::tls::now_unix();
    let mut base = opts.base.clone();
    base.run_scripts = false;
    let scopes = initial_scopes(
        base.environment.as_ref(),
        &base.environment_overrides,
        &base.run_values,
    );

    let mut results = Vec::new();
    let mut variants = Vec::new();
    let mut stats = RunStats {
        iterations: 1,
        ..Default::default()
    };
    let mut unauth = 0usize;

    for (ancestors, item) in collection.flatten() {
        if let Some(sel) = &opts.only
            && !(item.path == *sel
                || item.request.name == *sel
                || ancestors
                    .iter()
                    .skip(1)
                    .any(|f| f.path == *sel || f.name == *sel))
        {
            continue;
        }
        let effective = Collection::effective_auth(&ancestors, &item.request).clone();
        if matches!(effective, Auth::None | Auth::Inherit) {
            unauth += 1;
            continue;
        }
        let resolved = auth::resolve(&effective, &scopes);
        let folders: Vec<String> = ancestors.iter().skip(1).map(|f| f.name.clone()).collect();
        for planned in plan(&item.request, &effective, &resolved, opts, now) {
            let (kind, label) = match &planned {
                Planned::Run(v) => (v.kind, v.note.clone()),
                Planned::Skip { kind, reason } => (*kind, reason.clone()),
            };
            let expected = opts.expected(kind).to_vec();
            let mut result = RequestResult {
                attempts: 1,
                flaky: false,
                quarantined: false,
                steps: vec![],
                failure: None,
                iteration: 0,
                path: item.path.clone(),
                name: format!("{} [{}]", item.request.name, kind.as_str()),
                folders: folders.clone(),
                method: item.request.method.to_uppercase(),
                url: item.request.url.clone(),
                status: None,
                status_text: String::new(),
                time_ms: 0,
                time_us: 0,
                size: 0,
                tests: vec![],
                console: vec![],
                error: None,
                skipped: false,
                visualizer: None,
                published: Default::default(),
            };
            let mut outcome = VariantOutcome {
                path: item.path.clone(),
                name: item.request.name.clone(),
                kind,
                status: None,
                expected: expected.clone(),
                passed: false,
                skipped: None,
                error: None,
                note: label.clone(),
            };
            let test_name = format!("{} refused ({})", kind.as_str(), expectation(&expected));
            match planned {
                Planned::Skip { reason, .. } => {
                    result.skipped = true;
                    result.tests.push(TestResult {
                        name: test_name,
                        status: TestStatus::Skipped,
                        error: Some(reason.clone()),
                    });
                    outcome.skipped = Some(reason);
                }
                Planned::Run(v) => {
                    let mut send = base.clone();
                    send.environment_overrides.extend(v.overrides.clone());
                    match send_one(http, engines, collection, &item.path, &v.request, &send).await {
                        Ok(o) => {
                            result.status = o.result.status;
                            result.status_text = o.result.status_text.clone();
                            result.time_ms = o.result.time_ms;
                            result.size = o.result.size;
                            result.error = o.result.error.clone();
                            outcome.status = o.result.status;
                            outcome.error = o.result.error.clone();
                            match o.result.status {
                                Some(s) if expected.contains(&s) => {
                                    outcome.passed = true;
                                    result.tests.push(TestResult {
                                        name: test_name,
                                        status: TestStatus::Passed,
                                        error: None,
                                    });
                                }
                                Some(s) => result.tests.push(TestResult {
                                    name: test_name,
                                    status: TestStatus::Failed,
                                    error: Some(format!(
                                        "got {s}, expected {} ({})",
                                        expectation(&expected),
                                        v.note
                                    )),
                                }),
                                None => {
                                    if result.error.is_none() {
                                        result.error = Some("no response".into());
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            result.error = Some(e.to_string());
                            outcome.error = Some(e.to_string());
                        }
                    }
                }
            }
            stats.requests += 1;
            stats.requests_failed += usize::from(result.error.is_some());
            stats.requests_skipped += usize::from(result.skipped);
            for t in &result.tests {
                match t.status {
                    TestStatus::Passed => stats.tests_passed += 1,
                    TestStatus::Failed => stats.tests_failed += 1,
                    TestStatus::Skipped => stats.tests_skipped += 1,
                }
            }
            results.push(result);
            variants.push(outcome);
        }
    }
    AuthTestReport {
        summary: RunSummary {
            project: None,
            plain_summary: Vec::new(),
            collection: collection.meta.name.clone(),
            environment: base.environment.as_ref().map(|e| e.name.clone()),
            results,
            stats,
            duration_ms: started.elapsed().as_millis() as u64,
            seed: 0,
            run_id: String::new(),
            hooks: Vec::new(),
            cancelled: false,
            variables: Default::default(),
        },
        variants,
        unauthenticated_requests: unauth,
    }
}
