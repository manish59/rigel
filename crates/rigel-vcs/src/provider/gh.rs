//! GitHub and GitHub Enterprise (`/api/v3`).

use serde_json::{Value as Json, json};

use super::{
    CheckState, Credential, Http, NewComment, NewPr, PrCheck, PrComment, PrFilter, PrState,
    Provider, ProviderKind, PullRequestInfo, RemoteRepo, RepoFilter, RepoRef, ReviewEvent, enc,
    filter_repos, opt_str, provider_err, st,
};
use crate::Result;

/// GitHub REST client.
#[derive(Debug, Clone)]
pub struct GitHub {
    http: Http,
}

impl GitHub {
    /// Client for `base_url` (`https://api.github.com`, or `https://ghe.corp/api/v3`).
    pub fn new(base_url: &str, cred: Credential) -> Result<Self> {
        Ok(Self {
            http: Http::new("GitHub", base_url, cred)?,
        })
    }

    fn repo_path(repo: &RepoRef) -> String {
        format!("/repos/{}/{}", enc(&repo.owner), enc(&repo.name))
    }
}

fn parse_pr(v: &Json) -> PullRequestInfo {
    let state = if !v["merged_at"].is_null() || v["merged"].as_bool() == Some(true) {
        PrState::Merged
    } else if v["state"].as_str() == Some("open") {
        PrState::Open
    } else {
        PrState::Closed
    };
    PullRequestInfo {
        number: v["number"].as_u64().unwrap_or_default(),
        title: st(v, &["title"]),
        state,
        author: st(v, &["user", "login"]),
        source_branch: st(v, &["head", "ref"]),
        target_branch: st(v, &["base", "ref"]),
        web_url: st(v, &["html_url"]),
        body: st(v, &["body"]),
        draft: v["draft"].as_bool().unwrap_or(false),
        head_sha: opt_str(v, &["head", "sha"]),
    }
}

fn parse_repo(v: &Json) -> RemoteRepo {
    RemoteRepo {
        full_name: st(v, &["full_name"]),
        clone_url: st(v, &["clone_url"]),
        web_url: st(v, &["html_url"]),
        default_branch: st(v, &["default_branch"]),
        private: v["private"].as_bool().unwrap_or(false),
    }
}

impl Provider for GitHub {
    fn kind(&self) -> ProviderKind {
        ProviderKind::GitHub
    }

    async fn list_repos(&self, filter: &RepoFilter) -> Result<Vec<RemoteRepo>> {
        let path = match &filter.org {
            Some(org) => format!("/orgs/{}/repos?per_page=100", enc(org)),
            None => "/user/repos?per_page=100&affiliation=owner,collaborator,organization_member"
                .to_owned(),
        };
        let items = self.http.get_paged(&path, None).await?;
        Ok(filter_repos(items.iter().map(parse_repo).collect(), filter))
    }

    async fn default_branch(&self, repo: &RepoRef) -> Result<String> {
        let v = self.http.get_json(&Self::repo_path(repo)).await?;
        Ok(st(&v, &["default_branch"]))
    }

    async fn create_pr(&self, repo: &RepoRef, pr: &NewPr) -> Result<PullRequestInfo> {
        let body = json!({
            "title": pr.title, "head": pr.head, "base": pr.base,
            "body": pr.body, "draft": pr.draft,
        });
        let v = self
            .http
            .post_json(&format!("{}/pulls", Self::repo_path(repo)), &body)
            .await?;
        Ok(parse_pr(&v))
    }

    async fn list_prs(&self, repo: &RepoRef, filter: PrFilter) -> Result<Vec<PullRequestInfo>> {
        let state = match filter {
            PrFilter::Open => "open",
            PrFilter::Closed => "closed",
            PrFilter::All => "all",
        };
        let path = format!("{}/pulls?state={state}&per_page=100", Self::repo_path(repo));
        let items = self.http.get_paged(&path, None).await?;
        Ok(items.iter().map(parse_pr).collect())
    }

    async fn get_pr(&self, repo: &RepoRef, number: u64) -> Result<PullRequestInfo> {
        let v = self
            .http
            .get_json(&format!("{}/pulls/{number}", Self::repo_path(repo)))
            .await?;
        Ok(parse_pr(&v))
    }

    async fn pr_diff(&self, repo: &RepoRef, number: u64) -> Result<String> {
        self.http
            .get_text(
                &format!("{}/pulls/{number}", Self::repo_path(repo)),
                Some("application/vnd.github.v3.diff"),
            )
            .await
    }

    async fn pr_comments(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrComment>> {
        let base = Self::repo_path(repo);
        let review = self
            .http
            .get_paged(
                &format!("{base}/pulls/{number}/comments?per_page=100"),
                None,
            )
            .await?;
        let general = self
            .http
            .get_paged(
                &format!("{base}/issues/{number}/comments?per_page=100"),
                None,
            )
            .await?;
        let map = |v: &Json| PrComment {
            id: v["id"].to_string(),
            author: st(v, &["user", "login"]),
            body: st(v, &["body"]),
            file: opt_str(v, &["path"]),
            line: v["line"]
                .as_u64()
                .or_else(|| v["original_line"].as_u64())
                .and_then(|n| u32::try_from(n).ok()),
            created_at: st(v, &["created_at"]),
        };
        Ok(review.iter().chain(&general).map(map).collect())
    }

    async fn pr_checks(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrCheck>> {
        let pr = self.get_pr(repo, number).await?;
        let Some(sha) = pr.head_sha else {
            return Ok(Vec::new());
        };
        let v = self
            .http
            .get_json(&format!(
                "{}/commits/{}/check-runs?per_page=100",
                Self::repo_path(repo),
                enc(&sha)
            ))
            .await?;
        Ok(v["check_runs"]
            .as_array()
            .map(|runs| {
                runs.iter()
                    .map(|r| PrCheck {
                        name: st(r, &["name"]),
                        state: match (r["status"].as_str(), r["conclusion"].as_str()) {
                            (Some("completed"), Some("success")) => CheckState::Success,
                            (Some("completed"), Some("neutral" | "skipped")) => CheckState::Neutral,
                            (Some("completed"), _) => CheckState::Failure,
                            _ => CheckState::Pending,
                        },
                        url: opt_str(r, &["html_url"]),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    fn pr_head_ref(&self, number: u64) -> Option<String> {
        Some(format!("refs/pull/{number}/head"))
    }

    async fn submit_review(
        &self,
        repo: &RepoRef,
        number: u64,
        event: ReviewEvent,
        body: &str,
    ) -> Result<()> {
        let event = match event {
            ReviewEvent::Approve => "APPROVE",
            ReviewEvent::RequestChanges => "REQUEST_CHANGES",
            ReviewEvent::Comment => "COMMENT",
        };
        if event != "APPROVE" && body.trim().is_empty() {
            return Err(provider_err("GitHub", "this review needs a comment"));
        }
        let mut payload = json!({ "event": event });
        if !body.trim().is_empty() {
            payload["body"] = json!(body);
        }
        self.http
            .post_json(
                &format!("{}/pulls/{number}/reviews", Self::repo_path(repo)),
                &payload,
            )
            .await?;
        Ok(())
    }

    async fn add_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment: &NewComment,
    ) -> Result<PrComment> {
        if comment.body.trim().is_empty() {
            return Err(provider_err("GitHub", "the comment is empty"));
        }
        let base = Self::repo_path(repo);
        let v = match (&comment.file, comment.line) {
            (Some(file), Some(line)) => {
                let sha =
                    self.get_pr(repo, number).await?.head_sha.ok_or_else(|| {
                        provider_err("GitHub", "the pull request has no head commit")
                    })?;
                self.http
                    .post_json(
                        &format!("{base}/pulls/{number}/comments"),
                        &json!({"body": comment.body, "commit_id": sha, "path": file,
                                "line": line, "side": "RIGHT"}),
                    )
                    .await?
            }
            _ => {
                self.http
                    .post_json(
                        &format!("{base}/issues/{number}/comments"),
                        &json!({"body": comment.body}),
                    )
                    .await?
            }
        };
        Ok(PrComment {
            id: v["id"].to_string(),
            author: st(&v, &["user", "login"]),
            body: st(&v, &["body"]),
            file: opt_str(&v, &["path"]),
            line: v["line"].as_u64().and_then(|n| u32::try_from(n).ok()),
            created_at: st(&v, &["created_at"]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::Token;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer) -> GitHub {
        GitHub::new(&server.uri(), Credential::Bearer(Token::new("tok"))).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef::new("acme", "api")
    }

    fn pr_json() -> Json {
        json!({"number": 7, "title": "T", "state": "open", "merged_at": null,
               "user": {"login": "ann"}, "head": {"ref": "feat", "sha": "abc"},
               "base": {"ref": "main"}, "html_url": "https://gh/pr/7", "body": null, "draft": true})
    }

    #[tokio::test]
    async fn lists_repos_and_default_branch() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/repos"))
            .and(header("authorization", "Bearer tok"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"full_name": "acme/api", "clone_url": "https://gh/acme/api.git",
                 "html_url": "https://gh/acme/api", "default_branch": "main", "private": true}
            ])))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/api"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"default_branch": "trunk"})),
            )
            .mount(&s)
            .await;
        let c = client(&s);
        let repos = c.list_repos(&RepoFilter::default()).await.unwrap();
        assert_eq!(repos[0].full_name, "acme/api");
        assert!(repos[0].private);
        assert_eq!(c.default_branch(&repo()).await.unwrap(), "trunk");
    }

    #[tokio::test]
    async fn creates_and_lists_pull_requests() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/repos/acme/api/pulls"))
            .respond_with(ResponseTemplate::new(201).set_body_json(pr_json()))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/api/pulls"))
            .and(query_param("state", "open"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([pr_json()])))
            .mount(&s)
            .await;
        let c = client(&s);
        let new = NewPr {
            title: "T".into(),
            body: String::new(),
            head: "feat".into(),
            base: "main".into(),
            draft: true,
        };
        let pr = c.create_pr(&repo(), &new).await.unwrap();
        assert_eq!((pr.number, pr.draft, pr.state), (7, true, PrState::Open));
        assert_eq!(pr.source_branch, "feat");
        let all = c.list_prs(&repo(), PrFilter::Open).await.unwrap();
        assert_eq!(all.len(), 1);
    }

    #[tokio::test]
    async fn comments_checks_and_diff() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/api/pulls/7/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"id": 1, "user": {"login": "bob"}, "body": "nit", "path": "a/x.req.toml",
                 "line": 4, "created_at": "t"}])))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/api/issues/7/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"id": 2, "user": {"login": "ann"}, "body": "LGTM", "created_at": "t"}])))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/api/pulls/7"))
            .and(header("accept", "application/vnd.github.v3.diff"))
            .respond_with(ResponseTemplate::new(200).set_body_string("diff --git a/x b/x\n"))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/api/pulls/7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(pr_json()))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/api/commits/abc/check-runs"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"check_runs": [
                {"name": "ci", "status": "completed", "conclusion": "success"},
                {"name": "lint", "status": "in_progress", "conclusion": null}]})),
            )
            .mount(&s)
            .await;
        let c = client(&s);
        let comments = c.pr_comments(&repo(), 7).await.unwrap();
        assert_eq!(comments[0].file.as_deref(), Some("a/x.req.toml"));
        assert_eq!(comments[0].line, Some(4));
        assert_eq!(comments[1].file, None);
        assert!(
            c.pr_diff(&repo(), 7)
                .await
                .unwrap()
                .starts_with("diff --git")
        );
        let checks = c.pr_checks(&repo(), 7).await.unwrap();
        assert_eq!(checks[0].state, CheckState::Success);
        assert_eq!(checks[1].state, CheckState::Pending);
    }

    #[tokio::test]
    async fn submits_reviews_and_comments() {
        use wiremock::matchers::body_partial_json;
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/repos/acme/api/pulls/7/reviews"))
            .and(header("authorization", "Bearer tok"))
            .and(body_partial_json(
                json!({"event": "REQUEST_CHANGES", "body": "fix url"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 9})))
            .expect(1)
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/repos/acme/api/pulls/7/reviews"))
            .and(body_partial_json(json!({"event": "APPROVE"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 10})))
            .expect(1)
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/api/pulls/7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(pr_json()))
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/repos/acme/api/pulls/7/comments"))
            .and(body_partial_json(
                json!({"path": "a/x.req.toml", "line": 3, "commit_id": "abc", "side": "RIGHT"}),
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!(
                {"id": 5, "user": {"login": "me"}, "body": "why?", "path": "a/x.req.toml",
                 "line": 3, "created_at": "t"})))
            .expect(1)
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/repos/acme/api/issues/7/comments"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!(
                {"id": 6, "user": {"login": "me"}, "body": "hi", "created_at": "t"})))
            .expect(1)
            .mount(&s)
            .await;
        let c = client(&s);
        c.submit_review(&repo(), 7, ReviewEvent::RequestChanges, "fix url")
            .await
            .unwrap();
        c.submit_review(&repo(), 7, ReviewEvent::Approve, "")
            .await
            .unwrap();
        let line = NewComment {
            body: "why?".into(),
            file: Some("a/x.req.toml".into()),
            line: Some(3),
        };
        let got = c.add_comment(&repo(), 7, &line).await.unwrap();
        assert_eq!(
            (got.file.as_deref(), got.line),
            (Some("a/x.req.toml"), Some(3))
        );
        let general = NewComment {
            body: "hi".into(),
            ..Default::default()
        };
        assert_eq!(
            c.add_comment(&repo(), 7, &general).await.unwrap().file,
            None
        );
    }

    #[tokio::test]
    async fn review_without_comment_is_rejected_locally() {
        let s = MockServer::start().await; // no mocks: any request would 404
        let c = client(&s);
        let err = c
            .submit_review(&repo(), 7, ReviewEvent::RequestChanges, "  ")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("needs a comment"), "{err}");
        assert!(
            c.add_comment(&repo(), 7, &NewComment::default())
                .await
                .is_err()
        );
        assert!(s.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn errors_do_not_leak_the_token() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Bad credentials"))
            .mount(&s)
            .await;
        let err = client(&s)
            .default_branch(&repo())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("401") && !err.contains("tok"), "{err}");
    }
}
