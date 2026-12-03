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
        allow_outside: false,
        trust: rigel_engine::Trust::Full,
        env_name: None,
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
    rigel_model::fs::save_collection(dir.path(), &crate::demo::collection(port)).unwrap();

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
    assert!(view.read_with(vcx, |v, _| v.running.is_some() || v.report.is_some()));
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
    rigel_model::fs::save_collection(dir.path(), &crate::demo::collection(1)).unwrap();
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
    vcx.run_until_parked();
    view.read_with(vcx, |v, _| {
        assert!(v.running.is_none(), "nothing may be sent before confirming");
        let c = v.confirm.as_ref().expect("a confirmation");
        assert_eq!(c.hosts, vec!["api.example.com:443"]);
    });
}
