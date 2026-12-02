//! Typed audit event catalog: every mutating route (and every audited read such as logins
//! and exports) maps to a named event with a category. The route-scan test in this file
//! fails when a mutating route has no catalog entry, so a new handler cannot ship silently.

use serde::Serialize;

/// Event category (the SIEM-facing grouping).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// Sign-up, login, logout, identity linking.
    Auth,
    /// Members, teams, invitations, leaving.
    Membership,
    /// Roles and resource grants.
    Roles,
    /// API tokens and service accounts.
    Tokens,
    /// SSO / IdP / SCIM configuration.
    SsoConfig,
    /// Policy, retention, legal hold, SIEM and scan settings.
    Policy,
    /// Secret metadata access (never values).
    Secrets,
    /// Jobs, runners and runs.
    Jobs,
    /// Exports and bulk reads.
    Exports,
    /// Org, workspace and domain administration.
    Admin,
    /// The audit system itself (drops, verification).
    Audit,
}

impl Category {
    /// Stable lowercase name stored in the audit record.
    pub fn as_str(self) -> &'static str {
        match self {
            Category::Auth => "auth",
            Category::Membership => "membership",
            Category::Roles => "roles",
            Category::Tokens => "tokens",
            Category::SsoConfig => "sso_config",
            Category::Policy => "policy",
            Category::Secrets => "secrets",
            Category::Jobs => "jobs",
            Category::Exports => "exports",
            Category::Admin => "admin",
            Category::Audit => "audit",
        }
    }
}

use Category::*;

/// `(method, route, event name, category)`. Routes are the axum patterns under `/api/v1`.
pub const CATALOG: &[(&str, &str, &str, Category)] = &[
    ("POST", "/auth/signup", "auth.signup", Auth),
    ("POST", "/auth/login", "auth.login", Auth),
    ("POST", "/auth/logout", "auth.logout", Auth),
    (
        "DELETE",
        "/auth/identities/{id}",
        "auth.identity.unlink",
        Auth,
    ),
    (
        "POST",
        "/auth/github/token",
        "auth.login.github_token",
        Auth,
    ),
    (
        "GET",
        "/auth/{provider}/login",
        "auth.login.provider.start",
        Auth,
    ),
    (
        "POST",
        "/auth/{provider}/connect",
        "auth.identity.link",
        Auth,
    ),
    (
        "GET",
        "/auth/{provider}/callback",
        "auth.login.provider",
        Auth,
    ),
    ("GET", "/auth/oidc/callback", "auth.login.oidc", Auth),
    (
        "GET",
        "/auth/oidc/{org_slug}/login",
        "auth.login.oidc.start",
        Auth,
    ),
    (
        "POST",
        "/auth/oidc/{org_slug}/connect",
        "auth.sso.connect",
        Auth,
    ),
    (
        "POST",
        "/invitations/accept",
        "invitation.accept",
        Membership,
    ),
    (
        "POST",
        "/invitations/{id}/decline",
        "invitation.decline",
        Membership,
    ),
    ("POST", "/tokens", "token.create", Tokens),
    ("DELETE", "/tokens/{id}", "token.revoke", Tokens),
    ("POST", "/orgs", "org.create", Admin),
    ("PATCH", "/orgs/{org_id}", "org.update", Admin),
    ("PUT", "/orgs/{org_id}/oidc", "sso.config.put", SsoConfig),
    (
        "DELETE",
        "/orgs/{org_id}/oidc",
        "sso.config.delete",
        SsoConfig,
    ),
    (
        "POST",
        "/orgs/{org_id}/github-rules",
        "github_rule.create",
        Roles,
    ),
    (
        "POST",
        "/orgs/{org_id}/github-rules/sync",
        "github_rule.sync",
        Roles,
    ),
    (
        "DELETE",
        "/orgs/{org_id}/github-rules/{id}",
        "github_rule.delete",
        Roles,
    ),
    ("POST", "/orgs/{org_id}/members", "member.add", Membership),
    (
        "PATCH",
        "/orgs/{org_id}/members/{user_id}",
        "member.role.set",
        Roles,
    ),
    (
        "DELETE",
        "/orgs/{org_id}/members/{user_id}",
        "member.remove",
        Membership,
    ),
    ("POST", "/orgs/{org_id}/leave", "member.leave", Membership),
    (
        "DELETE",
        "/orgs/{org_id}/invitations/{id}",
        "invitation.revoke",
        Membership,
    ),
    ("POST", "/orgs/{org_id}/domains", "domain.add", Admin),
    (
        "DELETE",
        "/orgs/{org_id}/domains/{domain}",
        "domain.delete",
        Admin,
    ),
    (
        "POST",
        "/orgs/{org_id}/domains/{domain}/verify",
        "domain.verify",
        Admin,
    ),
    ("POST", "/orgs/{org_id}/teams", "team.create", Membership),
    (
        "DELETE",
        "/orgs/{org_id}/teams/{team_id}",
        "team.delete",
        Membership,
    ),
    (
        "PUT",
        "/orgs/{org_id}/teams/{team_id}/members/{user_id}",
        "team.member.add",
        Membership,
    ),
    (
        "DELETE",
        "/orgs/{org_id}/teams/{team_id}/members/{user_id}",
        "team.member.remove",
        Membership,
    ),
    (
        "POST",
        "/orgs/{org_id}/workspaces",
        "workspace.create",
        Admin,
    ),
    (
        "PATCH",
        "/orgs/{org_id}/workspaces/{ws_id}",
        "workspace.update",
        Admin,
    ),
    (
        "DELETE",
        "/orgs/{org_id}/workspaces/{ws_id}",
        "workspace.delete",
        Admin,
    ),
    (
        "PUT",
        "/orgs/{org_id}/workspaces/{ws_id}/members/{user_id}",
        "workspace.grant.user",
        Roles,
    ),
    (
        "DELETE",
        "/orgs/{org_id}/workspaces/{ws_id}/members/{user_id}",
        "workspace.revoke.user",
        Roles,
    ),
    (
        "PUT",
        "/orgs/{org_id}/workspaces/{ws_id}/teams/{team_id}",
        "workspace.grant.team",
        Roles,
    ),
    (
        "DELETE",
        "/orgs/{org_id}/workspaces/{ws_id}/teams/{team_id}",
        "workspace.revoke.team",
        Roles,
    ),
    (
        "PUT",
        "/orgs/{org_id}/workspaces/{ws_id}/grants/{kind}/{resource_id}/{grantee_kind}/{grantee_id}",
        "grant.put",
        Roles,
    ),
    (
        "DELETE",
        "/orgs/{org_id}/workspaces/{ws_id}/grants/{kind}/{resource_id}/{grantee_kind}/{grantee_id}",
        "grant.delete",
        Roles,
    ),
    (
        "PUT",
        "/orgs/{org_id}/runners/{runner_id}/grants/{grantee_kind}/{grantee_id}",
        "runner.grant.put",
        Jobs,
    ),
    (
        "DELETE",
        "/orgs/{org_id}/runners/{runner_id}/grants/{grantee_kind}/{grantee_id}",
        "runner.grant.delete",
        Jobs,
    ),
    (
        "GET",
        "/orgs/{org_id}/audit/export",
        "audit.export",
        Exports,
    ),
    // Audit compliance (this lane).
    (
        "POST",
        "/orgs/{org_id}/siem/sinks",
        "siem.sink.create",
        Policy,
    ),
    (
        "PATCH",
        "/orgs/{org_id}/siem/sinks/{sink_id}",
        "siem.sink.update",
        Policy,
    ),
    (
        "DELETE",
        "/orgs/{org_id}/siem/sinks/{sink_id}",
        "siem.sink.delete",
        Policy,
    ),
    (
        "POST",
        "/orgs/{org_id}/siem/sinks/{sink_id}/test",
        "siem.sink.test",
        Policy,
    ),
    (
        "POST",
        "/orgs/{org_id}/siem/dead-letters/requeue",
        "siem.dead_letter.requeue",
        Policy,
    ),
    ("PUT", "/orgs/{org_id}/retention", "retention.put", Policy),
    (
        "PUT",
        "/orgs/{org_id}/retention/legal-hold",
        "retention.legal_hold.set",
        Policy,
    ),
    (
        "DELETE",
        "/orgs/{org_id}/retention/legal-hold",
        "retention.legal_hold.release",
        Policy,
    ),
    (
        "POST",
        "/orgs/{org_id}/retention/purge",
        "retention.purge",
        Policy,
    ),
    (
        "PUT",
        "/orgs/{org_id}/secret-scan/policy",
        "secret_scan.policy.put",
        Policy,
    ),
    (
        "POST",
        "/orgs/{org_id}/secret-scan",
        "secret_scan.scan",
        Policy,
    ),
];

/// Route prefixes of lanes that add routes later: new mutating routes under these prefixes
/// are categorised without an explicit entry (the event name is derived from the route).
pub const PREFIX_RULES: &[(&str, Category)] = &[
    ("/orgs/{org_id}/jobs", Jobs),
    ("/orgs/{org_id}/runners", Jobs),
    ("/orgs/{org_id}/runner-tokens", Jobs),
    ("/orgs/{org_id}/runner-secrets", Secrets),
    ("/orgs/{org_id}/job-settings", Jobs),
    ("/orgs/{org_id}/schedules", Jobs),
    ("/orgs/{org_id}/runs", Jobs),
    ("/orgs/{org_id}/artifacts", Jobs),
    ("/runner", Jobs),
    ("/orgs/{org_id}/secrets", Secrets),
    ("/orgs/{org_id}/vault", Secrets),
    ("/orgs/{org_id}/scim", SsoConfig),
    ("/orgs/{org_id}/saml", SsoConfig),
    ("/orgs/{org_id}/idp", SsoConfig),
    ("/scim", SsoConfig),
    // SCIM 2.0 resources (nested under the SCIM base path) and SAML ACS logins.
    ("/Users", Membership),
    ("/Groups", Membership),
    ("/saml", Auth),
    ("/orgs/{org_id}/oidc", SsoConfig),
    ("/orgs/{org_id}/group-mappings", Membership),
    ("/orgs/{org_id}/policies", Policy),
    ("/orgs/{org_id}/policy", Policy),
    ("/orgs/{org_id}/service-accounts", Tokens),
    ("/orgs/{org_id}/groups", Membership),
    ("/orgs/{org_id}/workspaces", Admin),
    ("/orgs/{org_id}/admin", Admin),
    ("/admin", Admin),
];

/// Resolved audit identity of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventKind {
    /// Event name, e.g. `team.create`.
    pub name: String,
    /// Category.
    pub category: Category,
}

/// Whether an HTTP method changes state.
pub fn is_mutating(method: &str) -> bool {
    !matches!(method, "GET" | "HEAD" | "OPTIONS")
}

fn strip_api(route: &str) -> &str {
    route.strip_prefix("/api/v1").unwrap_or(route)
}

/// Resolve the event for a request. `override_name` is the action a handler set explicitly
/// (`auth.login.oidc.failed`, ...); its category comes from its first segment.
pub fn lookup(method: &str, route: &str, override_name: Option<&str>) -> Option<EventKind> {
    let route = strip_api(route);
    let base = CATALOG
        .iter()
        .find(|(m, r, _, _)| *m == method && *r == route);
    if let Some(name) = override_name {
        let category = match name.split('.').next().unwrap_or("") {
            "auth" => Auth,
            "audit" => Exports,
            "retention" | "siem" | "secret_scan" => Policy,
            "secret" | "secrets" => Secrets,
            _ => base.map_or(Admin, |b| b.3),
        };
        return Some(EventKind {
            name: name.to_string(),
            category,
        });
    }
    if let Some((_, _, name, cat)) = base {
        return Some(EventKind {
            name: (*name).to_string(),
            category: *cat,
        });
    }
    PREFIX_RULES
        .iter()
        .find(|(p, _)| route == *p || route.starts_with(&format!("{p}/")))
        .map(|(_, cat)| EventKind {
            name: format!(
                "{}.{}",
                route
                    .trim_start_matches('/')
                    .replace("{org_id}/", "")
                    .replace(['/', '{', '}'], "."),
                method.to_ascii_lowercase()
            ),
            category: *cat,
        })
}

/// `success`, `denied` or `failure` from the HTTP status.
pub fn outcome(status: i32) -> &'static str {
    match status {
        ..=399 => "success",
        401 | 403 | 404 | 429 => "denied",
        _ => "failure",
    }
}

/// Target of the action: the request path below the org (`teams/<id>`), or the path itself.
pub fn target(path: &str) -> String {
    let p = strip_api(path);
    let t = match p.strip_prefix("/orgs/") {
        Some(rest) => rest.split_once('/').map_or("", |(_, t)| t),
        None => p.trim_start_matches('/'),
    };
    t.chars().take(256).collect()
}

/// `(method, route)` pairs of the router calls in one source text.
#[cfg(test)]
const ROUTE_CALL: &str = concat!(".rou", "te(");

#[cfg(test)]
fn routes_with_methods(src: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = src[from..].find(ROUTE_CALL) {
        let open = from + i + ROUTE_CALL.len() - 1;
        let b = src.as_bytes();
        let (mut depth, mut j) = (0i32, open);
        while j < b.len() {
            match b[j] {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        let call = &src[open..j.min(src.len() - 1) + 1];
        from = open + call.len();
        let path = call.split('"').nth(1).unwrap_or_default().to_string();
        if !path.starts_with('/') {
            continue;
        }
        for (needle, m) in [
            ("get(", "GET"),
            ("post(", "POST"),
            ("put(", "PUT"),
            ("patch(", "PATCH"),
            ("delete(", "DELETE"),
        ] {
            let mut rest = call;
            while let Some(k) = rest.find(needle) {
                // Word boundary: `.get(`/`(get(` or start, not `forget(`.
                let ok = k == 0
                    || !rest.as_bytes()[k - 1].is_ascii_alphanumeric()
                        && rest.as_bytes()[k - 1] != b'_';
                if ok {
                    out.push((m.to_string(), path.clone()));
                }
                rest = &rest[k + needle.len()..];
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                rs_files(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    #[test]
    fn every_mutating_route_has_a_typed_audit_event() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rs_files(&root, &mut files);
        let mut checked = 0;
        let mut missing = Vec::new();
        for f in &files {
            // This file and the route-coverage test mention the router call in prose and code.
            if f.ends_with("audit/catalog.rs") || f.ends_with("rbac/coverage.rs") {
                continue;
            }
            let text = std::fs::read_to_string(f).unwrap();
            for (method, path) in routes_with_methods(&text) {
                let forced = CATALOG
                    .iter()
                    .any(|(m, r, _, _)| *m == method && *r == path);
                if !is_mutating(&method) && !forced {
                    continue;
                }
                checked += 1;
                if lookup(&method, &path, None).is_none() {
                    missing.push(format!("{method} {path} ({})", f.display()));
                }
            }
        }
        assert!(
            checked > 50,
            "route scan found only {checked} mutating routes"
        );
        assert!(
            missing.is_empty(),
            "mutating routes with no audit catalog entry (add one to audit/catalog.rs, or a \
             PREFIX_RULES category):\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn catalog_has_no_stale_or_duplicate_entries() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rs_files(&root, &mut files);
        let mut routes = Vec::new();
        for f in &files {
            if f.ends_with("audit/catalog.rs") || f.ends_with("rbac/coverage.rs") {
                continue;
            }
            routes.extend(routes_with_methods(&std::fs::read_to_string(f).unwrap()));
        }
        for (m, r, name, _) in CATALOG {
            assert!(
                routes.iter().any(|(rm, rr)| rm == m && rr == r),
                "stale catalog entry {m} {r} ({name})"
            );
            assert_eq!(
                CATALOG.iter().filter(|c| c.2 == *name).count(),
                1,
                "duplicate event {name}"
            );
        }
    }

    #[test]
    fn every_mutating_route_is_inside_the_audit_layer() {
        // All routes under /api/v1 hang off the router that carries `audit_mw`; the outer
        // router may only serve GET probes.
        let app = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app.rs"))
            .unwrap();
        let (_, outer) = app
            .split_once(".layer(from_fn_with_state(st.clone(), audit_mw))")
            .unwrap();
        let outer = outer.split("for (name, value)").next().unwrap();
        for (m, p) in routes_with_methods(outer) {
            assert!(!is_mutating(&m), "{m} {p} is outside the audit middleware");
        }
        assert!(app.contains("audit_mw"));
    }

    #[test]
    fn scanner_flags_an_uncatalogued_route() {
        let src = format!(
            "Router::new().{}(\"/orgs/{{org_id}}/widgets\", post(w::create).get(w::list))",
            "route"
        );
        let src = src.as_str();
        let r = routes_with_methods(src);
        assert_eq!(
            r,
            vec![
                ("GET".into(), "/orgs/{org_id}/widgets".into()),
                ("POST".into(), "/orgs/{org_id}/widgets".into())
            ]
        );
        assert!(lookup("POST", "/orgs/{org_id}/widgets", None).is_none());
        assert!(lookup("POST", "/orgs/{org_id}/jobs/{id}/cancel", None).is_some());
    }

    #[test]
    fn lookup_overrides_and_outcomes() {
        let e = lookup(
            "GET",
            "/api/v1/auth/oidc/callback",
            Some("auth.login.oidc.failed"),
        )
        .unwrap();
        assert_eq!(e.category, Auth);
        assert_eq!(e.name, "auth.login.oidc.failed");
        let e = lookup("POST", "/api/v1/orgs/{org_id}/teams", None).unwrap();
        assert_eq!((e.name.as_str(), e.category), ("team.create", Membership));
        assert_eq!(outcome(201), "success");
        assert_eq!(outcome(403), "denied");
        assert_eq!(outcome(500), "failure");
        assert_eq!(
            target("/api/v1/orgs/9b2f0c5e-0000-0000-0000-000000000001/teams/abc"),
            "teams/abc"
        );
        assert_eq!(target("/api/v1/tokens/xyz"), "tokens/xyz");
    }
}
