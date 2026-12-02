//! Inherit resolution for the auth panel: walk a request's ancestors
//! (root folder first) and say where its auth comes from.

use rigel_model::{Auth, Collection, Folder, Item};

use super::form::Kind;

/// One ancestor with the auth it declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ancestor {
    /// Display name: `collection "X"` or `folder "Y"`.
    pub label: String,
    /// The auth set on it (may be `Inherit`).
    pub auth: Auth,
}

/// Where an inherited auth comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inherited {
    /// Source label, or `None` when no ancestor sets auth.
    pub from: Option<String>,
    /// The effective auth.
    pub auth: Auth,
}

impl Inherited {
    /// One line for the panel, e.g. `Inherited from folder "Users": Bearer`.
    pub fn summary(&self) -> String {
        match &self.from {
            Some(f) => format!("Inherited from {f}: {}", Kind::of(&self.auth).label()),
            None => "No auth is set on any parent folder or the collection: sent without auth."
                .to_owned(),
        }
    }
}

/// Resolve the effective auth from `chain` (ordered collection root first,
/// nearest folder last): the nearest non-inherit one wins. Mirrors
/// `Collection::effective_auth`.
pub fn resolve(chain: &[Ancestor]) -> Inherited {
    match chain.iter().rev().find(|a| !a.auth.is_inherit()) {
        Some(a) => Inherited {
            from: Some(a.label.clone()),
            auth: a.auth.clone(),
        },
        None => Inherited {
            from: None,
            auth: Auth::None,
        },
    }
}

/// Ancestors of the request stored at `request_path` (collection-relative,
/// `/`-separated, e.g. `users/list.req.toml`), root first.
#[allow(dead_code)]
pub fn chain_for(collection: &Collection, request_path: &str) -> Vec<Ancestor> {
    let mut out = vec![Ancestor {
        label: format!("collection \"{}\"", collection.meta.name),
        auth: collection.root.auth.clone(),
    }];
    let mut folder: &Folder = &collection.root;
    let mut parts: Vec<&str> = request_path.split('/').collect();
    parts.pop(); // the file name
    let mut acc = String::new();
    for p in parts {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(p);
        let next = folder.items.iter().find_map(|i| match i {
            Item::Folder(f) if f.path == acc => Some(f),
            _ => None,
        });
        let Some(next) = next else { break };
        out.push(Ancestor {
            label: format!("folder \"{}\"", next.name),
            auth: next.auth.clone(),
        });
        folder = next;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{CollectionMeta, Request, RequestItem, Scripts};

    fn folder(name: &str, path: &str, auth: Auth, items: Vec<Item>) -> Folder {
        Folder {
            name: name.into(),
            seq: 0,
            path: path.into(),
            auth,
            scripts: Scripts::default(),
            items,
        }
    }

    fn coll(root_auth: Auth, mid: Auth, leaf: Auth) -> Collection {
        let req = Item::Request(RequestItem {
            path: "api/users/get.req.toml".into(),
            request: Request::new("get", "GET", "/"),
        });
        let users = folder("Users", "api/users", leaf, vec![req]);
        let api = folder("API", "api", mid, vec![Item::Folder(users)]);
        let root = folder("", "", root_auth, vec![Item::Folder(api)]);
        Collection {
            meta: CollectionMeta {
                network: Default::default(),
                name: "Shop".into(),
                format: 1,
                description: None,
                variables: vec![],
                auth: Auth::Inherit,
                scripts: Scripts::default(),
                git: Default::default(),
            },
            root,
            environments: vec![],
        }
    }

    fn bearer(t: &str) -> Auth {
        Auth::Bearer { token: t.into() }
    }

    #[test]
    fn nearest_non_inherit_wins() {
        let c = coll(bearer("root"), bearer("mid"), Auth::Inherit);
        let chain = chain_for(&c, "api/users/get.req.toml");
        assert_eq!(chain.len(), 3);
        let r = resolve(&chain);
        assert_eq!(r.from.as_deref(), Some("folder \"API\""));
        assert_eq!(r.auth, bearer("mid"));
        assert_eq!(r.summary(), "Inherited from folder \"API\": Bearer");
    }

    #[test]
    fn falls_back_to_collection() {
        let c = coll(bearer("root"), Auth::Inherit, Auth::Inherit);
        let r = resolve(&chain_for(&c, "api/users/get.req.toml"));
        assert_eq!(r.from.as_deref(), Some("collection \"Shop\""));
    }

    #[test]
    fn explicit_none_stops_the_walk() {
        let c = coll(bearer("root"), Auth::None, Auth::Inherit);
        let r = resolve(&chain_for(&c, "api/users/get.req.toml"));
        assert_eq!(r.auth, Auth::None);
        assert_eq!(r.summary(), "Inherited from folder \"API\": None");
    }

    #[test]
    fn nothing_set_is_none() {
        let c = coll(Auth::Inherit, Auth::Inherit, Auth::Inherit);
        let r = resolve(&chain_for(&c, "api/users/get.req.toml"));
        assert_eq!(r.from, None);
        assert_eq!(r.auth, Auth::None);
        assert!(r.summary().starts_with("No auth is set"));
    }

    #[test]
    fn matches_model_effective_auth() {
        let c = coll(bearer("root"), Auth::Inherit, bearer("leaf"));
        let folders: Vec<&Folder> = vec![&c.root];
        let req = Request::new("r", "GET", "/");
        // Model walk over the root only agrees with ours over the root only.
        let ours = resolve(&chain_for(&c, "x.req.toml"));
        assert_eq!(Collection::effective_auth(&folders, &req), &ours.auth);
    }

    #[test]
    fn request_at_root_and_unknown_path() {
        let c = coll(bearer("root"), Auth::Inherit, Auth::Inherit);
        assert_eq!(chain_for(&c, "x.req.toml").len(), 1);
        assert_eq!(chain_for(&c, "nope/x.req.toml").len(), 1);
    }
}
