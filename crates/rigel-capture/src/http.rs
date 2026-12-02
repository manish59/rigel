//! HTTP side of the capture server: the webhook catcher (`/hooks/**`) and
//! fake Twilio / AWS SNS / FCM v1 endpoints.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::model::{Payload, Sms, Webhook, run_id_from_segment};
use crate::smtp::ServerHandle;
use crate::store::{CaptureStore, now_ms};

/// How the catcher answers requests on a path.
#[derive(Debug, Clone)]
pub struct WebhookRoute {
    /// Exact path, or a prefix when it ends with `*`.
    pub path: String,
    /// Only this method (any when `None`).
    pub method: Option<String>,
    /// Response status.
    pub status: u16,
    /// Response body.
    pub body: String,
    /// Response `Content-Type`.
    pub content_type: String,
    /// Wait this long before answering.
    pub delay: Duration,
}

impl WebhookRoute {
    /// A route answering `status` with an empty JSON object.
    pub fn new(path: impl Into<String>, status: u16) -> Self {
        Self {
            path: path.into(),
            method: None,
            status,
            body: "{}".into(),
            content_type: "application/json".into(),
            delay: Duration::ZERO,
        }
    }

    fn matches(&self, method: &str, path: &str) -> bool {
        let path_ok = match self.path.strip_suffix('*') {
            Some(prefix) => path.starts_with(prefix),
            None => self.path == path,
        };
        path_ok
            && self
                .method
                .as_ref()
                .is_none_or(|m| m.eq_ignore_ascii_case(method))
    }
}

/// HTTP catcher settings.
#[derive(Debug, Clone)]
pub struct HttpConfig {
    /// Requests with a larger body get `413` and are not stored.
    pub max_body_bytes: usize,
    /// Response rules; the first match wins, otherwise `200 {"ok":true}`.
    pub routes: Vec<WebhookRoute>,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            max_body_bytes: 10 * 1024 * 1024,
            routes: vec![],
        }
    }
}

struct Ctx {
    store: Arc<CaptureStore>,
    cfg: HttpConfig,
}

/// Bind `addr` and serve the webhook catcher and SMS/push fakes into `store`.
pub async fn serve_http(
    addr: SocketAddr,
    store: Arc<CaptureStore>,
    cfg: HttpConfig,
) -> std::io::Result<ServerHandle> {
    let listener = TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;
    let app = Router::new()
        .fallback(handle)
        .with_state(Arc::new(Ctx { store, cfg }));
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(ServerHandle::new(local_addr, task))
}

fn respond(status: u16, content_type: &str, body: impl Into<Body>) -> Response {
    let mut r = Response::new(body.into());
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    if let Ok(v) = HeaderValue::from_str(content_type) {
        r.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    r
}

fn json_response(status: u16, v: &Value) -> Response {
    respond(status, "application/json", v.to_string())
}

async fn handle(State(st): State<Arc<Ctx>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let method = parts.method.as_str().to_owned();
    let path = parts.uri.path().to_owned();
    let query = parts.uri.query().unwrap_or("").to_owned();
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_owned(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let body = match to_bytes(body, st.cfg.max_body_bytes).await {
        Ok(b) => b,
        Err(_) => return json_response(413, &json!({"error": "request body too large"})),
    };
    let header_run = headers
        .iter()
        .find(|(k, _)| k == "x-rigel-run-id")
        .map(|(_, v)| v.clone());

    if path == "/hooks" || path.starts_with("/hooks/") {
        let run_id = header_run.or_else(|| {
            path.strip_prefix("/hooks/")
                .and_then(|r| r.split('/').next())
                .and_then(run_id_from_segment)
        });
        st.store.insert(
            run_id,
            Payload::Webhook(Webhook {
                method: method.clone(),
                path: path.clone(),
                query,
                headers,
                body: body.to_vec(),
            }),
        );
        let route = st.cfg.routes.iter().find(|r| r.matches(&method, &path));
        return match route {
            Some(r) => {
                if !r.delay.is_zero() {
                    tokio::time::sleep(r.delay).await;
                }
                respond(r.status, &r.content_type, r.body.clone())
            }
            None => json_response(200, &json!({"ok": true})),
        };
    }
    if method != "POST" {
        return json_response(404, &json!({"error": "not found", "path": path}));
    }
    let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    match segs.as_slice() {
        ["2010-04-01", "Accounts", sid, last]
            if *last == "Messages.json" || *last == "Messages" =>
        {
            twilio(&st, header_run, sid, &body)
        }
        ["v1", "projects", project, last] if *last == "messages:send" => {
            fcm(&st, header_run, project, &body)
        }
        _ => {
            let form: Vec<(String, String)> =
                url::form_urlencoded::parse(&body).into_owned().collect();
            if form.iter().any(|(k, v)| k == "Action" && v == "Publish") {
                sns(&st, header_run, &form)
            } else {
                json_response(404, &json!({"error": "not found", "path": path}))
            }
        }
    }
}

fn hex32() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn rfc2822_now() -> String {
    mail_parser::DateTime::from_timestamp((now_ms() / 1000) as i64).to_rfc822()
}

fn twilio(st: &Ctx, header_run: Option<String>, sid: &str, body: &[u8]) -> Response {
    let form: Vec<(String, String)> = url::form_urlencoded::parse(body).into_owned().collect();
    let get = |k: &str| {
        form.iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };
    let err = |code: u32, msg: &str| {
        json_response(
            400,
            &json!({
                "code": code,
                "message": msg,
                "more_info": format!("https://www.twilio.com/docs/errors/{code}"),
                "status": 400
            }),
        )
    };
    let Some(to) = get("To") else {
        return err(21201, "No 'To' number is specified");
    };
    let service = get("MessagingServiceSid");
    let from = get("From");
    if from.is_none() && service.is_none() {
        return err(
            21603,
            "A 'From' or 'MessagingServiceSid' parameter is required",
        );
    }
    let Some(text) = get("Body") else {
        return err(
            21602,
            "Message body is required. Please send a Body or MediaUrl.",
        );
    };
    let raw: serde_json::Map<String, Value> = form
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let run_id = header_run.or_else(|| run_id_from_segment(sid));
    st.store.insert(
        run_id,
        Payload::Sms(Sms {
            provider: "twilio".into(),
            to: to.clone(),
            from: from.clone().or_else(|| service.clone()),
            body: text.clone(),
            raw: Value::Object(raw),
        }),
    );
    let msid = format!("SM{}", hex32());
    let now = rfc2822_now();
    json_response(
        201,
        &json!({
            "account_sid": sid,
            "api_version": "2010-04-01",
            "body": text,
            "date_created": now,
            "date_sent": null,
            "date_updated": now,
            "direction": "outbound-api",
            "error_code": null,
            "error_message": null,
            "from": from,
            "messaging_service_sid": service,
            "num_media": "0",
            "num_segments": "1",
            "price": null,
            "price_unit": null,
            "sid": msid,
            "status": "queued",
            "subresource_uris": {
                "media": format!("/2010-04-01/Accounts/{sid}/Messages/{msid}/Media.json")
            },
            "to": to,
            "uri": format!("/2010-04-01/Accounts/{sid}/Messages/{msid}.json")
        }),
    )
}

fn sns(st: &Ctx, header_run: Option<String>, form: &[(String, String)]) -> Response {
    let get = |k: &str| {
        form.iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };
    let xml = |status: u16, body: String| respond(status, "text/xml", body);
    let Some(to) = get("PhoneNumber")
        .or_else(|| get("TopicArn"))
        .or_else(|| get("TargetArn"))
    else {
        return xml(
            400,
            format!(
                "<ErrorResponse xmlns=\"http://sns.amazonaws.com/doc/2010-03-31/\"><Error><Type>Sender</Type><Code>InvalidParameter</Code><Message>Invalid parameter: PhoneNumber, TopicArn or TargetArn is required</Message></Error><RequestId>{}</RequestId></ErrorResponse>",
                uuid::Uuid::new_v4()
            ),
        );
    };
    let Some(message) = get("Message") else {
        return xml(
            400,
            format!(
                "<ErrorResponse xmlns=\"http://sns.amazonaws.com/doc/2010-03-31/\"><Error><Type>Sender</Type><Code>InvalidParameter</Code><Message>Invalid parameter: Empty message</Message></Error><RequestId>{}</RequestId></ErrorResponse>",
                uuid::Uuid::new_v4()
            ),
        );
    };
    let raw: serde_json::Map<String, Value> = form
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    st.store.insert(
        header_run,
        Payload::Sms(Sms {
            provider: "sns".into(),
            to,
            from: get("Subject"),
            body: message,
            raw: Value::Object(raw),
        }),
    );
    xml(
        200,
        format!(
            "<PublishResponse xmlns=\"http://sns.amazonaws.com/doc/2010-03-31/\"><PublishResult><MessageId>{}</MessageId></PublishResult><ResponseMetadata><RequestId>{}</RequestId></ResponseMetadata></PublishResponse>",
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4()
        ),
    )
}

fn fcm(st: &Ctx, header_run: Option<String>, project: &str, body: &[u8]) -> Response {
    let invalid = |msg: &str| {
        json_response(
            400,
            &json!({"error": {"code": 400, "message": msg, "status": "INVALID_ARGUMENT"}}),
        )
    };
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return invalid("Invalid JSON payload received.");
    };
    let Some(msg) = v.get("message").filter(|m| m.is_object()) else {
        return invalid("Invalid JSON payload received. Unknown name \"message\": missing.");
    };
    let text = |k: &str| msg.get(k).and_then(Value::as_str).map(str::to_owned);
    let Some(to) = text("token")
        .or_else(|| text("topic"))
        .or_else(|| text("condition"))
    else {
        return invalid("Invalid value: one of token, topic or condition is required.");
    };
    let notification = msg.get("notification");
    let title = notification
        .and_then(|n| n.get("title"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let body_text = notification
        .and_then(|n| n.get("body"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| msg.get("data").map(Value::to_string))
        .unwrap_or_default();
    let run_id = header_run.or_else(|| run_id_from_segment(project));
    st.store.insert(
        run_id,
        Payload::Sms(Sms {
            provider: "fcm".into(),
            to,
            from: title,
            body: body_text,
            raw: v.clone(),
        }),
    );
    json_response(
        200,
        &json!({"name": format!("projects/{project}/messages/{}", hex32())}),
    )
}
