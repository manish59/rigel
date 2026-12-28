//! The Kubernetes window against a fake API server (no network, no real cluster, profiles
//! in a temporary folder with an in-memory secrets store).

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_k8s::{AddOptions, Prepared, ProfileStore};
use rigel_secrets::MemoryStore;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Collection, open_app, open_view, wait_until};
use crate::exec::runtime;
use crate::panels::host::Tool;
use crate::panels::kube::{Change, Dialog, KubeView, PodTab, Tab};

struct Profiles {
    dir: tempfile::TempDir,
    store: Arc<ProfileStore>,
}

impl Profiles {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ProfileStore::new(
            dir.path().join("cfg"),
            Arc::new(MemoryStore::new()),
        ));
        Self { dir, store }
    }

    fn kubeconfig(&self, server: &str, user: &str) -> PathBuf {
        let file = self.dir.path().join("profile.yaml");
        std::fs::write(
            &file,
            format!(
                "apiVersion: v1\nkind: Config\ncurrent-context: test\n\
                 clusters: [{{name: c, cluster: {{server: '{server}'}}}}]\n\
                 contexts: [{{name: test, context: {{cluster: c, user: u, namespace: shop}}}}]\n\
                 users: [{{name: u, user: {user}}}]\n"
            ),
        )
        .unwrap();
        file
    }

    fn add(&self, server: &str, exec: bool, write: bool) {
        let file = self.kubeconfig(server, "{token: sekret-token}");
        let options = AddOptions {
            allow_exec: exec,
            allow_write: write,
            ..AddOptions::default()
        };
        self.store
            .add("dev", &Prepared::read(&file).unwrap(), options)
            .unwrap();
    }
}

fn pod(name: &str, status: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": "shop"},
        "spec": {"nodeName": "node-a", "containers": [{"name": "app", "image": "img"}]},
        "status": {"phase": status, "containerStatuses": [
            {"name": "app", "ready": true, "restartCount": 2, "image": "img", "imageID": "",
             "state": {"running": {}}}]}
    })
}

fn list(items: Vec<Value>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "apiVersion": "v1", "kind": "List", "metadata": {}, "items": items
    }))
}

fn cluster() -> MockServer {
    runtime().block_on(async {
        let server = MockServer::start().await;
        let get = |p: &str, response: ResponseTemplate| {
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(response)
        };
        get(
            "/api/v1/namespaces/shop/pods",
            list(vec![pod("web-1", "Running"), pod("worker-1", "Failed")]),
        )
        .mount(&server)
        .await;
        get(
            "/api/v1/namespaces",
            list(vec![
                json!({"metadata": {"name": "shop"}}),
                json!({"metadata": {"name": "default"}}),
            ]),
        )
        .mount(&server)
        .await;
        get(
            "/api/v1/namespaces/shop/pods/web-1",
            ResponseTemplate::new(200).set_body_json(pod("web-1", "Running")),
        )
        .mount(&server)
        .await;
        get("/api/v1/namespaces/shop/events", list(Vec::new()))
            .mount(&server)
            .await;
        get(
            "/api/v1/namespaces/shop/pods/web-1/log",
            ResponseTemplate::new(200).set_body_string("start\nERROR \u{1b}[31mboom\nend\n"),
        )
        .mount(&server)
        .await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/namespaces/shop/pods/web-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(pod("web-1", "Running")))
            .mount(&server)
            .await;
        get(
            "/apis/apps/v1/namespaces/shop/deployments",
            list(vec![json!({
                "metadata": {"name": "web", "namespace": "shop"},
                "spec": {"replicas": 2, "selector": {}, "template": {}},
                "status": {"readyReplicas": 1}
            })]),
        )
        .mount(&server)
        .await;
        get("/api/v1/namespaces/shop/services", list(Vec::new()))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/apis/apps/v1/namespaces/shop/deployments/web/scale"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "apiVersion": "autoscaling/v1", "kind": "Scale", "metadata": {"name": "web"}
            })))
            .mount(&server)
            .await;
        server
    })
}

fn methods(server: &MockServer) -> Vec<String> {
    runtime()
        .block_on(server.received_requests())
        .unwrap_or_default()
        .iter()
        .map(|r| r.method.to_string())
        .collect()
}

fn open_window<'a>(
    cx: &'a mut TestAppContext,
    profiles: &Profiles,
) -> (Entity<KubeView>, &'a mut VisualTestContext) {
    let (view, vcx) = open_view(cx, KubeView::new);
    let store = profiles.store.clone();
    vcx.update(|_, a| {
        view.update(a, |v, cx| {
            v.set_store(store);
            v.opened(cx);
        })
    });
    (view, vcx)
}

fn wait_for_pods(cx: &mut VisualTestContext, view: &Entity<KubeView>) {
    wait_until(cx, "the pods", |c| {
        view.read_with(c, |v, _| v.pods.rows.len() == 2)
    });
}

#[gpui::test]
async fn kube_pods_details_and_logs_passes(cx: &mut TestAppContext) {
    let server = cluster();
    let profiles = Profiles::new();
    profiles.add(&server.uri(), false, false);
    let (view, vcx) = open_window(cx, &profiles);
    wait_for_pods(vcx, &view);
    view.read_with(vcx, |v, _| {
        assert_eq!(v.profile.as_deref(), Some("dev"));
        assert_eq!(v.context.as_deref(), Some("test"));
        assert_eq!(v.session.as_ref().unwrap().namespace(), "shop");
        assert_eq!(v.pods.rows[0].restarts, 2);
    });
    wait_until(vcx, "the namespaces", |c| {
        view.read_with(c, |v, _| v.namespaces.len() == 2)
    });

    vcx.update(|_, a| view.update(a, |v, cx| v.open_pod("web-1".into(), cx)));
    wait_until(vcx, "the description", |c| {
        view.read_with(c, |v, _| v.pod.as_ref().is_some_and(|p| p.detail.is_some()))
    });
    vcx.update(|_, a| view.update(a, |v, cx| v.show_pod_tab(PodTab::Logs, cx)));
    wait_until(vcx, "the log", |c| {
        view.read_with(c, |v, _| v.logs.lines.len() == 3 && !v.logs.running)
    });
    view.read_with(vcx, |v, _| {
        // Escape sequences never reach the window.
        assert_eq!(v.logs.lines.get(1).unwrap().text, "ERROR boom");
    });
    // The buttons of the toolbar are inside the window, not cut off.
    let width = vcx.update(|window, _| window.viewport_size().width);
    for id in ["kube-add", "kube-remove", "kube-logs-copy"] {
        let bounds = vcx.debug_bounds(id).unwrap_or_else(|| panic!("{id}"));
        assert!(bounds.right() <= width, "{id} is clipped: {bounds:?}");
    }
}

#[gpui::test]
async fn kube_read_only_profile_cannot_change_fails_correctly(cx: &mut TestAppContext) {
    let server = cluster();
    let profiles = Profiles::new();
    profiles.add(&server.uri(), false, false);
    let (view, vcx) = open_window(cx, &profiles);
    wait_for_pods(vcx, &view);
    vcx.update(|window, a| {
        view.update(a, |v, cx| {
            v.ask(Change::DeletePod("web-1".into()), window, cx);
            assert!(v.dialog.is_none(), "no confirmation is offered");
            v.open_pod("web-1".into(), cx);
            v.show_pod_tab(PodTab::Exec, cx);
            v.run_command(cx);
            v.start_forward(cx);
        })
    });
    vcx.update(|window, a| {
        view.update(a, |v, cx| {
            v.fill_add("x", "y", window, cx);
        })
    });
    wait_until(vcx, "the refusal", |c| {
        view.read_with(c, |v, _| matches!(v.notice, Some(Err(_))))
    });
    view.read_with(vcx, |v, _| {
        assert!(v.forwards.is_empty());
    });
    assert!(methods(&server).iter().all(|m| m == "GET"));
}

#[gpui::test]
async fn kube_allowed_delete_and_port_forward_passes(cx: &mut TestAppContext) {
    let server = cluster();
    let profiles = Profiles::new();
    profiles.add(&server.uri(), true, true);
    let col = Collection::new();
    let (app, vcx) = open_app(cx, &col.dir);
    let view = app.read_with(vcx, |v, _| v.tools.kube.clone());
    let store = profiles.store.clone();
    vcx.update(|window, a| {
        view.update(a, |v, _| v.set_store(store));
        app.update(a, |v, cx| v.toggle_tool(Tool::Kubernetes, window, cx));
    });
    wait_for_pods(vcx, &view);

    // A forward keeps running, and stays visible, when the window is closed.
    vcx.update(|window, a| {
        view.update(a, |v, cx| {
            v.open_pod("web-1".into(), cx);
            v.set_ports("", "8080", window, cx);
            v.start_forward(cx);
        })
    });
    wait_until(vcx, "the forward", |c| {
        view.read_with(c, |v, _| v.forwards.len() == 1)
    });
    let address = view.read_with(vcx, |v, _| v.forwards[0].local);
    assert!(address.ip().is_loopback());
    vcx.update(|_, a| app.update(a, |v, cx| v.close_tool(cx)));
    wait_until(vcx, "the status bar indicator", |c| {
        c.debug_bounds("status-forwards").is_some()
    });

    // Delete asks first, and Escape backs out without sending anything.
    vcx.update(|window, a| {
        app.update(a, |v, cx| v.toggle_tool(Tool::Kubernetes, window, cx));
        view.update(a, |v, cx| {
            v.ask(Change::DeletePod("web-1".into()), window, cx);
            assert!(matches!(v.dialog, Some(Dialog::Confirm { .. })));
            assert!(v.dismiss(cx));
        })
    });
    assert!(methods(&server).iter().all(|m| m == "GET"));
    vcx.update(|window, a| {
        view.update(a, |v, cx| {
            v.ask(Change::DeletePod("web-1".into()), window, cx);
            v.confirm_change(cx);
        })
    });
    wait_until(vcx, "the deletion", |c| {
        view.read_with(c, |v, _| matches!(v.notice, Some(Ok(_))))
    });
    assert!(methods(&server).iter().any(|m| m == "DELETE"));

    // Turning exec off closes the forwards.
    vcx.update(|_, a| view.update(a, |v, cx| v.set_permissions(Some(false), None, cx)));
    wait_until(vcx, "the reconnect", |c| {
        view.read_with(c, |v, _| {
            v.session.as_ref().is_some_and(|s| !s.permissions().exec)
        })
    });
    view.read_with(vcx, |v, _| assert!(v.forwards.is_empty()));
}

#[gpui::test]
async fn kube_program_consent_is_asked_before_adding(cx: &mut TestAppContext) {
    let profiles = Profiles::new();
    let file = profiles.kubeconfig(
        "http://127.0.0.1:1",
        &format!(
            "{{exec: {{apiVersion: client.authentication.k8s.io/v1, command: rigel-no-such-helper, args: [get-token, {}]}}}}",
            "x".repeat(600)
        ),
    );
    let (view, vcx) = open_window(cx, &profiles);
    vcx.update(|window, a| {
        view.update(a, |v, cx| {
            v.show_add(window, cx);
            v.fill_add("dev", file.to_str().unwrap(), window, cx);
            v.continue_add(cx);
        })
    });
    wait_until(vcx, "the consent dialog", |c| {
        view.read_with(c, |v, _| matches!(v.dialog, Some(Dialog::Review { .. })))
    });
    view.read_with(vcx, |v, _| {
        let Some(Dialog::Review { prepared, .. }) = &v.dialog else {
            panic!()
        };
        assert_eq!(
            prepared.programs[0].command_line(),
            format!("rigel-no-such-helper get-token {}", "x".repeat(600))
        );
        // Both switches are off unless the user turns them on.
        assert!(!v.add.allow_exec && !v.add.allow_write);
    });
    // The whole command is on screen: it wraps inside the dialog instead of being cut.
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let card = vcx.debug_bounds("kube-dialog").unwrap();
    let program = vcx.debug_bounds("kube-program-0").unwrap();
    let allow = vcx.debug_bounds("kube-allow-add").unwrap();
    assert!(program.size.height > gpui::px(60.), "wraps: {program:?}");
    assert!(program.left() >= card.left() && program.right() <= card.right());
    assert!(program.bottom() <= allow.top() && allow.bottom() <= card.bottom());
    vcx.update(|_, a| view.update(a, |v, cx| assert!(v.dismiss(cx))));
    assert!(
        profiles.store.list().unwrap().is_empty(),
        "nothing was added"
    );
}

#[gpui::test]
async fn kube_unreachable_cluster_and_bad_file_fail_correctly(cx: &mut TestAppContext) {
    let profiles = Profiles::new();
    profiles.add("http://127.0.0.1:1", false, false);
    let (view, vcx) = open_window(cx, &profiles);
    wait_until(vcx, "the failed list", |c| {
        view.read_with(c, |v, _| v.pods.error.is_some())
    });
    view.read_with(vcx, |v, _| {
        assert!(!v.pods.error.as_ref().unwrap().contains("sekret"));
    });
    vcx.update(|window, a| {
        view.update(a, |v, cx| {
            v.show_tab(Tab::Forwards, cx);
            v.show_add(window, cx);
            v.fill_add("other", "/no/such/kubeconfig", window, cx);
            v.continue_add(cx);
        })
    });
    wait_until(vcx, "the message", |c| {
        view.read_with(c, |v, _| v.dialog_error.is_some())
    });
}

/// Every control is inside the Kubernetes sheet and no two overlap.
fn assert_fits(cx: &mut VisualTestContext, ids: &[&'static str]) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let sheet = cx.debug_bounds("tool-sheet").expect("the sheet");
    let bounds: Vec<_> = ids
        .iter()
        .map(|id| {
            let b = cx
                .debug_bounds(id)
                .unwrap_or_else(|| panic!("{id} is missing"));
            assert!(
                b.left() >= sheet.left()
                    && b.right() <= sheet.right()
                    && b.top() >= sheet.top()
                    && b.bottom() <= sheet.bottom(),
                "{id} is clipped: {b:?} outside {sheet:?}"
            );
            (*id, b)
        })
        .collect();
    for (i, (a, x)) in bounds.iter().enumerate() {
        for (b, y) in &bounds[i + 1..] {
            let overlap = x.left() < y.right()
                && y.left() < x.right()
                && x.top() < y.bottom()
                && y.top() < x.bottom();
            assert!(!overlap, "{a} {x:?} overlaps {b} {y:?}");
        }
    }
}

#[gpui::test]
async fn kube_controls_fit_a_small_window(cx: &mut TestAppContext) {
    let server = cluster();
    let profiles = Profiles::new();
    profiles.add(&server.uri(), true, true);
    let col = Collection::new();
    let (app, vcx) = open_app(cx, &col.dir);
    let view = app.read_with(vcx, |v, _| v.tools.kube.clone());
    let store = profiles.store.clone();
    vcx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(620.)));
    vcx.update(|window, a| {
        view.update(a, |v, _| v.set_store(store));
        app.update(a, |v, cx| v.toggle_tool(Tool::Kubernetes, window, cx));
    });
    wait_for_pods(vcx, &view);
    let bar = [
        "kube-profile",
        "kube-context",
        "kube-namespace",
        "kube-refresh",
        "kube-allow-exec",
        "kube-allow-write",
        "kube-remove",
        "kube-add",
        "kube-selector-logs",
    ];
    assert_fits(vcx, &bar);
    assert_fits(vcx, &["kube-delete-pod-0", "kube-delete-pod-1"]);

    vcx.update(|_, a| view.update(a, |v, cx| v.open_pod("web-1".into(), cx)));
    wait_until(vcx, "the description", |c| {
        view.read_with(c, |v, _| v.pod.as_ref().is_some_and(|p| p.detail.is_some()))
    });
    assert_fits(
        vcx,
        &[
            "kube-back",
            "kube-pod-details",
            "kube-pod-logs",
            "kube-pod-exec",
            "kube-delete-open-pod",
            "kube-forward",
        ],
    );
    vcx.update(|_, a| view.update(a, |v, cx| v.show_pod_tab(PodTab::Logs, cx)));
    assert_fits(
        vcx,
        &[
            "kube-ignore-case",
            "kube-follow",
            "kube-previous",
            "kube-logs-start",
            "kube-logs-stop",
            "kube-logs-copy",
        ],
    );
    vcx.update(|_, a| view.update(a, |v, cx| v.show_pod_tab(PodTab::Exec, cx)));
    assert_fits(vcx, &["kube-run", "kube-run-stop", "kube-copy-shell"]);
    vcx.update(|_, a| view.update(a, |v, cx| v.show_pod_tab(PodTab::Logs, cx)));
    wait_until(vcx, "the log lines", |c| {
        c.debug_bounds("kube-log-lines-0").is_some()
    });
    vcx.update(|window, a| {
        view.update(a, |v, cx| {
            v.ask(Change::DeletePod("web-1".into()), window, cx)
        })
    });
    assert_fits(vcx, &["kube-cancel", "kube-confirm"]);
}

#[gpui::test]
async fn kube_deployments_scale_and_selector_logs_passes(cx: &mut TestAppContext) {
    let server = cluster();
    let profiles = Profiles::new();
    let file = profiles.kubeconfig(&server.uri(), "{token: sekret-token}");
    let (view, vcx) = open_window(cx, &profiles);
    // Added through the form, with changes allowed.
    vcx.update(|window, a| {
        view.update(a, |v, cx| {
            v.show_add(window, cx);
            v.fill_add("dev", file.to_str().unwrap(), window, cx);
            v.add.allow_write = true;
            v.continue_add(cx);
        })
    });
    // Plain http is warned about before anything is saved.
    wait_until(vcx, "the warning", |c| {
        view.read_with(c, |v, _| matches!(v.dialog, Some(Dialog::Review { .. })))
    });
    assert!(profiles.store.list().unwrap().is_empty());
    vcx.update(|_, a| view.update(a, |v, cx| v.confirm_add(cx)));
    wait_for_pods(vcx, &view);

    vcx.update(|_, a| view.update(a, |v, cx| v.show_tab(Tab::Deployments, cx)));
    wait_until(vcx, "the deployments", |c| {
        view.read_with(c, |v, _| v.deployments.rows.len() == 1)
    });
    vcx.update(|window, a| {
        view.update(a, |v, cx| {
            v.ask(Change::Scale("web".into()), window, cx);
            v.confirm_change(cx);
        })
    });
    wait_until(vcx, "the scaling", |c| {
        view.read_with(c, |v, _| {
            v.notice == Some(Ok("Scaled deployment web to 2.".into()))
        })
    });
    for tab in [Tab::Services, Tab::Events] {
        vcx.update(|_, a| view.update(a, |v, cx| v.show_tab(tab, cx)));
        wait_until(vcx, "the empty list", |c| {
            view.read_with(c, |v, _| match tab {
                Tab::Services => v.services.loaded && v.services.error.is_none(),
                _ => v.events.loaded && v.events.error.is_none(),
            })
        });
    }
    vcx.update(|window, a| {
        view.update(a, |v, cx| {
            v.show_tab(Tab::Pods, cx);
            v.set_selector("app=web", window, cx);
            v.open_selector_logs(cx);
        })
    });
    // The fake server has a log for web-1 only; worker-1 reports its own failure.
    wait_until(vcx, "the logs of both pods", |c| {
        view.read_with(c, |v, _| !v.logs.running && v.logs.lines.len() >= 4)
    });
    view.read_with(vcx, |v, _| {
        assert!(v.logs.lines.text().contains("[web-1] ERROR boom"));
    });
}

#[gpui::test]
async fn kube_changed_program_is_refused_until_allowed(cx: &mut TestAppContext) {
    let profiles = Profiles::new();
    let exec = |arg: &str| {
        format!(
            "{{exec: {{apiVersion: client.authentication.k8s.io/v1, command: rigel-no-such-helper, args: [{arg}]}}}}"
        )
    };
    let file = profiles.kubeconfig("http://127.0.0.1:1", &exec("one"));
    let options = AddOptions {
        link: true,
        approve_programs: true,
        ..AddOptions::default()
    };
    profiles
        .store
        .add("dev", &Prepared::read(&file).unwrap(), options)
        .unwrap();
    profiles.kubeconfig("http://127.0.0.1:1", &exec("two"));
    let (view, vcx) = open_window(cx, &profiles);
    wait_until(vcx, "the consent dialog", |c| {
        view.read_with(c, |v, _| matches!(v.dialog, Some(Dialog::Approve { .. })))
    });
    view.read_with(vcx, |v, _| {
        assert!(v.session.is_none());
        let Some(Dialog::Approve { programs, .. }) = &v.dialog else {
            panic!()
        };
        assert_eq!(programs[0].command_line(), "rigel-no-such-helper two");
    });
    vcx.update(|_, a| view.update(a, |v, cx| v.approve(cx)));
    // Allowed now: it is started (and does not exist).
    wait_until(vcx, "the start failure", |c| {
        view.read_with(c, |v, _| {
            !v.connecting && v.dialog.is_none() && (v.error.is_some() || v.session.is_some())
        })
    });
    let source = profiles.store.source("dev").unwrap();
    assert!(source.untrusted_programs("test").is_empty());
}
