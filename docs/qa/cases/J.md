# QA cases J — messaging and streaming

Tests live in `apps/rigel-desktop/src/e2e_tests/qa_messaging.rs` and `qa_kafka.rs`. They drive
the standalone Messaging and Kafka views: the tests type the broker address into the
`field-Address` / `kafka-brokers` box. These are the same widgets the Tool sheets use.

The protocol tabs hosted in the main window (the `proto_tab.rs` request bar) are not
click-tested yet.

Live cases need `RIGEL_TEST_SERVICES=1` and the testenv brokers. `RIGEL_TEST_*_URL` overrides
the ports.

Screenshots will go in `docs/qa/screenshots/J/` (pending the `--qa` harness).

| ID | Preconditions | Steps | Expected | Screenshots |
|---|---|---|---|---|
| J1.1 | RabbitMQ (live); queue declared during setup | Pick AMQP, enter Address, User and Secret; Subscribe tab: Listen on the queue, click Start; Publish tab: send a payload to the queue | The message arrives in the live log | `J1.1-amqp-sub`, `J1.1-amqp-pub` |
| J1.2 | RabbitMQ | Publish to an exchange with a routing key | Manual | `J1.2-exchange` |
| J1.3 | RabbitMQ, wrong password | Click Start | Refused, and the error never shows the password | `J1.3-auth` |
| J1.4 | RabbitMQ | Subscribe to a queue that does not exist | Fails and names the queue. Rigel does not create it (see the decisions) | `J1.4-missing-queue` |
| J2.1–J2.3 | Kafka (live) | Click Connect; on the Produce tab, send with a key; on the Consume tab, pick Earliest and click Start | The produced report shows the record; Consume receives it | `J2.1-connect`, `J2.2-produce`, `J2.3-consume` |
| J2.4 | Kafka | Topics tab: list and create a topic | Manual | `J2.4-topics` |
| J2.5 | Kafka | Groups tab: list the consumer groups and their lag | Manual | `J2.5-groups` |
| J2.6 | Nothing listening | Click Connect | Fails with a message | `J2.6-down` |
| J3.1 | Redis (live) | Subscribe to a channel, then publish to it | The message arrives | `J3.1-redis` |
| J4.1 | Mosquitto (live) | Subscribe to a topic, then publish to it | The message arrives | `J4.1-mqtt` |
| J4.2 / J5.3 | Nothing listening | Click Start | Fails with a message; the UI stays usable | `J4.2-down` |
| J5.1 | In-process NATS (always runs) | Subscribe, then publish | The message arrives | `J5.1-nats` |
| J5.2 | NATS (live) | Same as J5.1 | Same as J5.1 | — |
| J6.1 | SQS, Pub/Sub or Service Bus | Receive N messages, then release them | Blocked: no emulators in testenv (zero budget) | — |
| J7.1 | Request with `pm.messages.listen`, `publish`, `waitFor` (NATS) | Send in the desktop app (or Runs / the Runner) | Passes: the same `rigel-hubs` backend as `rigel run`, values from the active environment; in a production environment a script's publish is refused, naming production | gpui test `qa_database::qa_j7_pm_messages_in_desktop_send_passes`; unit test `exec::tests::hubs_follow_trust_and_production` |
| J7.2 | CLI | `rigel run` with `pm.messages` | Covered by `rigel-cli/tests/e2e_services.rs`. Not re-run here because its ports are hard-coded to the main testenv stack | — |
