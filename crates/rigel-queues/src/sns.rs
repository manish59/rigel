//! Amazon SNS `Publish` over the Query API (form-encoded POST), signed with SigV4.

use std::time::SystemTime;

use anyhow::{Result, bail};
use bytes::Bytes;
use rigel_script::Header;

use crate::aws::{AwsCredentials, Signer, send_signed};

/// An SNS client.
#[derive(Clone, Debug)]
pub struct SnsClient {
    signer: Signer,
    endpoint: String,
    http: reqwest::Client,
    clock: fn() -> SystemTime,
}

/// A message to publish.
#[derive(Debug, Clone, Default)]
pub struct SnsPublish {
    /// Topic ARN (or use `target_arn` / `phone_number` via the other fields).
    pub topic_arn: String,
    /// Message body.
    pub message: String,
    /// Subject (email endpoints).
    pub subject: Option<String>,
    /// FIFO group id.
    pub group_id: Option<String>,
    /// FIFO deduplication id.
    pub dedup_id: Option<String>,
    /// String message attributes.
    pub attributes: Vec<(String, String)>,
}

impl SnsClient {
    /// A client for `region`; the endpoint defaults to `https://sns.<region>.amazonaws.com/`.
    pub fn new(creds: AwsCredentials, region: &str) -> Result<Self> {
        Ok(Self {
            signer: Signer {
                creds,
                region: region.to_owned(),
                service: "sns",
            },
            endpoint: format!("https://sns.{region}.amazonaws.com/"),
            http: crate::http()?,
            clock: SystemTime::now,
        })
    }

    /// Override the endpoint (LocalStack).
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

    /// Publish; returns the message id.
    pub async fn publish(&self, p: &SnsPublish) -> Result<String> {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.append_pair("Action", "Publish")
            .append_pair("Version", "2010-03-31")
            .append_pair("TopicArn", &p.topic_arn)
            .append_pair("Message", &p.message);
        if let Some(s) = &p.subject {
            form.append_pair("Subject", s);
        }
        if let Some(g) = &p.group_id {
            form.append_pair("MessageGroupId", g);
        }
        if let Some(d) = &p.dedup_id {
            form.append_pair("MessageDeduplicationId", d);
        }
        for (i, (k, v)) in p.attributes.iter().enumerate() {
            let n = i + 1;
            form.append_pair(&format!("MessageAttributes.entry.{n}.Name"), k)
                .append_pair(
                    &format!("MessageAttributes.entry.{n}.Value.DataType"),
                    "String",
                )
                .append_pair(&format!("MessageAttributes.entry.{n}.Value.StringValue"), v);
        }
        let headers = vec![Header {
            key: "Content-Type".into(),
            value: "application/x-www-form-urlencoded; charset=utf-8".into(),
        }];
        let (status, resp) = send_signed(
            &self.http,
            &self.signer,
            &self.endpoint,
            headers,
            Bytes::from(form.finish()),
            (self.clock)(),
        )
        .await?;
        let text = String::from_utf8_lossy(&resp);
        if !(200..300).contains(&status) {
            let code = xml_tag(&text, "Code").unwrap_or("Error");
            let msg = xml_tag(&text, "Message")
                .map(str::to_owned)
                .unwrap_or_else(|| crate::excerpt(&resp));
            bail!("SNS Publish failed ({status}): {code}: {msg}");
        }
        match xml_tag(&text, "MessageId") {
            Some(id) => Ok(id.to_owned()),
            None => bail!(
                "SNS Publish: no MessageId in response: {}",
                crate::excerpt(&resp)
            ),
        }
    }
}

/// Text of the first `<tag>...</tag>` (no entity decoding beyond the basics).
fn xml_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{tag}>"))? + start;
    Some(&xml[start..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aws::testutil::verify_post;
    use std::time::{Duration, UNIX_EPOCH};
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";

    fn fixed() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_440_936_000)
    }

    fn client(server: &MockServer) -> SnsClient {
        SnsClient::new(
            AwsCredentials {
                access_key: "AKIDEXAMPLE".into(),
                secret_key: SECRET.into(),
                session_token: None,
            },
            "eu-west-1",
        )
        .unwrap()
        .endpoint(server.uri())
        .clock(fixed)
    }

    struct Verified(u16, &'static str);
    impl Respond for Verified {
        fn respond(&self, req: &Request) -> ResponseTemplate {
            if let Err(e) = verify_post(req, SECRET, "eu-west-1", "sns") {
                return ResponseTemplate::new(403).set_body_string(e);
            }
            ResponseTemplate::new(self.0).set_body_string(self.1)
        }
    }

    #[tokio::test]
    async fn publish_signs_and_encodes_the_query_form() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(Verified(
                200,
                "<PublishResponse><PublishResult><MessageId>abc-123</MessageId></PublishResult></PublishResponse>",
            ))
            .expect(1)
            .mount(&server)
            .await;
        let id = client(&server)
            .publish(&SnsPublish {
                topic_arn: "arn:aws:sns:eu-west-1:1:t".into(),
                message: "a b&c".into(),
                subject: Some("S".into()),
                attributes: vec![("k".into(), "v".into())],
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(id, "abc-123");
        let req = &server.received_requests().await.unwrap()[0];
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(&req.body)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let get = |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("Action"), Some("Publish"));
        assert_eq!(get("Message"), Some("a b&c"));
        assert_eq!(get("TopicArn"), Some("arn:aws:sns:eu-west-1:1:t"));
        assert_eq!(
            get("MessageAttributes.entry.1.Value.StringValue"),
            Some("v")
        );
        let auth = req.headers.get("authorization").unwrap().to_str().unwrap();
        assert!(
            auth.contains("/20150830/eu-west-1/sns/aws4_request"),
            "{auth}"
        );
    }

    #[tokio::test]
    async fn publish_reports_service_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(404).set_body_string(
                "<ErrorResponse><Error><Code>NotFound</Code><Message>Topic does not exist</Message></Error></ErrorResponse>",
            ))
            .mount(&server)
            .await;
        let e = client(&server)
            .publish(&SnsPublish {
                topic_arn: "x".into(),
                message: "m".into(),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("NotFound") && e.contains("Topic does not exist"),
            "{e}"
        );
    }
}
