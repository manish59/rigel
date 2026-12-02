//! Bitbucket Cloud (API 2.0).

use serde_json::{Value as Json, json};

use super::{
    CheckState, Credential, Http, NewPr, PrCheck, PrComment, PrFilter, PrState, Provider,
    ProviderKind, PullRequestInfo, RemoteRepo, RepoFilter, RepoRef, enc, filter_repos, opt_str, st,
};
use crate::Result;

/// Bitbucket Cloud REST client.
#[derive(Debug, Clone)]
pub struct Bitbucket {
    http: Http,
}

impl Bitbucket {
    /// Client for `base_url` (default `https://api.bitbucket.org/2.0`).
    pub fn new(base_url: &str, cred: Credential) -> Result<Self> {
        Ok(Self {
            http: Http::new("Bitbucket", base_url, cred)?,
        })
    }

    fn repo_path(repo: &RepoRef) -> String {
        format!("/repositories/{}/{}", enc(&repo.owner), enc(&repo.name))
    }
}

fn parse_pr(v: &Json) -> PullRequestInfo {
    PullRequestInfo {
        number: v["id"].as_u64().unwrap_or_default(),
        title: st(v, &["title"]),
        state: match v["state"].as_str() {
            Some("OPEN") => PrState::Open,
            Some("MERGED") => PrState::Merged,
            _ => PrState::Closed,
        },
        author: st(v, &["author", "display_name"]),
        source_branch: st(v, &["source", "branch", "name"]),
        target_branch: st(v, &["destination", "branch", "name"]),
        web_url: st(v, &["links", "html", "href"]),
        body: st(v, &["description"]),
        draft: v["draft"].as_bool().unwrap_or(false),
        head_sha: opt_str(v, &["source", "commit", "hash"]),
    }
}

fn parse_repo(v: &Json) -> RemoteRepo {
    let clone_url = v["links"]["clone"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["name"].as_str() == Some("https"))
        .map(|c| st(c, &["href"]))
        .unwrap_or_default();
    RemoteRepo {
        full_name: st(v, &["full_name"]),
        clone_url,
        web_url: st(v, &["links", "html", "href"]),
        default_branch: st(v, &["mainbranch", "name"]),
        private: v["is_private"].as_bool().unwrap_or(false),
    }
}

impl Provider for Bitbucket {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Bitbucket
    }

    async fn list_repos(&self, filter: &RepoFilter) -> Result<Vec<RemoteRepo>> {
        let path = match &filter.org {
            Some(ws) => format!("/repositories/{}?pagelen=100", enc(ws)),
            None => "/repositories?role=member&pagelen=100".to_owned(),
        };
        let items = self.http.get_paged(&path, Some("values")).await?;
        Ok(filter_repos(items.iter().map(parse_repo).collect(), filter))
    }

    async fn default_branch(&self, repo: &RepoRef) -> Result<String> {
        let v = self.http.get_json(&Self::repo_path(repo)).await?;
        Ok(st(&v, &["mainbranch", "name"]))
    }

    async fn create_pr(&self, repo: &RepoRef, pr: &NewPr) -> Result<PullRequestInfo> {
        let body = json!({
            "title": pr.title, "description": pr.body, "draft": pr.draft,
            "source": {"branch": {"name": pr.head}},
            "destination": {"branch": {"name": pr.base}},
        });
        let v = self
            .http
            .post_json(&format!("{}/pullrequests", Self::repo_path(repo)), &body)
            .await?;
        Ok(parse_pr(&v))
    }

    async fn list_prs(&self, repo: &RepoRef, filter: PrFilter) -> Result<Vec<PullRequestInfo>> {
        let states = match filter {
            PrFilter::Open => "state=OPEN",
            PrFilter::Closed => "state=MERGED&state=DECLINED&state=SUPERSEDED",
            PrFilter::All => "state=OPEN&state=MERGED&state=DECLINED&state=SUPERSEDED",
        };
        let path = format!("{}/pullrequests?{states}&pagelen=50", Self::repo_path(repo));
        let items = self.http.get_paged(&path, Some("values")).await?;
        Ok(items.iter().map(parse_pr).collect())
    }

    async fn get_pr(&self, repo: &RepoRef, number: u64) -> Result<PullRequestInfo> {
        let v = self
            .http
            .get_json(&format!("{}/pullrequests/{number}", Self::repo_path(repo)))
            .await?;
        Ok(parse_pr(&v))
    }

    async fn pr_diff(&self, repo: &RepoRef, number: u64) -> Result<String> {
        self.http
            .get_text(
                &format!("{}/pullrequests/{number}/diff", Self::repo_path(repo)),
                None,
            )
            .await
    }

    async fn pr_comments(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrComment>> {
        let items = self
            .http
            .get_paged(
                &format!(
                    "{}/pullrequests/{number}/comments?pagelen=100",
                    Self::repo_path(repo)
                ),
                Some("values"),
            )
            .await?;
        Ok(items
            .iter()
            .filter(|c| c["deleted"].as_bool() != Some(true))
            .map(|c| PrComment {
                id: c["id"].to_string(),
                author: st(c, &["user", "display_name"]),
                body: st(c, &["content", "raw"]),
                file: opt_str(c, &["inline", "path"]),
                line: c["inline"]["to"]
                    .as_u64()
                    .and_then(|l| u32::try_from(l).ok()),
                created_at: st(c, &["created_on"]),
            })
            .collect())
    }

    async fn pr_checks(&self, repo: &RepoRef, number: u64) -> Result<Vec<PrCheck>> {
        let items = self
            .http
            .get_paged(
                &format!(
                    "{}/pullrequests/{number}/statuses?pagelen=100",
                    Self::repo_path(repo)
                ),
                Some("values"),
            )
            .await?;
        Ok(items
            .iter()
            .map(|s| PrCheck {
                name: opt_str(s, &["name"]).unwrap_or_else(|| st(s, &["key"])),
                state: match s["state"].as_str() {
                    Some("SUCCESSFUL") => CheckState::Success,
                    Some("FAILED" | "STOPPED") => CheckState::Failure,
                    _ => CheckState::Pending,
                },
                url: opt_str(s, &["url"]),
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
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer) -> Bitbucket {
        Bitbucket::new(
            &server.uri(),
            Credential::Basic {
                user: "me".into(),
                secret: Token::new("apppw"),
            },
        )
        .unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef::new("ws", "api")
    }

    fn pr() -> Json {
        json!({"id": 4, "title": "T", "state": "OPEN", "author": {"display_name": "Ann"},
               "source": {"branch": {"name": "feat"}, "commit": {"hash": "abc"}},
               "destination": {"branch": {"name": "main"}},
               "links": {"html": {"href": "https://bb/pr/4"}}, "description": "d"})
    }

    #[tokio::test]
    async fn follows_next_pages_and_reads_default_branch() {
        let s = MockServer::start().await;
        let next = format!("{}/repositories/ws?page=2", s.uri());
        Mock::given(method("GET"))
            .and(path("/repositories/ws"))
            .and(header("authorization", "Basic bWU6YXBwcHc="))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{"full_name": "ws/api", "is_private": true, "mainbranch": {"name": "main"},
                    "links": {"html": {"href": "https://bb/ws/api"},
                              "clone": [{"name": "https", "href": "https://bb/ws/api.git"}]}}],
                "next": next})))
            .up_to_n_times(1)
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repositories/ws"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "values": [{"full_name": "ws/web", "mainbranch": {"name": "dev"}, "links": {}}]})))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repositories/ws/api"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"mainbranch": {"name": "main"}})),
            )
            .mount(&s)
            .await;
        let c = client(&s);
        let repos = c
            .list_repos(&RepoFilter {
                org: Some("ws".into()),
                query: None,
            })
            .await
            .unwrap();
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[0].clone_url, "https://bb/ws/api.git");
        assert_eq!(c.default_branch(&repo()).await.unwrap(), "main");
    }

    #[tokio::test]
    async fn creates_and_lists_pull_requests() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/repositories/ws/api/pullrequests"))
            .respond_with(ResponseTemplate::new(201).set_body_json(pr()))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repositories/ws/api/pullrequests"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [pr()]})))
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
        let created = c.create_pr(&repo(), &new).await.unwrap();
        assert_eq!((created.number, created.author.as_str()), (4, "Ann"));
        assert_eq!(c.list_prs(&repo(), PrFilter::All).await.unwrap().len(), 1);
        assert_eq!(c.pr_head_ref(4), None);
    }

    #[tokio::test]
    async fn comments_statuses_and_diff() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repositories/ws/api/pullrequests/4/comments"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [
                {"id": 1, "content": {"raw": "hm"}, "user": {"display_name": "Bob"},
                 "inline": {"path": "a.req.toml", "to": 3}, "created_on": "t"}]})))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repositories/ws/api/pullrequests/4/statuses"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"values": [
                {"name": "build", "state": "SUCCESSFUL", "url": "https://ci/1"},
                {"key": "lint", "state": "INPROGRESS"}]})))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/repositories/ws/api/pullrequests/4/diff"))
            .respond_with(ResponseTemplate::new(200).set_body_string("diff --git a/x b/x\n"))
            .mount(&s)
            .await;
        let c = client(&s);
        let comments = c.pr_comments(&repo(), 4).await.unwrap();
        assert_eq!(
            (comments[0].file.as_deref(), comments[0].line),
            (Some("a.req.toml"), Some(3))
        );
        let checks = c.pr_checks(&repo(), 4).await.unwrap();
        assert_eq!(checks[0].state, CheckState::Success);
        assert_eq!(
            (checks[1].name.as_str(), checks[1].state),
            ("lint", CheckState::Pending)
        );
        assert!(c.pr_diff(&repo(), 4).await.unwrap().starts_with("diff"));
    }
}
