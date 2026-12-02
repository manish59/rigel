//! Route-coverage guard: every route registered on the router must either call
//! `rbac::authorize` or be an explicitly justified exception. Adding a route without an
//! authorization call fails this test. Also asserts that request bodies never carry an
//! org or workspace id (those come from the path only).

use std::fs;
use std::path::{Path, PathBuf};

/// Unauthenticated by design (credential exchange, discovery, health).
const PUBLIC: &[(&str, &str)] = &[
    ("healthz", "liveness probe"),
    ("readyz", "readiness probe"),
    ("openapi::serve", "public API description"),
    ("auth::signup", "account creation"),
    ("auth::login", "credential exchange"),
    ("providers::providers", "lists configured sign-in providers"),
    ("providers::login", "starts a sign-in redirect"),
    (
        "providers::callback",
        "sign-in redirect target (state-bound)",
    ),
    (
        "providers::github_token",
        "exchanges a GitHub token for a session",
    ),
    ("oidc::login", "starts an org SSO redirect"),
    ("oidc::callback", "SSO redirect target (state-bound)"),
    ("saml::metadata", "public SP metadata derived from the slug"),
    ("saml::login", "starts an org SAML redirect"),
    (
        "saml::acs",
        "authenticates by the IdP's signed assertion (verified, replay-checked)",
    ),
    (
        "oidc_presets::list_presets",
        "static list of provider presets",
    ),
    (
        "scim::service_provider_config",
        "SCIM bearer token (ScimOrg)",
    ),
    (
        "scim::list_users",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
    (
        "scim::create_user",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
    (
        "scim::get_user",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
    (
        "scim::replace_user",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
    (
        "scim::patch_user",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
    (
        "scim::delete_user",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
    (
        "scim::list_groups",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
    (
        "scim::create_group",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
    (
        "scim::get_group",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
    (
        "scim::replace_group",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
    (
        "scim::patch_group",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
    (
        "scim::delete_group",
        "SCIM bearer token (ScimOrg); org comes from the token",
    ),
];

/// Authenticated, acting only on the caller's own account (every query is keyed by
/// `ctx.user_id`); no org data is reachable. The handler must take an `AuthCtx`.
const SELF: &[(&str, &str)] = &[
    ("auth::logout", "own session"),
    ("auth::me", "own identity"),
    ("auth::create_token", "own tokens"),
    ("auth::list_tokens", "own tokens"),
    ("auth::revoke_token", "own tokens (user_id in WHERE)"),
    ("providers::list_identities", "own identities"),
    (
        "providers::unlink_identity",
        "own identities (user_id in WHERE)",
    ),
    ("providers::connect", "own account linking"),
    ("oidc::connect", "own account linking"),
    ("orgs::create_org", "caller becomes owner of a new org"),
    ("orgs::list_orgs", "orgs the caller belongs to"),
    (
        "orgs::my_invitations",
        "invitations addressed to the caller's email",
    ),
    (
        "orgs::accept_invitation",
        "single-use secret + caller's email",
    ),
    (
        "orgs::decline_invitation",
        "invitation addressed to the caller",
    ),
    (
        "orgs::leave_org",
        "removes the caller's own membership; no-op for non-members",
    ),
];

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn balanced(s: &str, open: usize) -> &str {
    let b = s.as_bytes();
    let (mut depth, mut i) = (0i32, open);
    while i < b.len() {
        match b[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return &s[open..=i];
                }
            }
            _ => {}
        }
        i += 1;
    }
    &s[open..]
}

/// `(path, handler)` pairs found in `.route(...)` calls of one file.
fn routes_in(src: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = src[from..].find(".route(") {
        let open = from + i + ".route".len();
        let call = balanced(src, open);
        from = open + call.len();
        let path = call.split('"').nth(1).unwrap_or_default().to_string();
        let mut rest = call;
        while let Some(j) = ["get(", "post(", "put(", "patch(", "delete("]
            .iter()
            .filter_map(|m| rest.find(m).map(|k| (k, m.len())))
            .min()
        {
            let after = &rest[j.0 + j.1..];
            let end = after.find(')').unwrap_or(after.len());
            let name = after[..end].trim();
            if !name.is_empty() {
                out.push((path.clone(), name.to_string()));
            }
            rest = &after[end..];
        }
    }
    out
}

struct Src {
    path: PathBuf,
    text: String,
}

fn handler_body<'a>(files: &'a [Src], here: &Path, handler: &str) -> Option<&'a str> {
    let mut segs: Vec<&str> = handler.split("::").collect();
    let name = segs.pop()?;
    let module = segs.pop();
    let cand: Vec<&Src> = files
        .iter()
        .filter(|f| match module {
            Some(m) => f.path.file_stem().is_some_and(|s| s == m),
            None => f.path == here,
        })
        .collect();
    for f in cand {
        for needle in [format!("async fn {name}("), format!("fn {name}(")] {
            if let Some(i) = f.text.find(&needle) {
                let rest = &f.text[i..];
                let end = rest.find("\n}\n").unwrap_or(rest.len());
                return Some(&rest[..end]);
            }
        }
    }
    None
}

#[test]
fn every_route_is_authorized_or_explicitly_exempt() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = Vec::new();
    rs_files(&root, &mut paths);
    let files: Vec<Src> = paths
        .into_iter()
        .map(|p| Src {
            text: fs::read_to_string(&p).unwrap(),
            path: p,
        })
        .collect();

    let mut seen = Vec::new();
    let mut failures = Vec::new();
    let mut checked = 0;
    for f in &files {
        // Skip this file: it mentions `.route(` in prose and code.
        if f.path.ends_with("rbac/coverage.rs") {
            continue;
        }
        for (path, handler) in routes_in(&f.text) {
            checked += 1;
            seen.push(handler.clone());
            let Some(body) = handler_body(&files, &f.path, &handler) else {
                failures.push(format!("{path}: handler `{handler}` not found"));
                continue;
            };
            let is_public = PUBLIC.iter().any(|(h, _)| *h == handler);
            let is_self = SELF.iter().any(|(h, _)| *h == handler);
            if is_public || is_self {
                if is_self && !body.contains("AuthCtx") {
                    failures.push(format!("{path}: self-scoped `{handler}` must take AuthCtx"));
                }
                if path.contains("{org_id}") && handler != "orgs::leave_org" {
                    failures.push(format!(
                        "{path}: org-scoped route `{handler}` cannot be exempt"
                    ));
                }
                continue;
            }
            if !body.contains("authorize(") {
                failures.push(format!("{path}: `{handler}` never calls rbac::authorize"));
            }
        }
    }
    assert!(checked > 60, "route scan found only {checked} routes");
    for (h, _) in PUBLIC.iter().chain(SELF) {
        assert!(seen.iter().any(|s| s == h), "stale exemption `{h}`");
    }
    assert!(
        failures.is_empty(),
        "unauthorized routes:\n{}",
        failures.join("\n")
    );
}

#[test]
fn scanner_detects_a_missing_authorization_call() {
    let src = r#"Router::new().route("/orgs/{org_id}/x", get(orgs::oops).post(orgs::ok))"#;
    let r = routes_in(src);
    assert_eq!(
        r,
        vec![
            ("/orgs/{org_id}/x".to_string(), "orgs::oops".to_string()),
            ("/orgs/{org_id}/x".to_string(), "orgs::ok".to_string())
        ]
    );
    let files = [Src {
        path: PathBuf::from("orgs.rs"),
        text: "pub async fn oops() {\n    nothing();\n}\npub async fn ok() {\n    rbac::authorize(&st);\n}\n"
            .into(),
    }];
    let here = Path::new("app.rs");
    assert!(
        !handler_body(&files, here, "orgs::oops")
            .unwrap()
            .contains("authorize(")
    );
    assert!(
        handler_body(&files, here, "orgs::ok")
            .unwrap()
            .contains("authorize(")
    );
}

#[test]
fn request_bodies_never_carry_org_or_workspace_ids() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = Vec::new();
    rs_files(&root, &mut paths);
    for p in paths {
        if p.ends_with("rbac/coverage.rs") {
            continue;
        }
        let text = fs::read_to_string(&p).unwrap();
        let mut from = 0;
        while let Some(i) = text[from..].find("pub struct ") {
            let at = from + i;
            from = at + 1;
            // Attributes sit directly above the struct, within a few hundred bytes.
            let head = &text[at.saturating_sub(400)..at];
            let attrs = head.rsplit("\n\n").next().unwrap_or(head);
            if !attrs.contains("Deserialize") {
                continue;
            }
            let Some(end) = text[at..].find("\n}") else {
                continue;
            };
            for line in text[at..at + end].lines() {
                let l = line.trim();
                for banned in ["org_id", "org", "workspace_id", "ws_id", "org_slug"] {
                    assert!(
                        !l.starts_with(&format!("pub {banned}:")),
                        "{}: request body field `{banned}` (ids come from the path)",
                        p.display()
                    );
                }
            }
        }
    }
}
