//! Azure DevOps Services and Server (Git repositories, REST 7.1).

use serde_json::{Value as Json, json};

use super::{
    CheckState, Credential, Http, NewPr, PrCheck, PrComment, PrFilter, PrState, Provider,
    ProviderKind, PullRequestInfo, RemoteRepo, RepoFilter, RepoRef, enc, filter_repos, opt_str,
    provider_err, st,
};
use crate::Result;

const API: &str = "api-version=7.1";

/// Azure DevOps REST client.
#[derive(Debug, Clone)]
pub struct Azure {
    http: Http,
}

impl Azure {
    /// Client for `base_url` (default `https://dev.azure.com`; Server: `https://host/tfs`).
    pub fn new(base_url: &str, cred: Credential) -> Result<Self> {
        Ok(Self {
            http: Http::new("Azure DevOps", base_url, cred)?,
        })
    }

    fn repo_path(&self, repo: &RepoRef) -> Result<String> {
        let project = repo.project.as_deref().ok_or_else(|| {
            provider_err(
                "Azure DevOps",
                "the repository needs an organization and project",
            )
        })?;
        Ok(format!(
            "/{}/{}/_apis/git/repositories/{}",
            enc(&repo.owner),
            enc(project),
            enc(&repo.name)
        ))
    }

    fn web_url(&self, repo: &RepoRef, number: u64) -> String {
        format!(
            "{}/{}/{}/_git/{}/pullrequest/{number}",
            self.http.base_str(),
            enc(&repo.owner),
            enc(repo.project.as_deref().unwrap_or_default()),
            enc(&repo.name)
        )
    }

    fn pr(&self, repo: &RepoRef, v: &Json) -> PullRequestInfo {
        let number = v["pullRequestId"].as_u64().unwrap_or_default();
        let branch = |k: &str| st(v, &[k]).trim_start_matches("refs/heads/").to_owned();
        PullRequestInfo {
            number,
            title: st(v, &["title"]),
            state: match v["status"].as_str() {
                Some("active") => PrState::Open,
                Some("completed") => PrState::Merged,
                _ => PrState::Closed,
            },
            author: st(v, &["createdBy", "displayName"]),
            source_branch: branch("sourceRefName"),
            target_branch: branch("targetRefName"),
            web_url: self.web_url(repo, number),
            body: st(v, &["description"]),
            draft: v["isDraft"].as_bool().unwrap_or(false),
            head_sha: opt_str(v, &["lastMergeSourceCommit", "commitId"]),
        }
    }
}

impl Provider for Azure {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Azure
    }

    /// `filter.org` is `organization` or `organization/project`.
    async fn list_repos(&self, filter: &RepoFilter) -> Result<Vec<RemoteRepo>> {
        let org = filter.org.as_deref().ok_or_else(|| {
            provider_err(
                "Azure DevOps",
                "listing repositories needs an organization (--org <org>[/<project>])",
            )
        })?;
        let path = match org.split_once('/') {
            Some((o, p)) => format!("/{}/{}/_apis/git/repositories?{API}", enc(o), enc(p)),
            None => format!("/{}/_apis/git/repositories?{API}", enc(org)),
        };
        let v = self.http.get_json(&path).await?;
        let org_name = org.split('/').next().unwrap_or(org);
        let repos = v["value"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| RemoteRepo {
                full_name: format!(
                    "{org_name}/{}/{}",
                    st(r, &["project", "name"]),
                    st(r, &["name"])
                ),
                clone_url: st(r, &["remoteUrl"]),
                web_url: st(r, &["webUrl"]),
                default_branch: st(r, &["defaultBranch"])
                    .trim_start_matches("refs/heads/")
                    .to_owned(),
                private: r["project"]["visibility"].as_str() != Some("public"),
            })
            .collect();
        Ok(filter_repos(repos, filter))
    }

    async fn default_branch(&self, repo: &RepoRef) -> Result<String> {
        let v = self
            .http
            .get_json(&format!("{}?{API}", self.repo_path(repo)?))
            .await?;
        Ok(st(&v, &["defaultBranch"])
            .trim_start_matches("refs/heads/")
            .to_owned())
    }

    async fn create_pr(&self, repo: &RepoRef, pr: &NewPr) -> Result<PullRequestInfo> {
        let body = json!({
            "title": pr.title, "description": pr.body, "isDraft": pr.draft,
            "sourceRefName": format!("refs/heads/{}", pr.head),
            "targetRefName": format!("refs/heads/{}", pr.base),
        });
        let v = self
            .http
            .post_json(
                &format!("{}/pullrequests?{API}", self.repo_path(repo)?),
                &body,
            )
            .await?;
        Ok(self.pr(repo, &v))
    }

    async fn list_prs(&self, repo: &RepoRef, filter: PrFilter) -> Result<Vec<PullRequestInfo>> {
        let status = match filter {
            PrFilter::Open => "active",
            PrFilter::Closed => "completed",
            PrFilter::All => "all",
        };
        let path = format!(
            "{}/pullrequests?searchCriteria.status={status}&{API}",
            self.repo_path(repo)?
        );
        let v = self.http.get_json(&path).await?;
        let mut prs: Vec<PullRequestInfo> = v["value"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| self.pr(repo, p))
            .collect();
        if filter == PrFilter::Closed {
            let path = format!(
                "{}/pullrequests?searchCriteria.status=abandoned&{API}",
                self.repo_path(repo)?
            );
            let v = self.http.get_json(&path).await?;
            prs.extend(
                v["value"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| self.pr(repo, p)),
            );
        }
        Ok(prs)
    }

    async fn get_pr(&self, repo: &RepoRef, number: u64) -> Result<PullRequestInfo> {
        let v = self
            .http
            .get_json(&format!(
                "{}/pullrequests/{number}?{API}",
                self.repo_path(repo)?
            ))
            .await?;
        Ok(self.pr(repo, &v))
    }

    async fn pr_diff(&self, _repo: &RepoRef, _number: u64) -> Result<String> {
        Err(provider_err(
            "Azure DevOps",
            "the REST API has no unified pull request diff; review the changes from the local checkout",
        ))
    }

    async fn pr_comments(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrComment>> {
        let v = self
            .http
            .get_json(&format!(
                "{}/pullrequests/{number}/threads?{API}",
                self.repo_path(repo)?
            ))
            .await?;
        let mut out = Vec::new();
        for t in v["value"].as_array().into_iter().flatten() {
            let file = opt_str(t, &["threadContext", "filePath"])
                .map(|p| p.trim_start_matches('/').to_owned());
            let line = t["threadContext"]["rightFileStart"]["line"]
                .as_u64()
                .and_then(|l| u32::try_from(l).ok());
            for c in t["comments"].as_array().into_iter().flatten() {
                if c["commentType"].as_str() == Some("system")
                    || c["isDeleted"].as_bool() == Some(true)
                {
                    continue;
                }
                out.push(PrComment {
                    id: format!("{}.{}", t["id"], c["id"]),
                    author: st(c, &["author", "displayName"]),
                    body: st(c, &["content"]),
                    file: file.clone(),
                    line,
                    created_at: st(c, &["publishedDate"]),
                });
            }
        }
        Ok(out)
    }

    async fn pr_checks(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrCheck>> {
        let v = self
            .http
            .get_json(&format!(
                "{}/pullrequests/{number}/statuses?{API}",
                self.repo_path(repo)?
            ))
            .await?;
        Ok(v["value"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| {
                let (genre, name) = (st(s, &["context", "genre"]), st(s, &["context", "name"]));
                PrCheck {
                    name: if genre.is_empty() {
                        name
                    } else {
                        format!("{genre}/{name}")
                    },
                    state: match s["state"].as_str() {
                        Some("succeeded") => CheckState::Success,
                        Some("failed" | "error") => CheckState::Failure,
                        Some("notApplicable") => CheckState::Neutral,
                        _ => CheckState::Pending,
                    },
                    url: opt_str(s, &["targetUrl"]),
                }
            })
            .collect())
    }

    fn pr_head_ref(&self, _number: u64) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::Token;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer) -> Azure {
        Azure::new(
            &server.uri(),
            Credential::Basic {
                user: String::new(),
                secret: Token::new("pat"),
            },
        )
        .unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "org".into(),
            name: "api".into(),
            project: Some("proj".into()),
        }
    }

    const BASE: &str = "/org/proj/_apis/git/repositories/api";

    fn pr() -> Json {
        json!({"pullRequestId": 12, "title": "T", "status": "active",
               "createdBy": {"displayName": "Ann"}, "sourceRefName": "refs/heads/feat",
               "targetRefName": "refs/heads/main", "description": "d", "isDraft": true,
               "lastMergeSourceCommit": {"commitId": "abc"}})
    }

    #[tokio::test]
    async fn lists_repos_and_default_branch_with_pat_auth() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/org/_apis/git/repositories"))
            // base64(":pat")
            .and(header("authorization", "Basic OnBhdA=="))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
                {"name": "api", "project": {"name": "proj", "visibility": "private"},
                 "remoteUrl": "https://dev.azure.com/org/proj/_git/api",
                 "webUrl": "https://dev.azure.com/org/proj/_git/api", "defaultBranch": "refs/heads/main"}]})))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path(BASE))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"defaultBranch": "refs/heads/dev"})),
            )
            .mount(&s)
            .await;
        let c = client(&s);
        let repos = c
            .list_repos(&RepoFilter {
                org: Some("org".into()),
                query: None,
            })
            .await
            .unwrap();
        assert_eq!(repos[0].full_name, "org/proj/api");
        assert_eq!(repos[0].default_branch, "main");
        assert!(repos[0].private);
        assert_eq!(c.default_branch(&repo()).await.unwrap(), "dev");
        assert!(c.list_repos(&RepoFilter::default()).await.is_err());
    }

    #[tokio::test]
    async fn creates_and_lists_pull_requests() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("{BASE}/pullrequests")))
            .respond_with(ResponseTemplate::new(201).set_body_json(pr()))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/pullrequests")))
            .and(query_param("searchCriteria.status", "active"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [pr()]})))
            .mount(&s)
            .await;
        let c = client(&s);
        let new = NewPr {
            title: "T".into(),
            body: "d".into(),
            head: "feat".into(),
            base: "main".into(),
            draft: true,
        };
        let created = c.create_pr(&repo(), &new).await.unwrap();
        assert_eq!(
            (created.number, created.source_branch.as_str()),
            (12, "feat")
        );
        assert!(
            created
                .web_url
                .ends_with("/org/proj/_git/api/pullrequest/12")
        );
        assert_eq!(c.list_prs(&repo(), PrFilter::Open).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn threads_statuses_and_missing_diff() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/pullrequests/12/threads")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
                {"id": 1, "threadContext": {"filePath": "/a.req.toml", "rightFileStart": {"line": 5}},
                 "comments": [
                   {"id": 1, "content": "why?", "author": {"displayName": "Bob"}, "commentType": "text", "publishedDate": "t"},
                   {"id": 2, "content": "sys", "author": {"displayName": "x"}, "commentType": "system"}]}]})))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("{BASE}/pullrequests/12/statuses")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"value": [
                {"context": {"genre": "ci", "name": "build"}, "state": "failed", "targetUrl": "https://ci"}]})))
            .mount(&s)
            .await;
        let c = client(&s);
        let comments = c.pr_comments(&repo(), 12).await.unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(
            (comments[0].file.as_deref(), comments[0].line),
            (Some("a.req.toml"), Some(5))
        );
        let checks = c.pr_checks(&repo(), 12).await.unwrap();
        assert_eq!(
            (checks[0].name.as_str(), checks[0].state),
            ("ci/build", CheckState::Failure)
        );
        assert!(c.pr_diff(&repo(), 12).await.is_err());
    }
}
