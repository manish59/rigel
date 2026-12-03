//! A small Chrome DevTools Protocol client: JSON messages over one WebSocket.
//!
//! Commands are `{"id", "method", "params"}`; replies carry the same `id` with a `result` or an
//! `error`; everything else with a `method` is an event. The client matches replies to callers
//! and fans events out to subscribers. It speaks to a page target directly (the
//! `webSocketDebuggerUrl` of `/json/list`), so no session ids are needed.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// A connection to one DevTools target.
#[derive(Debug)]
pub struct Cdp {
    out: mpsc::UnboundedSender<Message>,
    pending: Pending,
    events: broadcast::Sender<(String, Value)>,
    next: AtomicU64,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Cdp {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Cdp {
    /// Connect to a `ws://` DevTools URL.
    pub async fn connect(url: &str) -> Result<Self, String> {
        let (ws, _) = tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async(url),
        )
        .await
        .map_err(|_| format!("timed out connecting to the browser at {url}"))?
        .map_err(|e| format!("cannot connect to the browser at {url}: {e}"))?;
        let (mut sink, mut stream) = ws.split();
        let (out, mut rx) = mpsc::unbounded_channel::<Message>();
        let pending: Pending = Arc::default();
        let (events, _) = broadcast::channel(256);

        let writer = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
        });
        let (p, ev) = (pending.clone(), events.clone());
        let reader = tokio::spawn(async move {
            while let Some(Ok(m)) = stream.next().await {
                let Message::Text(t) = m else { continue };
                let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else {
                    continue;
                };
                if let Some(id) = v.get("id").and_then(Value::as_u64) {
                    let tx = p.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                    if let Some(tx) = tx {
                        let reply = match v.get("error") {
                            Some(e) => Err(e
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("browser error")
                                .to_owned()),
                            None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                        };
                        let _ = tx.send(reply);
                    }
                } else if let Some(method) = v.get("method").and_then(Value::as_str) {
                    let _ = ev.send((
                        method.to_owned(),
                        v.get("params").cloned().unwrap_or(Value::Null),
                    ));
                }
            }
            // The socket closed: fail whatever is still waiting.
            let waiting: Vec<_> = p
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
                .collect();
            for (_, tx) in waiting {
                let _ = tx.send(Err("the browser closed the connection".into()));
            }
        });
        Ok(Self {
            out,
            pending,
            events,
            next: AtomicU64::new(1),
            tasks: vec![writer, reader],
        })
    }

    /// Send a command and wait for its reply.
    pub async fn send(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let msg = json!({"id": id, "method": method, "params": params}).to_string();
        if self.out.send(Message::text(msg)).is_err() {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err("the browser closed the connection".into());
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(r)) => r.map_err(|e| format!("{method}: {e}")),
            Ok(Err(_)) => Err("the browser closed the connection".into()),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                Err(format!(
                    "{method}: timed out after {} ms",
                    timeout.as_millis()
                ))
            }
        }
    }

    /// Subscribe to events (subscribe before the command that triggers them).
    pub fn subscribe(&self) -> broadcast::Receiver<(String, Value)> {
        self.events.subscribe()
    }

    /// Wait for the event `name` on `rx`.
    pub async fn wait_event(
        rx: &mut broadcast::Receiver<(String, Value)>,
        name: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        let wait = async {
            loop {
                match rx.recv().await {
                    Ok((n, v)) if n == name => return Ok(v),
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => return Err("the browser closed the connection".to_owned()),
                }
            }
        };
        tokio::time::timeout(timeout, wait)
            .await
            .map_err(|_| format!("timed out waiting for {name}"))?
    }

    /// `Runtime.evaluate` in the page; returns the value (JSON) or the page's exception.
    pub async fn evaluate(&self, expression: &str, timeout: Duration) -> Result<Value, String> {
        let r = self
            .send(
                "Runtime.evaluate",
                json!({"expression": expression, "returnByValue": true, "awaitPromise": true}),
                timeout,
            )
            .await?;
        if let Some(ex) = r.get("exceptionDetails") {
            let msg = ex
                .pointer("/exception/description")
                .or_else(|| ex.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("script error");
            return Err(format!(
                "page script failed: {}",
                msg.lines().next().unwrap_or(msg)
            ));
        }
        Ok(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A scripted fake DevTools server for tests.

    use super::*;
    use tokio::net::TcpListener;

    /// Serve one connection: answer each command with `reply(method, params)`
    /// (`Ok(result)` or `Err(message)`), optionally pushing events after a reply.
    pub async fn serve(
        reply: impl Fn(&str, &Value) -> (Result<Value, String>, Vec<(String, Value)>)
        + Send
        + Sync
        + 'static,
    ) -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/devtools/page/1", listener.local_addr().unwrap());
        let log: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let seen = log.clone();
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            while let Some(Ok(m)) = ws.next().await {
                let Message::Text(t) = m else { continue };
                let v: Value = serde_json::from_str(t.as_str()).unwrap();
                let (id, method) = (v["id"].clone(), v["method"].as_str().unwrap().to_owned());
                seen.lock()
                    .unwrap()
                    .push((method.clone(), v["params"].clone()));
                let (res, events) = reply(&method, &v["params"]);
                let body = match res {
                    Ok(r) => json!({"id": id, "result": r}),
                    Err(e) => json!({"id": id, "error": {"code": -32000, "message": e}}),
                };
                ws.send(Message::text(body.to_string())).await.unwrap();
                for (n, p) in events {
                    ws.send(Message::text(json!({"method": n, "params": p}).to_string()))
                        .await
                        .unwrap();
                }
            }
        });
        (url, log)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn matches_replies_to_ids_and_surfaces_errors() {
        let (url, log) = fake::serve(|m, _| match m {
            "Page.enable" => (Ok(json!({})), vec![]),
            "Bad.method" => (Err("not found".into()), vec![]),
            _ => (Ok(json!({"echo": m})), vec![]),
        })
        .await;
        let c = Cdp::connect(&url).await.unwrap();
        assert_eq!(
            c.send("Page.enable", json!({}), T).await.unwrap(),
            json!({})
        );
        assert_eq!(
            c.send("Foo.bar", json!({"a": 1}), T).await.unwrap()["echo"],
            "Foo.bar"
        );
        let e = c.send("Bad.method", json!({}), T).await.unwrap_err();
        assert!(e.contains("not found"), "{e}");
        let l = log.lock().unwrap();
        assert_eq!(l[1], ("Foo.bar".to_owned(), json!({"a": 1})));
    }

    #[tokio::test]
    async fn delivers_events_after_the_command_that_triggers_them() {
        let (url, _) = fake::serve(|m, _| {
            if m == "Page.navigate" {
                (
                    Ok(json!({"frameId": "f"})),
                    vec![("Page.loadEventFired".into(), json!({"timestamp": 1}))],
                )
            } else {
                (Ok(json!({})), vec![])
            }
        })
        .await;
        let c = Cdp::connect(&url).await.unwrap();
        let mut rx = c.subscribe();
        c.send("Page.navigate", json!({"url": "http://x"}), T)
            .await
            .unwrap();
        let ev = Cdp::wait_event(&mut rx, "Page.loadEventFired", T)
            .await
            .unwrap();
        assert_eq!(ev["timestamp"], 1);
    }

    #[tokio::test]
    async fn evaluate_returns_values_and_page_exceptions() {
        let (url, _) = fake::serve(|_, p| {
            let e = p["expression"].as_str().unwrap_or("");
            if e.contains("boom") {
                (Ok(json!({"exceptionDetails": {"text": "Uncaught", "exception": {"description": "ReferenceError: boom is not defined\n  at <anonymous>"}}})), vec![])
            } else {
                (Ok(json!({"result": {"type": "string", "value": "hi"}})), vec![])
            }
        })
        .await;
        let c = Cdp::connect(&url).await.unwrap();
        assert_eq!(c.evaluate("1+1", T).await.unwrap(), json!("hi"));
        let e = c.evaluate("boom()", T).await.unwrap_err();
        assert_eq!(e, "page script failed: ReferenceError: boom is not defined");
    }

    #[tokio::test]
    async fn a_silent_browser_times_out_and_a_closed_one_fails_waiters() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/x", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
            let _ = ws.next().await; // swallow one command, never answer
            let _ = ws.close(None).await;
        });
        let c = Cdp::connect(&url).await.unwrap();
        let e = c
            .send("Slow.thing", json!({}), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(e.contains("closed the connection"), "{e}");
        let e = c
            .send("Slow.thing", json!({}), Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(e.contains("closed") || e.contains("timed out"), "{e}");
    }
}
