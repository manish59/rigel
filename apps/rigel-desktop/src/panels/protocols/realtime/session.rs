//! The background task behind a realtime tab: connects with the engine
//! crate, forwards log lines and state changes, and executes commands. All
//! I/O runs on the shared tokio runtime, never on the UI thread.

use std::time::Duration;

use rigel_realtime::gqlws::{GqlEvent, GqlWsClient, GqlWsOptions, Subscription};
use rigel_realtime::socketio::{SioEvent, SioOptions, SocketIo};
use rigel_realtime::sse::{SseItem, SseOptions, SseStream};
use rigel_realtime::ws::{Reconnect, WsClient, WsOptions};
use rigel_realtime::{Direction, EntryKind, LogEntry, Payload, handshake};
use rigel_script::VariableScopes;
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::model::{Cmd, Kind, Plan};
use crate::exec::runtime;
use crate::panels::protocols::model::{ConnState, Dir, Ev, Line};

/// Handle to a running session.
pub struct Session {
    tx: UnboundedSender<Cmd>,
}

impl Session {
    /// Queue a command; false when the session already ended.
    pub fn send(&self, cmd: Cmd) -> bool {
        self.tx.send(cmd).is_ok()
    }
}

/// Start a session; events arrive on the returned receiver.
pub fn start(plan: Plan, vars: VariableScopes) -> (Session, UnboundedReceiver<Ev>) {
    let (tx, rx) = unbounded_channel();
    let (ev_tx, ev_rx) = unbounded_channel();
    runtime().spawn(run(plan, vars, rx, ev_tx));
    (Session { tx }, ev_rx)
}

fn emit(ev: &UnboundedSender<Ev>, line: Line) {
    let _ = ev.send(Ev::Line(line));
}

fn state(ev: &UnboundedSender<Ev>, s: ConnState) {
    let _ = ev.send(Ev::State(s));
}

async fn run(
    plan: Plan,
    vars: VariableScopes,
    cmds: UnboundedReceiver<Cmd>,
    ev: UnboundedSender<Ev>,
) {
    state(&ev, ConnState::Connecting);
    let hs = match handshake::resolve(&plan.url, &plan.headers, &plan.auth, &vars).await {
        Ok(h) => h,
        Err(e) => {
            state(&ev, ConnState::Failed(e.to_string()));
            return;
        }
    };
    // The policy's host and address rules before the handshake is sent (RIGEL-AUDIT-095).
    if let Err(e) =
        crate::panels::safety::connect::check_url(plan.kind.name(), &hs.url, !plan.insecure).await
    {
        state(&ev, ConnState::Failed(e));
        return;
    }
    match plan.kind {
        Kind::WebSocket => run_ws(plan, hs, cmds, ev).await,
        Kind::SocketIo => run_sio(plan, hs, cmds, ev).await,
        Kind::Sse => run_sse(plan, hs, cmds, ev).await,
        Kind::GraphQl => run_gql(plan, hs, cmds, ev).await,
    }
}

/// Convert an engine log entry into a UI line.
pub fn line_from_entry(e: &LogEntry) -> Line {
    let dir = match e.dir {
        Direction::Sent => Dir::Sent,
        Direction::Received => Dir::Received,
        Direction::Info => Dir::Info,
    };
    let label = match e.kind {
        EntryKind::Text => "text",
        EntryKind::Binary => "binary",
        EntryKind::Ping => "ping",
        EntryKind::Pong => "pong",
        EntryKind::Close => "close",
        EntryKind::Info => "info",
    };
    let mut line = match &e.payload {
        Payload::Text(t) => Line::new(dir, label, t.clone()),
        Payload::Binary(b) => Line::binary(dir, label, b),
    };
    line.ts_ms = e.ts_ms;
    line
}

async fn run_ws(
    plan: Plan,
    hs: handshake::Handshake,
    mut cmds: UnboundedReceiver<Cmd>,
    ev: UnboundedSender<Ev>,
) {
    let opts = WsOptions {
        headers: hs.headers,
        subprotocols: plan.subprotocols,
        insecure: plan.insecure,
        reconnect: plan.reconnect.then(Reconnect::default),
        ..Default::default()
    };
    let client = match WsClient::connect(&hs.url, opts).await {
        Ok(c) => c,
        Err(e) => {
            state(&ev, ConnState::Failed(e.to_string()));
            return;
        }
    };
    state(&ev, ConnState::Connected);
    let log = client.log();
    let mut next = 0u64;
    let mut tick = tokio::time::interval(Duration::from_millis(40));
    let mut closing = false;
    loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(Cmd::Send { fmt, text }) => {
                    if let Err(e) = client.send_input(fmt, &text).await {
                        emit(&ev, Line::error(e.to_string()));
                    }
                }
                Some(Cmd::Close) | None => {
                    let _ = client.close(1000, "").await;
                    closing = true;
                }
                Some(_) => emit(&ev, Line::error("not supported on a WebSocket")),
            },
            _ = tick.tick() => {
                for e in log.since(next) {
                    next = e.seq + 1;
                    emit(&ev, line_from_entry(&e));
                }
                if client.is_finished() {
                    break;
                }
            }
        }
        if closing {
            break;
        }
    }
    let info = tokio::time::timeout(Duration::from_secs(3), client.join())
        .await
        .ok();
    for e in log.since(next) {
        emit(&ev, line_from_entry(&e));
    }
    let why = info
        .map(|i| format!("{} {}", i.code, i.reason))
        .unwrap_or_default();
    state(&ev, ConnState::Closed(why.trim().to_owned()));
}

fn args_json(args: &[Value]) -> String {
    match args {
        [one] => one.to_string(),
        many => Value::Array(many.to_vec()).to_string(),
    }
}

async fn run_sio(
    plan: Plan,
    hs: handshake::Handshake,
    mut cmds: UnboundedReceiver<Cmd>,
    ev: UnboundedSender<Ev>,
) {
    let c = match SocketIo::connect(
        &hs.url,
        SioOptions {
            namespace: plan.namespace.clone(),
            headers: hs.headers,
            insecure: plan.insecure,
            ..Default::default()
        },
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            state(&ev, ConnState::Failed(e.to_string()));
            return;
        }
    };
    state(&ev, ConnState::Connected);
    emit(
        &ev,
        Line::info(format!("connected, sid {} ns {}", c.sid(), plan.namespace)),
    );
    loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(Cmd::Emit { event, args }) => {
                    let body = args_json(&args);
                    match c.emit(&event, args) {
                        Ok(()) => emit(&ev, Line::new(Dir::Sent, event, body)),
                        Err(e) => emit(&ev, Line::error(e.to_string())),
                    }
                }
                Some(Cmd::Close) | None => {
                    c.disconnect();
                    state(&ev, ConnState::Closed(String::new()));
                    return;
                }
                Some(_) => emit(&ev, Line::error("not supported on Socket.IO")),
            },
            e = c.next_event() => match e {
                Some(SioEvent::Event { name, args, ack_id }) => {
                    let label = if ack_id.is_some() { format!("{name} (ack?)") } else { name };
                    emit(&ev, Line::new(Dir::Received, label, args_json(&args)));
                }
                Some(SioEvent::Disconnected(why)) => {
                    state(&ev, ConnState::Closed(why));
                    return;
                }
                None => {
                    state(&ev, ConnState::Closed(String::new()));
                    return;
                }
            },
        }
    }
}

async fn run_sse(
    plan: Plan,
    hs: handshake::Handshake,
    mut cmds: UnboundedReceiver<Cmd>,
    ev: UnboundedSender<Ev>,
) {
    let mut stream = match SseStream::new(
        &hs.url,
        SseOptions {
            headers: hs.headers,
            insecure: plan.insecure,
            reconnect: plan.reconnect,
            ..Default::default()
        },
    ) {
        Ok(s) => s,
        Err(e) => {
            state(&ev, ConnState::Failed(e.to_string()));
            return;
        }
    };
    state(&ev, ConnState::Connected);
    emit(&ev, Line::info(format!("streaming {}", hs.url)));
    loop {
        tokio::select! {
            cmd = cmds.recv() => {
                if matches!(cmd, Some(Cmd::Close) | None) {
                    state(&ev, ConnState::Closed(String::new()));
                    return;
                }
                emit(&ev, Line::error("SSE is receive-only"));
            }
            r = stream.next() => match r {
                Ok(Some(SseItem::Event(e))) => {
                    let label = match &e.id {
                        Some(id) => format!("{}#{id}", e.event),
                        None => e.event.clone(),
                    };
                    emit(&ev, Line::new(Dir::Received, label, e.data));
                }
                Ok(Some(SseItem::Comment(c))) => emit(&ev, Line::new(Dir::Info, "comment", c)),
                Ok(None) => {
                    state(&ev, ConnState::Closed("stream ended".into()));
                    return;
                }
                Err(e) => {
                    state(&ev, ConnState::Failed(e.to_string()));
                    return;
                }
            },
        }
    }
}

async fn next_gql(sub: &mut Option<Subscription>) -> Option<GqlEvent> {
    match sub {
        Some(s) => s.recv().await,
        None => std::future::pending().await,
    }
}

async fn run_gql(
    plan: Plan,
    hs: handshake::Handshake,
    mut cmds: UnboundedReceiver<Cmd>,
    ev: UnboundedSender<Ev>,
) {
    let client = match GqlWsClient::connect(
        &hs.url,
        GqlWsOptions {
            headers: hs.headers,
            init_payload: plan.init_payload,
            insecure: plan.insecure,
            ..Default::default()
        },
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            state(&ev, ConnState::Failed(e.to_string()));
            return;
        }
    };
    state(&ev, ConnState::Connected);
    emit(&ev, Line::info("connection_ack received"));
    let mut sub: Option<Subscription> = None;
    loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(Cmd::Subscribe { query, variables }) => {
                    let shown = query.clone();
                    match client.subscribe(&query, variables, None) {
                        Ok(s) => {
                            emit(&ev, Line::new(Dir::Sent, format!("subscribe {}", s.id()), shown));
                            sub = Some(s);
                        }
                        Err(e) => emit(&ev, Line::error(e.to_string())),
                    }
                }
                Some(Cmd::Close) | None => {
                    drop(sub);
                    state(&ev, ConnState::Closed(String::new()));
                    return;
                }
                Some(_) => emit(&ev, Line::error("not supported on GraphQL subscriptions")),
            },
            e = next_gql(&mut sub) => match e {
                Some(GqlEvent::Next(v)) => emit(&ev, Line::new(Dir::Received, "next", v.to_string())),
                Some(GqlEvent::Error(v)) => emit(&ev, Line::new(Dir::Error, "error", v.to_string())),
                Some(GqlEvent::Complete) => {
                    emit(&ev, Line::info("operation complete"));
                    sub = None;
                }
                None => {
                    state(&ev, ConnState::Closed("connection ended".into()));
                    return;
                }
            },
        }
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;
    use crate::panels::safety::connect::tests::{DENY_LOCAL_CIDRS, address_rules};

    /// Run one session to its end; the final state.
    async fn outcome(kind: Kind, url: &str) -> ConnState {
        outcome_with(kind, url, false).await
    }

    /// [`outcome`], with the window's insecure option (no certificate checks) set or not.
    async fn outcome_with(kind: Kind, url: &str, insecure: bool) -> ConnState {
        let form = super::super::model::Form {
            kind,
            url: url.into(),
            insecure,
            ..Default::default()
        };
        let plan = form.plan().unwrap();
        let (_tx, rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel();
        let task = run(plan, VariableScopes::default(), rx, ev_tx);
        tokio::time::timeout(Duration::from_secs(30), task)
            .await
            .expect("session ended");
        let mut last = ConnState::Idle;
        while let Ok(e) = ev_rx.try_recv() {
            if let Ev::State(s) = e {
                last = s;
            }
        }
        last
    }

    fn cases(host: &str) -> [(Kind, String); 4] {
        [
            (Kind::WebSocket, format!("ws://{host}:1/socket")),
            (Kind::SocketIo, format!("http://{host}:1")),
            (Kind::Sse, format!("http://{host}:1/events")),
            (Kind::GraphQl, format!("ws://{host}:1/graphql")),
        ]
    }

    /// RIGEL-AUDIT-095: a realtime session asks the policy's host rules before it
    /// connects, and the refusal is the session's error state. Port 1 on this machine:
    /// nothing outside it is dialed.
    #[tokio::test(flavor = "multi_thread")]
    async fn realtime_sessions_follow_the_host_rules() {
        let _ws = address_rules("deny_hosts = [\"127.0.0.1\"]\n");
        for (kind, url) in cases("127.0.0.1") {
            match outcome(kind, &url).await {
                ConnState::Failed(e) => assert!(
                    e.contains("refused by policy") && e.contains("127.0.0.1:1"),
                    "{kind:?}: {e}"
                ),
                s => panic!("{kind:?}: {s:?}"),
            }
        }
    }

    /// RIGEL-AUDIT-098: with the insecure option on, `forbid_insecure_tls` refuses every
    /// kind of session before it connects; with it off the rule does not refuse.
    #[tokio::test(flavor = "multi_thread")]
    async fn insecure_sessions_follow_forbid_insecure_tls() {
        let _ws = address_rules("forbid_insecure_tls = true\n");
        for (kind, url) in [
            (Kind::WebSocket, "wss://127.0.0.1:1/socket"),
            (Kind::SocketIo, "https://127.0.0.1:1"),
            (Kind::Sse, "https://127.0.0.1:1/events"),
            (Kind::GraphQl, "wss://127.0.0.1:1/graphql"),
        ] {
            match outcome_with(kind, url, true).await {
                ConnState::Failed(e) => assert!(
                    e.contains("refused by policy") && e.contains("verify_tls = false"),
                    "{kind:?}: {e}"
                ),
                s => panic!("{kind:?}: {s:?}"),
            }
            if let ConnState::Failed(e) = outcome_with(kind, url, false).await {
                assert!(!e.contains("refused by policy"), "{kind:?} checked: {e}");
            }
        }
    }

    /// RIGEL-AUDIT-095: the address rules judge the address dialed (no `[hosts]` aliases
    /// apply here): `localhost` passes a `deny_cidrs` rule by name but resolves to loopback.
    #[tokio::test(flavor = "multi_thread")]
    async fn realtime_sessions_follow_the_address_rules() {
        let _ws = address_rules(DENY_LOCAL_CIDRS);
        for (kind, url) in cases("localhost") {
            match outcome(kind, &url).await {
                ConnState::Failed(e) => assert!(e.contains("refused by policy"), "{kind:?}: {e}"),
                s => panic!("{kind:?}: {s:?}"),
            }
        }
    }

    /// No policy: nothing is refused, the session dials as before (and fails to connect).
    #[tokio::test(flavor = "multi_thread")]
    async fn realtime_sessions_without_a_policy_are_unchanged() {
        let d = tempfile::tempdir().unwrap();
        crate::panels::safety::connect::TEST_ACTIVE
            .with(|t| *t.borrow_mut() = Some((d.path().to_owned(), true)));
        for (kind, url) in cases("127.0.0.1") {
            if let ConnState::Failed(e) = outcome(kind, &url).await {
                assert!(!e.contains("policy"), "{kind:?}: {e}");
            }
        }
    }
}
