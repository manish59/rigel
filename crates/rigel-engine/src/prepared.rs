//! Building the request that goes on the wire, shared by Send and Preview.
//!
//! [`build_http`] is the one step between "the request after pre-request
//! scripts" and "bytes on the wire": interpolation, body encoding, simple
//! auth ([`crate::http::prepare`]), auth hooks (SigV4, JWT, OAuth 1.0, ...)
//! and trace headers. The send pipeline (`single::execute_request`) calls it,
//! and so does [`preview_one`], so a preview can never disagree with a send.
//! With the same [`SendOptions::seed`], dynamic variables (`{{$guid}}`,
//! `{{$randomEmail}}`) and template helpers (`random.*`, `faker.*`) produce
//! the same values in both.

use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use rigel_model::{Auth, Collection, Request};
use rigel_script::{ConsoleLine, Engines, Header, ScriptInfo, ScriptRequest, VariableScopes};
use serde::Serialize;

use crate::auth::{self, AuthContext};
use crate::http::{
    AllowedFiles, HttpClient, PreparedBody, PreparedRequest, prepare_allowing, script_view,
};
use crate::runner::RequestResult;
use crate::single::{ItemStage, SendOptions, Trust, restricted_file_use};
use crate::template::{TemplateCtx, TemplateError};

/// Whether [`build_http`] prepares a real send or a preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuildMode {
    /// Everything runs (OAuth 2.0 may fetch a token).
    Send,
    /// Nothing touches the network: OAuth 2.0 shows a placeholder.
    Preview,
}

/// The request ready to send.
pub(crate) struct Built {
    pub prepared: PreparedRequest,
    /// URL before query-string credentials were added (safe for reports).
    pub display_url: String,
    /// The effective auth with variables resolved (for the 401 challenge).
    pub resolved_auth: Auth,
    /// Notes for a preview (values computed at send time).
    pub notes: Vec<String>,
}

/// Placeholder shown where an OAuth 2.0 token is fetched at send time.
pub const OAUTH2_PLACEHOLDER: &str = "Bearer <token fetched when the request is sent>";

/// Interpolate, encode, authenticate: the request exactly as it will be sent.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_http(
    req: &Request,
    view: &ScriptRequest,
    effective_auth: &Auth,
    vars: &VariableScopes,
    base_dir: &Path,
    allow_outside_files: bool,
    allowed_files: &AllowedFiles,
    auth_ctx: &AuthContext<'_>,
    correlate: Option<&str>,
    mode: BuildMode,
) -> Result<Built, String> {
    let (mut prepared, display_url) = prepare_allowing(
        req,
        view,
        effective_auth,
        vars,
        base_dir,
        allow_outside_files,
        allowed_files,
    )
    .await
    .map_err(|e| e.to_string())?;
    let resolved_auth = auth::resolve(effective_auth, vars);
    let mut notes = Vec::new();
    match (&resolved_auth, mode) {
        (Auth::OAuth2(_), BuildMode::Preview) => {
            if !prepared
                .headers
                .iter()
                .any(|h| h.key.eq_ignore_ascii_case("authorization"))
            {
                prepared.headers.push(Header {
                    key: "Authorization".into(),
                    value: OAUTH2_PLACEHOLDER.into(),
                });
            }
            notes.push(
                "OAuth 2.0: the access token is fetched (or taken from the cache) when the \
                 request is sent."
                    .into(),
            );
        }
        _ => auth::apply(&resolved_auth, &mut prepared, auth_ctx)
            .await
            .map_err(|e| e.to_string())?,
    }
    if mode == BuildMode::Preview {
        match &resolved_auth {
            Auth::AwsSigV4(_)
            | Auth::OAuth1(_)
            | Auth::Hawk(_)
            | Auth::Akamai(_)
            | Auth::Asap(_)
            | Auth::Jwt(_) => notes.push(
                "The auth signature includes a timestamp and nonce, so it is computed again \
                 for each send."
                    .into(),
            ),
            Auth::Digest(_) => notes.push(
                "Digest auth: the Authorization header is computed after the server's 401 \
                 challenge."
                    .into(),
            ),
            Auth::Ntlm(_) => {
                notes.push("NTLM: the handshake continues after the first response.".into())
            }
            _ => {}
        }
    }
    if let Some(run_id) = correlate {
        crate::single::inject_correlation(&mut prepared, run_id);
    }
    Ok(Built {
        prepared,
        display_url,
        resolved_auth,
        notes,
    })
}

/// Options for [`preview_one`].
#[derive(Debug, Clone, Copy, Default)]
pub struct PreviewOptions {
    /// Run the pre-request scripts first (in the sandbox; they may have side
    /// effects such as `pm.sendRequest`). Off by default.
    pub run_pre_request: bool,
}

/// Where a previewed header comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HeaderOrigin {
    /// The request's own headers.
    Request,
    /// Added for the body (`Content-Type`).
    Body,
    /// Added by auth (inherited auth included).
    Auth,
    /// Added by the HTTP client (`Host`, `User-Agent`, `Accept`, ...).
    Client,
    /// From the cookie jar.
    Cookie,
}

impl HeaderOrigin {
    /// Short label.
    pub fn label(self) -> &'static str {
        match self {
            HeaderOrigin::Request => "request",
            HeaderOrigin::Body => "body",
            HeaderOrigin::Auth => "auth",
            HeaderOrigin::Client => "client",
            HeaderOrigin::Cookie => "cookie jar",
        }
    }
}

/// One header as it will be sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreviewHeader {
    /// Name.
    pub key: String,
    /// Value (unmasked; see `secret`).
    pub value: String,
    /// Why it is there.
    pub origin: HeaderOrigin,
    /// The value is a credential or contains a secret: show it masked.
    pub secret: bool,
}

/// A template that failed to render.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TemplateIssue {
    /// Where: `url`, `header Foo`, `body`, ...
    pub field: String,
    /// What went wrong.
    pub message: String,
    /// 1-based line in that field's text.
    pub line: Option<usize>,
    /// 1-based column (characters) in that line.
    pub column: Option<usize>,
}

/// A `{{variable}}` left unresolved in what will be sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unresolved {
    /// Where: `url`, `header Foo`, `body`.
    pub field: String,
    /// Variable name.
    pub name: String,
}

/// What a send would transmit, without sending it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RequestPreview {
    /// Request kind (`http`, `graphql`, `websocket`, `grpc`, `kafka`, `db`, ...).
    pub kind: String,
    /// Method (the kind in upper case for non-HTTP items).
    pub method: String,
    /// Final URL with query parameters (the target for non-HTTP items).
    pub url: String,
    /// Every header, in send order (client headers last).
    pub headers: Vec<PreviewHeader>,
    /// Body bytes after templates and dynamic variables.
    #[serde(skip)]
    pub body: Bytes,
    /// For bodies that are not shown as bytes (multipart, files).
    pub body_note: Option<String>,
    /// `Content-Type` of the body.
    pub content_type: Option<String>,
    /// Template errors with positions.
    pub template_errors: Vec<TemplateIssue>,
    /// Unresolved variables.
    pub unresolved: Vec<Unresolved>,
    /// Things to know (scripts, signatures, tokens fetched at send time).
    pub notices: Vec<String>,
    /// The request (or a folder above it) has pre-request scripts.
    pub has_pre_request: bool,
    /// They ran for this preview.
    pub pre_request_ran: bool,
    /// Script console output, when they ran.
    pub console: Vec<ConsoleLine>,
    /// Secret values to mask wherever they appear.
    #[serde(skip)]
    pub secrets: Vec<String>,
    /// Why nothing can be sent (a refused file, a script error, a bad URL).
    pub error: Option<String>,
    /// A pre-request script skipped the request.
    pub skipped: bool,
}

/// Notice shown when pre-request scripts exist but did not run.
pub const SCRIPT_NOTICE: &str = "Pre-request script will run on send and may change this.";

/// Show exactly what [`crate::send_one`] with the same `opts` would send,
/// without sending it. Pre-request scripts run only when asked. Never
/// touches the network unless a script you chose to run does.
pub async fn preview_one(
    http: &HttpClient,
    engines: &Arc<Engines>,
    collection: &Collection,
    path: &str,
    request: &Request,
    opts: &SendOptions,
    popts: PreviewOptions,
) -> RequestPreview {
    let tokens = opts.tokens.clone().unwrap_or_default();
    let (ancestors, mut vars, params) =
        match crate::single::single_setup(http, collection, path, opts, ItemStage::Pre).await {
            Ok(x) => x,
            Err(e) => {
                return RequestPreview {
                    kind: request.kind.as_str().to_owned(),
                    error: Some(e.to_string()),
                    ..Default::default()
                };
            }
        };
    let fut = async {
        let mut out = RequestPreview {
            kind: request.kind.as_str().to_owned(),
            ..Default::default()
        };
        out.has_pre_request = ancestors.iter().any(|f| f.scripts.pre_request.is_some())
            || request.scripts.pre_request.is_some();
        if opts.trust == Trust::Restricted {
            if let Some(what) = restricted_file_use(&request.body) {
                out.error = Some(format!(
                    "{what} refused: workspace not trusted (run `rigel trust <dir>`)"
                ));
                return out;
            }
            if out.has_pre_request {
                out.notices
                    .push("Scripts do not run: this workspace is not trusted.".into());
            }
        }
        let mut view = script_view(request);
        if out.has_pre_request && params.run_scripts {
            if popts.run_pre_request {
                let info = ScriptInfo {
                    request_name: request.name.clone(),
                    request_path: path.to_owned(),
                    iteration: 0,
                    iteration_count: 1,
                    environment_name: params.environment_name.clone(),
                    run_id: String::new(),
                    seed: params.run.seed,
                    stream: 0,
                };
                let mut result = RequestResult {
                    iteration: 0,
                    path: path.to_owned(),
                    name: request.name.clone(),
                    folders: vec![],
                    method: request.method.to_uppercase(),
                    url: request.url.clone(),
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
                    attempts: 1,
                    flaky: false,
                    quarantined: false,
                    steps: vec![],
                    failure: None,
                };
                let pre = crate::single::run_pre_request(
                    http,
                    engines,
                    &ancestors,
                    request,
                    view,
                    &mut vars,
                    &params,
                    &request.settings,
                    &info,
                    &mut result,
                )
                .await;
                view = pre.view;
                out.pre_request_ran = true;
                out.skipped = pre.skip;
                out.console = result.console;
                if let Some(e) = result.error {
                    out.error = Some(e);
                }
            } else {
                out.notices.push(SCRIPT_NOTICE.into());
            }
        }
        params.log.note_secrets(&params.secret_keys, &vars);
        out.template_errors = template_issues(request, &view, &vars);
        let effective_auth = Collection::effective_auth(&ancestors, request);
        if !request.kind.is_http_like() {
            preview_item(request, effective_auth, &vars, &mut out);
        } else {
            let token_scope = crate::auth::token_scope(&opts.base_dir);
            let auth_ctx = AuthContext {
                http,
                tokens: &tokens,
                interactive: false,
                scope: &token_scope,
                // Preview never fetches a token.
                guard: None,
            };
            match build_http(
                request,
                &view,
                effective_auth,
                &vars,
                &opts.base_dir,
                opts.allow_outside_files,
                &opts.allowed_outside_files,
                &auth_ctx,
                None,
                BuildMode::Preview,
            )
            .await
            {
                Ok(b) => fill_http(http, view.headers.len(), b, &mut out),
                Err(e) => out.error = Some(e),
            }
        }
        out.secrets = params.log.secret_values();
        let masker = crate::netlog::mask::Masker::new(&out.secrets, crate::netlog::mask::DOTS);
        for h in &mut out.headers {
            h.secret = masker.header_is_secret(&h.key, &h.value);
        }
        out.unresolved = unresolved_in(&out);
        if !out.unresolved.is_empty() {
            out.notices.push(
                "Unresolved {{variables}} are sent as literal text unless a script sets them."
                    .into(),
            );
        }
        if mentions_clock(request) {
            out.notices.push(
                "Time-based values ($timestamp, $isoTimestamp, now()) are taken when the \
                 request is sent."
                    .into(),
            );
        }
        out
    };
    crate::single::with_seed(opts.seed, fut).await
}

/// "Get new access token": resolve the request's effective OAuth 2.0 auth
/// exactly as [`crate::send_one`] with the same `opts` would (inherited auth,
/// environment, run values, secret references), run the
/// grant now (`opts.interactive` allows a browser login) and store the token
/// in `opts.tokens`, scoped to `opts.base_dir`, so the next send uses it and
/// refreshes it with the refresh token when it expires. Pre-request scripts
/// do not run.
pub async fn fetch_oauth2_token(
    http: &HttpClient,
    collection: &Collection,
    path: &str,
    request: &Request,
    opts: &SendOptions,
) -> Result<auth::oauth2::NewToken, String> {
    let tokens = opts.tokens.clone().unwrap_or_default();
    let (ancestors, vars, params) =
        crate::single::single_setup(http, collection, path, opts, ItemStage::Pre)
            .await
            .map_err(|e| e.to_string())?;
    let effective = Collection::effective_auth(&ancestors, request);
    let Auth::OAuth2(cfg) = auth::resolve(effective, &vars) else {
        return Err("this request does not use OAuth 2.0".into());
    };
    let scope = auth::token_scope(&opts.base_dir);
    let ctx = AuthContext {
        http,
        tokens: &tokens,
        interactive: opts.interactive,
        scope: &scope,
        guard: opts.guard.as_ref(),
    };
    params.log.note_secrets(&params.secret_keys, &vars);
    auth::oauth2::get_new_token(&cfg, &ctx)
        .await
        .map_err(|e| params.log.scrub(&e.to_string()))
}

fn mentions_clock(req: &Request) -> bool {
    let s = serde_json::to_string(req).unwrap_or_default();
    s.contains("$timestamp") || s.contains("$isoTimestamp") || s.contains("now(")
}

fn fill_http(http: &HttpClient, user_headers: usize, b: Built, out: &mut RequestPreview) {
    let p = b.prepared;
    out.method = p.method.clone();
    out.url = p.url.clone();
    out.notices.extend(b.notes);
    for (i, h) in p.headers.iter().enumerate() {
        let origin = if i < user_headers {
            HeaderOrigin::Request
        } else if h.key.eq_ignore_ascii_case("content-type") {
            HeaderOrigin::Body
        } else {
            HeaderOrigin::Auth
        };
        out.headers.push(PreviewHeader {
            key: h.key.clone(),
            value: h.value.clone(),
            origin,
            secret: false,
        });
    }
    for h in crate::netlog::client_headers(http, &p) {
        let origin = if h.key.eq_ignore_ascii_case("cookie") {
            HeaderOrigin::Cookie
        } else {
            HeaderOrigin::Client
        };
        out.headers.push(PreviewHeader {
            key: h.key,
            value: h.value,
            origin,
            secret: false,
        });
    }
    out.content_type = out
        .headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
        .map(|h| h.value.clone());
    let body = crate::netlog::request_body(&p.body);
    match &p.body {
        PreparedBody::Bytes(b) => out.body = b.clone(),
        PreparedBody::None => {}
        _ => {
            out.body = body.bytes;
            out.body_note = body.note;
        }
    }
}

/// Non-HTTP items: the resolved target, headers and payload.
fn preview_item(
    request: &Request,
    effective_auth: &Auth,
    vars: &VariableScopes,
    out: &mut RequestPreview,
) {
    let mut with_auth = request.clone();
    with_auth.auth = effective_auth.clone();
    let resolved = match crate::protocol::resolve(&with_auth, vars) {
        Ok(r) => r,
        Err(e) => {
            out.error = Some(e);
            return;
        }
    };
    out.method = request.kind.as_str().to_uppercase();
    out.url = resolved.target();
    out.headers = resolved
        .headers
        .iter()
        .filter(|h| h.enabled && !h.key.is_empty())
        .map(|h| PreviewHeader {
            key: h.key.clone(),
            value: h.value.clone(),
            origin: HeaderOrigin::Request,
            secret: false,
        })
        .collect();
    let (body, ct): (String, &str) = match request.kind {
        rigel_model::RequestKind::Db => match &resolved.db {
            Some(d) => {
                let mut s = d.sql.clone();
                if !d.params.is_empty() {
                    s.push_str("\n\n-- parameters\n");
                    for (i, p) in d.params.iter().enumerate() {
                        s.push_str(&format!("-- ${}: {p}\n", i + 1));
                    }
                }
                (s, "application/sql")
            }
            None => (String::new(), "text/plain"),
        },
        rigel_model::RequestKind::Grpc => json_of(&resolved.grpc),
        rigel_model::RequestKind::Kafka => json_of(&resolved.kafka),
        rigel_model::RequestKind::Message => json_of(&resolved.message),
        rigel_model::RequestKind::Mail => json_of(&resolved.mail),
        _ => json_of(&resolved.websocket),
    };
    out.body = Bytes::from(body.into_bytes());
    out.content_type = Some(ct.to_owned());
}

fn json_of<T: Serialize>(v: &Option<T>) -> (String, &'static str) {
    match v {
        Some(v) => (
            serde_json::to_string_pretty(v).unwrap_or_default(),
            "application/json",
        ),
        None => (String::new(), "application/json"),
    }
}

/// 1-based column (in characters) of byte offset `pos` in `text`.
fn column_at(text: &str, pos: usize) -> usize {
    let pos = pos.min(text.len());
    let line_start = text[..pos].rfind('\n').map_or(0, |i| i + 1);
    text[line_start..pos].chars().count() + 1
}

fn issue(field: &str, text: &str, e: TemplateError) -> TemplateIssue {
    TemplateIssue {
        field: field.to_owned(),
        column: e.range.as_ref().map(|r| column_at(text, r.start)),
        line: e.line,
        message: e.message,
    }
}

/// Template errors in every text the request sends, with positions.
fn template_issues(
    req: &Request,
    view: &ScriptRequest,
    vars: &VariableScopes,
) -> Vec<TemplateIssue> {
    // A throwaway context: diagnostics must not consume the send's seeded stream.
    let ctx = TemplateCtx::with_seed(Some(0));
    let mut out = Vec::new();
    let mut check = |field: &str, text: &str| {
        if (text.contains("{{") || text.contains("{%"))
            && let Err(e) = crate::template::preview(text, vars, &ctx)
        {
            out.push(issue(field, text, e));
        }
    };
    check("url", &view.url);
    for h in &view.headers {
        check(&format!("header {}", h.key), &h.value);
    }
    match &req.body {
        rigel_model::Body::FormUrlencoded { fields } => {
            for f in fields.iter().filter(|f| f.enabled) {
                check(&format!("form field {}", f.key), &f.value);
            }
        }
        rigel_model::Body::Multipart { parts } => {
            for p in parts.iter().filter(|p| p.enabled) {
                check(&format!("form part {}", p.key), &p.value);
            }
        }
        _ => {
            if let Some(b) = &view.body {
                check("body", b);
            }
        }
    }
    out
}

/// `{{name}}` tokens left in the URL, headers and body.
fn unresolved_in(p: &RequestPreview) -> Vec<Unresolved> {
    let mut out: Vec<Unresolved> = Vec::new();
    let mut scan = |field: &str, text: &str| {
        for name in leftover_vars(text) {
            if !out.iter().any(|u| u.name == name && u.field == field) {
                out.push(Unresolved {
                    field: field.to_owned(),
                    name,
                });
            }
        }
    };
    scan("url", &p.url);
    for h in &p.headers {
        scan(&format!("header {}", h.key), &h.value);
    }
    if let Ok(b) = std::str::from_utf8(&p.body) {
        scan("body", b);
    }
    out
}

/// Names of plain `{{variable}}` tokens in `text` (expressions are not names).
pub fn leftover_vars(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else { break };
        // An unclosed `{{` before this one: start again at the inner one.
        if let Some(inner) = after[..end].find("{{") {
            rest = &after[inner..];
            continue;
        }
        let name = after[..end].trim();
        let plain = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '$'));
        if plain && !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
        rest = &after[end + 2..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_count_characters_from_the_line_start() {
        assert_eq!(column_at("abc", 0), 1);
        assert_eq!(column_at("ab\ncdé{{", 7), 4);
    }

    #[test]
    fn leftover_vars_skip_expressions() {
        assert_eq!(
            leftover_vars("{{a}} {{ b.c }} {{ random.int(1,2) }} {{a}} {{$x}}"),
            vec!["a", "b.c", "$x"]
        );
    }

    #[test]
    fn leftover_vars_survive_an_unclosed_tag() {
        assert_eq!(leftover_vars("{{ a | upper } and {{plan}}"), vec!["plan"]);
    }
}
