//! The script-facing side: `pm.mail`, `pm.webhook` and `pm.sms` calls served
//! from a [`CaptureStore`], and `pm.oauth` calls served by the fake identity provider.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use rigel_script::CaptureService;
use serde_json::{Map, Value, json};
use tokio::runtime::Handle;

use crate::model::{Channel, Item, Mailbox, Payload};
use crate::oidc::Idp;
use crate::store::{CaptureStore, Filter};

/// Default `waitFor` timeout when the script gives none.
const DEFAULT_WAIT: Duration = Duration::from_secs(10);
/// Headroom left so a timed-out wait fails inside the script, not as a script timeout.
const HEADROOM: Duration = Duration::from_millis(50);

/// Serves script calls for one run.
#[derive(Debug)]
pub struct CaptureHandler {
    store: Arc<CaptureStore>,
    run_id: Option<String>,
    handle: Handle,
    oidc: Option<Arc<Idp>>,
}

impl CaptureHandler {
    /// `run_id` is what `runOnly: true` filters by. Must be created inside a tokio runtime.
    pub fn new(store: Arc<CaptureStore>, run_id: Option<String>) -> Self {
        Self {
            store,
            run_id,
            handle: Handle::current(),
            oidc: None,
        }
    }

    /// Serve `pm.oauth` from `idp` as well.
    pub fn with_oidc(mut self, idp: Option<Arc<Idp>>) -> Self {
        self.oidc = idp;
        self
    }
}

fn addr(m: &Mailbox) -> String {
    m.address.clone()
}

fn headers_obj(h: &[(String, String)]) -> Value {
    let mut o = Map::new();
    for (k, v) in h {
        o.insert(k.to_ascii_lowercase(), Value::String(v.clone()));
    }
    Value::Object(o)
}

/// The JSON a script sees for an item.
pub fn item_json(item: &Item) -> Value {
    let base = |mut v: Value| {
        if let Value::Object(o) = &mut v {
            o.insert("id".into(), json!(item.id));
            o.insert("runId".into(), json!(item.run_id));
            o.insert("receivedAt".into(), json!(item.received_ms));
        }
        v
    };
    match &item.payload {
        Payload::Mail(m) => base(json!({
            "subject": m.subject,
            "from": m.from.first().map(addr),
            "fromName": m.from.first().and_then(|f| f.name.clone()),
            "to": m.to.iter().map(addr).collect::<Vec<_>>(),
            "cc": m.cc.iter().map(addr).collect::<Vec<_>>(),
            "bcc": m.bcc.iter().map(addr).collect::<Vec<_>>(),
            "envelopeFrom": m.envelope_from,
            "envelopeTo": m.envelope_to,
            "date": m.date,
            "text": m.text,
            "html": m.html,
            "headers": headers_obj(&m.headers),
            "links": m.links,
            "attachments": m.attachments.iter().map(|a| json!({
                "filename": a.filename,
                "contentType": a.content_type,
                "size": a.size,
                "content": base64::engine::general_purpose::STANDARD.encode(&a.data),
            })).collect::<Vec<_>>(),
        })),
        Payload::Webhook(w) => {
            let text = String::from_utf8_lossy(&w.body).into_owned();
            let parsed = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
            base(json!({
                "method": w.method,
                "path": w.path,
                "query": w.query,
                "headers": headers_obj(&w.headers),
                "body": text,
                "json": parsed,
            }))
        }
        Payload::Sms(s) => base(json!({
            "provider": s.provider,
            "to": s.to,
            "from": s.from,
            "body": s.body,
            "text": s.body,
            "raw": s.raw,
        })),
    }
}

impl CaptureService for CaptureHandler {
    fn call(&self, arg: Value, timeout: Duration) -> Result<Value, String> {
        if arg.get("channel").and_then(Value::as_str) == Some("oauth") {
            return match &self.oidc {
                Some(idp) => idp.call(&arg),
                None => Err(
                    "pm.oauth is not enabled (turn on OAuth/OIDC in Test services, \
                             or run with --capture --oidc)"
                        .into(),
                ),
            };
        }
        let channel = arg
            .get("channel")
            .and_then(Value::as_str)
            .and_then(Channel::parse)
            .ok_or("unknown capture channel")?;
        let empty = json!({});
        let filter = Filter::from_json(
            channel,
            arg.get("filter").unwrap_or(&empty),
            self.run_id.as_deref(),
        )?;
        match arg.get("op").and_then(Value::as_str) {
            Some("wait") => {
                let requested = arg
                    .get("options")
                    .and_then(|o| o.get("timeout"))
                    .and_then(Value::as_u64)
                    .map_or(DEFAULT_WAIT, Duration::from_millis);
                let wait = requested.min(timeout.saturating_sub(HEADROOM));
                match self.handle.block_on(self.store.wait_for(&filter, wait)) {
                    Some(item) => Ok(item_json(&item)),
                    None => Err(format!(
                        "timed out after {} ms waiting for {} matching {}",
                        wait.as_millis(),
                        match channel {
                            Channel::Mail => "mail",
                            Channel::Webhook => "a webhook request",
                            Channel::Sms => "an SMS/push message",
                        },
                        arg.get("filter").unwrap_or(&empty)
                    )),
                }
            }
            Some("list") => Ok(Value::Array(
                self.store
                    .list(&filter)
                    .iter()
                    .map(|i| item_json(i))
                    .collect(),
            )),
            Some("clear") => Ok(json!(self.store.clear(&filter))),
            other => Err(format!("unknown capture operation {other:?}")),
        }
    }
}
