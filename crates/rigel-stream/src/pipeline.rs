//! Consume pipeline: optional Schema Registry decoding, filtering, a match
//! limit, and rendering each message as one JSON object (for JSON lines).

use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use tokio::runtime::Handle;

use crate::filter::MessageFilter;
use crate::registry::{SchemaRegistry, looks_like_wire_format};
use crate::{Flow, MessageHandler, StreamMessage};

/// Decodes, filters and renders messages; hands matches to `sink`.
pub struct Pipeline {
    /// Registry used to decode wire-format values (plain rendering when `None`).
    pub registry: Option<Arc<SchemaRegistry>>,
    /// Filter applied to every message.
    pub filter: MessageFilter,
    /// Stop after this many matches.
    pub limit: Option<u64>,
    /// Receives each matching message as JSON.
    /// Returns [`Flow::Stop`] when the consumer of the output has gone away (e.g. a closed pipe).
    pub sink: Box<dyn FnMut(Value) -> Flow + Send>,
}

impl Pipeline {
    /// Converts into a [`MessageHandler`] to pass to `StreamClient::consume`.
    /// Must be called inside a Tokio runtime (registry fetches run on it).
    pub fn into_handler(mut self) -> MessageHandler {
        let handle = Handle::current();
        let mut matched = 0u64;
        Box::new(move |msg| {
            let (value_json, encoding, schema_id, decode_error) = self.decode_value(&handle, &msg);
            if !self.filter.matches(&msg, value_json.as_ref()) {
                return Flow::Continue;
            }
            let rendered = render(&msg, value_json, encoding, schema_id, decode_error);
            let sink_flow = (self.sink)(rendered);
            matched += 1;
            if sink_flow == Flow::Stop || self.limit.is_some_and(|l| matched >= l) {
                Flow::Stop
            } else {
                Flow::Continue
            }
        })
    }

    fn decode_value(
        &self,
        handle: &Handle,
        msg: &StreamMessage,
    ) -> (Option<Value>, &'static str, Option<i32>, Option<String>) {
        let Some(bytes) = msg.value.as_deref() else {
            return (Some(Value::Null), "null", None, None);
        };
        if let Some(reg) = &self.registry
            && looks_like_wire_format(bytes)
        {
            match handle.block_on(reg.decode(bytes)) {
                Ok(d) => return (Some(d.json), d.format, Some(d.schema_id), None),
                Err(e) => return plain(bytes, Some(format!("{e:#}"))),
            }
        }
        plain(bytes, None)
    }
}

fn plain(
    bytes: &[u8],
    err: Option<String>,
) -> (Option<Value>, &'static str, Option<i32>, Option<String>) {
    if let Ok(v) = serde_json::from_slice::<Value>(bytes) {
        return (Some(v), "json", None, err);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => (Some(Value::String(s.to_string())), "text", None, err),
        Err(_) => (
            Some(Value::String(STANDARD.encode(bytes))),
            "base64",
            None,
            err,
        ),
    }
}

/// Renders one message as the JSON-lines record.
pub fn render(
    msg: &StreamMessage,
    value: Option<Value>,
    encoding: &str,
    schema_id: Option<i32>,
    decode_error: Option<String>,
) -> Value {
    let mut o = Map::new();
    o.insert("topic".into(), json!(msg.destination));
    o.insert("partition".into(), json!(msg.partition));
    o.insert("offset".into(), json!(msg.offset));
    o.insert("timestamp".into(), json!(msg.timestamp_ms));
    match &msg.key {
        None => o.insert("key".into(), Value::Null),
        Some(k) => match std::str::from_utf8(k) {
            Ok(s) => o.insert("key".into(), json!(s)),
            Err(_) => {
                o.insert("key_encoding".into(), json!("base64"));
                o.insert("key".into(), json!(STANDARD.encode(k)))
            }
        },
    };
    let headers: Vec<Value> = msg
        .headers
        .iter()
        .map(|(n, v)| match std::str::from_utf8(v) {
            Ok(s) => json!({"name": n, "value": s}),
            Err(_) => json!({"name": n, "value": STANDARD.encode(v), "encoding": "base64"}),
        })
        .collect();
    o.insert("headers".into(), Value::Array(headers));
    o.insert("value".into(), value.unwrap_or(Value::Null));
    o.insert("value_encoding".into(), json!(encoding));
    if let Some(id) = schema_id {
        o.insert("schema_id".into(), json!(id));
    }
    if let Some(e) = decode_error {
        o.insert("decode_error".into(), json!(e));
    }
    Value::Object(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(value: Option<&[u8]>) -> StreamMessage {
        StreamMessage {
            destination: "t".into(),
            partition: 2,
            offset: 9,
            timestamp_ms: Some(5),
            key: Some(b"k".to_vec()),
            value: value.map(<[u8]>::to_vec),
            headers: vec![("h".into(), b"v".to_vec()), ("bin".into(), vec![0xff])],
        }
    }

    #[test]
    fn renders_json_text_binary_and_tombstone() {
        let p = Pipeline {
            registry: None,
            filter: MessageFilter::default(),
            limit: None,
            sink: Box::new(|_| Flow::Continue),
        };
        let h = Handle::try_current();
        assert!(h.is_err());
        let (v, enc, ..) = plain(br#"{"a":1}"#, None);
        assert_eq!((v.unwrap()["a"].clone(), enc), (json!(1), "json"));
        let (v, enc, ..) = plain(b"hello", None);
        assert_eq!((v.unwrap(), enc), (json!("hello"), "text"));
        let (v, enc, ..) = plain(&[0xff, 0xfe], None);
        assert_eq!((v.unwrap(), enc), (json!("//4="), "base64"));
        drop(p);

        let r = render(&m(Some(b"x")), Some(json!("x")), "text", None, None);
        assert_eq!(r["partition"], 2);
        assert_eq!(r["key"], "k");
        assert_eq!(r["headers"][0]["value"], "v");
        assert_eq!(r["headers"][1]["encoding"], "base64");
        assert_eq!(r["value_encoding"], "text");
    }

    #[tokio::test]
    async fn sink_can_stop_the_run() {
        let p = Pipeline {
            registry: None,
            filter: MessageFilter::default(),
            limit: None,
            sink: Box::new(|_| Flow::Stop),
        };
        let mut handler = p.into_handler();
        let f = tokio::task::spawn_blocking(move || handler(m(Some(b"x"))))
            .await
            .unwrap();
        assert_eq!(f, Flow::Stop);
    }

    #[tokio::test]
    async fn handler_filters_and_stops_at_limit() {
        use std::sync::Mutex;
        let out = Arc::new(Mutex::new(Vec::new()));
        let sink_out = out.clone();
        let p = Pipeline {
            registry: None,
            filter: MessageFilter {
                contains: Some("keep".into()),
                ..Default::default()
            },
            limit: Some(2),
            sink: Box::new(move |v| {
                sink_out.lock().unwrap().push(v);
                Flow::Continue
            }),
        };
        let mut handler = p.into_handler();
        let flows = tokio::task::spawn_blocking(move || {
            vec![
                handler(m(Some(b"drop"))),
                handler(m(Some(b"keep 1"))),
                handler(m(Some(b"keep 2"))),
            ]
        })
        .await
        .unwrap();
        assert_eq!(flows, [Flow::Continue, Flow::Continue, Flow::Stop]);
        assert_eq!(out.lock().unwrap().len(), 2);
    }
}
