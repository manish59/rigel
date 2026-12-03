//! Git hosting providers behind one interface: GitHub (and Enterprise), GitLab
//! (and self-managed), Bitbucket Cloud and Azure DevOps.
//!
//! Tokens travel only in HTTP headers, never in URLs, argv or git remotes.
//! Every provider takes a base-URL override for self-hosted installs.

mod azure;
mod bitbucket;
mod gh;
mod gitlab;

use std::process::{Command, Stdio};

use serde::Serialize;
use serde_json::Value as Json;
use url::Url;

pub use crate::github::{RepoFilter, Token};
pub use azure::Azure;
pub use bitbucket::Bitbucket;
pub use gh::GitHub;
pub use gitlab::GitLab;

use crate::{Result, VcsError};

/// Which hosting service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// github.com or GitHub Enterprise.
    GitHub,
    /// gitlab.com or self-managed GitLab.
    GitLab,
    /// Bitbucket Cloud.
    Bitbucket,
    /// Azure DevOps.
    Azure,
}

impl ProviderKind {
    /// Lowercase name (`github`, `gitlab`, `bitbucket`, `azure`).
    pub fn name(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Bitbucket => "bitbucket",
            Self::Azure => "azure",
        }
    }

    /// Guess the provider from a remote's host name.
    pub fn detect(host: &str) -> Option<Self> {
        let h = host.to_ascii_lowercase();
        if h == "github.com" || h.starts_with("github.") {
            Some(Self::GitHub)
        } else if h == "gitlab.com" || h.starts_with("gitlab.") {
            Some(Self::GitLab)
        } else if h == "bitbucket.org" {
            Some(Self::Bitbucket)
        } else if h == "dev.azure.com"
            || h.ends_with(".visualstudio.com")
            || h == "ssh.dev.azure.com"
        {
            Some(Self::Azure)
        } else {
            None
        }
    }

    /// Default REST API base URL.
    pub fn default_api_url(self) -> &'static str {
        match self {
            Self::GitHub => "https://api.github.com",
            Self::GitLab => "https://gitlab.com/api/v4",
            Self::Bitbucket => "https://api.bitbucket.org/2.0",
            Self::Azure => "https://dev.azure.com",
        }
    }
}

impl std::str::FromStr for ProviderKind {
    type Err = VcsError;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "github" | "gh" => Ok(Self::GitHub),
            "gitlab" | "gl" => Ok(Self::GitLab),
            "bitbucket" | "bb" => Ok(Self::Bitbucket),
            "azure" | "azdo" | "ado" => Ok(Self::Azure),
            _ => Err(VcsError::Invalid {
                what: "provider",
                reason: format!("{s:?} (use github, gitlab, bitbucket or azure)"),
            }),
        }
    }
}

/// A repository on a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    /// GitHub owner, GitLab namespace (may contain `/`), Bitbucket workspace or Azure organization.
    pub owner: String,
    /// Repository name.
    pub name: String,
    /// Azure DevOps project.
    pub project: Option<String>,
}

impl RepoRef {
    /// Plain `owner/name` (GitHub, GitLab, Bitbucket).
    pub fn new(owner: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            name: name.into(),
            project: None,
        }
    }

    /// Parse a git remote URL for `kind`.
    pub fn from_remote(kind: ProviderKind, url: &str) -> Option<RepoRef> {
        let rest = if let Some((_, r)) = url.split_once("://") {
            r.split_once('@').map_or(r, |(_, h)| h).to_owned()
        } else {
            let (_, r) = url.split_once('@')?;
            r.replacen(':', "/", 1)
        };
        let parts: Vec<&str> = rest
            .trim_end_matches('/')
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();
        let parts = parts.get(1..)?;
        let clean = |s: &str| s.trim_end_matches(".git").to_owned();
        match kind {
            ProviderKind::Azure => {
                // https://dev.azure.com/org/project/_git/repo or ssh: v3/org/project/repo
                if let Some(i) = parts.iter().position(|p| *p == "_git") {
                    let (org, project) = (parts.first()?, parts.get(i.checked_sub(1)?)?);
                    let repo = parts.get(i + 1)?;
                    return Some(RepoRef {
                        owner: (*org).to_owned(),
                        name: clean(repo),
                        project: Some((*project).to_owned()),
                    });
                }
                match parts {
                    ["v3", org, project, repo] => Some(RepoRef {
                        owner: (*org).to_owned(),
                        name: clean(repo),
                        project: Some((*project).to_owned()),
                    }),
                    _ => None,
                }
            }
            ProviderKind::GitLab if parts.len() >= 2 => Some(RepoRef::new(
                parts[..parts.len() - 1].join("/"),
                clean(parts[parts.len() - 1]),
            )),
            _ if parts.len() == 2 => Some(RepoRef::new(parts[0], clean(parts[1]))),
            _ => None,
        }
    }
}

/// A repository returned by a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteRepo {
    /// `owner/name` (Azure: `org/project/name`).
    pub full_name: String,
    /// HTTPS clone URL.
    pub clone_url: String,
    /// Browser URL.
    pub web_url: String,
    /// Default branch (may be empty when the listing omits it).
    pub default_branch: String,
    /// Not public.
    pub private: bool,
}

/// Lifecycle of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PrState {
    /// Open for review.
    Open,
    /// Closed without merging.
    Closed,
    /// Merged.
    Merged,
}

/// Which pull requests to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrFilter {
    /// Open only.
    #[default]
    Open,
    /// Closed and merged.
    Closed,
    /// Everything.
    All,
}

/// A pull request (GitLab: merge request).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PullRequestInfo {
    /// Number shown to users (GitLab `iid`).
    pub number: u64,
    /// Title.
    pub title: String,
    /// State.
    pub state: PrState,
    /// Author login or display name.
    pub author: String,
    /// Branch with the changes.
    pub source_branch: String,
    /// Branch being merged into.
    pub target_branch: String,
    /// Browser URL.
    pub web_url: String,
    /// Description.
    pub body: String,
    /// Marked as draft.
    pub draft: bool,
    /// Commit at the tip of the source branch.
    pub head_sha: Option<String>,
}

/// A review comment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrComment {
    /// Provider's id for the comment.
    pub id: String,
    /// Author.
    pub author: String,
    /// Text.
    pub body: String,
    /// File the comment is attached to (`None` for a general comment).
    pub file: Option<String>,
    /// Line in the new version of the file.
    pub line: Option<u32>,
    /// Creation time as the provider reports it.
    pub created_at: String,
}

/// Outcome of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckState {
    /// Queued or running.
    Pending,
    /// Passed.
    Success,
    /// Failed, errored or cancelled.
    Failure,
    /// Skipped or not applicable.
    Neutral,
}

/// One CI check or status on a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrCheck {
    /// Check name.
    pub name: String,
    /// Outcome.
    pub state: CheckState,
    /// Details page.
    pub url: Option<String>,
}

/// Overall state of a set of checks: any failure, else any pending, else success.
pub fn overall_state(checks: &[PrCheck]) -> CheckState {
    if checks.iter().any(|c| c.state == CheckState::Failure) {
        CheckState::Failure
    } else if checks.iter().any(|c| c.state == CheckState::Pending) {
        CheckState::Pending
    } else if checks.iter().any(|c| c.state == CheckState::Success) {
        CheckState::Success
    } else {
        CheckState::Neutral
    }
}

/// A pull request to open.
#[derive(Debug, Clone)]
pub struct NewPr {
    /// Title.
    pub title: String,
    /// Description.
    pub body: String,
    /// Branch holding the changes.
    pub head: String,
    /// Branch to merge into.
    pub base: String,
    /// Open as a draft.
    pub draft: bool,
}

/// The verdict of a pull request review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewEvent {
    /// Approve the changes.
    Approve,
    /// Ask for changes (a body is required).
    RequestChanges,
    /// Comment without a verdict.
    Comment,
}

/// A comment to post on a pull request.
#[derive(Debug, Clone, Default)]
pub struct NewComment {
    /// Text.
    pub body: String,
    /// File to attach it to (`None` for a general comment).
    pub file: Option<String>,
    /// Line in the new version of `file`.
    pub line: Option<u32>,
}

/// How to authenticate to a provider.
#[derive(Debug, Clone)]
pub enum Credential {
    /// `Authorization: Bearer <token>`.
    Bearer(Token),
    /// HTTP basic auth (Bitbucket app password, Azure DevOps PAT with an empty user).
    Basic {
        /// User name (empty for Azure DevOps PATs).
        user: String,
        /// Password or PAT.
        secret: Token,
    },
    /// A custom header such as GitLab's `PRIVATE-TOKEN`.
    Header {
        /// Header name.
        name: &'static str,
        /// Header value.
        value: Token,
    },
}

fn env(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn cli_token(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let t = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !t.is_empty()).then_some(t)
}

/// Find credentials for `kind` in the environment or the provider's CLI.
///
/// GitHub: `GITHUB_TOKEN`, `GH_TOKEN`, `gh auth token`. GitLab: `GITLAB_TOKEN`,
/// `glab auth token`. Bitbucket: `BITBUCKET_TOKEN` or `BITBUCKET_USERNAME` +
/// `BITBUCKET_APP_PASSWORD`. Azure DevOps: `AZURE_DEVOPS_TOKEN` /
/// `AZURE_DEVOPS_EXT_PAT`, or `az account get-access-token`.
pub fn resolve_credential(kind: ProviderKind) -> Option<Credential> {
    match kind {
        ProviderKind::GitHub => crate::github::resolve_token().map(Credential::Bearer),
        ProviderKind::GitLab => env("GITLAB_TOKEN")
            .or_else(|| cli_token("glab", &["auth", "token"]))
            .map(|t| Credential::Header {
                name: "PRIVATE-TOKEN",
                value: Token::new(t),
            }),
        ProviderKind::Bitbucket => {
            if let Some(t) = env("BITBUCKET_TOKEN") {
                return Some(Credential::Bearer(Token::new(t)));
            }
            Some(Credential::Basic {
                user: env("BITBUCKET_USERNAME")?,
                secret: Token::new(env("BITBUCKET_APP_PASSWORD")?),
            })
        }
        ProviderKind::Azure => {
            if let Some(pat) = env("AZURE_DEVOPS_TOKEN").or_else(|| env("AZURE_DEVOPS_EXT_PAT")) {
                return Some(Credential::Basic {
                    user: String::new(),
                    secret: Token::new(pat),
                });
            }
            // 499b84ac-... is the Azure DevOps resource id.
            cli_token(
                "az",
                &[
                    "account",
                    "get-access-token",
                    "--resource",
                    "499b84ac-1321-427f-aa17-267ca6975798",
                    "--query",
                    "accessToken",
                    "-o",
                    "tsv",
                ],
            )
            .map(|t| Credential::Bearer(Token::new(t)))
        }
    }
}

pub(crate) fn provider_err(provider: &'static str, message: impl Into<String>) -> VcsError {
    VcsError::Provider {
        provider,
        message: message.into(),
    }
}

/// Percent-encode one URL path segment.
pub(crate) fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Navigate `v` by keys and return the string there (empty when absent).
pub(crate) fn st(v: &Json, path: &[&str]) -> String {
    let mut n = v;
    for k in path {
        n = &n[*k];
    }
    n.as_str().unwrap_or_default().to_owned()
}

pub(crate) fn opt_str(v: &Json, path: &[&str]) -> Option<String> {
    Some(st(v, path)).filter(|s| !s.is_empty())
}

/// A tiny authenticated JSON-over-HTTP client shared by the providers.
#[derive(Debug, Clone)]
pub(crate) struct Http {
    client: reqwest::Client,
    base: Url,
    cred: Credential,
    provider: &'static str,
}

impl Http {
    pub(crate) fn new(provider: &'static str, base_url: &str, cred: Credential) -> Result<Http> {
        let base = Url::parse(base_url.trim_end_matches('/'))
            .map_err(|e| provider_err(provider, format!("bad base URL: {e}")))?;
        if !matches!(base.scheme(), "http" | "https") {
            return Err(provider_err(provider, "base URL must be http or https"));
        }
        let client = reqwest::Client::builder()
            .user_agent("rigel")
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| provider_err(provider, e.to_string()))?;
        Ok(Http {
            client,
            base,
            cred,
            provider,
        })
    }

    pub(crate) fn base_str(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }

    fn url(&self, path: &str) -> Result<Url> {
        Url::parse(&format!("{}{path}", self.base_str()))
            .map_err(|e| provider_err(self.provider, format!("bad URL: {e}")))
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.cred {
            Credential::Bearer(t) => rb.bearer_auth(t.expose()),
            Credential::Basic { user, secret } => rb.basic_auth(user, Some(secret.expose())),
            Credential::Header { name, value } => rb.header(*name, value.expose()),
        }
    }

    async fn send(
        &self,
        rb: reqwest::RequestBuilder,
    ) -> Result<(reqwest::header::HeaderMap, String)> {
        let resp = self
            .auth(rb)
            .send()
            .await
            .map_err(|e| provider_err(self.provider, e.without_url().to_string()))?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = resp
            .text()
            .await
            .map_err(|e| provider_err(self.provider, e.without_url().to_string()))?;
        if !status.is_success() {
            let snippet: String = body.chars().take(300).collect();
            return Err(provider_err(
                self.provider,
                format!("HTTP {status}: {snippet}"),
            ));
        }
        Ok((headers, body))
    }

    fn parse(&self, body: &str) -> Result<Json> {
        serde_json::from_str(body)
            .map_err(|e| provider_err(self.provider, format!("unexpected response: {e}")))
    }

    pub(crate) async fn get_text(&self, path: &str, accept: Option<&str>) -> Result<String> {
        let mut rb = self.client.get(self.url(path)?);
        if let Some(a) = accept {
            rb = rb.header("Accept", a);
        }
        Ok(self.send(rb).await?.1)
    }

    pub(crate) async fn get_json(&self, path: &str) -> Result<Json> {
        let body = self.get_text(path, Some("application/json")).await?;
        self.parse(&body)
    }

    pub(crate) async fn post_json(&self, path: &str, body: &Json) -> Result<Json> {
        let rb = self
            .client
            .post(self.url(path)?)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .body(body.to_string());
        let (_, text) = self.send(rb).await?;
        self.parse(&text)
    }

    /// GET every page: `items_key` names the array in an object response (none: the body is the array).
    /// Follows `Link: rel="next"` and a body `next` URL, on the same origin only.
    pub(crate) async fn get_paged(&self, path: &str, items_key: Option<&str>) -> Result<Vec<Json>> {
        let mut next = Some(self.url(path)?);
        let mut out = Vec::new();
        for _ in 0..50 {
            let Some(url) = next.take() else { break };
            let rb = self.client.get(url).header("Accept", "application/json");
            let (headers, body) = self.send(rb).await?;
            let page = self.parse(&body)?;
            let items = match items_key {
                Some(k) => page[k].as_array(),
                None => page.as_array(),
            };
            out.extend(items.cloned().unwrap_or_default());
            let link = headers
                .get("link")
                .and_then(|v| v.to_str().ok())
                .and_then(next_link)
                .or_else(|| page["next"].as_str().map(str::to_owned));
            next = link
                .and_then(|l| Url::parse(&l).ok())
                .filter(|u| u.origin() == self.base.origin());
        }
        Ok(out)
    }
}

fn next_link(header: &str) -> Option<String> {
    header.split(',').find_map(|part| {
        let (url, rels) = part.split_once(';')?;
        rels.contains("rel=\"next\"").then(|| {
            url.trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_owned()
        })
    })
}

pub(crate) fn filter_repos(mut repos: Vec<RemoteRepo>, filter: &RepoFilter) -> Vec<RemoteRepo> {
    if let Some(q) = &filter.query {
        let q = q.to_lowercase();
        repos.retain(|r| r.full_name.to_lowercase().contains(&q));
    }
    repos
}

/// What every hosting provider can do.
#[allow(async_fn_in_trait)]
pub trait Provider {
    /// Which provider this is.
    fn kind(&self) -> ProviderKind;
    /// Repositories the credential can see.
    async fn list_repos(&self, filter: &RepoFilter) -> Result<Vec<RemoteRepo>>;
    /// The repository's default branch.
    async fn default_branch(&self, repo: &RepoRef) -> Result<String>;
    /// Open a pull request.
    async fn create_pr(&self, repo: &RepoRef, pr: &NewPr) -> Result<PullRequestInfo>;
    /// List pull requests.
    async fn list_prs(&self, repo: &RepoRef, filter: PrFilter) -> Result<Vec<PullRequestInfo>>;
    /// One pull request.
    async fn get_pr(&self, repo: &RepoRef, number: u64) -> Result<PullRequestInfo>;
    /// Unified diff of a pull request.
    async fn pr_diff(&self, repo: &RepoRef, number: u64) -> Result<String>;
    /// Comments, review comments included.
    async fn pr_comments(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrComment>>;
    /// CI checks and statuses for the pull request's head.
    async fn pr_checks(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrCheck>>;
    /// A git ref that holds the pull request's head, when the provider publishes one.
    fn pr_head_ref(&self, number: u64) -> Option<String>;
    /// Submit a review verdict. Only GitHub supports it for now.
    async fn submit_review(
        &self,
        _repo: &RepoRef,
        _number: u64,
        _event: ReviewEvent,
        _body: &str,
    ) -> Result<()> {
        Err(provider_err(
            self.kind().name(),
            "submitting reviews is not supported for this provider yet",
        ))
    }
    /// Post a comment, on a file line when `file` and `line` are set.
    async fn add_comment(
        &self,
        _repo: &RepoRef,
        _number: u64,
        _comment: &NewComment,
    ) -> Result<PrComment> {
        Err(provider_err(
            self.kind().name(),
            "posting comments is not supported for this provider yet",
        ))
    }
}

/// Any of the supported providers; implements [`Provider`] by delegation.
#[derive(Debug, Clone)]
pub enum AnyProvider {
    /// GitHub or GitHub Enterprise.
    GitHub(GitHub),
    /// GitLab or self-managed GitLab.
    GitLab(GitLab),
    /// Bitbucket Cloud.
    Bitbucket(Bitbucket),
    /// Azure DevOps.
    Azure(Azure),
}

impl AnyProvider {
    /// Build a provider with explicit credentials; `base_url` overrides the default API URL.
    pub fn new(kind: ProviderKind, base_url: Option<&str>, cred: Credential) -> Result<Self> {
        let base = base_url.unwrap_or(kind.default_api_url());
        Ok(match kind {
            ProviderKind::GitHub => Self::GitHub(GitHub::new(base, cred)?),
            ProviderKind::GitLab => Self::GitLab(GitLab::new(base, cred)?),
            ProviderKind::Bitbucket => Self::Bitbucket(Bitbucket::new(base, cred)?),
            ProviderKind::Azure => Self::Azure(Azure::new(base, cred)?),
        })
    }

    /// Build a provider using credentials from [`resolve_credential`].
    pub fn from_env(kind: ProviderKind, base_url: Option<&str>) -> Result<Self> {
        let cred = resolve_credential(kind).ok_or_else(|| {
            let hint = match kind {
                ProviderKind::GitHub => "set GITHUB_TOKEN or run `gh auth login`",
                ProviderKind::GitLab => "set GITLAB_TOKEN or run `glab auth login`",
                ProviderKind::Bitbucket => {
                    "set BITBUCKET_TOKEN, or BITBUCKET_USERNAME and BITBUCKET_APP_PASSWORD"
                }
                ProviderKind::Azure => "set AZURE_DEVOPS_TOKEN (a PAT) or run `az login`",
            };
            provider_err(kind.name(), format!("no credentials found; {hint}"))
        })?;
        Self::new(kind, base_url, cred)
    }
}

macro_rules! dispatch {
    ($self:ident, $p:ident => $e:expr) => {
        match $self {
            AnyProvider::GitHub($p) => $e,
            AnyProvider::GitLab($p) => $e,
            AnyProvider::Bitbucket($p) => $e,
            AnyProvider::Azure($p) => $e,
        }
    };
}

impl Provider for AnyProvider {
    fn kind(&self) -> ProviderKind {
        dispatch!(self, p => p.kind())
    }
    async fn list_repos(&self, filter: &RepoFilter) -> Result<Vec<RemoteRepo>> {
        dispatch!(self, p => p.list_repos(filter).await)
    }
    async fn default_branch(&self, repo: &RepoRef) -> Result<String> {
        dispatch!(self, p => p.default_branch(repo).await)
    }
    async fn create_pr(&self, repo: &RepoRef, pr: &NewPr) -> Result<PullRequestInfo> {
        dispatch!(self, p => p.create_pr(repo, pr).await)
    }
    async fn list_prs(&self, repo: &RepoRef, filter: PrFilter) -> Result<Vec<PullRequestInfo>> {
        dispatch!(self, p => p.list_prs(repo, filter).await)
    }
    async fn get_pr(&self, repo: &RepoRef, number: u64) -> Result<PullRequestInfo> {
        dispatch!(self, p => p.get_pr(repo, number).await)
    }
    async fn pr_diff(&self, repo: &RepoRef, number: u64) -> Result<String> {
        dispatch!(self, p => p.pr_diff(repo, number).await)
    }
    async fn pr_comments(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrComment>> {
        dispatch!(self, p => p.pr_comments(repo, number).await)
    }
    async fn pr_checks(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrCheck>> {
        dispatch!(self, p => p.pr_checks(repo, number).await)
    }
    fn pr_head_ref(&self, number: u64) -> Option<String> {
        dispatch!(self, p => p.pr_head_ref(number))
    }
    async fn submit_review(
        &self,
        repo: &RepoRef,
        number: u64,
        event: ReviewEvent,
        body: &str,
    ) -> Result<()> {
        dispatch!(self, p => p.submit_review(repo, number, event, body).await)
    }
    async fn add_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment: &NewComment,
    ) -> Result<PrComment> {
        dispatch!(self, p => p.add_comment(repo, number, comment).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_providers_by_host() {
        assert_eq!(
            ProviderKind::detect("github.com"),
            Some(ProviderKind::GitHub)
        );
        assert_eq!(
            ProviderKind::detect("gitlab.corp.io"),
            Some(ProviderKind::GitLab)
        );
        assert_eq!(
            ProviderKind::detect("bitbucket.org"),
            Some(ProviderKind::Bitbucket)
        );
        assert_eq!(
            ProviderKind::detect("dev.azure.com"),
            Some(ProviderKind::Azure)
        );
        assert_eq!(ProviderKind::detect("git.example.com"), None);
    }

    #[test]
    fn parses_remotes() {
        let r = RepoRef::from_remote(ProviderKind::GitHub, "git@github.com:acme/api.git").unwrap();
        assert_eq!((r.owner.as_str(), r.name.as_str()), ("acme", "api"));
        let r = RepoRef::from_remote(ProviderKind::GitLab, "https://gitlab.com/a/b/c.git").unwrap();
        assert_eq!((r.owner.as_str(), r.name.as_str()), ("a/b", "c"));
        let r = RepoRef::from_remote(
            ProviderKind::Azure,
            "https://org@dev.azure.com/org/proj/_git/repo",
        )
        .unwrap();
        assert_eq!(
            (r.owner.as_str(), r.project.as_deref(), r.name.as_str()),
            ("org", Some("proj"), "repo")
        );
        let r = RepoRef::from_remote(
            ProviderKind::Azure,
            "git@ssh.dev.azure.com:v3/org/proj/repo",
        )
        .unwrap();
        assert_eq!(r.project.as_deref(), Some("proj"));
    }

    #[test]
    fn overall_check_state() {
        let c = |state| PrCheck {
            name: "x".into(),
            state,
            url: None,
        };
        assert_eq!(
            overall_state(&[c(CheckState::Success), c(CheckState::Pending)]),
            CheckState::Pending
        );
        assert_eq!(
            overall_state(&[c(CheckState::Success), c(CheckState::Failure)]),
            CheckState::Failure
        );
        assert_eq!(overall_state(&[]), CheckState::Neutral);
    }
}
