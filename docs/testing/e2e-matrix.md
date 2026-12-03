# End-to-end coverage matrix

Every behaviour has a passing test and a matching `_fails_correctly` test that proves a wrong server answer is
reported as failed: exit code 1, the failed test and its message in the run result, `stats.tests_failed`, the
JUnit `<failure>` and the HTML report (CLI), or a red test with failure text and counts in the window (desktop).
Servers are in `crates/rigel-testkit` (no network). Status: P = passes, I = ignored (bug), O = opt-in / not possible offline.
Service suite: real Docker services, `scripts/test-services.sh test` (`crates/rigel-cli/tests/e2e_services.rs`, gated by `RIGEL_TEST_SERVICES=1`).

CLI files: `crates/rigel-cli/tests/e2e_*.rs` (`e2e_negative.rs` holds the pairs). Desktop: `apps/rigel-desktop/src/e2e_tests/`.

| Type | Option | Pass test | Fail test | CLI | Desktop |
|---|---|---|---|---|---|
| HTTP | status | `http_status_passes` | `http_status_fails_correctly` | P | P |
| HTTP | JSON field, header, cookies, gzip | `http_json_field_*`, `http_header_*`, `http_cookies_*`, `http_gzip_*` | same, `_fails_correctly` | P | P (json) |
| HTTP | body json, raw, urlencoded, multipart (files), binary, graphql | `http_body_*_passes` | `http_body_*_fails_correctly` | P | P |
| HTTP | query params, redirects on/off, timeout | `http_query_params_*`, `http_redirect_follow_*`, `http_timeout_*` | `_fails_correctly` | P | P |
| HTTP | TLS verify, CA bundle, min TLS, mTLS, proxy, HTTP version | `e2e_settings.rs` | rejected cert / wrong CA | P | P (verify) |
| HTTP | collection-level `[network]` | `collection_level_network_settings_apply_to_every_request` | - | P (fixed) | - |
| Auth | basic, bearer, api key (header, query), digest, jwt, SigV4, OAuth2 | `auth_*_passes`, `http_auth_*_passes` | `auth_*_fails_correctly` | P | P |
| Auth | hawk, oauth1, akamai, asap, NTLM, grants, token cache | `e2e_auth.rs` | wrong secret cases | P | - |
| Scripts | Chai, variables, JS and Python tests | `script_*_passes` | `script_*_fails_correctly` | P | P |
| Scripts | thrown error, syntax error, async reject | `script_error_fails_correctly`, `e2e_negative_space.rs` | same | P | - |
| Scripts | unhandled rejection after tests | `an_unhandled_error_after_the_test_body_is_not_swallowed` | - | P (fixed) | - |
| Runner | iterations, CSV/JSON data, bail, delay, retries, quarantine | `runner_*_passes` | `runner_*_fails_correctly` | P | P |
| Runner | parallel, shard, folder selection, before/after-all, seed | `e2e_runner.rs` | exit-code cases | P | P (folder) |
| Runner | data file rows drive iterations (desktop) | `runner_data_file_rows_drive_the_iterations` | - | - | P (fixed) |
| Reports | JSON, JUnit, HTML, markdown, console | `e2e_runner.rs`, `assert_fails_correctly` | failure present in each | P | - |
| Exit codes | 0 green, 1 test failure, 2 usage, 4 config | `exit_codes_are_*` | - | P | - |
| Trust, policy | restricted, trusted, policy deny | `e2e_scripts.rs`, `e2e_runner.rs` | refusal asserts | P | - |
| WebSocket | frames, close code, subprotocol, connect failure | `websocket_echo_passes` | `websocket_connect_fails_correctly` | P | P |
| SSE | events, reconnect, last-event-id, bad status | `sse_stream_passes` | `sse_stream_fails_correctly` | P | P |
| Socket.IO, GraphQL subs | events, subscribe, error | `graphql_subscription_passes` | `graphql_subscription_fails_correctly` | P | P |
| gRPC | unary, server/client/bidi streaming, metadata, reflection | `grpc_*_passes` | `grpc_unary_fails_correctly`, deadline, unreachable | P | P (unary, reflection) |
| Redis | publish and waitFor | `redis_publish_and_wait_passes` | `redis_wait_for_a_missing_message_fails_correctly` | P | - |
| NATS | publish and waitFor | `nats_publish_and_wait_passes` | `nats_wait_for_a_wrong_value_fails_correctly` | P | - |
| SQS/SNS, Pub/Sub, Service Bus | - | - | - | O (no fake broker crate) | O |
| MQTT, AMQP (RabbitMQ) | publish and waitFor, real broker | `mqtt_real_publish_and_wait_passes`, `amqp_real_publish_and_wait_passes` | `*_real_wait_for_a_missing_message_fails_correctly` | P (service suite) | - |
| Redis, NATS (real servers) | publish and waitFor | `redis_real_*_passes`, `nats_real_*_passes` | `redis_real_wait_for_a_missing_message_fails_correctly`, `nats_real_wait_for_a_wrong_value_fails_correctly` | P (service suite) | - |
| Kafka (real broker) | `pm.messages` publish and waitFor, `rigel kafka produce/consume`, saved kafka items | `kafka_real_produce_and_wait_passes`, `kafka_real_cli_produce_then_consume_passes`, `saved_kafka_items_passes` | `kafka_real_wait_for_a_missing_message_fails_correctly`, `kafka_real_cli_consume_a_missing_message_fails_correctly` (I, bug 6), `saved_kafka_item_consume_nothing_fails_correctly` | P (service suite) | - |
| Saved message and db items (real) | amqp message item, postgres and mysql db items via `rigel run` | `saved_message_items_passes`, `saved_db_items_pass` | `saved_message_item_wait_timeout_fails_correctly`, `saved_db_item_wrong_row_fails_correctly` | P (service suite) | - |
| Database (SQLite) | `pm.db.one/query`, read-only guard | `db_query_passes`, `db_read_only_guard_passes` | `db_row_mismatch_fails_correctly`, `db_read_only_guard_fails_correctly` | P | P |
| Database (Postgres, MySQL) | `pm.db.one/query`, row mismatch, read-only guard | `postgres_real_*_passes`, `mysql_real_*_passes` | `*_real_row_mismatch_fails_correctly`, `*_real_read_only_guard_fails_correctly` | P (service suite) | O |
| SQL Server, MongoDB, SQS/SNS (LocalStack) | - | - | - | O (not in the stack: memory budget) | O |
| Mail, webhook capture | wait for message | - | - | not covered yet | - |

## Negative space (a broken server or test that still showed green)

Found as bugs, now fixed; each has a regression test.

- `rigel run --folder <missing>` was green with nothing run (bug 2): now exit 2 naming the folder.
- `rigel run -d <header-only.csv>` was green with nothing run (bug 3): now exit 2.
- A floating `Promise.reject` in a script was swallowed (bug 4): now a script error.
- Desktop runner ignored a data file's row count (bug 5): fixed (0 = one iteration per row).
- `rigel kafka consume -n 1 --contains X` exits 0 and prints `read 1 message(s)` when nothing matched (bug 6, service suite): open.
- By design: a request with no test and a 500 response is green (the 500 shows in the report; asserted by
  `a_request_without_any_test_is_green_even_when_the_server_answers_500`).
