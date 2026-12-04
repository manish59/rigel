# 0024: Cloud queues are read with "Receive N" and released at once, never watched

Date: 2026-12-04. Status: accepted (owner decision, option (a) of audit item P0-09 / MSG-01).

## Context

SQS, Azure Service Bus and Google Pub/Sub have no true peek. Every receive hides the message
from the app's own consumers for the visibility timeout, lock duration or ack deadline, and
raises its receive or delivery count. The desktop messaging view polled these queues
continuously while "watching", so each message was received again every visibility period
and eventually went to the dead-letter queue. `pm.messages` waits on `sqs:` and the CLI
receive commands deleted (acked, completed) every message they read, including the ones that
did not match the filter. AMQP was fixed separately (`AmqpConsume::peek`, never acked).

Options put to the owner: (a) an explicit "Receive N" action that warns about receive counts
and releases the messages at once; (b) keep watching but hold messages invisible while the
view is open; (c) watch only a test-owned subscription or queue. The owner chose (a) for
queues.

## Decision

- **Desktop: no watch on SQS, Pub/Sub or Service Bus.** The read sub-tab is called
  **Receive**. It reads up to N messages once (default 10, at most 50,
  `rigel_queues::MAX_BROWSE`), shows them in Received and releases them at once. A one-line
  warning above it says that receiving raises each message's receive/delivery count and can
  push messages toward the dead-letter queue. The primary action is "Receive"; the session
  refuses to start a watch loop on these sources.
- **Release, never delete.** SQS: `ChangeMessageVisibilityBatch` with `VisibilityTimeout 0`
  (ten per call); the receive itself asks for a 30 s visibility timeout, so a failed release
  hides messages for 30 s, not the queue default (up to 12 h). Service Bus: abandon (unlock,
  `PUT .../messages/{id}/{lockToken}`). Pub/Sub: `modifyAckDeadline` with
  `ackDeadlineSeconds 0`. A failed release is shown as an error line naming the messages and
  saying they stay hidden until the timeout or lock expires.
- **Service Bus has no browse peek here.** Service Bus does offer a non-destructive
  peek (browse) that neither locks nor counts, but only over AMQP 1.0 (the
  `com.microsoft:peek-message` management operation). Rigel's client uses the REST API, which
  only has peek-lock. Adding an AMQP 1.0 client is a new dependency, so Service Bus uses
  Receive N + abandon like the others. Revisit if an AMQP 1.0 client is added.
- **Waits take only the match.** `wait_for_message` now ends with `MessageSource::settle`:
  queue consumers (SQS, Pub/Sub, Service Bus) delete / ack / complete only the matching
  message and release every other message they received during the wait. Unread messages
  buffered from the last batch are released too and dropped from the buffer. Stream readers
  and topics keep the old behaviour (default `settle` does nothing). This applies to
  `pm.messages` waits on `sqs:` and to `rigel sqs receive`, `rigel pubsub pull` and
  `rigel servicebus receive`; `--keep`, `--no-ack` and `--no-complete` now mean "take
  nothing, release everything".
- **The script contract is unchanged.** Deleting the matching message stays the default for
  `pm.messages` waits (test semantics: a matched message is not seen twice). Making that
  deletion opt-in would need a new field in the `pm.messages` contract and is left open.

## Consequences

- Viewing a cloud queue no longer drives messages to the dead-letter queue by itself; each
  explicit Receive still raises the count by one, and the warning says so.
- A wait still raises the receive count of the non-matching messages it sees once per wait
  (`rigel sqs receive --count 3` can see the same message up to three times).
- If a wait is cancelled in the middle of an HTTP receive, the messages of that in-flight
  response are not tracked and come back only when their visibility timeout expires.
- Topics are not covered by this decision: SNS is publish only; Pub/Sub topics are read
  through subscriptions (Receive N covers those). The audit's option (c), a test-owned
  subscription or queue fanned out from the app's topic, is still open.
