//! Dead-letter-queue redrive for SQS-style queues: a pure plan, then a guarded execute.
//!
//! Flow: [`fetch_for_redrive`] reads a batch from the DLQ (hidden for
//! [`REDRIVE_HOLD_SECS`]), [`plan_redrive`] decides what would move (pure, no I/O), and
//! [`execute_redrive`] sends each planned message to the target queue and only then deletes
//! it from the DLQ. Execution is a write: it needs an explicit [`RedriveGuard`] whose
//! confirmed count equals the plan, and everything not moved is released back to the DLQ.
//! Failures never include message bodies.

use std::time::Duration;

use anyhow::{Result, bail};
use serde::Serialize;

use crate::sqs::{SqsClient, SqsSend};
use crate::wait::{Message, MessageFilter};

/// Most messages one redrive moves.
pub const MAX_REDRIVE: u32 = 50;
/// Seconds fetched messages stay hidden while the plan is reviewed and executed.
pub const REDRIVE_HOLD_SECS: u32 = 120;

/// SQS system attributes the client reports next to user attributes; not copied on redrive.
const SYSTEM_ATTRS: &[&str] = &[
    "SenderId",
    "SentTimestamp",
    "ApproximateReceiveCount",
    "ApproximateFirstReceiveTimestamp",
    "MessageGroupId",
    "MessageDeduplicationId",
    "SequenceNumber",
    "AWSTraceHeader",
    "DeadLetterQueueSourceArn",
];

/// What to redrive.
#[derive(Debug, Default)]
pub struct RedriveOptions {
    /// Most messages to move (default and cap: [`MAX_REDRIVE`]).
    pub limit: Option<u32>,
    /// Only move messages that match; the rest stay in the DLQ.
    pub filter: Option<MessageFilter>,
}

/// One message the plan would move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedMove {
    /// Index into the fetched slice.
    pub index: usize,
    /// SQS message id.
    pub id: String,
    /// Body size in bytes.
    pub body_len: usize,
}

/// Why a fetched message is not in the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    /// Index into the fetched slice.
    pub index: usize,
    /// Message id, when known.
    pub id: Option<String>,
    /// Plain-language reason.
    pub reason: String,
}

/// What a redrive would do. Nothing has happened yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RedrivePlan {
    /// Queue the messages come from (the DLQ).
    pub source: String,
    /// Queue they are sent to.
    pub target: String,
    /// Messages that would move, in receive order.
    pub moves: Vec<PlannedMove>,
    /// Messages left in the DLQ, with the reason.
    pub skipped: Vec<Skipped>,
}

/// Build a redrive plan from fetched DLQ messages. Pure: no network, no changes.
/// Fails for an empty URL, source equal to target, or a FIFO/standard mismatch.
pub fn plan_redrive(
    source: &str,
    target: &str,
    msgs: &[Message],
    opts: &RedriveOptions,
) -> Result<RedrivePlan> {
    let (source, target) = (source.trim(), target.trim());
    if source.is_empty() || target.is_empty() {
        bail!("redrive needs both a source and a target queue URL");
    }
    if source == target {
        bail!("redrive source and target are the same queue");
    }
    if source.ends_with(".fifo") != target.ends_with(".fifo") {
        bail!("redrive between a FIFO and a standard queue is not supported");
    }
    let limit = opts.limit.unwrap_or(MAX_REDRIVE).clamp(1, MAX_REDRIVE) as usize;
    let mut plan = RedrivePlan {
        source: source.to_owned(),
        target: target.to_owned(),
        moves: Vec::new(),
        skipped: Vec::new(),
    };
    for (index, m) in msgs.iter().enumerate() {
        let skip = |reason: &str| Skipped {
            index,
            id: m.id.clone(),
            reason: reason.to_owned(),
        };
        let Some(id) = m.id.clone() else {
            plan.skipped.push(skip("no message id"));
            continue;
        };
        if m.ack.is_none() {
            plan.skipped.push(skip("no receipt handle"));
        } else if std::str::from_utf8(&m.body).is_err() {
            plan.skipped.push(skip("body is not text"));
        } else if opts.filter.as_ref().is_some_and(|f| !f.matches(m)) {
            plan.skipped.push(skip("does not match the filter"));
        } else if plan.moves.len() >= limit {
            plan.skipped.push(skip("over the limit"));
        } else {
            plan.moves.push(PlannedMove {
                index,
                id,
                body_len: m.body.len(),
            });
        }
    }
    Ok(plan)
}

/// Permission to run a redrive. Both parts are required.
#[derive(Debug, Clone, Copy)]
pub struct RedriveGuard {
    /// The caller's write rules allow changing queues.
    pub allow_write: bool,
    /// Number of messages the user confirmed; must equal the plan's.
    pub confirmed_count: usize,
}

/// What an executed redrive did.
#[derive(Debug, Default, Serialize)]
pub struct RedriveReport {
    /// Ids sent to the target and deleted from the source.
    pub moved: Vec<String>,
    /// Ids that could not be sent; they stay in the source (released).
    pub send_failed: Vec<(String, String)>,
    /// Ids sent to the target but not deleted from the source: they now exist in both
    /// queues and will reappear in the source when their hold ends.
    pub delete_failed: Vec<(String, String)>,
    /// Why releasing the unmoved messages failed, if it did.
    pub release_error: Option<String>,
}

/// Read up to `n` messages (at most [`MAX_REDRIVE`]) from the DLQ and keep them hidden for
/// [`REDRIVE_HOLD_SECS`]. Nothing is deleted. Pass the result to [`plan_redrive`], then
/// [`execute_redrive`], which releases whatever it does not move.
pub async fn fetch_for_redrive(
    client: &SqsClient,
    source: &str,
    n: u32,
    wait: Duration,
) -> Result<Vec<Message>> {
    let n = n.clamp(1, MAX_REDRIVE) as usize;
    let mut out: Vec<Message> = Vec::new();
    while out.len() < n {
        let want = u32::try_from(n - out.len()).unwrap_or(10);
        let batch = match client
            .receive(source, want, wait, Some(REDRIVE_HOLD_SECS))
            .await
        {
            Ok(b) => b,
            Err(e) if out.is_empty() => return Err(e),
            Err(_) => break,
        };
        if batch.is_empty() {
            break;
        }
        out.extend(batch);
    }
    Ok(out)
}

/// Carry out `plan` for the messages it was built from. Refuses unless the guard allows
/// writes and confirms the plan's exact size. Each message is sent to the target first and
/// deleted from the source only after the send succeeded; every message not moved is
/// released back to the source at once.
pub async fn execute_redrive(
    client: &SqsClient,
    plan: &RedrivePlan,
    msgs: &[Message],
    guard: RedriveGuard,
) -> Result<RedriveReport> {
    if !guard.allow_write {
        bail!("redrive changes queues and is blocked by the write rules");
    }
    if guard.confirmed_count != plan.moves.len() {
        bail!(
            "redrive confirmation covers {} message(s) but the plan has {}",
            guard.confirmed_count,
            plan.moves.len()
        );
    }
    let mut report = RedriveReport::default();
    let mut settled = vec![false; msgs.len()];
    for mv in &plan.moves {
        let Some(m) = msgs.get(mv.index) else {
            bail!("the plan does not match the fetched messages");
        };
        let handle = m.ack.as_deref().unwrap_or_default();
        match client.send(&plan.target, &send_for(m)).await {
            Err(e) => report.send_failed.push((mv.id.clone(), format!("{e:#}"))),
            Ok(_) => {
                settled[mv.index] = true;
                match client.delete(&plan.source, handle).await {
                    Ok(()) => report.moved.push(mv.id.clone()),
                    Err(e) => report.delete_failed.push((mv.id.clone(), format!("{e:#}"))),
                }
            }
        }
    }
    let rest: Vec<Message> = msgs
        .iter()
        .zip(&settled)
        .filter(|(_, done)| !**done)
        .map(|(m, _)| m.clone())
        .collect();
    report.release_error = client
        .release(&plan.source, &rest)
        .await
        .err()
        .map(|e| format!("{e:#}"));
    Ok(report)
}

/// The send request that reproduces `m` on the target queue.
fn send_for(m: &Message) -> SqsSend {
    let fifo = m.key.is_some();
    SqsSend {
        body: m.text().into_owned(),
        group_id: m.key.clone(),
        dedup_id: fifo
            .then(|| {
                m.header("MessageDeduplicationId")
                    .map(str::to_owned)
                    .or_else(|| m.id.clone())
            })
            .flatten(),
        attributes: m
            .headers
            .iter()
            .filter(|(k, _)| !SYSTEM_ATTRS.contains(&k.as_str()))
            .cloned()
            .collect(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aws::AwsCredentials;
    use serde_json::{Value, json};
    use wiremock::matchers::{header, method};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    const SRC: &str = "http://q/1/orders-dlq";
    const DST: &str = "http://q/1/orders";

    fn msg(id: &str, body: &str) -> Message {
        let mut m = Message::new(SRC, body.to_owned());
        m.id = Some(id.into());
        m.ack = Some(format!("R-{id}"));
        m
    }

    #[test]
    fn plan_moves_everything_up_to_the_limit_and_explains_the_rest() {
        let mut no_handle = msg("c", "z");
        no_handle.ack = None;
        let msgs = [
            msg("a", "x"),
            msg("b", "y"),
            no_handle,
            Message::new(SRC, "q"),
        ];
        let plan = plan_redrive(
            SRC,
            DST,
            &msgs,
            &RedriveOptions {
                limit: Some(1),
                filter: None,
            },
        )
        .unwrap();
        assert_eq!(plan.moves.len(), 1);
        assert_eq!(plan.moves[0].id, "a");
        let why: Vec<_> = plan.skipped.iter().map(|s| s.reason.as_str()).collect();
        assert_eq!(
            why,
            ["over the limit", "no receipt handle", "no message id"]
        );
    }

    #[test]
    fn plan_applies_the_filter_and_rejects_non_text() {
        let mut bin = msg("bin", "");
        bin.body = bytes::Bytes::from_static(&[0xff, 0xfe]);
        let msgs = [msg("a", "order 1"), msg("b", "refund 2"), bin];
        let f = MessageFilter {
            body_contains: Some("order".into()),
            ..Default::default()
        };
        let plan = plan_redrive(
            SRC,
            DST,
            &msgs,
            &RedriveOptions {
                limit: None,
                filter: Some(f),
            },
        )
        .unwrap();
        assert_eq!(
            plan.moves.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["a"]
        );
        let b = plan
            .skipped
            .iter()
            .find(|s| s.id.as_deref() == Some("b"))
            .unwrap();
        assert_eq!(b.reason, "does not match the filter");
        let bin = plan
            .skipped
            .iter()
            .find(|s| s.id.as_deref() == Some("bin"))
            .unwrap();
        assert_eq!(bin.reason, "body is not text");
    }

    #[test]
    fn plan_rejects_bad_queue_pairs_and_caps_the_limit() {
        let o = RedriveOptions::default();
        assert!(plan_redrive("", DST, &[], &o).is_err());
        assert!(plan_redrive(SRC, SRC, &[], &o).is_err());
        assert!(plan_redrive("http://q/a.fifo", DST, &[], &o).is_err());
        assert!(plan_redrive("http://q/a.fifo", "http://q/b.fifo", &[], &o).is_ok());
        let many: Vec<_> = (0..80).map(|i| msg(&i.to_string(), "x")).collect();
        let plan = plan_redrive(
            SRC,
            DST,
            &many,
            &RedriveOptions {
                limit: Some(1000),
                filter: None,
            },
        )
        .unwrap();
        assert_eq!(plan.moves.len(), MAX_REDRIVE as usize);
    }

    #[test]
    fn user_attributes_are_copied_but_system_ones_are_not() {
        let mut m = msg("a", "body");
        m.headers = vec![
            ("SentTimestamp".into(), "1".into()),
            ("ApproximateReceiveCount".into(), "5".into()),
            ("trace".into(), "t-1".into()),
        ];
        let s = send_for(&m);
        assert_eq!(s.attributes, vec![("trace".to_owned(), "t-1".to_owned())]);
        assert_eq!(s.group_id, None);
        assert_eq!(s.dedup_id, None);
        m.key = Some("g1".into());
        let s = send_for(&m);
        assert_eq!(s.group_id.as_deref(), Some("g1"));
        assert_eq!(
            s.dedup_id.as_deref(),
            Some("a"),
            "falls back to the message id"
        );
    }

    fn client(server: &MockServer) -> SqsClient {
        SqsClient::new(
            AwsCredentials {
                access_key: "AKIDEXAMPLE".into(),
                secret_key: "secret".into(),
                session_token: None,
            },
            "us-east-1",
        )
        .unwrap()
        .endpoint(server.uri())
    }

    async fn calls(server: &MockServer, action: &str) -> Vec<Value> {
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

    async fn mount(server: &MockServer, action: &str, body: &'static str) {
        Mock::given(method("POST"))
            .and(header(
                "x-amz-target",
                format!("AmazonSQS.{action}").as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn execute_is_refused_without_the_write_guard_or_a_matching_count() {
        let server = MockServer::start().await;
        let msgs = [msg("a", "x")];
        let plan = plan_redrive(SRC, DST, &msgs, &RedriveOptions::default()).unwrap();
        let c = client(&server);
        let blocked = RedriveGuard {
            allow_write: false,
            confirmed_count: 1,
        };
        assert!(execute_redrive(&c, &plan, &msgs, blocked).await.is_err());
        let wrong = RedriveGuard {
            allow_write: true,
            confirmed_count: 2,
        };
        let e = execute_redrive(&c, &plan, &msgs, wrong)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("2") && e.contains("1"), "{e}");
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "nothing was sent"
        );
    }

    #[tokio::test]
    async fn execute_sends_then_deletes_and_releases_the_rest() {
        let server = MockServer::start().await;
        mount(&server, "SendMessage", r#"{"MessageId":"new"}"#).await;
        mount(&server, "DeleteMessage", "{}").await;
        mount(
            &server,
            "ChangeMessageVisibilityBatch",
            r#"{"Successful":[{"Id":"m0"}],"Failed":[]}"#,
        )
        .await;
        let msgs = [msg("a", "order 1"), msg("b", "refund 2")];
        let f = MessageFilter {
            body_contains: Some("order".into()),
            ..Default::default()
        };
        let plan = plan_redrive(
            SRC,
            DST,
            &msgs,
            &RedriveOptions {
                limit: None,
                filter: Some(f),
            },
        )
        .unwrap();
        let g = RedriveGuard {
            allow_write: true,
            confirmed_count: 1,
        };
        let r = execute_redrive(&client(&server), &plan, &msgs, g)
            .await
            .unwrap();
        assert_eq!(r.moved, ["a"]);
        assert!(
            r.send_failed.is_empty() && r.delete_failed.is_empty() && r.release_error.is_none()
        );
        let sent = calls(&server, "SendMessage").await;
        assert_eq!(
            (
                sent[0]["QueueUrl"].as_str(),
                sent[0]["MessageBody"].as_str()
            ),
            (Some(DST), Some("order 1"))
        );
        let del = calls(&server, "DeleteMessage").await;
        assert_eq!(
            (del.len(), del[0]["ReceiptHandle"].as_str()),
            (1, Some("R-a"))
        );
        assert_eq!(del[0]["QueueUrl"], SRC);
        let rel = calls(&server, "ChangeMessageVisibilityBatch").await;
        assert_eq!(
            rel[0]["Entries"],
            json!([{"Id": "m0", "ReceiptHandle": "R-b", "VisibilityTimeout": 0}])
        );
    }

    /// Fails SendMessage for one body, accepts everything else.
    struct FailFor(&'static str);
    impl Respond for FailFor {
        fn respond(&self, req: &Request) -> ResponseTemplate {
            let b: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            if b["MessageBody"] == self.0 {
                ResponseTemplate::new(400)
                    .set_body_string(r#"{"__type":"AccessDenied","message":"no"}"#)
            } else {
                ResponseTemplate::new(200).set_body_string(r#"{"MessageId":"n"}"#)
            }
        }
    }

    #[tokio::test]
    async fn a_failed_send_never_deletes_that_message_and_it_is_released() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("x-amz-target", "AmazonSQS.SendMessage"))
            .respond_with(FailFor("bad"))
            .mount(&server)
            .await;
        mount(&server, "DeleteMessage", "{}").await;
        mount(
            &server,
            "ChangeMessageVisibilityBatch",
            r#"{"Successful":[],"Failed":[]}"#,
        )
        .await;
        let msgs = [msg("a", "bad"), msg("b", "good")];
        let plan = plan_redrive(SRC, DST, &msgs, &RedriveOptions::default()).unwrap();
        let g = RedriveGuard {
            allow_write: true,
            confirmed_count: 2,
        };
        let r = execute_redrive(&client(&server), &plan, &msgs, g)
            .await
            .unwrap();
        assert_eq!(r.moved, ["b"]);
        assert_eq!(r.send_failed.len(), 1);
        assert!(r.send_failed[0].1.contains("AccessDenied"));
        let del = calls(&server, "DeleteMessage").await;
        assert_eq!(del.len(), 1);
        assert_eq!(del[0]["ReceiptHandle"], "R-b");
        let rel = calls(&server, "ChangeMessageVisibilityBatch").await;
        assert_eq!(rel[0]["Entries"][0]["ReceiptHandle"], "R-a");
    }

    #[tokio::test]
    async fn fetch_hides_messages_for_the_redrive_hold_and_never_deletes() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("x-amz-target", "AmazonSQS.ReceiveMessage"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"Messages":[{"MessageId":"a","ReceiptHandle":"R-a","Body":"x"}]}"#,
            ))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        mount(&server, "ReceiveMessage", "{}").await;
        let got = fetch_for_redrive(&client(&server), SRC, 5, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(got.len(), 1);
        let rec = calls(&server, "ReceiveMessage").await;
        assert_eq!(rec[0]["VisibilityTimeout"], REDRIVE_HOLD_SECS);
        assert!(calls(&server, "DeleteMessage").await.is_empty());
    }
}
