//! Window-level tests of the Safety window: each tab does its main action.
//! Policy, secret and trust pass/fail pairs run end to end in
//! `e2e_tests/safety.rs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_engine::auth::TokenCache;
use rigel_workspace::TrustStore;

use super::view_plugins::cap_rows;
use super::{BlockRow, Ctx, SafetyView, Section, set_text};
use crate::e2e_tests::{open_view, wait_until};

const DENY_EVIL: &str =
    "version = 1\n[[rule]]\nid = \"no-evil\"\ndeny_hosts = [\"evil.example\"]\n";

fn collection() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("rigel.toml"), "name = \"demo\"\n").unwrap();
    // A project with environment `local`, the active one (see `ctx`).
    crate::test_project::make(d.path());
    for (n, host) in [("bad", "evil.example"), ("good", "good.example")] {
        std::fs::write(
            d.path().join(format!("{n}.req.toml")),
            format!("name = \"{n}\"\nmethod = \"GET\"\nurl = \"https://{host}/x\"\n"),
        )
        .unwrap();
    }
    d
}

fn ctx(root: &Path, trusted: bool) -> Ctx {
    Ctx {
        root: Some(root.to_owned()),
        collection: Some("demo".into()),
        trusted,
        env: Some("local".into()),
        envs: vec!["local".into()],
        ..Ctx::default()
    }
}

fn window<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    section: Section,
    trusted: bool,
) -> (Entity<SafetyView>, &'a mut VisualTestContext) {
    let (view, vcx) = open_view(cx, SafetyView::new);
    let c = ctx(root, trusted);
    view.update_in(vcx, |v, w, cx| v.open(section, c, w, cx));
    (view, vcx)
}

#[gpui::test]
async fn policy_tab_saves_a_valid_file_explains_the_run_and_rejects_a_bad_one(
    cx: &mut TestAppContext,
) {
    let d = collection();
    let (view, vcx) = window(cx, d.path(), Section::Policy, true);
    view.update_in(vcx, |v, w, cx| {
        set_text(&v.policy.editor, DENY_EVIL, w, cx);
        v.save_policy(cx);
    });
    let file = d.path().join(".rigel/policy.toml");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), DENY_EVIL);
    view.read_with(vcx, |v, _| {
        let l = v.policy.loaded.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(l.policy.rules().len(), 1);
        assert!(l.sources[0].applied);
    });

    view.update(vcx, |v, cx| v.explain_run(cx));
    wait_until(vcx, "the explanation", |c| {
        view.read_with(c, |v, _| v.policy.explain.is_some())
    });
    view.read_with(vcx, |v, _| {
        let ex = v.policy.explain.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(ex.requests, 2);
        assert_eq!(ex.blocked(), 1, "{:?}", ex.findings);
        assert!(ex.findings[0].request.as_deref().unwrap().contains("bad"));
    });

    // A broken file is refused and the saved one stays.
    view.update_in(vcx, |v, w, cx| {
        set_text(
            &v.policy.editor,
            "version = 1\n[[rule]]\nbogus = 1\n",
            w,
            cx,
        );
        v.save_policy(cx);
    });
    assert_eq!(std::fs::read_to_string(&file).unwrap(), DENY_EVIL);
    view.read_with(vcx, |v, _| {
        assert!(matches!(v.policy.validation, Some(Err(_))));
        assert!(v.policy.note.as_ref().unwrap().1, "an error note");
    });
}

#[gpui::test]
async fn an_untrusted_collection_policy_is_listed_but_not_applied(cx: &mut TestAppContext) {
    let d = collection();
    std::fs::create_dir_all(d.path().join(".rigel")).unwrap();
    std::fs::write(d.path().join(".rigel/policy.toml"), DENY_EVIL).unwrap();
    let (view, vcx) = window(cx, d.path(), Section::Policy, false);
    view.read_with(vcx, |v, _| {
        let l = v.policy.loaded.as_ref().unwrap().as_ref().unwrap();
        assert!(l.policy.is_empty());
        assert!(!l.sources[0].applied);
        assert!(l.sources[0].note.contains("not trusted"), "{:?}", l.sources);
    });
}

#[gpui::test]
async fn the_enforcement_prompt_approves_confirmations_but_never_denials(cx: &mut TestAppContext) {
    let d = collection();
    let (view, vcx) = window(cx, d.path(), Section::Policy, true);
    let row = |deny| BlockRow {
        target: "POST https://x.example/".into(),
        deny,
        reason: "writes [rule local/writes]".into(),
    };
    // A denial cannot be approved.
    view.update(vcx, |v, cx| {
        v.show_block(vec![row(true)], cx);
        v.approve_blocked(cx);
        assert!(!v.take_approval());
        assert_eq!(v.policy.block.len(), 1);
    });
    // A confirmation can: it is logged and the next send is approved once.
    view.update(vcx, |v, cx| {
        v.show_block(vec![row(false)], cx);
        v.approve_blocked(cx);
        assert!(v.policy.block.is_empty());
        assert_eq!(v.policy.approvals.len(), 1);
        assert!(v.take_approval());
        assert!(!v.take_approval(), "approval is single use");
    });
}

#[gpui::test]
async fn trust_tab_trusts_and_revokes_a_folder(cx: &mut TestAppContext) {
    let d = collection();
    let store_dir = tempfile::tempdir().unwrap();
    let store = TrustStore::at(store_dir.path().join("trusted.toml"));
    let (view, vcx) = open_view(cx, SafetyView::new);
    let c = ctx(d.path(), false);
    let s2 = store.clone();
    view.update_in(vcx, move |v, w, cx| {
        v.set_trust_store(s2);
        v.open(Section::Trust, c, w, cx);
    });
    let root = d.path().to_owned();
    view.update(vcx, |v, cx| v.trust_path(&root, cx));
    assert!(store.is_trusted(d.path()));
    view.read_with(vcx, |v, _| {
        assert_eq!(v.trust.entries.len(), 1);
        assert!(v.ctx.trusted, "the open collection is now trusted");
    });
    view.update(vcx, |v, cx| v.revoke_path(&root, cx));
    assert!(!store.is_trusted(d.path()));
    view.read_with(vcx, |v, _| {
        assert!(v.trust.entries.is_empty());
        assert!(!v.ctx.trusted);
    });
    // Revoking a folder that is not listed says so.
    view.update(vcx, |v, cx| v.revoke_path(&root, cx));
    view.read_with(vcx, |v, _| assert!(v.trust.note.as_ref().unwrap().1));
}

#[gpui::test]
async fn secrets_tab_saves_tests_and_verifies_references(cx: &mut TestAppContext) {
    let d = collection();
    let (view, vcx) = window(cx, d.path(), Section::Secrets, true);
    for (name, reference) in [
        ("good", "env://PATH"),
        ("bad", "env://RIGEL_SURELY_UNSET_VARIABLE_9"),
    ] {
        view.update_in(vcx, |v, w, cx| {
            set_text(&v.secrets.name, name, w, cx);
            set_text(&v.secrets.reference, reference, w, cx);
            v.save_secret(cx);
        });
    }
    view.read_with(vcx, |v, _| assert_eq!(v.secrets.rows.len(), 2));
    // A value that is not a reference is refused.
    view.update_in(vcx, |v, w, cx| {
        set_text(&v.secrets.name, "typo", w, cx);
        set_text(&v.secrets.reference, "hunter2", w, cx);
        v.save_secret(cx);
    });
    view.read_with(vcx, |v, _| {
        assert_eq!(v.secrets.rows.len(), 2);
        assert!(v.secrets.note.as_ref().unwrap().1);
    });

    view.update(vcx, |v, cx| v.verify_secrets(cx));
    wait_until(vcx, "verify", |c| {
        view.read_with(c, |v, _| {
            v.secrets
                .summary
                .as_ref()
                .is_some_and(|s| s.0.contains(" of "))
        })
    });
    view.read_with(vcx, |v, _| {
        assert_eq!(
            v.secrets.summary.as_ref().unwrap().0,
            "1 of 2 reference(s) resolve"
        );
        // Rows are in file order: bad, good.
        let st = |name: &str| {
            let ix = v.secrets.rows.iter().position(|r| r.name == name).unwrap();
            v.secrets.status_text(ix)
        };
        assert!(st("good").starts_with("ok "), "{}", st("good"));
        assert!(st("bad").starts_with("failed"), "{}", st("bad"));
        let shown = st("good");
        let path = std::env::var("PATH").unwrap();
        assert!(!shown.contains(&path), "the value is masked until revealed");
    });
}

#[gpui::test]
async fn scan_tab_finds_a_secret_and_the_keychain_fix_removes_it(cx: &mut TestAppContext) {
    let d = collection();
    // Built at runtime so this file does not trip secret scanners.
    let token = format!("ghp_{}", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6");
    std::fs::write(
        d.path().join("tok.req.toml"),
        format!(
            "name = \"tok\"\nmethod = \"GET\"\nurl = \"https://x.example\"\n\n[[headers]]\nkey = \"X-T\"\nvalue = \"{token}\"\n"
        ),
    )
    .unwrap();
    let (view, vcx) = window(cx, d.path(), Section::Scan, true);
    view.update(vcx, |v, cx| v.run_scan(cx));
    wait_until(vcx, "the scan", |c| {
        view.read_with(c, |v, _| v.scan.scanned)
    });
    view.read_with(vcx, |v, _| {
        assert_eq!(v.scan.findings.len(), 1);
        assert!(
            !format!("{:?}", v.scan.findings).contains(&token),
            "redacted"
        );
    });
    view.update_in(vcx, |v, w, cx| {
        v.select_finding(0, w, cx);
        v.fix_selected("keychain", cx);
    });
    wait_until(vcx, "the rescan", |c| {
        view.read_with(c, |v, _| !v.scan.scanning)
    });
    view.read_with(vcx, |v, _| {
        assert!(v.scan.findings.is_empty());
        assert!(!v.scan.note.as_ref().unwrap().1, "{:?}", v.scan.note);
    });
    let text = std::fs::read_to_string(d.path().join("tok.req.toml")).unwrap();
    assert!(
        !text.contains(&token) && text.contains("{{GITHUB_TOKEN}}"),
        "{text}"
    );
}

fn prebuilt(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/plugins/prebuilt")
        .join(name)
}

#[gpui::test]
async fn plugins_tab_installs_grants_revokes_and_removes(cx: &mut TestAppContext) {
    let d = collection();
    let store_dir = tempfile::tempdir().unwrap();
    let (view, vcx) = window(cx, d.path(), Section::Plugins, true);
    let store = rigel_plugin::PluginStore::at(store_dir.path().join("plugins"));
    view.update(vcx, |v, cx| v.set_plugin_store(store, cx));
    view.update(vcx, |v, cx| v.install_plugin(prebuilt("probe.wasm"), cx));
    wait_until(vcx, "the install", |c| {
        view.read_with(c, |v, _| !v.plugins.list.is_empty())
    });
    let id = view.read_with(vcx, |v, _| {
        let pl = &v.plugins.list[0];
        let rows = cap_rows(pl);
        assert_eq!(rows.len(), 5, "{rows:?}");
        assert!(
            rows.iter().all(|r| !r.granted),
            "nothing is granted at install"
        );
        pl.manifest.id.clone()
    });
    // Grant the network host, then revoke it.
    let net = view.read_with(vcx, |v, _| cap_rows(&v.plugins.list[0])[0].only.clone());
    view.update(vcx, |v, cx| v.set_grant(&id, &net, true, cx));
    view.read_with(vcx, |v, _| {
        assert!(cap_rows(&v.plugins.list[0])[0].granted);
        assert!(v.plugins.list[0].missing.network.is_empty());
    });
    view.update(vcx, |v, cx| v.set_grant(&id, &net, false, cx));
    view.read_with(vcx, |v, _| {
        assert!(!cap_rows(&v.plugins.list[0])[0].granted)
    });
    // A capability the plugin never asked for cannot be granted.
    let wrong = rigel_plugin::Capabilities {
        network: vec!["evil.example".into()],
        ..Default::default()
    };
    view.update(vcx, |v, cx| v.set_grant(&id, &wrong, true, cx));
    view.read_with(vcx, |v, _| assert!(v.plugins.note.as_ref().unwrap().1));
    view.update(vcx, |v, cx| v.remove_plugin(&id, cx));
    view.read_with(vcx, |v, _| assert!(v.plugins.list.is_empty()));
}

#[gpui::test]
async fn tokens_tab_lists_masked_tokens_refreshes_and_clears(cx: &mut TestAppContext) {
    let cache = Arc::new(TokenCache::default());
    let base = "https://idp.example/token\ncid\nclient_credentials\n\n\n\nabc";
    cache.put(base, "access-token-value-123", None);
    cache.put(format!("{base}#refresh"), "refresh-token-value-456", None);
    let (view, vcx) = open_view(cx, SafetyView::new);
    let c = Ctx {
        tokens: Some(cache.clone()),
        ..Ctx::default()
    };
    view.update_in(vcx, |v, w, cx| v.open(Section::Tokens, c, w, cx));
    view.read_with(vcx, |v, _| {
        assert_eq!(v.tokens.rows.len(), 2);
        assert!(!format!("{:?}", v.tokens.rows).contains("token-value"));
    });
    view.update(vcx, |v, cx| v.refresh_token(base, cx));
    view.read_with(vcx, |v, _| {
        assert_eq!(v.tokens.rows.len(), 1, "the refresh token stays");
    });
    assert!(cache.get(base).is_none() && cache.get(&format!("{base}#refresh")).is_some());
    view.update(vcx, |v, cx| v.clear_all_tokens(cx));
    view.read_with(vcx, |v, _| assert!(v.tokens.rows.is_empty()));
}
