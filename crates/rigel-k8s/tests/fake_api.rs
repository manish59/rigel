//! The library against a wiremock API server.

mod common;

#[cfg(unix)]
use common::source;
use common::{kubeconfig, pod, session};
use rigel_k8s::{ConnectOptions, Error, LogItem, LogRequest, Scope, Session};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn list(items: Vec<serde_json::Value>, token: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "apiVersion": "v1", "kind": "List", "metadata": {"continue": token}, "items": items
    }))
}

#[tokio::test]
async fn pods_are_paged_and_cleaned() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces/shop/pods"))
        .and(query_param_is_missing("continue"))
        .and(header("authorization", "Bearer sekret-token"))
        .respond_with(list(vec![pod("web-1")], "next"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces/shop/pods"))
        .and(query_param("continue", "next"))
        .respond_with(list(vec![pod("web-\u{1b}]0;x\u{7}2")], ""))
        .mount(&server)
        .await;
    let s = session(&server.uri(), false, false).await;
    let got = s.pods(Scope::Namespace, None).await.unwrap();
    let names: Vec<_> = got.items.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["web-1", "web-2"]);
    assert!(!got.truncated);
    assert_eq!((got.items[0].ready, got.items[0].restarts), (1, 2));
}

#[tokio::test]
async fn all_namespaces_and_selectors_reach_the_server() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/pods"))
        .and(query_param("labelSelector", "app=web"))
        .respond_with(list(vec![pod("web-1")], ""))
        .expect(1)
        .mount(&server)
        .await;
    let s = session(&server.uri(), false, false).await;
    assert_eq!(
        s.pods(Scope::All, Some("app=web"))
            .await
            .unwrap()
            .items
            .len(),
        1
    );
}

#[tokio::test]
async fn api_errors_are_reported_without_credentials() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "kind": "Status", "apiVersion": "v1", "status": "Failure", "code": 403,
            "reason": "Forbidden", "message": "namespaces is \u{1b}[31mforbidden"
        })))
        .mount(&server)
        .await;
    let s = session(&server.uri(), false, false).await;
    let e = s.namespaces().await.unwrap_err();
    assert_eq!(
        e.to_string(),
        "the cluster answered 403 Forbidden: namespaces is forbidden"
    );
    assert!(!format!("{e:?} {s:?}").contains("sekret"));
}

#[tokio::test]
async fn an_unreachable_cluster_is_an_io_error() {
    let s = session("http://127.0.0.1:1", false, false).await;
    let e = s.namespaces().await.unwrap_err();
    assert!(matches!(e, Error::Unreachable(_)), "{e:?}");
    assert!(!e.to_string().contains("sekret"));
}

#[tokio::test]
async fn read_only_profiles_send_nothing() {
    let server = MockServer::start().await;
    let s = session(&server.uri(), false, false).await;
    for e in [
        s.delete_pod("web-1").await.unwrap_err(),
        s.scale_deployment("web", 2).await.unwrap_err(),
        s.restart_deployment("web").await.unwrap_err(),
        s.exec("web-1", None, vec!["ls".into()])
            .await
            .map(|_| ())
            .unwrap_err(),
        s.shell("web-1", None).await.map(|_| ()).unwrap_err(),
        s.port_forward("web-1", "80".parse().unwrap())
            .await
            .map(|_| ())
            .unwrap_err(),
    ] {
        assert!(matches!(e, Error::NotAllowed(_)), "{e}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn changes_hit_the_expected_endpoints() {
    let server = MockServer::start().await;
    let deployment =
        json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web"}});
    Mock::given(method("DELETE"))
        .and(path("/api/v1/namespaces/shop/pods/web-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pod("web-1")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/apis/apps/v1/namespaces/shop/deployments/web/scale"))
        .and(body_json(json!({"spec": {"replicas": 3}})))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"apiVersion": "autoscaling/v1", "kind": "Scale", "metadata": {"name": "web"}}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/apis/apps/v1/namespaces/shop/deployments/web"))
        .respond_with(ResponseTemplate::new(200).set_body_json(deployment))
        .expect(1)
        .mount(&server)
        .await;
    let s = session(&server.uri(), false, true).await;
    s.delete_pod("web-1").await.unwrap();
    s.scale_deployment("web", 3).await.unwrap();
    s.restart_deployment("web").await.unwrap();
    assert!(matches!(
        s.delete_pod("../secrets").await,
        Err(Error::Invalid(_))
    ));
}

#[tokio::test]
async fn describe_includes_events_of_the_pod() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces/shop/pods/web-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pod("web-1")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces/shop/events"))
        .and(query_param("fieldSelector", "involvedObject.kind=Pod,involvedObject.name=web-1"))
        .respond_with(list(
            vec![json!({"metadata": {"name": "e"}, "type": "Warning", "reason": "BackOff",
                        "message": "restarting", "involvedObject": {"kind": "Pod", "name": "web-1"}})],
            "",
        ))
        .mount(&server)
        .await;
    let s = session(&server.uri(), false, false).await;
    let d = s.describe_pod("web-1").await.unwrap();
    assert_eq!(d.events[0].reason, "BackOff");
    assert_eq!(d.details[0].image, "web:1");
}

#[tokio::test]
async fn logs_of_a_selector_are_filtered_per_pod() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces/shop/pods"))
        .respond_with(list(vec![pod("web-1"), pod("web-2")], ""))
        .mount(&server)
        .await;
    for (name, body) in [("web-1", "ok\nERROR one\nok\n"), ("web-2", "fine\n")] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/namespaces/shop/pods/{name}/log")))
            .and(query_param("container", "app"))
            .and(query_param("tailLines", "10"))
            .and(query_param("sinceSeconds", "60"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
    }
    let s = session(&server.uri(), false, false).await;
    let mut stream = s
        .logs(LogRequest {
            selector: Some("app=web".into()),
            tail: Some(10),
            since_seconds: Some(60),
            grep: Some("error".into()),
            ignore_case: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(stream.multiple);
    let mut lines = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            LogItem::Line(l) => lines.push(format!("{} {}", l.pod, l.text)),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(lines, ["web-1 ERROR one"]);
}

#[tokio::test]
async fn an_unapproved_program_is_refused_before_it_runs() {
    let text = kubeconfig("http://127.0.0.1:1").replace(
        "token: sekret-token",
        "exec: {command: rigel-test-no-such-program, args: [--token, sekret-arg]}",
    );
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("k.yaml");
    std::fs::write(&file, &text).unwrap();
    let source = rigel_k8s::Source::from_file(&file).unwrap();
    let e = Session::connect(&source, ConnectOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(e, Error::ProgramNotTrusted(_)), "{e}");
    assert!(e.to_string().contains("rigel-test-no-such-program"));
    let shown = format!("{e} {e:?}");
    assert!(!shown.contains("sekret"), "{shown}");
}

/// A token refresh fails inside the client's request path, not while connecting.
#[cfg(unix)]
#[tokio::test]
async fn a_failing_token_refresh_does_not_leak_the_program_output() {
    let dir = tempfile::tempdir().unwrap();
    let mode = dir.path().join("mode");
    let script = dir.path().join("plugin.sh");
    // An expired token, so that the first request asks for a new one.
    std::fs::write(
        &script,
        format!(
            "case \"$(cat '{}' 2>/dev/null)\" in\n\
             fail) echo sekret-output; echo sekret-error >&2; exit 3 ;;\n\
             garbage) echo '{{\"token\": sekret-output' ;;\n\
             *) echo '{{\"apiVersion\":\"client.authentication.k8s.io/v1\",\"kind\":\"ExecCredential\",\"status\":{{\"token\":\"t\",\"expirationTimestamp\":\"2020-01-01T00:00:00Z\"}}}}' ;;\n\
             esac\n",
            mode.display()
        ),
    )
    .unwrap();
    let text = kubeconfig("http://127.0.0.1:1").replace(
        "token: sekret-token",
        &format!(
            "exec: {{apiVersion: client.authentication.k8s.io/v1, command: /bin/sh, \
             args: ['{}'], interactiveMode: Never}}",
            script.display()
        ),
    );
    let source = source(&text, false, false);
    for broken in ["fail", "garbage"] {
        std::fs::write(&mode, "ok").unwrap();
        let s = Session::connect(&source, ConnectOptions::default())
            .await
            .unwrap();
        std::fs::write(&mode, broken).unwrap();
        let e = s.namespaces().await.unwrap_err();
        let shown = format!("{e} {e:?}");
        assert!(matches!(e, Error::Auth(_)), "{broken}: {shown}");
        assert!(!shown.contains("sekret"), "{broken}: {shown}");
    }
}

#[tokio::test]
async fn a_repeated_or_endless_continue_token_stops_the_listing() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/namespaces/shop/pods"))
        .respond_with(list(Vec::new(), "again"))
        .expect(2)
        .mount(&server)
        .await;
    let n = std::sync::atomic::AtomicUsize::new(0);
    Mock::given(method("GET"))
        .and(path("/api/v1/pods"))
        .respond_with(move |_: &wiremock::Request| {
            let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            list(Vec::new(), &format!("t{i}"))
        })
        .expect(100)
        .mount(&server)
        .await;
    let s = session(&server.uri(), false, false).await;
    assert!(s.pods(Scope::Namespace, None).await.unwrap().truncated);
    assert!(s.pods(Scope::All, None).await.unwrap().truncated);
}

#[cfg(unix)]
#[tokio::test]
async fn a_failing_program_does_not_leak_its_output() {
    let text = kubeconfig("http://127.0.0.1:1").replace(
        "token: sekret-token",
        "exec: {apiVersion: client.authentication.k8s.io/v1, command: /bin/sh, \
         args: [-c, 'echo sekret-output; exit 3'], interactiveMode: Never}",
    );
    let source = source(&text, false, false);
    let e = Session::connect(&source, ConnectOptions::default())
        .await
        .unwrap_err();
    let shown = format!("{e} {e:?}");
    assert!(matches!(e, Error::Auth(_)), "{shown}");
    assert!(!shown.contains("sekret"), "{shown}");
}

/// Reads only. `RIGEL_K8S_TEST_KUBECONFIG=~/.kube/config cargo test -p rigel-k8s -- --ignored`
#[tokio::test]
#[ignore = "needs a real cluster"]
async fn reads_a_real_cluster() {
    let path = std::env::var("RIGEL_K8S_TEST_KUBECONFIG").expect("set RIGEL_K8S_TEST_KUBECONFIG");
    let source = rigel_k8s::Source::from_file(path.as_ref()).unwrap();
    let s = Session::connect(&source, ConnectOptions::default())
        .await
        .unwrap();
    s.namespaces().await.unwrap();
    s.pods(Scope::All, None).await.unwrap();
}
