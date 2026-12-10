//! HTML pages of the fake identity provider: the test login page, errors,
//! `form_post` responses and the signed-out page. Plain, unbranded, every
//! value escaped.

use super::{Preset, UserCfg};

/// Escape text for HTML element content and double-quoted attributes.
pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

const STYLE: &str = "body{font:15px/1.45 system-ui,sans-serif;background:#f4f5f7;color:#1d2330;margin:0}\
main{max-width:460px;margin:48px auto;background:#fff;border:1px solid #dfe2e8;border-radius:10px;padding:28px}\
h1{font-size:20px;margin:0 0 4px}.sub{color:#5b6475;font-size:13px;margin:0 0 18px}\
.badge{display:inline-block;font-size:11px;background:#fff3cd;color:#7a5a00;border:1px solid #f0d78a;border-radius:4px;padding:1px 6px}\
button{display:block;width:100%;text-align:left;margin:8px 0;padding:10px 12px;border:1px solid #cfd4dc;border-radius:8px;background:#fafbfc;font:inherit;cursor:pointer}\
button:hover{background:#eef2f8}button .m{display:block;color:#5b6475;font-size:12px}\
button.deny{text-align:center;color:#a1261b;border-color:#e3b4ae;background:#fff}\
code{background:#f0f1f4;padding:1px 4px;border-radius:3px}";

fn page(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" \
         content=\"width=device-width\"><meta name=\"referrer\" content=\"no-referrer\">\
         <title>{}</title><style>{STYLE}</style></head><body><main>{body}</main></body></html>",
        esc(title)
    )
}

/// The login page: one button per test user, plus "Deny consent". `params` are
/// the authorization request parameters, posted back unchanged.
pub fn login(
    preset: Preset,
    action: &str,
    client_id: &str,
    params: &[(String, String)],
    users: &[UserCfg],
) -> String {
    let mut hidden = String::new();
    for (k, v) in params {
        if k.starts_with("rigel_") {
            continue;
        }
        hidden.push_str(&format!(
            "<input type=\"hidden\" name=\"{}\" value=\"{}\">",
            esc(k),
            esc(v)
        ));
    }
    let mut buttons = String::new();
    for u in users {
        let mut meta = vec![];
        if let Some(e) = &u.email {
            meta.push(esc(e));
        }
        if !u.roles.is_empty() {
            meta.push(format!("roles: {}", esc(&u.roles.join(", "))));
        }
        if !u.groups.is_empty() {
            meta.push(format!("groups: {}", esc(&u.groups.join(", "))));
        }
        buttons.push_str(&format!(
            "<button type=\"submit\" name=\"rigel_user\" value=\"{}\">{}<span class=\"m\">{}</span></button>",
            esc(&u.id),
            esc(u.name.as_deref().unwrap_or(&u.id)),
            meta.join(" &middot; ")
        ));
    }
    if users.is_empty() {
        buttons.push_str("<p>No test users yet. Add <code>[[users]]</code> to <code>services/oidc.toml</code>.</p>");
    }
    let title = format!("Rigel test login ({}-compatible)", preset.label());
    page(
        &title,
        &format!(
            "<h1>{}</h1><p class=\"sub\"><span class=\"badge\">test provider</span> \
             Not a real sign-in: Rigel stands in for the identity provider during \
             development.</p><p>Sign in to <b>{}</b> as:</p>\
             <form method=\"post\" action=\"{}\">{hidden}{buttons}\
             <button class=\"deny\" type=\"submit\" name=\"rigel_action\" value=\"deny\">Deny consent</button>\
             </form>",
            esc(&title),
            esc(client_id),
            esc(action)
        ),
    )
}

/// An authorization error that must not be redirected (bad client or redirect URI).
pub fn error(message: &str) -> String {
    page(
        "Rigel test login: error",
        &format!(
            "<h1>Cannot sign in</h1><p class=\"sub\"><span class=\"badge\">test provider</span></p><p>{}</p>",
            esc(message)
        ),
    )
}

/// `response_mode=form_post`: a form the browser posts to the client. The inline
/// script is allowed by its CSP hash only; without scripts the button works.
pub fn form_post(redirect_uri: &str, fields: &[(&str, String)]) -> String {
    let mut inputs = String::new();
    for (k, v) in fields {
        inputs.push_str(&format!(
            "<input type=\"hidden\" name=\"{}\" value=\"{}\">",
            esc(k),
            esc(v)
        ));
    }
    page(
        "Rigel test login: continue",
        &format!(
            "<form id=\"f\" method=\"post\" action=\"{}\">{inputs}\
             <button type=\"submit\">Continue to the app</button></form>\
             <script>{FORM_POST_SCRIPT}</script>",
            esc(redirect_uri)
        ),
    )
}

/// The only script the server ever sends (allowed by hash in the CSP).
pub const FORM_POST_SCRIPT: &str = "document.getElementById('f').submit();";

/// After RP-initiated logout without a redirect.
pub fn signed_out() -> String {
    page(
        "Signed out",
        "<h1>Signed out</h1><p class=\"sub\"><span class=\"badge\">test provider</span></p>\
         <p>You are signed out of the Rigel test provider.</p>",
    )
}

/// `/`: what this server is.
pub fn index(base: &str) -> String {
    let mut rows = String::new();
    for p in Preset::ALL {
        let ep = p.endpoints();
        let link = p
            .discovery_path()
            .map(|d| format!("<a href=\"{}\">discovery</a>", esc(&d)))
            .unwrap_or_else(|| "OAuth 2 only".to_owned());
        rows.push_str(&format!(
            "<li><b>{}</b>: <code>{}{}</code> ({link})</li>",
            esc(p.label()),
            esc(base),
            esc(&ep.issuer)
        ));
    }
    page(
        "Rigel test identity provider",
        &format!(
            "<h1>Rigel test identity provider</h1><p class=\"sub\"><span class=\"badge\">test provider</span> \
             For development and tests only.</p><p>Issuers:</p><ul>{rows}</ul>"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_page_escapes_everything() {
        let users = vec![UserCfg {
            id: "a\"><script>".into(),
            sub: None,
            email: Some("<b>@x".into()),
            email_verified: true,
            name: None,
            given_name: None,
            family_name: None,
            picture: None,
            locale: None,
            hd: None,
            oid: None,
            roles: vec![],
            groups: vec![],
            password: None,
            claims: Default::default(),
        }];
        let html = login(
            Preset::Google,
            "/google/o/oauth2/v2/auth",
            "c<1>",
            &[("state".into(), "\"><img src=x onerror=1>".into())],
            &users,
        );
        assert!(
            !html.contains("<script>") && !html.contains("<img"),
            "{html}"
        );
        assert!(html.contains("Rigel test login (Google-compatible)"));
        assert!(html.contains("Deny consent"));
    }
}
