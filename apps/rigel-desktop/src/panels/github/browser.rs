//! Repo browser state: the loaded repo list, search and selection.

use std::path::{Path, PathBuf};

use rigel_vcs::github::RepoInfo;

/// State behind the repo browser view.
#[derive(Debug, Default)]
pub struct RepoBrowser {
    repos: Vec<RepoInfo>,
    /// Current search text.
    pub query: String,
    selected: Option<String>,
}

impl RepoBrowser {
    /// Replace the loaded repos (drops a selection that no longer exists).
    pub fn set_repos(&mut self, repos: Vec<RepoInfo>) {
        if let Some(s) = &self.selected
            && !repos.iter().any(|r| &r.full_name == s)
        {
            self.selected = None;
        }
        self.repos = repos;
    }

    /// Repos matching the query (case-insensitive over name and description).
    pub fn visible(&self) -> Vec<&RepoInfo> {
        let q = self.query.trim().to_lowercase();
        self.repos
            .iter()
            .filter(|r| {
                q.is_empty()
                    || r.full_name.to_lowercase().contains(&q)
                    || r.description
                        .as_deref()
                        .is_some_and(|d| d.to_lowercase().contains(&q))
            })
            .collect()
    }

    /// Select a repo by full name; false if unknown.
    pub fn select(&mut self, full_name: &str) -> bool {
        let ok = self.repos.iter().any(|r| r.full_name == full_name);
        if ok {
            self.selected = Some(full_name.to_owned());
        }
        ok
    }

    /// The selected repo.
    pub fn selected(&self) -> Option<&RepoInfo> {
        let s = self.selected.as_ref()?;
        self.repos.iter().find(|r| &r.full_name == s)
    }
}

/// Where a repo is cloned: `<data>/workspaces/<owner>-<name>`.
pub fn clone_dest(data_dir: &Path, repo: &RepoInfo) -> PathBuf {
    let slug = rigel_model::fs::slugify(&repo.full_name.replace('/', "-"));
    data_dir.join("workspaces").join(slug)
}

/// The collection directory inside a cloned repo: the chosen location if it holds a
/// `rigel.toml`, else the first Rigel collection `discover` finds.
pub fn resolve_collection(
    repo_root: &Path,
    loc: &super::location::CollectionLocation,
) -> Result<PathBuf, String> {
    let dir = loc.collection_dir(repo_root)?;
    if dir.join("rigel.toml").is_file() {
        return Ok(dir);
    }
    let found = rigel_vcs::discover(repo_root).map_err(|e| e.to_string())?;
    found
        .iter()
        .find(|c| c.kind == rigel_vcs::CollectionKind::Rigel)
        .map(|c| repo_root.join(&c.path))
        .ok_or_else(|| format!("No Rigel collection found in {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str, desc: Option<&str>) -> RepoInfo {
        RepoInfo {
            full_name: name.into(),
            clone_url: format!("https://github.com/{name}.git"),
            ssh_url: String::new(),
            html_url: String::new(),
            private: false,
            description: desc.map(Into::into),
            default_branch: "main".into(),
        }
    }

    #[test]
    fn search_and_select() {
        let mut b = RepoBrowser::default();
        b.set_repos(vec![
            repo("acme/api", Some("Payments service")),
            repo("acme/web", None),
        ]);
        assert_eq!(b.visible().len(), 2);
        b.query = "PAYMENT".into();
        assert_eq!(b.visible()[0].full_name, "acme/api");
        assert!(b.select("acme/api"));
        assert!(!b.select("nope"));
        assert_eq!(b.selected().unwrap().full_name, "acme/api");
        b.set_repos(vec![repo("acme/web", None)]);
        assert!(b.selected().is_none());
    }

    #[test]
    fn resolves_chosen_location_then_falls_back_to_discovery() {
        use super::super::location::CollectionLocation;
        let dir = tempfile::tempdir().unwrap();
        let api = dir.path().join("rigel");
        std::fs::create_dir_all(&api).unwrap();
        std::fs::write(api.join("rigel.toml"), "name = \"x\"\n").unwrap();
        let got = resolve_collection(dir.path(), &CollectionLocation::default()).unwrap();
        assert_eq!(got, api);
        // Dedicated points at the root, which has no rigel.toml: discovery finds `rigel/`.
        let got = resolve_collection(dir.path(), &CollectionLocation::Dedicated).unwrap();
        assert_eq!(got, dir.path().join("rigel"));
        let empty = tempfile::tempdir().unwrap();
        assert!(resolve_collection(empty.path(), &CollectionLocation::Dedicated).is_err());
    }

    #[test]
    fn clone_dest_is_flat_and_safe() {
        let d = clone_dest(Path::new("/d"), &repo("acme/api", None));
        assert_eq!(d, Path::new("/d/workspaces/acme-api"));
    }
}
