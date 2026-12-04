//! WebSocket, Server-Sent Events, Socket.IO and GraphQL subscriptions through
//! the real `rigel ws` / `rigel sse` commands against local fixture servers.

mod common;

use std::process::Output;

use common::rigel;
use rigel_testkit::ws;
use serde_json::Value;

fn lines(o: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn received(o: &Output) -> Vec<String> {
    lines(o)
        .into_iter()
        .filter(|v| v["dir"] == "received" && (v["kind"] == "text" || v["kind"] == "binary"))
        .map(|v| v["data"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn websocket_sends_text_json_hex_and_base64_frames_and_gets_them_echoed() {
    let srv = ws::ws_echo();
    let o = rigel(&[
        "ws",
        &srv.ws_url(),
        "--json",
        "-n",
        "5",
        // Safety net: under heavy load a lost frame must fail the test, not hang it.
        "--duration",
        "20",
        "--send",
        "plain text",
        "--send-json",
        "{\"a\": [1, 2]}",
        "--send-hex",
        "00ff10",
        "--send-base64",
        "AQID",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    // welcome + 4 echoes (binary ones are logged as hex).
    let got = received(&o);
    assert_eq!(got[0], r#"{"type":"welcome"}"#, "{got:?}");
    assert_eq!(got[1], "plain text");
    assert_eq!(got[2], "{\"a\": [1, 2]}");
    assert_eq!(got[3], "00ff10");
    assert_eq!(got[4], "010203");
    // What the server actually received.
    let rx = srv.received();
    assert_eq!(
        rx,
        [
            "text:plain text",
            "text:{\"a\": [1, 2]}",
            "bin:00ff10",
            "bin:010203"
        ]
    );
}

#[test]
fn websocket_handshake_carries_headers_bearer_basic_and_subprotocols() {
    let srv = ws::ws_echo();
    let o = rigel(&[
        "ws",
        &srv.ws_url(),
        "-n",
        "1",
        "-H",
        "X-Trace: abc",
        "--bearer",
        "tok-1",
        "--protocol",
        "chat.v2",
        "--protocol",
        "chat.v1",
        "--json",
        "--duration",
        "4",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    let hs = srv.handshakes();
    assert_eq!(hs[0].header("x-trace"), Some("abc"));
    assert_eq!(hs[0].header("authorization"), Some("Bearer tok-1"));
    assert!(
        hs[0]
            .header("sec-websocket-protocol")
            .unwrap()
            .contains("chat.v2")
    );

    let srv2 = ws::ws_echo();
    let o = rigel(&[
        "ws",
        &srv2.ws_url(),
        "-n",
        "1",
        "--basic",
        "ada:lovelace",
        "--var",
        "unused=1",
        "--json",
        "--duration",
        "4",
    ]);
    assert!(o.status.success());
    assert!(
        srv2.handshakes()[0]
            .header("authorization")
            .unwrap()
            .starts_with("Basic ")
    );
}

#[test]
fn websocket_variables_in_the_url_and_headers_are_resolved() {
    let srv = ws::ws_echo();
    let url = format!(
        "ws://{}/room/{{{{room}}}}?token={{{{tok}}}}",
        srv.ws_url().trim_start_matches("ws://")
    );
    let o = rigel(&[
        "ws",
        &url,
        "--var",
        "room=lobby",
        "--var",
        "tok=s3",
        "-H",
        "X-User: {{room}}",
        "-n",
        "1",
        "--json",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    let hs = srv.handshakes();
    assert_eq!(hs[0].target, "/room/lobby?token=s3");
    assert_eq!(hs[0].header("x-user"), Some("lobby"));
}

#[test]
fn websocket_server_close_code_is_reported() {
    let srv = ws::ws_echo();
    let o = rigel(&[
        "ws",
        &srv.ws_url(),
        "--send",
        "!close",
        "--duration",
        "5",
        "--json",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    let all = lines(&o);
    assert!(
        all.iter()
            .any(|v| v["kind"] == "close" && v["data"].as_str().unwrap_or("").contains("4001")),
        "{all:?}"
    );
}

#[test]
fn websocket_connect_failure_exits_non_zero_with_a_message() {
    let o = rigel(&["ws", "ws://127.0.0.1:1", "--duration", "2"]);
    assert!(!o.status.success());
    assert!(!err(&o).is_empty());
}

#[test]
fn sse_streams_events_with_ids_names_and_multi_line_data() {
    let srv = ws::sse();
    let o = rigel(&[
        "sse",
        &format!("{}/?count=3&every_ms=10", srv.http_url()),
        "-n",
        "3",
        "--json",
        "--duration",
        "20",
        "-H",
        "X-Token: t1",
        "--bearer",
        "b1",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    let ev: Vec<Value> = lines(&o);
    assert_eq!(ev.len(), 3, "{ev:?}");
    assert_eq!(ev[0]["event"], "update");
    assert_eq!(ev[0]["id"], "1");
    assert_eq!(ev[0]["data"], "{\"n\":1}");
    assert_eq!(
        ev[1]["data"], "line one\n{\"n\":2}",
        "multi-line data is joined with newlines"
    );
    let hs = &srv.handshakes()[0];
    assert_eq!(hs.header("accept"), Some("text/event-stream"));
    assert_eq!(hs.header("x-token"), Some("t1"));
    assert_eq!(hs.header("authorization"), Some("Bearer b1"));
}

#[test]
fn sse_reconnects_with_last_event_id_unless_disabled() {
    let srv = ws::sse();
    let url = format!("{}/?count=4&every_ms=10&drop=2", srv.http_url());
    let o = rigel(&["sse", &url, "-n", "4", "--json", "--duration", "10"]);
    assert!(o.status.success(), "{}", err(&o));
    let ids: Vec<String> = lines(&o)
        .iter()
        .map(|v| v["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        ids,
        ["1", "2", "3", "4"],
        "the stream resumes where it was cut"
    );
    let hs = srv.handshakes();
    assert_eq!(hs.len(), 2, "one reconnect");
    assert_eq!(hs[1].header("last-event-id"), Some("2"));

    let srv = ws::sse();
    let url = format!("{}/?count=4&every_ms=10&drop=2", srv.http_url());
    let o = rigel(&[
        "sse",
        &url,
        "-n",
        "4",
        "--json",
        "--no-reconnect",
        "--duration",
        "5",
    ]);
    assert_eq!(
        lines(&o).len(),
        2,
        "without reconnect only the first two events arrive"
    );
    assert_eq!(srv.handshakes().len(), 1);
}

#[test]
fn sse_initial_last_event_id_is_sent() {
    let srv = ws::sse();
    let o = rigel(&[
        "sse",
        &format!("{}/?count=3&every_ms=10", srv.http_url()),
        "--last-event-id",
        "1",
        "-n",
        "2",
        "--json",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(srv.handshakes()[0].header("last-event-id"), Some("1"));
    let ids: Vec<String> = lines(&o)
        .iter()
        .map(|v| v["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, ["2", "3"]);
}

#[test]
fn sse_rejects_a_wrong_status_and_a_wrong_content_type() {
    let srv = ws::sse();
    let o = rigel(&[
        "sse",
        &format!("{}/?status=500", srv.http_url()),
        "--no-reconnect",
        "--duration",
        "3",
    ]);
    assert!(!o.status.success(), "a 500 is not an event stream");
    let o = rigel(&[
        "sse",
        &format!("{}/?ct=text/plain", srv.http_url()),
        "--no-reconnect",
        "--duration",
        "3",
    ]);
    assert!(
        !o.status.success(),
        "the content type must be text/event-stream"
    );
}

#[test]
fn socketio_events_namespaces_and_server_welcome() {
    let srv = ws::socketio();
    let o = rigel(&[
        "ws",
        &srv.http_url(),
        "--socketio",
        "--namespace",
        "/chat",
        "--emit",
        "hello={\"who\": \"ada\"}",
        "--emit",
        "multi=[1, \"two\"]",
        "--emit",
        "bare",
        "-n",
        "4",
        "--json",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    let ev = lines(&o);
    assert_eq!(ev[0]["event"], "welcome", "{ev:?}");
    assert_eq!(ev[1]["event"], "hello");
    assert_eq!(ev[1]["args"][0]["who"], "ada");
    assert_eq!(ev[2]["event"], "multi");
    assert_eq!(ev[2]["args"], serde_json::json!([1, "two"]));
    assert_eq!(ev[3]["event"], "bare");
    let rx = srv.received();
    assert!(
        rx.iter().any(|f| f.starts_with("40/chat")),
        "namespace connect packet: {rx:?}"
    );
    assert!(
        rx.iter().any(|f| f.starts_with("42/chat,[\"hello\"")),
        "{rx:?}"
    );
}

#[test]
fn socketio_default_namespace_works() {
    let srv = ws::socketio();
    let o = rigel(&[
        "ws",
        &srv.http_url(),
        "--socketio",
        "--emit",
        "ping={\"n\": 1}",
        "-n",
        "2",
        "--json",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(lines(&o)[1]["event"], "ping");
}

#[test]
fn graphql_subscription_streams_results_then_completes() {
    let srv = ws::graphql_ws();
    let o = rigel(&[
        "ws",
        &srv.ws_url(),
        "--subscribe",
        "subscription { tick }",
        "--variables",
        "{\"count\": 3}",
        "--bearer",
        "gq",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    for i in 1..=3 {
        assert!(out.contains(&format!("\"tick\":{i}")), "{out}");
    }
    let rx = srv.received();
    assert!(rx[0].contains("connection_init"));
    assert!(
        rx[1].contains("subscribe")
            && rx[1].contains("subscription { tick }")
            && rx[1].contains("\"count\":3"),
        "{rx:?}"
    );
    assert_eq!(
        srv.handshakes()[0].header("sec-websocket-protocol"),
        Some("graphql-transport-ws")
    );
}

#[test]
fn graphql_subscription_errors_fail_the_command() {
    let srv = ws::graphql_ws();
    let o = rigel(&["ws", &srv.ws_url(), "--subscribe", "subscription { fail }"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("boom"), "{}", err(&o));
}

#[test]
fn websocket_connection_files_run_saved_messages() {
    let srv = ws::ws_echo();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("chat.ws.toml");
    std::fs::write(
        &file,
        format!(
            "name = \"chat\"\nkind = \"websocket\"\nurl = \"{}\"\nsubprotocols = [\"saved.v1\"]\n\n[[messages]]\nname = \"hello\"\nformat = \"text\"\nbody = \"from the saved file\"\n",
            srv.ws_url()
        ),
    )
    .unwrap();
    let o = rigel(&["ws", "--file", file.to_str().unwrap(), "-n", "2", "--json"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        srv.received()
            .contains(&"text:from the saved file".to_string())
    );
    assert!(
        srv.handshakes()[0]
            .header("sec-websocket-protocol")
            .unwrap()
            .contains("saved.v1")
    );
}
