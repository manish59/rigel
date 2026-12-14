//! The policy check before the desktop's own tools (Database window, messaging and Kafka
//! panels) open a connection: the same host rules as a send (RIGEL-AUDIT-080).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rigel_engine::single::SendGuard;

/// The open workspace: collection root (its policy) and project root (its trust).
static ACTIVE: Mutex<Option<(PathBuf, PathBuf)>> = Mutex::new(None);

/// Record the open workspace (`None` when it closes).
pub fn set_active(roots: Option<(PathBuf, PathBuf)>) {
    *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = roots;
}

#[cfg(test)]
thread_local! {
    /// A test's workspace (root, trusted) in place of the app's, for this thread only.
    pub(crate) static TEST_ACTIVE: std::cell::RefCell<Option<(PathBuf, bool)>> =
        const { std::cell::RefCell::new(None) };
}

/// The open workspace's collection root and whether its project is trusted.
pub fn active() -> Option<(PathBuf, bool)> {
    #[cfg(test)]
    if let Some(a) = TEST_ACTIVE.with(|t| t.borrow().clone()) {
        return Some(a);
    }
    let roots = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    roots.map(|(root, project)| {
        let trusted =
            crate::trust::WorkspaceTrust::open(&project).level() == rigel_engine::Trust::Full;
        (root, trusted)
    })
}

/// The policy guard for `root` (org files, plus its own file when `trusted`); `None` when
/// no rule applies. `Err` when a policy file that should apply is invalid.
pub fn guard_for(root: &Path, trusted: bool) -> Result<Option<Arc<dyn SendGuard>>, String> {
    let loaded = super::policy::enforced(root, trusted)?;
    Ok((!loaded.policy.is_empty())
        .then(|| super::policy::guard(loaded.policy, None, None, false) as Arc<dyn SendGuard>))
}

/// Ask the policy about every address before connection `name` opens: the open
/// workspace's policy, or with none open the org policy files only.
pub fn check(name: &str, addrs: &[(String, u16)]) -> Result<(), String> {
    let (root, trusted) = active().unwrap_or_else(|| (PathBuf::from("."), false));
    check_in(&root, trusted, name, addrs)
}

/// [`check`] against the policy of `root`.
pub fn check_in(
    root: &Path,
    trusted: bool,
    name: &str,
    addrs: &[(String, u16)],
) -> Result<(), String> {
    let g = guard_for(root, trusted)?;
    rigel_hubs::endpoints::check_connect(g.as_deref(), name, addrs)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn connections_follow_the_workspace_policy() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".rigel")).unwrap();
        std::fs::write(
            d.path().join(".rigel/policy.toml"),
            "version = 1\n[[rule]]\nid = \"h\"\ndeny_hosts = [\"evil.example\"]\n",
        )
        .unwrap();
        let evil = [("evil.example".to_owned(), 5432)];
        let e = check_in(d.path(), true, "orders-db", &evil).unwrap_err();
        assert!(
            e.contains("orders-db") && e.contains("evil.example:5432"),
            "{e}"
        );
        assert!(check_in(d.path(), true, "ok", &[("db.example".into(), 5432)]).is_ok());
        // Untrusted: the collection's own file does not apply.
        assert!(check_in(d.path(), false, "orders-db", &evil).is_ok());
        // A broken policy stops the connection.
        std::fs::write(d.path().join(".rigel/policy.toml"), "nope [").unwrap();
        assert!(check_in(d.path(), true, "orders-db", &evil).is_err());
    }

    /// A workspace whose policy denies `evil.example`, active on this thread.
    pub(crate) fn deny_evil() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".rigel")).unwrap();
        std::fs::write(
            d.path().join(".rigel/policy.toml"),
            "version = 1\n[[rule]]\nid = \"h\"\ndeny_hosts = [\"evil.example\"]\n",
        )
        .unwrap();
        TEST_ACTIVE.with(|t| *t.borrow_mut() = Some((d.path().to_owned(), true)));
        d
    }
}
