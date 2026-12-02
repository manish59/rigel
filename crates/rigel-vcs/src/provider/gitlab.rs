//! GitLab (gitlab.com and self-managed): merge requests behind the PR interface.

use serde_json::{Value as Json, json};

use super::{
    CheckState, Credential, Http, NewPr, PrCheck, PrComment, PrFilter, PrState, Provider,
    ProviderKind, PullRequestInfo, RemoteRepo, RepoFilter, RepoRef, enc, filter_repos, opt_str, st,
};
use crate::Result;

/// GitLab REST client (API v4).
#[derive(Debug, Clone)]
pub struct GitLab {
    http: Http,
}

impl GitLab {
    /// Client for `base_url`; `/api/v4` is appended when the URL has no `/api/` path.
    pub fn new(base_url: &str, cred: Credential) -> Result<Self> {
        let base = base_url.trim_end_matches('/');
        let base = if base.contains("/api/") {
            base.to_owned()
        } else {
            format!("{base}/api/v4")
        };
        Ok(Self {
            http: Http::new("GitLab", &base, cred)?,
        })
    }

    fn project(repo: &RepoRef) -> String {
        format!(
            "/projects/{}",
            enc(&format!("{}/{}", repo.owner, repo.name))
        )
    }
}

fn parse_mr(v: &Json) -> PullRequestInfo {
    PullRequestInfo {
        number: v["iid"].as_u64().unwrap_or_default(),
        title: st(v, &["title"]),
        state: match v["state"].as_str() {
            Some("opened") => PrState::Open,
            Some("merged") => PrState::Merged,
            _ => PrState::Closed,
        },
        author: st(v, &["author", "username"]),
        source_branch: st(v, &["source_branch"]),
        target_branch: st(v, &["target_branch"]),
        web_url: st(v, &["web_url"]),
        body: st(v, &["description"]),
        draft: v["draft"].as_bool().unwrap_or(false)
            || v["work_in_progress"].as_bool().unwrap_or(false),
        head_sha: opt_str(v, &["sha"]),
    }
}

impl Provider for GitLab {
    fn kind(&self) -> ProviderKind {
        ProviderKind::GitLab
    }

    async fn list_repos(&self, filter: &RepoFilter) -> Result<Vec<RemoteRepo>> {
        let path = match &filter.org {
            Some(g) => format!(
                "/groups/{}/projects?per_page=100&include_subgroups=true",
                enc(g)
            ),
            None => "/projects?membership=true&per_page=100".to_owned(),
        };
        let items = self.http.get_paged(&path, None).await?;
        let repos = items
            .iter()
            .map(|v| RemoteRepo {
                full_name: st(v, &["path_with_namespace"]),
                clone_url: st(v, &["http_url_to_repo"]),
                web_url: st(v, &["web_url"]),
                default_branch: st(v, &["default_branch"]),
                private: v["visibility"].as_str() == Some("private"),
            })
            .collect();
        Ok(filter_repos(repos, filter))
    }

    async fn default_branch(&self, repo: &RepoRef) -> Result<String> {
        let v = self.http.get_json(&Self::project(repo)).await?;
        Ok(st(&v, &["default_branch"]))
    }

    async fn create_pr(&self, repo: &RepoRef, pr: &NewPr) -> Result<PullRequestInfo> {
        let title = if pr.draft && !pr.title.starts_with("Draft:") {
            format!("Draft: {}", pr.title)
        } else {
            pr.title.clone()
        };
        let body = json!({
            "source_branch": pr.head, "target_branch": pr.base,
            "title": title, "description": pr.body,
        });
        let v = self
            .http
            .post_json(&format!("{}/merge_requests", Self::project(repo)), &body)
            .await?;
        Ok(parse_mr(&v))
    }

    async fn list_prs(&self, repo: &RepoRef, filter: PrFilter) -> Result<Vec<PullRequestInfo>> {
        let state = match filter {
            PrFilter::Open => "opened",
            PrFilter::Closed => "closed",
            PrFilter::All => "all",
        };
        let mut items = self
            .http
            .get_paged(
                &format!(
                    "{}/merge_requests?state={state}&per_page=100",
                    Self::project(repo)
                ),
                None,
            )
            .await?;
        if filter == PrFilter::Closed {
            items.extend(
                self.http
                    .get_paged(
                        &format!(
                            "{}/merge_requests?state=merged&per_page=100",
                            Self::project(repo)
                        ),
                        None,
                    )
                    .await?,
            );
        }
        Ok(items.iter().map(parse_mr).collect())
    }

    async fn get_pr(&self, repo: &RepoRef, number: u64) -> Result<PullRequestInfo> {
        let v = self
            .http
            .get_json(&format!("{}/merge_requests/{number}", Self::project(repo)))
            .await?;
        Ok(parse_mr(&v))
    }

    async fn pr_diff(&self, repo: &RepoRef, number: u64) -> Result<String> {
        let v = self
            .http
            .get_json(&format!(
                "{}/merge_requests/{number}/changes",
                Self::project(repo)
            ))
            .await?;
        let mut out = String::new();
        for c in v["changes"].as_array().into_iter().flatten() {
            let (old, new) = (st(c, &["old_path"]), st(c, &["new_path"]));
            out.push_str(&format!(
                "diff --git a/{old} b/{new}\n--- a/{old}\n+++ b/{new}\n"
            ));
            out.push_str(&st(c, &["diff"]));
        }
        Ok(out)
    }

    async fn pr_comments(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrComment>> {
        let notes = self
            .http
            .get_paged(
                &format!(
                    "{}/merge_requests/{number}/notes?per_page=100&sort=asc",
                    Self::project(repo)
                ),
                None,
            )
            .await?;
        Ok(notes
            .iter()
            .filter(|n| n["system"].as_bool() != Some(true))
            .map(|n| PrComment {
                id: n["id"].to_string(),
                author: st(n, &["author", "username"]),
                body: st(n, &["body"]),
                file: opt_str(n, &["position", "new_path"]),
                line: n["position"]["new_line"]
                    .as_u64()
                    .and_then(|l| u32::try_from(l).ok()),
                created_at: st(n, &["created_at"]),
            })
            .collect())
    }

    async fn pr_checks(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrCheck>> {
        let items = self
            .http
            .get_paged(
                &format!(
                    "{}/merge_requests/{number}/pipelines?per_page=20",
                    Self::project(repo)
                ),
                None,
            )
            .await?;
        // Pipelines are newest first; the latest one is the PR's current state.
        Ok(items
            .iter()
            .take(1)
            .map(|p| PrCheck {
                name: format!("pipeline #{}", p["id"]),
                state: match p["status"].as_str() {
                    Some("success") => CheckState::Success,
                    Some("failed" | "canceled") => CheckState::Failure,
                    Some("skipped" | "manual") => CheckState::Neutral,
                    _ => CheckState::Pending,
                },
                url: opt_str(p, &["web_url"]),
            })
            .collect())
    }

    fn pr_head_ref(&self, number: u64) -> Option<String> {
        Some(format!("refs/merge-requests/{number}/head"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::Token;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer) -> GitLab {
        GitLab::new(
            &server.uri(),
            Credential::Header {
                name: "PRIVATE-TOKEN",
                value: Token::new("glpat"),
            },
        )
        .unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef::new("grp/sub", "api")
    }

    fn mr() -> Json {
        json!({"iid": 3, "title": "T", "state": "opened", "author": {"username": "ann"},
               "source_branch": "feat", "target_branch": "main", "web_url": "https://gl/mr/3",
               "description": "d", "draft": false, "sha": "abc"})
    }

    #[tokio::test]
    async fn lists_repos_and_default_branch_with_encoded_project_path() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects"))
            .and(header("private-token", "glpat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"path_with_namespace": "grp/sub/api", "http_url_to_repo": "https://gl/grp/sub/api.git",
                 "web_url": "https://gl/grp/sub/api", "default_branch": "main", "visibility": "private"}])))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v4/projects/grp%2Fsub%2Fapi"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"default_branch": "develop"})),
            )
            .mount(&s)
            .await;
        let c = client(&s);
        let repos = c.list_repos(&RepoFilter::default()).await.unwrap();
        assert!(repos[0].private);
        assert_eq!(c.default_branch(&repo()).await.unwrap(), "develop");
    }

    #[tokio::test]
    async fn creates_lists_and_reads_merge_requests() {
        let s = MockServer::start().await;
        let p = "/api/v4/projects/grp%2Fsub%2Fapi/merge_requests";
        Mock::given(method("POST"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(201).set_body_json(mr()))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path(p))
            .and(query_param("state", "opened"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([mr()])))
            .mount(&s)
            .await;
        let c = client(&s);
        let new = NewPr {
            title: "T".into(),
            body: "d".into(),
            head: "feat".into(),
            base: "main".into(),
            draft: false,
        };
        assert_eq!(c.create_pr(&repo(), &new).await.unwrap().number, 3);
        let list = c.list_prs(&repo(), PrFilter::Open).await.unwrap();
        assert_eq!(list[0].state, PrState::Open);
        assert_eq!(
            c.pr_head_ref(3).as_deref(),
            Some("refs/merge-requests/3/head")
        );
    }

    #[tokio::test]
    async fn notes_pipelines_and_diff() {
        let s = MockServer::start().await;
        let p = "/api/v4/projects/grp%2Fsub%2Fapi/merge_requests/3";
        Mock::given(method("GET"))
            .and(path(format!("{p}/notes")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"id": 1, "body": "merged", "system": true, "author": {"username": "x"}, "created_at": "t"},
                {"id": 2, "body": "fix", "system": false, "author": {"username": "bob"}, "created_at": "t",
                 "position": {"new_path": "a.req.toml", "new_line": 9}}])))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{p}/pipelines")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"id": 55, "status": "failed", "web_url": "https://gl/p/55"}])))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{p}/changes")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"changes": [
                {"old_path": "a", "new_path": "a", "diff": "@@ -1 +1 @@\n-x\n+y\n"}]})))
            .mount(&s)
            .await;
        let c = client(&s);
        let notes = c.pr_comments(&repo(), 3).await.unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(
            (notes[0].file.as_deref(), notes[0].line),
            (Some("a.req.toml"), Some(9))
        );
        let checks = c.pr_checks(&repo(), 3).await.unwrap();
        assert_eq!(checks[0].state, CheckState::Failure);
        let diff = c.pr_diff(&repo(), 3).await.unwrap();
        assert!(diff.starts_with("diff --git a/a b/a") && diff.contains("+y"));
    }

    #[test]
    fn appends_api_path_only_when_missing() {
        let cred = || Credential::Bearer(Token::new("t"));
        let a = GitLab::new("https://gl.corp", cred()).unwrap();
        assert_eq!(a.http.base_str(), "https://gl.corp/api/v4");
        let b = GitLab::new("https://gl.corp/api/v4/", cred()).unwrap();
        assert_eq!(b.http.base_str(), "https://gl.corp/api/v4");
    }
}
