//! The policy check before the desktop's own tools (Database window, messaging and Kafka
//! panels, gRPC and realtime windows) open a connection: the same host rules as a send
//! (RIGEL-AUDIT-080, RIGEL-AUDIT-095).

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

/// The policy's `forbid_insecure_tls` for connection `name` to `addrs`, which skips TLS
/// certificate checks (RIGEL-AUDIT-099). The open workspace's policy, as [`check`].
pub fn check_insecure(name: &str, addrs: &[(String, u16)]) -> Result<(), String> {
    let (root, trusted) = active().unwrap_or_else(|| (PathBuf::from("."), false));
    check_insecure_in(&root, trusted, name, addrs)
}

/// [`check_insecure`] against the policy of `root`.
pub fn check_insecure_in(
    root: &Path,
    trusted: bool,
    name: &str,
    addrs: &[(String, u16)],
) -> Result<(), String> {
    let g = guard_for(root, trusted)?;
    rigel_hubs::endpoints::check_insecure_tls(g.as_deref(), name, addrs)
}

/// [`check`], then the address rules (`no_private_networks`, `deny_cidrs`) on `addrs` as
/// dialed, for a window that applies no `[hosts]` aliases (RIGEL-AUDIT-081).
pub async fn check_resolved(name: &str, addrs: &[(String, u16)]) -> Result<(), String> {
    check(name, addrs)?;
    check_dialed(name, addrs, addrs.to_vec(), &Default::default()).await
}

/// The policy's address rules on the addresses connection `name` dials (`dialed`, after the
/// environment's `[hosts]` `aliases` applied to `configured`), names resolved off the async
/// threads; nothing is looked up without such a rule (RIGEL-AUDIT-081). The open
/// workspace's policy, as [`check`].
pub async fn check_dialed(
    name: &str,
    configured: &[(String, u16)],
    dialed: Vec<(String, u16)>,
    aliases: &rigel_model::hosts::HostAliases,
) -> Result<(), String> {
    let (root, trusted) = active().unwrap_or_else(|| (PathBuf::from("."), false));
    check_dialed_in(&root, trusted, name, configured, dialed, aliases).await
}

/// [`check_dialed`] against the policy of `root`.
pub async fn check_dialed_in(
    root: &Path,
    trusted: bool,
    name: &str,
    configured: &[(String, u16)],
    dialed: Vec<(String, u16)>,
    aliases: &rigel_model::hosts::HostAliases,
) -> Result<(), String> {
    let g = guard_for(root, trusted)?;
    rigel_hubs::endpoints::check_dialed(g.as_deref(), name, configured, move || Ok(dialed), aliases)
        .await
}

/// The `host:port` a URL dials (`ws`, `wss`, `http`, `https`; the scheme's port when none is
/// given). A URL with no readable host yields a placeholder under `.invalid` that no host
/// rule allows and that never resolves, so it fails closed under a policy.
pub fn url_address(url: &str) -> (String, u16) {
    url::Url::parse(url.trim())
        .ok()
        .and_then(|u| {
            let host = u.host_str()?.trim_matches(['[', ']']).to_owned();
            Some((host, u.port_or_known_default()?))
        })
        .filter(|(h, _)| !h.is_empty())
        .unwrap_or_else(|| ("unreadable-address.invalid".to_owned(), 1))
}

/// The policy before a URL-addressed connection `name` (WebSocket, Socket.IO, SSE,
/// GraphQL-WS, gRPC) opens: its `scheme://host:port/` with the URL's own scheme, as
/// `rigel run` judges these items, so `require_tls` and scheme-pinned host patterns apply;
/// then the address rules on the host it dials (these windows apply no `[hosts]` aliases
/// or proxy), on the runtime (RIGEL-AUDIT-095). `verify_tls` is false when the window skips
/// certificate checks (its insecure option), so `forbid_insecure_tls` applies (RIGEL-AUDIT-098).
pub async fn check_url(name: &str, url: &str, verify_tls: bool) -> Result<(), String> {
    let (root, trusted) = active().unwrap_or_else(|| (PathBuf::from("."), false));
    let Some(g) = guard_for(&root, trusted)? else {
        return Ok(());
    };
    let (host, port) = url_address(url);
    let scheme =
        url::Url::parse(url.trim()).map_or_else(|_| "tcp".to_owned(), |u| u.scheme().to_owned());
    let shown = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let op = if verify_tls {
        "connect"
    } else {
        "connect-insecure"
    };
    g.check_op(op, &format!("{scheme}://{shown}:{port}/"))
        .map_err(|e| format!("connection `{name}` to {host}:{port} refused by policy: {e}"))?;
    let addrs = [(host, port)];
    let dialed = addrs.to_vec();
    rigel_hubs::endpoints::check_dialed(
        Some(&*g),
        name,
        &addrs,
        move || Ok(dialed),
        &Default::default(),
    )
    .await
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// URL connections are judged with their own scheme, as `rigel run` judges these items:
    /// `require_tls` tells `wss`/`https` from `ws`/`http`, and scheme-pinned host patterns
    /// match (RIGEL-AUDIT-095 review).
    #[tokio::test]
    async fn url_connections_are_judged_by_their_scheme() {
        let _ws = address_rules("require_tls = true\n");
        for ok in ["wss://127.0.0.1:1/socket", "https://127.0.0.1:1"] {
            check_url("rt", ok, true)
                .await
                .unwrap_or_else(|e| panic!("{ok} refused: {e}"));
        }
        for bad in ["ws://127.0.0.1:1/socket", "http://127.0.0.1:1"] {
            check_url("rt", bad, true).await.expect_err(bad);
        }
        let _ws = address_rules("deny_hosts = [\"wss://127.0.0.1:1\"]\n");
        check_url("rt", "wss://127.0.0.1:1/socket", true)
            .await
            .expect_err("wss:// deny rule");
        check_url("rt", "https://127.0.0.1:1", true).await.unwrap();
    }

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

    /// RIGEL-AUDIT-095: the address a realtime or gRPC URL dials.
    #[test]
    fn url_addresses() {
        let a = |u: &str| url_address(u);
        assert_eq!(a("ws://h.example/x"), ("h.example".into(), 80));
        assert_eq!(a("wss://h.example/x"), ("h.example".into(), 443));
        assert_eq!(a("https://[::1]:50051"), ("::1".into(), 50051));
        assert_eq!(
            a("http://h.example:3000/socket.io"),
            ("h.example".into(), 3000)
        );
        assert_eq!(a("not a url"), ("unreadable-address.invalid".into(), 1));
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

    /// The `deny_cidrs` rule of [`address_rules`]: loopback and 10/8 are refused once
    /// resolved, while a host name (`localhost`) passes the name check.
    pub(crate) const DENY_LOCAL_CIDRS: &str =
        "deny_cidrs = [\"127.0.0.0/8\", \"::1/128\", \"10.0.0.0/8\"]\n";

    /// A `no_private_networks` rule scoped to `*.example` names.
    pub(crate) const NO_PRIVATE_EXAMPLE: &str =
        "hosts = [\"*.example\"]\nno_private_networks = true\n";

    /// A trusted workspace whose policy has one address `rule` (RIGEL-AUDIT-081), active on
    /// this thread.
    pub(crate) fn address_rules(rule: &str) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".rigel")).unwrap();
        std::fs::write(
            d.path().join(".rigel/policy.toml"),
            format!("version = 1\n[[rule]]\nid = \"addr\"\n{rule}"),
        )
        .unwrap();
        TEST_ACTIVE.with(|t| *t.borrow_mut() = Some((d.path().to_owned(), true)));
        d
    }

    /// RIGEL-AUDIT-081: a name that resolves to a refused address, or an alias to one, is
    /// refused after the name check passed it. Without an address rule nothing is looked
    /// up, so a name that does not resolve still passes.
    #[tokio::test(flavor = "multi_thread")]
    async fn dialed_addresses_follow_the_address_rules() {
        let none = rigel_model::hosts::HostAliases::default();
        let d = address_rules(DENY_LOCAL_CIDRS);
        let local = [("localhost".to_owned(), 1)];
        assert!(
            check_in(d.path(), true, "orders-db", &local).is_ok(),
            "passes by name"
        );
        let e = check_dialed_in(d.path(), true, "orders-db", &local, local.to_vec(), &none)
            .await
            .unwrap_err();
        assert!(
            e.contains("orders-db") && e.contains("localhost:1 refused by policy"),
            "{e}"
        );
        // An alias: the address dialed is judged under the configured name.
        let d = address_rules(NO_PRIVATE_EXAMPLE);
        let mut hosts = std::collections::BTreeMap::new();
        hosts.insert("broker.example".to_owned(), "127.0.0.1".parse().unwrap());
        let aliases = rigel_model::hosts::HostAliases::new(&hosts);
        let configured = [("broker.example".to_owned(), 1)];
        let dialed = vec![("127.0.0.1".to_owned(), 1)];
        assert!(
            check_in(d.path(), true, "kafka", &dialed).is_ok(),
            "passes by name"
        );
        let e = check_dialed_in(d.path(), true, "kafka", &configured, dialed, &aliases)
            .await
            .unwrap_err();
        assert!(e.contains("broker.example:1 refused by policy"), "{e}");
        // No address rule: no lookup, so an unresolvable name is not refused here.
        let d = deny_evil();
        let nothing = [("nothing.invalid".to_owned(), 1)];
        assert!(
            check_dialed_in(d.path(), true, "x", &nothing, nothing.to_vec(), &none)
                .await
                .is_ok()
        );
    }
}
