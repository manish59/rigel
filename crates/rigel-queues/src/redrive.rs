//! Dead-letter-queue redrive for SQS-style queues: a pure plan, then a guarded execute.
//!
//! Flow: [`fetch_for_redrive`] reads a batch from the DLQ (hidden for
//! [`REDRIVE_HOLD_SECS`]), [`plan_redrive`] decides what would move (pure, no I/O), and
//! [`execute_redrive`] sends each planned message to the target queue and only then deletes
//! it from the DLQ. Execution is a write: it needs an explicit [`RedriveGuard`] that names the
//! plan's digest and size, and everything not moved is released back to the DLQ.
//!
//! A source message is deleted only when the target acknowledged a copy with the same body,
//! message attributes (types and binary values included) and group. Messages that cannot be
//! copied that way are left in the DLQ. Failures never include message bodies.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::sqs::{SqsClient, SqsSend};
use crate::wait::{Browsed, Message, MessageFilter};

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
    "SqsManagedSseEnabled",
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
    /// SHA-256 of the body, attributes and group that will be sent.
    pub fingerprint: String,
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

impl RedrivePlan {
    /// SHA-256 over source, target and moves: what a [`RedriveGuard`] confirms.
    pub fn digest(&self) -> String {
        let moves: Vec<_> = self
            .moves
            .iter()
            .map(|m| (m.index, &m.id, m.body_len, &m.fingerprint))
            .collect();
        sha256(&json!([self.source, self.target, moves]))
    }
}

fn sha256(v: &Value) -> String {
    hex::encode(Sha256::digest(v.to_string().as_bytes()))
}

/// What makes two spellings the same queue: host (lower case, legacy AWS names mapped),
/// non-default port and path without empty segments. The scheme is ignored.
#[derive(PartialEq, Eq)]
struct QueueId {
    host: String,
    port: Option<u16>,
    path: String,
}

fn queue_id(url: &str) -> Result<QueueId> {
    let parsed = Url::parse(url.trim()).ok().filter(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.query().is_none()
            && u.fragment().is_none()
            && !u.path().contains('%')
    });
    let Some((u, host)) = parsed
        .as_ref()
        .and_then(|u| Some((u, u.host_str()?.trim_end_matches('.'))))
    else {
        bail!("a redrive queue must be a plain http(s) queue URL");
    };
    let host = match host.strip_suffix(".queue.amazonaws.com") {
        Some(region) => format!("sqs.{region}.amazonaws.com"),
        None if host == "queue.amazonaws.com" => "sqs.us-east-1.amazonaws.com".to_owned(),
        None => host.to_owned(),
    };
    let path: Vec<&str> = u.path().split('/').filter(|s| !s.is_empty()).collect();
    Ok(QueueId {
        host,
        port: u.port(),
        path: path.join("/"),
    })
}

/// Check the queue pair; returns the source's identity and whether the target is FIFO.
fn check_queues(source: &str, target: &str) -> Result<(QueueId, bool)> {
    if source.trim().is_empty() || target.trim().is_empty() {
        bail!("redrive needs both a source and a target queue URL");
    }
    let (s, t) = (queue_id(source)?, queue_id(target)?);
    if s == t {
        bail!("redrive source and target are the same queue");
    }
    let fifo = t.path.ends_with(".fifo");
    if s.path.ends_with(".fifo") != fifo {
        bail!("redrive between a FIFO and a standard queue is not supported");
    }
    Ok((s, fifo))
}

/// The message attributes to send, exactly as received. `None` when a copy would lose or
/// change one.
fn copy_attributes(m: &Message) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for (name, v) in &m.typed_attributes {
        let kind = v["DataType"].as_str().filter(|k| !k.is_empty())?;
        let lists = ["StringListValues", "BinaryListValues"];
        if lists
            .iter()
            .any(|l| v[*l].as_array().is_some_and(|a| !a.is_empty()))
        {
            return None;
        }
        let (field, value) = match (v["StringValue"].as_str(), v["BinaryValue"].as_str()) {
            (Some(s), None) => ("StringValue", s),
            (None, Some(b)) => ("BinaryValue", b),
            _ => return None,
        };
        out.insert(name.clone(), json!({"DataType": kind, field: value}));
    }
    // A header with no typed form has an unknown type.
    let untyped = m
        .headers
        .iter()
        .any(|(k, _)| !SYSTEM_ATTRS.contains(&k.as_str()) && !out.contains_key(k));
    (!untyped).then_some(out)
}

fn group_of(m: &Message) -> Option<&str> {
    m.key.as_deref().filter(|g| !g.is_empty())
}

fn fingerprint(m: &Message, attributes: &Map<String, Value>) -> String {
    sha256(&json!([
        String::from_utf8_lossy(&m.body),
        m.key,
        attributes,
        m.header("AWSTraceHeader"),
    ]))
}

/// Build a redrive plan from fetched DLQ messages. Pure: no network, no changes.
/// Fails for a bad URL, source and target naming the same queue, or a FIFO/standard mismatch.
/// In a FIFO queue, a message that cannot be copied also holds back the later messages of its
/// group, so their order is kept.
pub fn plan_redrive(
    source: &str,
    target: &str,
    msgs: &[Message],
    opts: &RedriveOptions,
) -> Result<RedrivePlan> {
    let (source, target) = (
        source.trim().trim_end_matches('/'),
        target.trim().trim_end_matches('/'),
    );
    let (source_id, fifo) = check_queues(source, target)?;
    let limit = opts.limit.unwrap_or(MAX_REDRIVE).clamp(1, MAX_REDRIVE) as usize;
    let mut plan = RedrivePlan {
        source: source.to_owned(),
        target: target.to_owned(),
        moves: Vec::new(),
        skipped: Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut blocked = HashSet::new();
    for (index, m) in msgs.iter().enumerate() {
        let skip = |reason: &str| Skipped {
            index,
            id: m.id.clone(),
            reason: reason.to_owned(),
        };
        let Some(id) = m.id.clone().filter(|id| !id.is_empty()) else {
            plan.skipped.push(skip("no message id"));
            continue;
        };
        if !seen.insert(id.clone()) {
            plan.skipped.push(skip("same message id as an earlier one"));
            continue;
        }
        if queue_id(&m.source).ok().as_ref() != Some(&source_id) {
            plan.skipped.push(skip("read from another queue"));
            continue;
        }
        let attributes = copy_attributes(m);
        let cannot = if m.ack.as_deref().is_none_or(str::is_empty) {
            Some("no receipt handle")
        } else if std::str::from_utf8(&m.body).is_err() {
            Some("body is not text")
        } else if fifo && group_of(m).is_none() {
            Some("no message group id")
        } else if attributes.is_none() {
            Some("attributes cannot be copied exactly")
        } else {
            None
        };
        if let Some(reason) = cannot {
            plan.skipped.push(skip(reason));
            if fifo {
                blocked.extend(group_of(m));
            }
        } else if opts.filter.as_ref().is_some_and(|f| !f.matches(m)) {
            plan.skipped.push(skip("does not match the filter"));
        } else if group_of(m).is_some_and(|g| blocked.contains(g)) {
            plan.skipped
                .push(skip("an earlier message of its group stays in the queue"));
        } else if plan.moves.len() >= limit {
            plan.skipped.push(skip("over the limit"));
        } else {
            plan.moves.push(PlannedMove {
                index,
                id,
                body_len: m.body.len(),
                fingerprint: fingerprint(m, &attributes.unwrap_or_default()),
            });
        }
    }
    Ok(plan)
}

/// Permission to run a redrive. Every part is required.
#[derive(Debug, Clone)]
pub struct RedriveGuard {
    /// The caller's write rules allow changing queues.
    pub allow_write: bool,
    /// Number of messages the user confirmed; must equal the plan's.
    pub confirmed_count: usize,
    /// [`RedrivePlan::digest`] of the plan the user reviewed.
    pub confirmed_digest: String,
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
/// [`REDRIVE_HOLD_SECS`]. Nothing is deleted. Pass the messages to [`plan_redrive`], then
/// [`execute_redrive`], which releases whatever it does not move. A receive that fails after
/// some messages were read is reported in [`Browsed::receive_error`]. A message delivered
/// twice is kept once, with its latest receipt handle.
pub async fn fetch_for_redrive(
    client: &SqsClient,
    source: &str,
    n: u32,
    wait: Duration,
) -> Result<Browsed> {
    let n = n.clamp(1, MAX_REDRIVE) as usize;
    let mut out = Browsed::default();
    while out.messages.len() < n {
        let want = u32::try_from(n - out.messages.len()).unwrap_or(10);
        let batch = match client
            .receive(source, want, wait, Some(REDRIVE_HOLD_SECS))
            .await
        {
            Ok(b) => b,
            Err(e) if out.messages.is_empty() => return Err(e),
            Err(e) => {
                out.receive_error = Some(format!("{e:#}"));
                break;
            }
        };
        let before = out.messages.len();
        for m in batch {
            match out
                .messages
                .iter_mut()
                .find(|o| m.id.is_some() && o.id == m.id)
            {
                Some(seen) => *seen = m,
                None => out.messages.push(m),
            }
        }
        // Empty, or nothing but repeats.
        if out.messages.len() == before {
            break;
        }
    }
    Ok(out)
}

/// One validated move, ready to send.
struct Outgoing<'a> {
    message: &'a Message,
    id: &'a str,
    handle: &'a str,
    send: SqsSend,
    attributes: Map<String, Value>,
}

/// The send request that reproduces `m` on the target queue. A FIFO target gets a new
/// deduplication id, fixed per source and message: reusing the original one would let SQS
/// silently discard the copy within its 5-minute window, while retrying a redrive still
/// cannot send the message twice within it.
fn send_for(source: &QueueId, fifo: bool, id: &str, m: &Message) -> SqsSend {
    SqsSend {
        body: m.text().into_owned(),
        group_id: m.key.clone(),
        dedup_id: fifo.then(|| {
            let of = json!([source.host, source.port, source.path, id]);
            format!("rigel-redrive-{}", sha256(&of))
        }),
        ..Default::default()
    }
}

/// Check every invariant of `plan` against `msgs`. No I/O.
fn validate<'a>(plan: &'a RedrivePlan, msgs: &'a [Message]) -> Result<(bool, Vec<Outgoing<'a>>)> {
    let (source_id, fifo) = check_queues(&plan.source, &plan.target)?;
    if plan.moves.len() > MAX_REDRIVE as usize {
        bail!("a redrive moves at most {MAX_REDRIVE} messages");
    }
    let (mut indexes, mut ids) = (HashSet::new(), HashSet::new());
    let mut out = Vec::with_capacity(plan.moves.len());
    for mv in &plan.moves {
        let mismatch = || anyhow::anyhow!("the plan does not match the fetched messages");
        let m = msgs.get(mv.index).ok_or_else(mismatch)?;
        let attributes = copy_attributes(m).ok_or_else(mismatch)?;
        let handle = m.ack.as_deref().filter(|h| !h.is_empty());
        let handle = handle.ok_or_else(mismatch)?;
        if !indexes.insert(mv.index)
            || !ids.insert(mv.id.as_str())
            || mv.id.is_empty()
            || m.id.as_deref() != Some(mv.id.as_str())
            || queue_id(&m.source).ok().as_ref() != Some(&source_id)
            || std::str::from_utf8(&m.body).is_err()
            || m.body.len() != mv.body_len
            || fingerprint(m, &attributes) != mv.fingerprint
            || fifo && group_of(m).is_none()
        {
            return Err(mismatch());
        }
        out.push(Outgoing {
            message: m,
            id: &mv.id,
            handle,
            send: send_for(&source_id, fifo, &mv.id, m),
            attributes,
        });
    }
    Ok((fifo, out))
}

/// Carry out `plan` for the messages it was built from. Refuses, before anything is sent,
/// unless the guard allows writes and confirms this exact plan and the plan matches the
/// messages. Each message's hold is renewed, then it is sent to the target and deleted from
/// the source only once the target acknowledged it. In a FIFO queue a message that does not
/// move stops the later ones of its group. Every message not moved is released back to the
/// source at once, and failures are listed in the report.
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
    if guard.confirmed_digest != plan.digest() {
        bail!("the redrive plan changed since it was confirmed; review it again");
    }
    let (fifo, moves) = validate(plan, msgs)?;
    let mut report = RedriveReport::default();
    let mut sent = HashSet::new();
    let mut blocked = HashSet::new();
    for mv in moves {
        let group = group_of(mv.message).filter(|_| fifo);
        let result = if group.is_some_and(|g| blocked.contains(g)) {
            Err("not sent: an earlier message of its group did not move".to_owned())
        } else {
            send_one(client, plan, &mv).await
        };
        match result {
            Err(why) => {
                blocked.extend(group);
                report.send_failed.push((mv.id.to_owned(), why));
            }
            Ok(()) => {
                sent.insert(mv.id);
                match client.delete(&plan.source, mv.handle).await {
                    Ok(()) => report.moved.push(mv.id.to_owned()),
                    Err(e) => report
                        .delete_failed
                        .push((mv.id.to_owned(), format!("{e:#}"))),
                }
            }
        }
    }
    let rest: Vec<Message> = msgs
        .iter()
        .filter(|m| !m.id.as_deref().is_some_and(|id| sent.contains(id)))
        .cloned()
        .collect();
    report.release_error = client
        .release(&plan.source, &rest)
        .await
        .err()
        .map(|e| format!("{e:#}"));
    Ok(report)
}

/// Renew the hold and send one message. `Ok` only when the target acknowledged it.
async fn send_one(client: &SqsClient, plan: &RedrivePlan, mv: &Outgoing<'_>) -> Result<(), String> {
    // An expired handle means someone else may have the message: do not send it.
    let hold = [(mv.id.to_owned(), mv.handle.to_owned())];
    client
        .change_visibility(&plan.source, &hold, REDRIVE_HOLD_SECS)
        .await
        .map_err(|e| format!("not sent: its hold could not be renewed: {e:#}"))?;
    let trace = mv.message.header("AWSTraceHeader");
    let id = client
        .send_with(&plan.target, &mv.send, mv.attributes.clone(), trace)
        .await
        .map_err(|e| format!("{e:#}"))?;
    if id.is_empty() {
        return Err("the send was not acknowledged with a message id".to_owned());
    }
    Ok(())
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

    fn typed(m: &mut Message, name: &str, attr: Value) {
        if let Some(s) = attr["StringValue"].as_str() {
            m.headers.push((name.to_owned(), s.to_owned()));
        }
        m.typed_attributes.push((name.to_owned(), attr));
    }

    #[test]
    fn attributes_keep_their_type_and_binary_value() {
        let mut m = msg("a", "body");
        m.headers = vec![
            ("SentTimestamp".into(), "1".into()),
            ("ApproximateReceiveCount".into(), "5".into()),
        ];
        typed(
            &mut m,
            "n",
            json!({"DataType": "Number.int", "StringValue": "7"}),
        );
        typed(
            &mut m,
            "b",
            json!({"DataType": "Binary", "BinaryValue": "AAH/"}),
        );
        assert_eq!(
            Value::Object(copy_attributes(&m).unwrap()),
            json!({
                "n": {"DataType": "Number.int", "StringValue": "7"},
                "b": {"DataType": "Binary", "BinaryValue": "AAH/"}
            })
        );
    }

    #[test]
    fn a_message_whose_attributes_cannot_be_copied_stays_in_the_queue() {
        let mut list = msg("a", "x");
        typed(
            &mut list,
            "l",
            json!({"DataType": "String", "StringListValues": ["v"]}),
        );
        let mut empty = msg("b", "x");
        typed(&mut empty, "e", json!({"DataType": "String"}));
        let mut untyped = msg("c", "x");
        untyped.headers.push(("trace".into(), "t".into()));
        let plan = plan_redrive(SRC, DST, &[list, empty, untyped], &Default::default()).unwrap();
        assert!(plan.moves.is_empty());
        for s in &plan.skipped {
            assert_eq!(s.reason, "attributes cannot be copied exactly");
        }
    }

    #[test]
    fn a_fifo_redrive_never_reuses_the_original_deduplication_id() {
        let (src, _) = check_queues("http://q/a.fifo", "http://q/b.fifo").unwrap();
        let (other, _) = check_queues("http://q/c.fifo", "http://q/b.fifo").unwrap();
        let mut m = msg("a", "body");
        m.key = Some("g".into());
        m.headers = vec![("MessageDeduplicationId".into(), "orig".into())];
        let id = send_for(&src, true, "a", &m).dedup_id.unwrap();
        assert!(id != "orig" && id != "a" && id.len() <= 128, "{id}");
        assert_eq!(send_for(&src, true, "a", &m).dedup_id.unwrap(), id);
        assert_ne!(send_for(&src, true, "b", &m).dedup_id.unwrap(), id);
        assert_ne!(send_for(&other, true, "a", &m).dedup_id.unwrap(), id);
        assert_eq!(send_for(&src, false, "a", &m).dedup_id, None);
    }

    fn guard(plan: &RedrivePlan) -> RedriveGuard {
        RedriveGuard {
            allow_write: true,
            confirmed_count: plan.moves.len(),
            confirmed_digest: plan.digest(),
        }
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
            ..guard(&plan)
        };
        assert!(execute_redrive(&c, &plan, &msgs, blocked).await.is_err());
        let wrong = RedriveGuard {
            confirmed_count: 2,
            ..guard(&plan)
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
        let g = guard(&plan);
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
        let rel = released(&server).await;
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
        let g = guard(&plan);
        let r = execute_redrive(&client(&server), &plan, &msgs, g)
            .await
            .unwrap();
        assert_eq!(r.moved, ["b"]);
        assert_eq!(r.send_failed.len(), 1);
        assert!(r.send_failed[0].1.contains("AccessDenied"));
        let del = calls(&server, "DeleteMessage").await;
        assert_eq!(del.len(), 1);
        assert_eq!(del[0]["ReceiptHandle"], "R-b");
        let rel = released(&server).await;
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
        assert_eq!(got.messages.len(), 1);
        let rec = calls(&server, "ReceiveMessage").await;
        assert_eq!(rec[0]["VisibilityTimeout"], REDRIVE_HOLD_SECS);
        assert!(calls(&server, "DeleteMessage").await.is_empty());
    }

    #[test]
    fn other_spellings_of_the_same_queue_are_refused() {
        let o = RedriveOptions::default();
        let a = "https://sqs.us-east-1.amazonaws.com/1/q";
        for b in [
            "https://sqs.us-east-1.amazonaws.com/1/q/",
            "https://SQS.US-EAST-1.amazonaws.com/1/q",
            "https://sqs.us-east-1.amazonaws.com:443/1/q",
            "https://queue.amazonaws.com/1/q",
        ] {
            assert!(plan_redrive(a, b, &[], &o).is_err(), "{b}");
        }
        assert!(plan_redrive("http://q/a.fifo/", "http://q/b", &[], &o).is_err());
    }

    /// The release calls, without the per-message hold renewals.
    async fn released(server: &MockServer) -> Vec<Value> {
        let mut all = calls(server, "ChangeMessageVisibilityBatch").await;
        all.retain(|c| c["Entries"][0]["VisibilityTimeout"] == 0);
        all
    }

    /// A target that accepts everything.
    async fn accepting() -> MockServer {
        let server = MockServer::start().await;
        mount(&server, "SendMessage", r#"{"MessageId":"new"}"#).await;
        mount(&server, "DeleteMessage", "{}").await;
        mount(&server, "ChangeMessageVisibilityBatch", "{}").await;
        server
    }

    #[tokio::test]
    async fn a_redrive_sends_exactly_what_was_received() {
        let server = accepting().await;
        mount(
            &server,
            "ReceiveMessage",
            r#"{"Messages":[{"MessageId":"a","ReceiptHandle":"R-a","Body":"x",
            "Attributes":{"MessageGroupId":"g","MessageDeduplicationId":"orig","AWSTraceHeader":"Root=1"},
            "MessageAttributes":{
                "b":{"DataType":"Binary","BinaryValue":"AAH/"},
                "n":{"DataType":"Number","StringValue":"7"}}}]}"#,
        )
        .await;
        let c = client(&server);
        let got = fetch_for_redrive(&c, "http://q/dlq.fifo", 1, Duration::ZERO)
            .await
            .unwrap();
        let plan = plan_redrive(
            "http://q/dlq.fifo",
            "http://q/t.fifo",
            &got.messages,
            &Default::default(),
        )
        .unwrap();
        let r = execute_redrive(&c, &plan, &got.messages, guard(&plan))
            .await
            .unwrap();
        assert_eq!(r.moved, ["a"]);
        let sent = &calls(&server, "SendMessage").await[0];
        assert_eq!(
            sent["MessageAttributes"],
            json!({
                "b": {"DataType": "Binary", "BinaryValue": "AAH/"},
                "n": {"DataType": "Number", "StringValue": "7"}
            })
        );
        assert_eq!(sent["MessageGroupId"], "g");
        assert_ne!(sent["MessageDeduplicationId"], "orig");
        assert_eq!(
            sent["MessageSystemAttributes"]["AWSTraceHeader"]["StringValue"],
            "Root=1"
        );
    }

    #[tokio::test]
    async fn a_changed_plan_or_changed_messages_send_nothing() {
        let server = accepting().await;
        let c = client(&server);
        let msgs = [msg("a", "x"), msg("b", "y")];
        let plan = plan_redrive(SRC, DST, &msgs, &Default::default()).unwrap();
        // Same size, another target than the one confirmed.
        let mut other = plan.clone();
        other.target = "http://q/1/elsewhere".into();
        assert!(
            execute_redrive(&c, &other, &msgs, guard(&plan))
                .await
                .is_err()
        );
        // Plans that are confirmed as they are but break an invariant.
        let edits: [fn(&mut RedrivePlan); 5] = [
            |p| p.moves[1].index = 9,
            |p| p.moves[1] = p.moves[0].clone(),
            |p| p.moves[1].id = "z".into(),
            |p| p.target = format!("{}/", p.source),
            |p| p.target = "http://q/1/orders.fifo".into(),
        ];
        for edit in edits {
            let mut bad = plan.clone();
            edit(&mut bad);
            assert!(execute_redrive(&c, &bad, &msgs, guard(&bad)).await.is_err());
        }
        // Messages other than the planned ones.
        let changed = [msg("a", "x"), msg("b", "Z")];
        let mut unacked = msgs.clone();
        unacked[1].ack = None;
        for other in [&changed[..], &unacked[..], &msgs[..1]] {
            assert!(
                execute_redrive(&c, &plan, other, guard(&plan))
                    .await
                    .is_err()
            );
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_send_without_a_message_id_deletes_nothing() {
        let server = MockServer::start().await;
        mount(&server, "SendMessage", "<html>ok</html>").await;
        mount(&server, "ChangeMessageVisibilityBatch", "{}").await;
        let msgs = [msg("a", "x")];
        let plan = plan_redrive(SRC, DST, &msgs, &Default::default()).unwrap();
        let r = execute_redrive(&client(&server), &plan, &msgs, guard(&plan))
            .await
            .unwrap();
        assert_eq!(r.send_failed.len(), 1);
        assert!(calls(&server, "DeleteMessage").await.is_empty());
    }

    #[tokio::test]
    async fn an_expired_hold_is_not_sent_or_deleted() {
        let server = MockServer::start().await;
        mount(
            &server,
            "ChangeMessageVisibilityBatch",
            r#"{"Failed":[{"Id":"m0","Code":"MessageNotInflight"}]}"#,
        )
        .await;
        let msgs = [msg("a", "x")];
        let plan = plan_redrive(SRC, DST, &msgs, &Default::default()).unwrap();
        let r = execute_redrive(&client(&server), &plan, &msgs, guard(&plan))
            .await
            .unwrap();
        assert!(r.send_failed[0].1.contains("MessageNotInflight"));
        assert!(r.release_error.is_some());
        assert!(calls(&server, "SendMessage").await.is_empty());
        assert!(calls(&server, "DeleteMessage").await.is_empty());
        let renew = &calls(&server, "ChangeMessageVisibilityBatch").await[0];
        assert_eq!(renew["Entries"][0]["VisibilityTimeout"], REDRIVE_HOLD_SECS);
    }

    #[tokio::test]
    async fn a_failed_fifo_send_holds_back_the_rest_of_its_group_only() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("x-amz-target", "AmazonSQS.SendMessage"))
            .respond_with(FailFor("bad"))
            .mount(&server)
            .await;
        mount(&server, "DeleteMessage", "{}").await;
        mount(&server, "ChangeMessageVisibilityBatch", "{}").await;
        let fifo = |id: &str, body: &str, group: &str| {
            let mut m = msg(id, body);
            m.source = "http://q/d.fifo".into();
            m.key = Some(group.into());
            m
        };
        let msgs = [
            fifo("a", "bad", "g1"),
            fifo("b", "next", "g1"),
            fifo("c", "other", "g2"),
        ];
        let plan = plan_redrive(
            "http://q/d.fifo",
            "http://q/t.fifo",
            &msgs,
            &Default::default(),
        )
        .unwrap();
        let r = execute_redrive(&client(&server), &plan, &msgs, guard(&plan))
            .await
            .unwrap();
        assert_eq!(r.moved, ["c"]);
        assert_eq!(r.send_failed.len(), 2);
        assert_eq!(calls(&server, "SendMessage").await.len(), 2);
        let rel = released(&server).await;
        assert_eq!(rel[0]["Entries"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_stuck_fifo_message_holds_back_its_group_in_the_plan() {
        let fifo = |id: &str, group: &str| {
            let mut m = msg(id, "x");
            m.source = "http://q/d.fifo".into();
            m.key = Some(group.into());
            m
        };
        let mut stuck = fifo("a", "g1");
        stuck.ack = None;
        let msgs = [stuck, fifo("b", "g1"), fifo("c", "g2"), fifo("c", "g2")];
        let plan = plan_redrive(
            "http://q/d.fifo",
            "http://q/t.fifo",
            &msgs,
            &Default::default(),
        )
        .unwrap();
        assert_eq!(plan.moves.len(), 1);
        assert_eq!(plan.moves[0].id, "c");
        assert_eq!(plan.skipped.len(), 3);
    }

    #[tokio::test]
    async fn fetch_keeps_the_latest_handle_and_reports_a_later_failure() {
        let server = MockServer::start().await;
        for body in [
            r#"{"Messages":[{"MessageId":"a","ReceiptHandle":"R1","Body":"x"}]}"#,
            r#"{"Messages":[{"MessageId":"a","ReceiptHandle":"R2","Body":"x"},
                {"MessageId":"b","ReceiptHandle":"R3","Body":"y"}]}"#,
        ] {
            Mock::given(header("x-amz-target", "AmazonSQS.ReceiveMessage"))
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .up_to_n_times(1)
                .mount(&server)
                .await;
        }
        Mock::given(header("x-amz-target", "AmazonSQS.ReceiveMessage"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let got = fetch_for_redrive(&client(&server), SRC, 5, Duration::ZERO)
            .await
            .unwrap();
        let handles: Vec<_> = got.messages.iter().filter_map(|m| m.ack.clone()).collect();
        assert_eq!(handles, ["R2", "R3"]);
        assert!(got.receive_error.is_some());
    }
}
