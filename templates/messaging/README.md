# Messaging

Event-driven apps are tested at their brokers: publish what starts a flow, wait for what the
app publishes back.

| Request | Shows |
|---|---|
| `01 Kafka: publish an event` | a Kafka item that produces one record with a per-run key |
| `02 Kafka: wait for that record` | a Kafka item that consumes until the key matches |
| `03 The API call publishes an event` | `rigel.messages.listen`, call the API, `rigel.messages.waitFor` |
| `04 SQS: send a job` | a message item that sends to an SQS queue |
| `05 SQS: wait for that job` | wait with Receive semantics (see below) |

Connections are files in `connections/messaging/`, shared through git, with no credentials:
`events.toml` (Kafka) and `jobs.toml` (SQS, keys named by `access_key_id_var` and
`secret_access_key_var`).

## Connect your brokers

1. Pick the `local` environment and set `kafka_brokers`, `jobs_queue_url` and `base_url`
   (your app). For LocalStack, uncomment `endpoint` in `connections/messaging/jobs.toml`.
2. Sign in to `jobs` once: the desktop app asks and keeps the keys in the OS keychain; in CI
   set `RIGEL_SECRET_AWS_ACCESS_KEY_ID` and `RIGEL_SECRET_AWS_SECRET_ACCESS_KEY`.
3. Run it: `rigel run . -e local`

Without a broker, each item says what is missing: `connect your Kafka: nothing answers on
localhost:9092`, or `Sign in to jobs ...` for SQS. Nothing hangs.

## Reading never steals messages

- Kafka reads (items and `waitFor`) never remove anything; other consumer groups see the same
  records.
- SQS has no peek. A wait takes (deletes) only the message it matched, the test's own, and
  releases every other message it received at once (visibility 0), so your app's consumers
  still get them. Each receive does raise a message's receive count.
- The desktop app never watches a cloud queue: its Receive tab reads N messages once and
  releases them.
- Publishing in an environment named like production needs `--allow-prod-publish`.
