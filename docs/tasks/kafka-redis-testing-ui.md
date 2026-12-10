# Kafka and Redis testing UI (lane K2)

Rule: build what a tester needs to check their own app's behaviour; leave cluster admin to
dedicated tools. The engine side (message matching, `expect = "none"`, `pm.redis`, Redis
consumer groups, host aliases) is already on main. This lane is the desktop UI for it.

## Owns

- `apps/rigel-desktop/src/panels/response/happened.rs` (merged event list) and its use in
  `timeline.rs`, `exec.rs`, `panels/netlog/model.rs`, `panels/runs/view.rs`.
- `apps/rigel-desktop/src/panels/protocols/kafka/**` (produce format, watch, timeline tab).
- `apps/rigel-desktop/src/panels/protocols/messaging/{keys,watch}.rs` and the Messaging tab
  wiring (`mod.rs`, `tab.rs`), plus `Primary::ReadKeys` in `protocols/model.rs`.

## Built

1. **What happened.** One list of HTTP calls, Kafka messages produced or seen, Redis
   changes and other script steps (database, mail, webhook) in time order, with offsets and
   clock times. Shown in the response Timeline tab (top section), in a new Timeline tab on
   Kafka and Redis/messaging requests, and as a tag plus offset column in the run history
   Timeline. Steps are placed by their `at_ms` (from the start of the request's execution).
2. **Watch from now.** A toggle on the Kafka and live messaging Message tab. On Send it
   starts a listener from the latest offset (or the Subscribe target for Redis pub/sub and
   streams), waits a short lead, then sends. New messages land in Consumed or Received with
   key, headers, value, partition, offset and time. The Consume tab's filters apply.
3. **Redis keys.** A read-only Keys tab (string, hash, list, set, zset, stream, with TTL, size
   and a value preview) and a Watch keys field on the Message tab: the keys are read before
   and after each publish and the difference shows in Key changes. Every command passes the
   console read-only guard, so no write is possible whatever the connection policy says.
4. **Kafka produce format.** Text, JSON, Avro, Protobuf or JSON Schema. The schema formats encode with the
   subject's latest schema in the Schema Registry and refuse a subject of the other format.

## Not done

- Protobuf message choice (the first message of the schema is used).
- Watch from now during a collection run: the run's steps already appear in the timeline.
- Redis key diff around a collection run (only around a send from the tab).
