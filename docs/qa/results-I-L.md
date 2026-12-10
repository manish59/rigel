# QA results — suites I to L (2026-12-04)

Case definitions are in `docs/qa/cases/{I,J,K,L}.md`.

## How the tests were run

- Tests: `apps/rigel-desktop/src/e2e_tests/qa_*.rs`.
- Local cases always run.
- Live cases ran against a separate compose project, `rigel-qa`, with remapped ports. Every live
  case (`qa_` filter, threaded) passed twice in a row.

## Summary

| | Cases | Pass | Fixed | Fail | Needs decision | Manual | Blocked |
|---|---|---|---|---|---|---|---|
| I databases | 62 | 55 | 3 | 0 | 2 | 2 | 0 |
| J messaging | 19 | 12 | 1 | 0 | 1 | 4 | 1 |
| K protocols | 18 | 16 | 0 | 0 | 0 | 2 | 0 |
| L capture and traffic | 25 | 23 | 0 | 0 | 0 | 2 | 0 |
| **Total** | **124** | **106** | **4** | **0** | **3** | **10** | **1** |

Case ranges such as I2.1–I2.6 count every case in the range.

**The connection model is being redesigned.** All I cases, J7 and L5.4 must be re-done after
the redesign. J, K and L1–L4 type addresses straight into their views and do not depend on it.

**Screenshots:** none taken. They are pending the `--qa` harness from the A–H lane. The names
are listed in the case files.

**Harness note for the A–H lane:** gpui 0.2.2 never clears `debug_bounds` between frames. A
control drawn once stays "found" after it is hidden. To check that something disappeared,
assert on view state.

## Bugs fixed

| Bug | Root cause | Fix |
|---|---|---|
| A recent collection showed as Restricted while trusts ran in parallel (found in I11.1) | `TrustStore` used one shared temp file name and an unlocked read-modify-write, so two trusts lost each other's entries | 9420d69 `workspace: fix lost trust entries when two trusts race`, with regression test `concurrent_trust_keeps_every_entry` |
| RabbitMQ exited on boot on a fresh volume (J1.1) | `.erlang.cookie` was unreadable (`eacces`) | a6839ee `testenv: fix RabbitMQ exiting on boot with an unreadable cookie` (sets `RABBITMQ_ERLANG_COOKIE`) |
| Mongo seed in `scripts/test-services.sh` was refused (I6.1) | A delete with an empty filter needs `"all": true` | Included in 6eb3475 |
| Database window: clicking Mark prod and then Writes allowed quickly left a read-only connection under a "Writes allowed" button, and the confirmed write was refused (I4.8, found as a flaky live I2/I3/I5 run) | The second toggle's reconnect was skipped while the first was still opening, and the first finished with the old settings | ae45531 `database: fix stale connection after quick prod and writes toggles`, with regression test `qa_i4_quick_prod_and_writes_toggles_reconnect` (verified to fail without the fix) |
| BUG-001 (2026-12-09): a database query always ran on the last connection created | The tab re-bound itself to each newly saved connection and the run re-read the selection | `open_saved` keeps the query's connection; `launch` takes the connection it was started for; the selection is saved with the query. Regression test `the_selected_connection_answers_not_the_last_created` (`panels/database/tests_bugs.rs`) |
| BUG-002 (2026-12-09): "Turn on Allow writes" pointed at a button labelled "Read-only"; the DELETE still did not run | Writes are per connection session and the statement ran on another one; the control had different words | Toolbar switch "Writes: off / on" (tooltip "Allow statements that write, for this session only"); the refusal offers "Allow writes for this session", which enables the refused connection and re-runs (production keeps the typed confirmation); errors copyable. Regression test `allow_writes_in_the_error_runs_the_write` |
| BUG-003 (2026-12-09): no Params in the SQL query tab, scripts ignored | The editor's Run sent raw text | Item Run: pre-request script, Params bound through `db_bind`, statement, tests; Params table; "Turn {{name}} into a parameter"; params kept on save. Regression test `params_bind_variables_and_survive_save` |
| BUG-005 (2026-12-09): connections created from a query tab not saved or no feedback | Same re-binding as BUG-001; Save gave no message | Each create writes its own file; Save says "Saved connections/databases/<name>.toml; user and password in the keychain", with a Reveal link and "stored in keychain ✓" in the edit form. Regression test `each_created_connection_gets_its_file_and_says_so` |
| BUG-015 (2026-12-09): windows are squeezed and cannot all be resized | One OS window whose size was never saved; tool sheets had fixed sizes and fixed inner widths | The main window's bounds (and maximized) are saved in settings and restored, clamped to the current screens; every tool sheet resizes by any edge or corner (drawers by the left edge), never below 480x320, never above 96 % x 92 % of the window, and each kind remembers its size; Connections grid scrolls sideways instead of cutting columns. Regression tests `window_size::tests::*` (round trip, clamping, minimums, drag math) |
| BUG-022 (2026-12-09): the Kafka request's Connection tab crammed every field into one row | The tool window's row layout was reused in the tab | In a tab the Connection sub-tab is a labelled vertical form (Brokers, Security, SASL fields, Schema Registry URL) with helper text, status beside the connection choice and no second Connect; the connection choice reads "Custom for this request" or "Use a saved connection: <name>" with values and "Edit in Connections"; Messaging connection fields and gRPC TLS fields are labelled one per row. Regression test `kafka_connection_tab_is_a_labelled_form` (bounds at 900 and 760 px) |
| BUG-023 (2026-12-09): no visible way to unhide a folder hidden from the tree | Only a faint footer link that unhid everything | Toast "<name> hidden from the tree" with Undo; footer control "N hidden · Show…" opens a Hidden folders list (Show one, Show all); also in the project's right-click menu ("Hidden folders…"), View > Hidden Folders… and the palette ("Show hidden folders…"). Regression tests `hide_from_the_tree_can_be_undone_from_the_toast`, `hidden_folders_list_shows_one_folder_at_a_time` |

## Needs decision

1. **`pm.db` and `pm.messages` are not available in desktop sends or Runs (I10.1, I10.2, J7.1).**
   - What happens: `SendOptions::db` and `messages` are never set in the desktop. Scripts get
     "pm.db is not available: no databases are enabled for this run".
   - Impact: the testenv collection's own `01-sql` tests fail when opened in the desktop app.
   - Where it works today: the working hubs (`DbHub`, `MessageHub`) live in the `rigel-cli`
     binary.
   - Recommendation: move them into a shared crate (or `rigel-app-core`) and wire them into
     `exec.rs` and `runs/exec.rs`. This fits the connection redesign.
   - Tests: `qa_i10_*` are `#[ignore]` with the reason.
2. **AMQP subscribe never declares the queue (J1.4).**
   - What happens: a missing queue fails and names the queue. The profile format already has
     `declare = true`, which the CLI uses, but the desktop UI has no control for it.
   - Recommendation: keep "no infrastructure created by default" and expose the profile's
     `declare` option as an opt-in in the new connection editor.
3. **UX note: NoSQL needs JSON statements.** In the Database window, Mongo, Redis and Dynamo
   take `SELECT {json}` / `UPDATE {json}`. That works but is hard to discover. Consider
   per-engine starters in the redesign.

## Results

The screenshot folder is "pending" for every row.

| Case | Title | Test | Result | Notes |
|---|---|---|---|---|
| I1.1–I1.4 | New, edit, duplicate, delete a connection | `qa_i1_new_edit_duplicate_delete` | pass | |
| I1.5 | Save with no name | `qa_i1_save_without_name_fails_correctly` | pass | |
| I1.6 | Copy from another collection | `qa_i1_copy_from_another_collection` | pass | |
| I2.1–I2.6 | Postgres engine script | `qa_i2_live_postgres_engine_script` | pass | flake fixed by ae45531 |
| I2.7, I2.8, I3.7 | Wrong password; server down | `qa_i2_i3_live_wrong_password_and_down_fail_correctly` | pass | |
| I3.1–I3.6 | MySQL engine script | `qa_i3_live_mysql_engine_script` | pass | |
| I4.1–I4.5 | SQLite engine script | `qa_i4_sqlite_engine_script` | pass | |
| I4.6 | Missing SQLite file | `qa_i4_sqlite_missing_file_fails_correctly` | pass | |
| I4.7 | SQL error | `qa_i4_sqlite_sql_error_fails_correctly` | pass | |
| I4.8 | Quick prod and writes toggles | `qa_i4_quick_prod_and_writes_toggles_reconnect` | fixed | ae45531 |
| I5.1–I5.6 | SQL Server engine script | `qa_i5_live_mssql_engine_script` | pass | |
| I6.1 | Mongo find | `qa_i6_live_mongo_find_aggregate` | fixed | seed fix in 6eb3475 |
| I6.2–I6.4 | Mongo aggregate; write refused | `qa_i6_live_mongo_find_aggregate` | pass | |
| I7.1–I7.4 | Redis keys and commands | `qa_i7_live_redis_keys_and_commands` | pass | |
| I8.1–I8.3 | DynamoDB scan, get, missing table | `qa_i8_live_dynamo_scan` | pass | |
| I9.1–I9.2 | Paging, export, SSH command | existing unit tests | pass | |
| I9.3–I9.4 | SSH tunnel, TLS to a real server | manual | manual | |
| I10.1–I10.2 | `pm.db` in a desktop send | `qa_i10_*` | pass | decision 1 done: `rigel-hubs` wired into sends, item stages and Runs |
| I11.1 | List grouped; Test a working row | `qa_i11_list_and_test_each_row` | fixed | 9420d69; sidebar since ADR 0038 |
| I11.2–I11.5 | Test each row's failure kinds | `qa_i11_list_and_test_each_row` | pass | |
| I11.6–I11.7 | Group test, Test all, fold, environment switch | `qa_i11_test_all_group_and_fold`, `qa_i11_environment_switch_tests_again` | not run yet | rewritten for the sidebar (ADR 0038) |
| I11.8 | New connection picker | `qa_i11_new_connection_picker` | not run yet | rewritten for the sidebar (ADR 0038) |
| I11.9 | Empty state | `qa_i11_empty_state` | pass | |
| I11.10 | Live Test all | `qa_i11_live_test_all_services` | pass | |
| J1.1 | AMQP queue round trip | `qa_j1_live_amqp_queue` | fixed | a6839ee |
| J1.2 | AMQP exchange and routing key | manual | manual | |
| J1.3 | AMQP wrong password | `qa_j1_live_amqp_wrong_password_fails_correctly` | pass | |
| J1.4 | AMQP missing queue | `qa_j1_live_amqp_missing_queue_fails_correctly` | pass | decision 2 |
| J2.1–J2.3 | Kafka connect, produce, consume | `qa_j2_live_kafka_produce_consume` | pass | |
| J2.4–J2.5 | Kafka topics and groups tabs | manual | manual | |
| J2.6 | Kafka broker down | `qa_j2_kafka_broker_down_fails_correctly` | pass | |
| J3.1 | Redis pub/sub | `qa_j3_live_redis_pubsub` | pass | |
| J4.1 | MQTT | `qa_j4_live_mqtt` | pass | |
| J4.2, J5.3 | Broker down | `qa_j_broker_down_fails_correctly` | pass | |
| J5.1 | NATS (in-process) | `qa_j5_nats_round_trip_local` | pass | |
| J5.2 | NATS (live) | `qa_j5_live_nats` | pass | |
| J6.1 | Cloud queues | — | blocked | no emulators |
| J7.1 | `pm.messages` in a desktop send | `qa_j7_pm_messages_in_desktop_send_passes` | pass | decision 1 done |
| J7.2 | `pm.messages` in the CLI | `rigel-cli` `e2e_services` | manual | ports are hard-coded to the main stack |
| K1.1–K1.5 | WebSocket send, JSON, save, headers | `qa_k1_websocket_send_save_headers` | pass | |
| K1.6 | WebSocket refused | `qa_k1_websocket_refused_fails_correctly` | pass | |
| K1.7 | Bad header line | `qa_k1_websocket_bad_header_fails_correctly` | pass | |
| K2.1 | SSE | `qa_k2_sse_stream` | pass | |
| K2.2 | SSE error status | `qa_k2_sse_error_status_fails_correctly` | pass | |
| K2.3 | Socket.IO | `qa_k2_socketio_events` | pass | |
| K3.1 | GraphQL subscription | `qa_k3_graphql_subscription` | pass | |
| K3.2 | GraphQL error | `qa_k3_graphql_error_fails_correctly` | pass | |
| K3.3 | GraphQL introspection and autocomplete | manual | manual | |
| K4.1–K4.2 | gRPC reflection, unary call | `qa_k4_grpc_reflection_and_unary` | pass | |
| K4.3–K4.4 | gRPC proto files, error status | `qa_k4_grpc_proto_files_and_error_status` | pass | |
| K5.1 | SOAP | existing crate tests | manual | |
| L1.1–L1.7 | Inbox receive, filter, search, link, Clear, Stop | `qa_l1_inbox_receive_filter_clear_stop` | pass | |
| L1.8 | Reject recipient | `qa_l1_inbox_reject_recipient` | pass | |
| L1.9 | Port in use | `qa_l1_inbox_port_in_use_fails_correctly` | pass | |
| L1.10 | `pm.mail` and `pm.webhook` wait in a send | `qa_l1_inbox_wait_for_in_a_request_passes` | pass | |
| L1.11 | Wait timeout | `qa_l1_inbox_wait_for_timeout_fails_correctly` | pass | |
| L2.1–L2.3 | Mock serve, fault, Stop | `qa_l2_mock_serve_fault_stop` | pass | |
| L2.4 | Bad fault | `qa_l2_mock_bad_fault_fails_correctly` | pass | |
| L3.1–L3.2 | Proxy record, Block rule | `qa_l3_proxy_records_and_blocks` | pass | |
| L4.1 | Netcheck healthy | `qa_l4_netcheck_healthy` | pass | |
| L4.2 | Netcheck self-signed TLS | `qa_l4_netcheck_tls_self_signed` | pass | |
| L4.3 | Netcheck closed port | `qa_l4_netcheck_closed_port_fails_correctly` | pass | |
| L5.1–L5.3 | S3, Loki, Jaeger (live) | `rigel-integrations` `tests/live.rs` | pass | |
| L5.4 | Integrations in desktop Runs | manual | manual | re-do after the redesign |
| L5.5 | `pm.browser` | manual | manual | |
| BUG-016 (2026-12-09): macOS asked for the keychain password once per secret (about 10 times a run) | One keychain item per secret; the app is ad-hoc signed, so every item prompts, again after each update | One encrypted vault file per project under one master key (one keychain item `Rigel Safe Storage`, DPAPI on Windows), read once per process; ADR 0037. Regression tests `the_master_key_is_read_once_per_store_across_projects`, `concurrent_sets_from_separate_stores_lose_nothing`, `tampering_is_detected_without_panicking`, `a_failed_write_leaves_the_old_vault_intact_and_no_temp_file` (`crates/rigel-secrets/src/vault/tests.rs`); CLI `set_reads_the_value_from_stdin_not_argv` |
| BUG-021 (2026-12-09): saving a connection moved a plain `user` into the keychain and dropped comments | The save plan turned every user into `user_var`; the file was re-serialised | A plain `user` stays in the file; an unchanged save writes nothing; the header comment is kept; an environment tab's user is a plain `user` in its `[env.<name>]` section. Regression tests in `rigel-db` config and `an_environment_user_overlays_only_that_environment` (`panels/database/model/tests.rs`) |
| BUG-024 (2026-12-10): saving a request rewrote a hand-written `code = '''…'''` script as `"""…"""` | The file is re-serialised and the serializer writes a multi-line string without a backslash as a basic string (one with a backslash was already kept literal) | Multi-line script `code` is written as a literal block unless it holds `'''`, a control character or ends with `'`; a value the old file held as a basic string keeps that style. Only a `code = """` that starts a line outside any other string is touched, the closing delimiter is the last of a run of quotes, and the result is parsed and compared with the serializer's text (any difference writes the serializer's text). Regression tests `a_literal_script_without_backslashes_stays_literal`, `script_code_always_round_trips_and_saves_stably` (every piece combination), `a_code_key_inside_another_string_is_not_rewritten` (`rigel-model` fs) |
