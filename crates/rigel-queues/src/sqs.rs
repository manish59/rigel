//! Amazon SQS over the JSON protocol (`X-Amz-Target: AmazonSQS.*`), signed with SigV4.
//! Works against LocalStack or any compatible endpoint via [`SqsClient::endpoint`].

use std::time::{Duration, SystemTime};

use anyhow::{Result, bail};
use bytes::Bytes;
use rigel_script::Header;
use serde_json::{Map, Value, json};

use crate::aws::{AwsCredentials, Signer, send_signed};
use crate::wait::{BatchReceive, BoxFuture, Message};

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
        if !m.attributes.is_empty() {
            let mut a = Map::new();
            for (k, v) in &m.attributes {
                a.insert(k.clone(), json!({"DataType": "String", "StringValue": v}));
            }
            b["MessageAttributes"] = Value::Object(a);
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

    /// A [`BatchReceive`] over `queue_url` that deletes each message once it has been received
    /// (at-most-once, which is what test assertions want).
    pub fn consumer(&self, queue_url: &str) -> SqsConsumer {
        SqsConsumer {
            client: self.clone(),
            queue_url: queue_url.to_owned(),
            delete: true,
        }
    }
}

/// Long-polls one SQS queue; plug into [`crate::BatchSource`].
#[derive(Debug)]
pub struct SqsConsumer {
    client: SqsClient,
    queue_url: String,
    /// Delete messages after receiving them.
    pub delete: bool,
}

impl BatchReceive for SqsConsumer {
    fn receive_batch(&mut self, wait: Duration) -> BoxFuture<'_, Result<Vec<Message>>> {
        Box::pin(async move {
            let msgs = self.client.receive(&self.queue_url, 10, wait, None).await?;
            if self.delete {
                for m in &msgs {
                    if let Some(h) = &m.ack {
                        self.client.delete(&self.queue_url, h).await?;
                    }
                }
            }
            Ok(msgs)
        })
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

    #[tokio::test]
    async fn consumer_deletes_what_it_receives() {
        let server = MockServer::start().await;
        Mock::given(header("x-amz-target", "AmazonSQS.ReceiveMessage"))
            .respond_with(Verified(
                r#"{"Messages":[{"MessageId":"m","ReceiptHandle":"R","Body":"b"}]}"#,
            ))
            .mount(&server)
            .await;
        Mock::given(header("x-amz-target", "AmazonSQS.DeleteMessage"))
            .respond_with(Verified("{}"))
            .expect(1)
            .mount(&server)
            .await;
        let mut src = crate::BatchSource::new(
            client(&server).consumer("http://q/q"),
            Duration::from_secs(1),
        );
        let m = crate::wait_for_message(
            &mut src,
            &crate::MessageFilter::any(),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(m.text(), "b");
    }
}
