//! Opens the Load test window against the local demo server, runs a short test
//! and checks that it shows throughput and finishes; and that a non-local host
//! asks for confirmation before anything is sent.

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_model::Request;
use rigel_model::load::Executor;

use super::{LoadContext, LoadView, set};

fn ctx(root: &std::path::Path) -> LoadContext {
    LoadContext {
        root: root.to_path_buf(),
        trust: rigel_engine::Trust::Full,
        // The demo project's selected environment (holds `base_url`).
        env_name: Some("local".into()),
    }
}

fn wait(vcx: &mut VisualTestContext, view: &Entity<LoadView>, ok: impl Fn(&LoadView) -> bool) {
    for _ in 0..600 {
        vcx.run_until_parked();
        if view.read_with(vcx, |v, _| ok(v)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("timed out waiting for the Load test window");
}

#[gpui::test]
async fn runs_against_a_local_server_and_shows_throughput(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = crate::demo_server::bind().unwrap();
    crate::exec::runtime().spawn(crate::demo_server::serve(listener));
    crate::demo::save_at(dir.path(), port);

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, true);
    });
    let (view, vcx) = cx.add_window_view(LoadView::new);
    view.update_in(vcx, |v, window, cx| {
        v.open(ctx(dir.path()), None, window, cx)
    });
    wait(vcx, &view, |v| v.collection.is_some());

    view.update_in(vcx, |v, window, cx| {
        v.executor = Executor::Iterations;
        set(&v.fields.vus, "3", window, cx);
        set(&v.fields.iterations, "40", window, cx);
        let name = v.fields.name.clone();
        set(&name, "Smoke load", window, cx);
        v.add_threshold("error_rate<100%", window, cx);
        v.start(window, cx);
    });
    assert!(view.read_with(vcx, |v, _| v.preparing
        || v.running.is_some()
        || v.report.is_some()));
    wait(vcx, &view, |v| v.running.is_none() && v.report.is_some());
    view.read_with(vcx, |v, _| {
        let r = v.report.as_ref().unwrap();
        assert!(r.stats.requests >= 40, "{}", r.stats.requests);
        assert!(r.stats.rps_avg > 0.0);
        assert!(v.live.as_ref().unwrap().latency.p95_ms >= 0.0);
        assert!(r.passed, "{:?}", r.stats.thresholds);
        assert_eq!(r.name, "Smoke load");
    });
    // The finished run was stored and is listed.
    wait(vcx, &view, |v| !v.past.is_empty());
    view.read_with(vcx, |v, _| assert_eq!(v.past[0].name, "Smoke load"));
    // The window renders with results on screen.
    vcx.run_until_parked();
}

#[gpui::test]
async fn non_local_host_asks_before_sending(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    crate::demo::save_at(dir.path(), 1);
    rigel_model::fs::save_request(
        &dir.path().join("remote.req.toml"),
        &Request::new("Remote", "GET", "https://api.example.com/health"),
    )
    .unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, true);
    });
    let (view, vcx) = cx.add_window_view(LoadView::new);
    view.update_in(vcx, |v, window, cx| {
        v.open(ctx(dir.path()), Some("remote.req.toml".into()), window, cx)
    });
    wait(vcx, &view, |v| v.collection.is_some());
    view.update_in(vcx, |v, window, cx| v.start(window, cx));
    wait(vcx, &view, |v| !v.preparing);
    view.read_with(vcx, |v, _| {
        assert!(v.running.is_none(), "nothing may be sent before confirming");
        let c = v.confirm.as_ref().expect("a confirmation");
        assert_eq!(c.hosts, vec!["api.example.com:443"]);
    });
}

/// BUG-006 fixture: a project whose `local` environment holds a secret `api_key` (value in
/// the keychain only) and a personal `.local` value for `tenant`, and a collection where
/// "Create product" uses `{{token}}`, set only by the login in `auth/`.
fn bearer_project() -> (tempfile::TempDir, std::path::PathBuf) {
    let project = crate::test_project::project();
    let envs = project.path().join("environments");
    std::fs::write(
        envs.join("local.toml"),
        "name = \"local\"\n\n[[variables]]\nkey = \"api_key\"\nsecret = true\n\n\
         [[variables]]\nkey = \"tenant\"\nvalue = \"\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(envs.join(".local")).unwrap();
    std::fs::write(
        envs.join(".local").join("local.toml"),
        "name = \"local\"\n\n[[variables]]\nkey = \"tenant\"\nvalue = \"acme\"\n",
    )
    .unwrap();
    let root = project.path().join("collections").join("shop");
    std::fs::create_dir_all(root.join("auth")).unwrap();
    rigel_model::fs::save_collection(&root, &rigel_import::empty_collection("Shop")).unwrap();
    let mut login = Request::new("Login", "POST", "http://127.0.0.1:1/login");
    login.scripts.tests = Some(rigel_model::Script {
        lang: rigel_model::ScriptLang::Js,
        code: "pm.environment.set('token', pm.response.json().token);".into(),
    });
    rigel_model::fs::save_request(&root.join("auth").join("login.req.toml"), &login).unwrap();
    let mut create = Request::new(
        "Create product",
        "POST",
        "http://127.0.0.1:1/{{tenant}}/products?key={{api_key}}",
    );
    create.auth = rigel_model::Auth::Bearer {
        token: "{{token}}".into(),
    };
    rigel_model::fs::save_request(&root.join("create.req.toml"), &create).unwrap();
    (project, root)
}

fn load_profile(setup: &str) -> rigel_model::load::LoadProfile {
    let mut p = rigel_model::load::LoadProfile::named("t");
    p.environment = Some("local".into());
    p.target.path = "create.req.toml".into();
    p.setup = setup.into();
    p
}

/// A load run gets keychain secrets and `.local` personal values, as Send and the Runner
/// do; a variable only another request sets stops it before anything is sent; a setup
/// step that sets it lets it start.
#[test]
fn prepare_fills_secrets_and_stops_on_unset_variables() {
    let (_project, root) = bearer_project();
    let (store, scope) = crate::panels::env::secrets::store_for(&root);
    store
        .set(
            &rigel_secrets::SecretKey::new(&scope, Some("local"), "api_key"),
            "k-123",
        )
        .unwrap();
    let col = rigel_model::fs::load_collection(&root).unwrap();
    let c = ctx(&root);

    let err = super::prepare(&c, &col, &load_profile(""), false)
        .err()
        .unwrap();
    assert_eq!(err, super::PrepError::Missing(vec!["token".into()]));
    let msg = super::missing_message(&["token".into()], false);
    assert!(
        msg.contains("{{token}}") && msg.contains("setup step"),
        "{msg}"
    );

    let prep = super::prepare(&c, &col, &load_profile("auth"), false)
        .ok()
        .unwrap();
    let env = prep.opts.environment.as_ref().unwrap();
    let val = |k: &str| {
        env.variables
            .iter()
            .find(|v| v.key == k)
            .map(|v| v.value.clone())
            .unwrap_or_default()
    };
    assert_eq!(val("api_key"), "k-123", "keychain secret");
    assert_eq!(val("tenant"), "acme", ".local personal value");
    // "Start anyway" skips the check.
    assert!(super::prepare(&c, &col, &load_profile(""), true).is_ok());
}

#[gpui::test]
async fn unset_variable_stops_the_run_and_offers_a_setup_step(cx: &mut TestAppContext) {
    let (_project, root) = bearer_project();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, true);
    });
    let (view, vcx) = cx.add_window_view(LoadView::new);
    view.update_in(vcx, |v, window, cx| {
        v.open(ctx(&root), Some("create.req.toml".into()), window, cx)
    });
    wait(vcx, &view, |v| v.collection.is_some());
    view.update_in(vcx, |v, window, cx| {
        v.executor = Executor::Iterations;
        set(&v.fields.iterations, "5", window, cx);
        v.start(window, cx)
    });
    wait(vcx, &view, |v| !v.preparing);
    view.read_with(vcx, |v, _| {
        assert!(v.running.is_none() && v.report.is_none());
        // `api_key` too: its keychain value was never set in this test.
        assert_eq!(v.missing.as_ref().unwrap().names, ["api_key", "token"]);
    });
    vcx.run_until_parked();
    // The setup step is part of the saved profile.
    view.update_in(vcx, |v, _, cx| {
        v.setup = "auth".into();
        assert_eq!(v.read_profile(cx).unwrap().setup, "auth");
    });
    // Fields without a form input survive a Run or Save.
    view.update_in(vcx, |v, window, cx| {
        let mut p = rigel_model::load::LoadProfile::named("keep");
        p.allow_hosts = vec!["gateway:80".into()];
        p.description = "d".into();
        p.timeout_ms = 1234;
        v.apply_profile(&p, window, cx);
        let r = v.read_profile(cx).unwrap();
        assert_eq!(r.allow_hosts, ["gateway:80"]);
        assert_eq!((r.description.as_str(), r.timeout_ms), ("d", 1234));
    });
}
