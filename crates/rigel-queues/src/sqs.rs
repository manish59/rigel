//! Amazon SQS over the JSON protocol (`X-Amz-Target: AmazonSQS.*`), signed with SigV4.
//! Works against LocalStack or any compatible endpoint via [`SqsClient::endpoint`].

use std::time::{Duration, SystemTime};

use anyhow::{Result, bail};
use bytes::Bytes;
use rigel_script::Header;
use serde_json::{Map, Value, json};

use crate::aws::{AwsCredentials, Signer, send_signed};
use crate::wait::{BatchReceive, BoxFuture, Browsed, MAX_BROWSE, Message};

/// Visibility timeout (seconds) for messages read by [`SqsClient::receive_n`]: if the
/// release fails, they come back on their own after this, not after the queue's default
/// (which can be 12 hours).
pub const BROWSE_HOLD_SECS: u32 = 30;

/// An SQS client.
#[derive(Clone, Debug)]
pub struct SqsClient {
    signer: Signer,
    endpoint: String,
    http: reqwest::Client,
    clock: fn() -> SystemTime,
}

/// Options for [`SqsClient::send`].
#[derive(Debug, Clone, Default)]
pub struct SqsSend {
    /// Message body.
    pub body: String,
    /// Delivery delay in seconds.
    pub delay_seconds: Option<u32>,
    /// FIFO message group id.
    pub group_id: Option<String>,
    /// FIFO deduplication id.
    pub dedup_id: Option<String>,
    /// String message attributes.
    pub attributes: Vec<(String, String)>,
}

impl SqsClient {
    /// A client for `region`; the endpoint defaults to `https://sqs.<region>.amazonaws.com/`.
    pub fn new(creds: AwsCredentials, region: &str) -> Result<Self> {
        Ok(Self {
            signer: Signer {
                creds,
                region: region.to_owned(),
                service: "sqs",
            },
            endpoint: format!("https://sqs.{region}.amazonaws.com/"),
            http: crate::http()?,
            clock: SystemTime::now,
        })
    }

    /// Override the endpoint (LocalStack, ElasticMQ).
    pub fn endpoint(mut self, url: impl Into<String>) -> Self {
        self.endpoint = url.into();
        self
    }

    /// The URL every call goes to, for host checks before the first call.
    pub fn endpoint_url(&self) -> &str {
        &self.endpoint
    }

    /// Replace the clock (tests).
    pub fn clock(mut self, clock: fn() -> SystemTime) -> Self {
        self.clock = clock;
        self
    }

    async fn call(&self, action: &str, body: Value) -> Result<Value> {
        let payload = Bytes::from(serde_json::to_vec(&body)?);
        let headers = vec![
            Header {
                key: "Content-Type".into(),
                value: "application/x-amz-json-1.0".into(),
            },
            Header {
                key: "X-Amz-Target".into(),
                value: format!("AmazonSQS.{action}"),
            },
        ];
        let (status, resp) = send_signed(
            &self.http,
            &self.signer,
            &self.endpoint,
            headers,
            payload,
            (self.clock)(),
        )
        .await?;
        let v: Value = if resp.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&resp).unwrap_or(Value::Null)
        };
        if !(200..300).contains(&status) {
            let kind = v["__type"].as_str().unwrap_or("Error");
            let msg = v["message"]
                .as_str()
                .or_else(|| v["Message"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| crate::excerpt(&resp));
            bail!("SQS {action} failed ({status}): {kind}: {msg}");
        }
        Ok(v)
    }

    /// SendMessage; returns the message id.
    pub async fn send(&self, queue_url: &str, m: &SqsSend) -> Result<String> {
        self.send_with(queue_url, m, Map::new(), None).await
    }

    /// [`SqsClient::send`] with already-typed message attributes and an X-Ray trace header.
    pub(crate) async fn send_with(
        &self,
        queue_url: &str,
        m: &SqsSend,
        mut attributes: Map<String, Value>,
        trace_header: Option<&str>,
    ) -> Result<String> {
        let mut b = json!({"QueueUrl": queue_url, "MessageBody": m.body});
        if let Some(d) = m.delay_seconds {
            b["DelaySeconds"] = d.into();
        }
        if let Some(g) = &m.group_id {
            b["MessageGroupId"] = g.clone().into();
        }
        if let Some(d) = &m.dedup_id {
            b["MessageDeduplicationId"] = d.clone().into();
        }
        for (k, v) in &m.attributes {
            attributes.insert(k.clone(), json!({"DataType": "String", "StringValue": v}));
        }
        if !attributes.is_empty() {
            b["MessageAttributes"] = Value::Object(attributes);
        }
        if let Some(t) = trace_header {
            b["MessageSystemAttributes"] =
                json!({"AWSTraceHeader": {"DataType": "String", "StringValue": t}});
        }
        let r = self.call("SendMessage", b).await?;
        Ok(r["MessageId"].as_str().unwrap_or_default().to_owned())
    }

    /// ReceiveMessage with long polling (`wait` is rounded down to whole seconds, max 20).
    /// Messages stay invisible until deleted or `visibility` expires.
    pub async fn receive(
        &self,
        queue_url: &str,
        max: u32,
        wait: Duration,
        visibility: Option<u32>,
    ) -> Result<Vec<Message>> {
        let mut b = json!({
            "QueueUrl": queue_url,
            "MaxNumberOfMessages": max.clamp(1, 10),
            "WaitTimeSeconds": wait.as_secs().min(20),
            "MessageAttributeNames": ["All"],
            "MessageSystemAttributeNames": ["All"],
        });
        if let Some(v) = visibility {
            b["VisibilityTimeout"] = v.into();
        }
        let r = self.call("ReceiveMessage", b).await?;
        let mut out = Vec::new();
        for m in r["Messages"].as_array().into_iter().flatten() {
            let mut msg = Message::new(
                queue_url,
                Bytes::from(m["Body"].as_str().unwrap_or_default().to_owned()),
            );
            msg.id = m["MessageId"].as_str().map(str::to_owned);
            msg.ack = m["ReceiptHandle"].as_str().map(str::to_owned);
            if let Some(attrs) = m["Attributes"].as_object() {
                for (k, v) in attrs {
                    if let Some(v) = v.as_str() {
                        msg.headers.push((k.clone(), v.to_owned()));
                    }
                }
            }
            msg.key = m["Attributes"]["MessageGroupId"]
                .as_str()
                .map(str::to_owned);
            if let Some(attrs) = m["MessageAttributes"].as_object() {
                for (k, v) in attrs {
                    msg.typed_attributes.push((k.clone(), v.clone()));
                    if let Some(s) = v["StringValue"].as_str() {
                        msg.headers.push((k.clone(), s.to_owned()));
                    }
                }
            }
            out.push(msg);
        }
        Ok(out)
    }

    /// DeleteMessage by receipt handle.
    pub async fn delete(&self, queue_url: &str, receipt_handle: &str) -> Result<()> {
        self.call(
            "DeleteMessage",
            json!({"QueueUrl": queue_url, "ReceiptHandle": receipt_handle}),
        )
        .await
        .map(drop)
    }

    /// PurgeQueue (destructive; AWS allows one purge per queue per 60 s).
    pub async fn purge(&self, queue_url: &str) -> Result<()> {
        self.call("PurgeQueue", json!({"QueueUrl": queue_url}))
            .await
            .map(drop)
    }

    /// A [`BatchReceive`] over `queue_url` for waits: the match is deleted when the wait
    /// ends, everything else it received is released (see [`SqsConsumer`]).
    pub fn consumer(&self, queue_url: &str) -> SqsConsumer {
        SqsConsumer {
            client: self.clone(),
            queue_url: queue_url.to_owned(),
            delete: true,
            held: Vec::new(),
        }
    }

    /// ChangeMessageVisibilityBatch: set the visibility timeout of the given messages
    /// (`(message id, receipt handle)` pairs) to `seconds`, ten per call. `0` releases them
    /// to other consumers at once. Fails listing every message AWS refused.
    pub async fn change_visibility(
        &self,
        queue_url: &str,
        msgs: &[(String, String)],
        seconds: u32,
    ) -> Result<()> {
        let mut failed = Vec::new();
        for chunk in msgs.chunks(10) {
            let entries: Vec<Value> = chunk
                .iter()
                .enumerate()
                .map(|(i, (_, h))| {
                    json!({"Id": format!("m{i}"), "ReceiptHandle": h, "VisibilityTimeout": seconds})
                })
                .collect();
            let r = match self
                .call(
                    "ChangeMessageVisibilityBatch",
                    json!({"QueueUrl": queue_url, "Entries": entries}),
                )
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    failed.push(format!("{} message(s): {e:#}", chunk.len()));
                    continue;
                }
            };
            for f in r["Failed"].as_array().into_iter().flatten() {
                let id = f["Id"]
                    .as_str()
                    .and_then(|i| i.strip_prefix('m'))
                    .and_then(|i| i.parse::<usize>().ok())
                    .and_then(|i| chunk.get(i))
                    .map_or("?", |(id, _)| id.as_str());
                let why = f["Message"]
                    .as_str()
                    .or_else(|| f["Code"].as_str())
                    .unwrap_or("refused");
                failed.push(format!("{id}: {why}"));
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            bail!("SQS could not release {}", failed.join("; "))
        }
    }

    /// Release messages to other consumers at once (visibility 0). Never deletes.
    pub async fn release(&self, queue_url: &str, msgs: &[Message]) -> Result<()> {
        let pairs: Vec<(String, String)> = msgs
            .iter()
            .filter_map(|m| Some((m.id.clone().unwrap_or_default(), m.ack.clone()?)))
            .collect();
        if pairs.is_empty() {
            return Ok(());
        }
        self.change_visibility(queue_url, &pairs, 0).await
    }

    /// "Receive N": read up to `n` messages (at most [`MAX_BROWSE`]), then release them all
    /// at once with visibility 0. Nothing is deleted, but every read raises each message's
    /// receive count (SQS has no peek), which counts toward a redrive policy.
    pub async fn receive_n(&self, queue_url: &str, n: u32, wait: Duration) -> Result<Browsed> {
        let n = n.clamp(1, MAX_BROWSE) as usize;
        let mut out = Browsed::default();
        while out.messages.len() < n {
            let want = u32::try_from(n - out.messages.len()).unwrap_or(10);
            match self
                .receive(queue_url, want, wait, Some(BROWSE_HOLD_SECS))
                .await
            {
                Ok(b) if b.is_empty() => break,
                Ok(b) => out.messages.extend(b),
                Err(e) if out.messages.is_empty() => return Err(e),
                Err(e) => {
                    out.receive_error = Some(format!("{e:#}"));
                    break;
                }
            }
        }
        out.release_error = self
            .release(queue_url, &out.messages)
            .await
            .err()
            .map(|e| format!("{e:#}"));
        Ok(out)
    }
}

/// Long-polls one SQS queue for waits; plug into [`crate::BatchSource`]. When a wait ends
/// the matching message is deleted (if `delete`) and every other message it received is
/// released at once (visibility 0), so it stays on the queue for the app.
#[derive(Debug)]
pub struct SqsConsumer {
    client: SqsClient,
    queue_url: String,
    /// Delete the matching message when a wait ends. Other messages are always released.
    pub delete: bool,
    /// Received and not settled yet: (message id, latest receipt handle).
    held: Vec<(String, String)>,
}

impl BatchReceive for SqsConsumer {
    fn receive_batch(&mut self, wait: Duration) -> BoxFuture<'_, Result<Vec<Message>>> {
        Box::pin(async move {
            let msgs = self.client.receive(&self.queue_url, 10, wait, None).await?;
            for m in &msgs {
                let (Some(id), Some(h)) = (&m.id, &m.ack) else {
                    continue;
                };
                // A message seen again (its visibility ran out mid-wait) has a new handle;
                // only the latest one is valid.
                match self.held.iter_mut().find(|(i, _)| i == id) {
                    Some(e) => e.1.clone_from(h),
                    None => self.held.push((id.clone(), h.clone())),
                }
            }
            Ok(msgs)
        })
    }

    fn settle(&mut self, matched: Option<&Message>) -> BoxFuture<'_, Result<()>> {
        let matched = matched.and_then(|m| m.id.clone());
        Box::pin(async move {
            let mut held = std::mem::take(&mut self.held);
            let mut deleted = Ok(());
            if self.delete
                && let Some(id) = matched
                && let Some(ix) = held.iter().position(|(i, _)| *i == id)
            {
                let (_, h) = held.remove(ix);
                deleted = self.client.delete(&self.queue_url, &h).await;
            }
            let released = if held.is_empty() {
                Ok(())
            } else {
                self.client
                    .change_visibility(&self.queue_url, &held, 0)
                    .await
            };
            deleted.and(released)
        })
    }

    fn releases_unread(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aws::testutil::verify_post;
    use std::time::UNIX_EPOCH;
    use wiremock::matchers::{header, method};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    fn fixed() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_440_936_000) // 2015-08-30T12:00:00Z
    }

    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";

    fn client(server: &MockServer) -> SqsClient {
        let creds = AwsCredentials {
            access_key: "AKIDEXAMPLE".into(),
            secret_key: SECRET.into(),
            session_token: Some("SESSION".into()),
        };
        SqsClient::new(creds, "us-east-1")
            .unwrap()
            .endpoint(server.uri())
            .clock(fixed)
    }

    /// Verifies the SigV4 signature independently, then replies with `body`.
    struct Verified(&'static str);
    impl Respond for Verified {
        fn respond(&self, req: &Request) -> ResponseTemplate {
            if let Err(e) = verify_post(req, SECRET, "us-east-1", "sqs") {
                return ResponseTemplate::new(403).set_body_string(e);
            }
            ResponseTemplate::new(200).set_body_string(self.0)
        }
    }

    #[tokio::test]
    async fn send_is_signed_and_targets_the_action() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("x-amz-target", "AmazonSQS.SendMessage"))
            .and(header("x-amz-date", "20150830T120000Z"))
            .and(header("x-amz-security-token", "SESSION"))
            .respond_with(Verified(r#"{"MessageId":"m-1","MD5OfMessageBody":"x"}"#))
            .expect(1)
            .mount(&server)
            .await;
        let id = client(&server)
            .send(
                "http://q/1/orders",
                &SqsSend {
                    body: "hello".into(),
                    attributes: vec![("k".into(), "v".into())],
                    group_id: Some("g".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(id, "m-1");
        let req = &server.received_requests().await.unwrap()[0];
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        assert_eq!(body["QueueUrl"], "http://q/1/orders");
        assert_eq!(body["MessageBody"], "hello");
        assert_eq!(body["MessageGroupId"], "g");
        assert_eq!(body["MessageAttributes"]["k"]["StringValue"], "v");
        let auth = req.headers.get("authorization").unwrap().to_str().unwrap();
        assert!(
            auth.starts_with(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/sqs/aws4_request"
            ),
            "{auth}"
        );
        assert!(
            auth.contains("x-amz-target"),
            "target must be signed: {auth}"
        );
    }

    #[tokio::test]
    async fn receive_parses_messages_and_long_polls() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("x-amz-target", "AmazonSQS.ReceiveMessage"))
            .respond_with(Verified(
                r#"{"Messages":[{"MessageId":"m1","ReceiptHandle":"rh1","Body":"{\"a\":1}",
                "Attributes":{"MessageGroupId":"g1","SentTimestamp":"1"},
                "MessageAttributes":{"trace":{"DataType":"String","StringValue":"t-9"}}}]}"#,
            ))
            .mount(&server)
            .await;
        let msgs = client(&server)
            .receive("http://q/1/orders", 50, Duration::from_secs(45), Some(5))
            .await
            .unwrap();
        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        assert_eq!(m.text(), r#"{"a":1}"#);
        assert_eq!(m.ack.as_deref(), Some("rh1"));
        assert_eq!(m.key.as_deref(), Some("g1"));
        assert_eq!(m.header("trace"), Some("t-9"));
        let req = &server.received_requests().await.unwrap()[0];
        let b: Value = serde_json::from_slice(&req.body).unwrap();
        assert_eq!(b["WaitTimeSeconds"], 20, "wait is capped at 20 s");
        assert_eq!(b["MaxNumberOfMessages"], 10);
        assert_eq!(b["VisibilityTimeout"], 5);
    }

    #[tokio::test]
    async fn delete_purge_and_errors() {
        let server = MockServer::start().await;
        Mock::given(header("x-amz-target", "AmazonSQS.DeleteMessage"))
            .respond_with(Verified("{}"))
            .mount(&server)
            .await;
        Mock::given(header("x-amz-target", "AmazonSQS.PurgeQueue"))
            .respond_with(ResponseTemplate::new(400).set_body_string(
                r#"{"__type":"com.amazonaws.sqs#PurgeQueueInProgress","message":"too soon"}"#,
            ))
            .mount(&server)
            .await;
        let c = client(&server);
        c.delete("http://q/1/orders", "rh").await.unwrap();
        let e = c.purge("http://q/1/orders").await.unwrap_err().to_string();
        assert!(
            e.contains("PurgeQueueInProgress") && e.contains("too soon"),
            "{e}"
        );
    }

    const TWO: &str = r#"{"Messages":[
        {"MessageId":"other","ReceiptHandle":"R-other","Body":"not mine"},
        {"MessageId":"mine","ReceiptHandle":"R-mine","Body":"order 7"}]}"#;

    /// Bodies of the requests sent for `action`.
    async fn bodies(server: &MockServer, action: &str) -> Vec<Value> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| {
                r.headers.get("x-amz-target").and_then(|v| v.to_str().ok())
                    == Some(&format!("AmazonSQS.{action}"))
            })
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn a_wait_deletes_only_the_match_and_releases_the_rest() {
        let server = MockServer::start().await;
        Mock::given(header("x-amz-target", "AmazonSQS.ReceiveMessage"))
            .respond_with(Verified(TWO))
            .mount(&server)
            .await;
        Mock::given(header("x-amz-target", "AmazonSQS.DeleteMessage"))
            .respond_with(Verified("{}"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(header(
            "x-amz-target",
            "AmazonSQS.ChangeMessageVisibilityBatch",
        ))
        .respond_with(Verified(r#"{"Successful":[{"Id":"m0"}],"Failed":[]}"#))
        .expect(1)
        .mount(&server)
        .await;
        let mut src = crate::BatchSource::new(
            client(&server).consumer("http://q/q"),
            Duration::from_secs(1),
        );
        let f = crate::MessageFilter {
            body_contains: Some("order".into()),
            ..Default::default()
        };
        let m = crate::wait_for_message(&mut src, &f, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(m.text(), "order 7");
        let del = bodies(&server, "DeleteMessage").await;
        assert_eq!(
            del[0]["ReceiptHandle"], "R-mine",
            "only the match is deleted"
        );
        let rel = bodies(&server, "ChangeMessageVisibilityBatch").await;
        assert_eq!(
            rel[0]["Entries"],
            json!([{"Id": "m0", "ReceiptHandle": "R-other", "VisibilityTimeout": 0}])
        );
    }

    #[tokio::test]
    async fn a_kept_wait_and_a_timeout_release_everything_and_delete_nothing() {
        let server = MockServer::start().await;
        Mock::given(header("x-amz-target", "AmazonSQS.ReceiveMessage"))
            .respond_with(Verified(TWO))
            .mount(&server)
            .await;
        Mock::given(header("x-amz-target", "AmazonSQS.DeleteMessage"))
            .respond_with(Verified("{}"))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(header(
            "x-amz-target",
            "AmazonSQS.ChangeMessageVisibilityBatch",
        ))
        .respond_with(Verified(r#"{"Successful":[],"Failed":[]}"#))
        .mount(&server)
        .await;
        let mut consumer = client(&server).consumer("http://q/q");
        consumer.delete = false;
        let mut src = crate::BatchSource::new(consumer, Duration::from_secs(1));
        let any = crate::MessageFilter::any();
        crate::wait_for_message(&mut src, &any, Duration::from_secs(2))
            .await
            .unwrap();
        let none = crate::MessageFilter {
            body_contains: Some("never".into()),
            ..Default::default()
        };
        let e = crate::wait_for_message(&mut src, &none, Duration::from_millis(300))
            .await
            .unwrap_err();
        assert!(matches!(e, crate::WaitError::Timeout { .. }), "{e}");
        let rel = bodies(&server, "ChangeMessageVisibilityBatch").await;
        // First wait: both (the match is kept too). Second wait: whatever it held.
        assert_eq!(rel[0]["Entries"].as_array().unwrap().len(), 2);
        assert!(rel.len() >= 2, "the timed-out wait released its messages");
        for r in &rel {
            for e in r["Entries"].as_array().unwrap() {
                assert_eq!(e["VisibilityTimeout"], 0);
            }
        }
    }

    #[tokio::test]
    async fn receive_n_reads_then_releases_all_and_never_deletes() {
        let server = MockServer::start().await;
        Mock::given(header("x-amz-target", "AmazonSQS.ReceiveMessage"))
            .respond_with(Verified(TWO))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(header("x-amz-target", "AmazonSQS.ReceiveMessage"))
            .respond_with(Verified(r#"{"Messages":[]}"#))
            .mount(&server)
            .await;
        Mock::given(header("x-amz-target", "AmazonSQS.DeleteMessage"))
            .respond_with(Verified("{}"))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(header(
            "x-amz-target",
            "AmazonSQS.ChangeMessageVisibilityBatch",
        ))
        .respond_with(Verified(r#"{"Successful":[{"Id":"m0"},{"Id":"m1"}]}"#))
        .expect(1)
        .mount(&server)
        .await;
        let b = client(&server)
            .receive_n("http://q/q", 10, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(b.messages.len(), 2);
        assert!(b.release_error.is_none() && b.receive_error.is_none());
        let recv = bodies(&server, "ReceiveMessage").await;
        assert_eq!(recv[0]["VisibilityTimeout"], BROWSE_HOLD_SECS);
        assert_eq!(recv.len(), 2, "stops at the first empty receive");
        let rel = bodies(&server, "ChangeMessageVisibilityBatch").await;
        assert_eq!(
            rel[0]["Entries"],
            json!([
                {"Id": "m0", "ReceiptHandle": "R-other", "VisibilityTimeout": 0},
                {"Id": "m1", "ReceiptHandle": "R-mine", "VisibilityTimeout": 0}
            ])
        );
    }

    #[tokio::test]
    async fn receive_n_reports_a_failed_release() {
        let server = MockServer::start().await;
        Mock::given(header("x-amz-target", "AmazonSQS.ReceiveMessage"))
            .respond_with(Verified(TWO))
            .mount(&server)
            .await;
        Mock::given(header(
            "x-amz-target",
            "AmazonSQS.ChangeMessageVisibilityBatch",
        ))
        .respond_with(Verified(
            r#"{"Successful":[{"Id":"m0"}],"Failed":[{"Id":"m1","Code":"ReceiptHandleIsInvalid","Message":"expired","SenderFault":true}]}"#,
        ))
        .mount(&server)
        .await;
        let b = client(&server)
            .receive_n("http://q/q", 2, Duration::from_secs(1))
            .await
            .unwrap();
        let e = b.release_error.unwrap();
        assert!(e.contains("mine") && e.contains("expired"), "{e}");
    }
}
