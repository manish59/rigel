# QA cases I — databases

Tests live in `apps/rigel-desktop/src/e2e_tests/qa_db_connections.rs`, `qa_database.rs` and
`qa_conn_window.rs`. They work like a user would: they find each control by its debug selector,
check that it is visible, then click it or type into it. Live cases skip themselves unless
`RIGEL_TEST_SERVICES=1` is set.

**Test data**
- Live cases use the testenv stack: `testenv/docker-compose.yml` with the connection files in
  `testenv/collection/connections/databases/`.
- `qa_live::testenv_collection()` copies those files into a temp collection. It adds the
  `pg-wrong-password`, `mysql-wrong-password` and `pg-down` connections and an environment
  named `qa`.
- SQLite cases need no service: `sqlite_collection()` seeds a `products` table with three rows
  (Apple, Banana, Cherry).
- Live SQL cases create a `qa_products` table with the same three rows.

> **Connections (ADR 0038, 2026-12-10):** a connection is project scope with one set of values; what
> differs per environment is a `{{variable}}` from the active environment (no `[env.<name>]` sections,
> no environment tabs). The list is the Connections section of the sidebar; the title-bar environment
> picks the values and tests every connection again. I1.7, I1.8, I1.10 and I11.11-I11.15 are also `--qa` cases
> in `apps/rigel-desktop/src/qa/i.rs` (`scripts/qa/run.sh I1.7 I1.8 I1.10 I11.11`); the gpui tests are in
> `e2e_tests/qa_conn_window.rs`, `e2e_tests/integrations_layout.rs` and
> `panels/protocols/tests_conn_values.rs`.

Screenshots of the `--qa` cases go to `docs/qa/screens/<id>/` (`scripts/qa/run.sh`).

| ID | Preconditions | Steps | Expected | Screenshots |
|---|---|---|---|---|
| I1.1 | Trusted temp collection | Open Database, click New, pick PostgreSQL, fill name, host and password, click Save | `connections/databases/<name>.toml` is written with no password in it; the password is in the keychain | `I1.1-new-form`, `I1.1-saved` |
| I1.2 | I1.1 | Right-click the connection, choose Edit, change the host, click Save | The host changes and the password is kept | `I1.2-edit` |
| I1.3 | I1.1 | Right-click, choose Duplicate | `<name>-copy` appears | `I1.3-duplicate` |
| I1.4 | I1.3 | Right-click, choose Delete, confirm | A dialog asks first; then the file is removed | `I1.4-delete-dialog` |
| I1.5 | Empty form | Click Save with no name | A field error is shown and nothing is written | `I1.5-name-error` |
| I1.6 | A recent collection with connections | Click Copy from, pick a connection, click Save | The form is filled without credentials; Save writes the file here | `I1.6-copy-picker` |
| I1.7 | Trusted collection with `local`, `prod` (red) and `staging` | Open Database, click New, pick SQLite, type a name and a file, click Save | The form has no environment tabs and no environment question; the file has `database` and no `[env.*]` section | `01-form`, `02-saved` |
| I1.8 | `orders` (SQLite), environment `prod` (red) | Run `SELECT name FROM who`; Run `DELETE FROM who`; click Read-only (Writes allowed); Run the DELETE; type `orders`; Run write | The read works; the first DELETE is refused (production is read-only); the second asks for the typed name, then deletes | `01-prod-read-only`, `02-confirm`, `03-prod-written` |
| I1.9 | `orders` with `host = "{{db_host}}"`, `db_host` set only in `dev` | Select `staging`, Run | The message names the missing variable and the environment (`{{db_host}}` has no value in staging); nothing connects | unit test `database::model::tests::missing_variable_names_the_environment` |
| I1.10 | `storage/files.toml`: minio, `endpoint`, `bucket`, `secret_key_var` | Sidebar, Storage group, click the pencil (Edit) on `files`, type `http://minio.{{region}}:9000` as the endpoint (the second field; the first is the name), Save | The same editor as databases, with no environment tabs; the file keeps the keys the form does not show and has no `[env.*]` section | `01-storage-form` |
| I1.11 | Messaging connection (AMQP) | `+` in the sidebar, Messaging tab, AMQP: URL `amqp://app@{{mq_host}}:5672` and a password, switch on **Declare queue if missing**, Save | `connections/messaging/<name>.toml` has `url`, `declare = true`; the password is in the vault; nothing secret in the file; no `[env.*]` | gpui test `tests_conn_values::editing_keeps_what_the_form_does_not_show` |
| I1.12 | A connection file that still has `[env.prod]` | Use it | It is refused: "per-environment `[env.<name>]` sections are no longer supported: a connection has one set of values. Use {{variables}} of the active environment for values that differ per environment"; the sidebar row shows the same text | gpui test `tests_conn_values::environment_sections_in_a_file_are_refused_with_the_new_way` |
| I1.13 | Redis console, `prod`, Allow writes on | Run `SET k v` | Asks for `prod` typed first (writes in production always confirm, for every kind) | gpui test `qa_database` production console cases |
| I2.1–I2.6 | Postgres (live) | Click the connection in the tree; browse the schema; click Test; run a SELECT; run a DELETE while read-only; click Mark prod and Writes allowed, then run the DELETE and confirm | Connected; schema shown; "Connection works"; 3 rows; "Refused"; a wrong typed name is refused; the right name runs the write, leaving 2 rows | `I2.1-tree` … `I2.6-confirm` |
| I2.7 / I3.7 | `*-wrong-password` | Connect | The server's auth error is shown and the password never appears | `I2.7-auth-error` |
| I2.8 | `pg-down` | Connect | Says it cannot connect to the server | `I2.8-down` |
| I3.1–I3.6 | MySQL (live) | Same as I2.1–I2.6 | Same as I2.1–I2.6 | `I3.*` |
| I4.1–I4.5 | SQLite | Same as I2.1–I2.6 | Same as I2.1–I2.6 | `I4.*` |
| I4.6 | A connection pointing at a SQLite file that does not exist | Connect | "Cannot connect to missing"; the file is not created | `I4.6-missing-file` |
| I4.7 | SQLite | Run `SELECT * FROM no_such_table` | Shows "no such table"; the grid is empty | `I4.7-sql-error` |
| I4.8 | SQLite, connected | Click Mark prod, then Writes allowed straight away; run a DELETE and confirm | The write runs (the reconnect uses the new settings) | — |
| I5.1–I5.6 | SQL Server (live, tempdb) | Same as I2.1–I2.6 | Same as I2.1–I2.6 | `I5.*` |
| I6.1–I6.4 | Mongo (live, seeded) | Run `SELECT {"op":"find",…}` and `SELECT {"op":"aggregate",…}`; try an `UPDATE {…}` write | Rows are returned; the write is refused while read-only | `I6.*` |
| I7.1–I7.4 | Redis (live) | Open the keys browser; run GET and TTL; try SET | Values are shown; the write is refused | `I7.*` |
| I8.1–I8.3 | DynamoDB Local (live) | Run a scan with a filter and a get_item; query a missing table; try a write | Items are returned; the missing table is named; the write is refused | `I8.*` |
| I9.1 | — | Page through more than one page of rows; export | Covered by unit test `database::model::tests::grid_paging_extend_and_exports` | — |
| I9.2 | — | Build the SSH tunnel command | Covered by unit test `rigel-db` `tunnel::builds_ssh_command` | — |
| I9.3 | A real SSH bastion | Connect through the tunnel | Manual | `I9.3-ssh` |
| I9.4 | Postgres with TLS | Connect with `sslmode=require` | Manual (testenv has no TLS Postgres) | `I9.4-tls` |
| I10.1 | Request with a `pm.db` test | Send in the desktop app (or run it in Runs / the Runner) | `pm.db.query`, `pm.db.one` and a refused `pm.db.exec` all pass: the same `rigel-hubs` backend as `rigel run`; values come from the active environment (ADR 0027); production writes are refused (a script cannot confirm) | gpui test `qa_database::qa_i10_pm_db_in_tests_passes` |
| I10.2 | Same | Send with a wrong expectation and an unknown connection | Both fail with their messages | gpui test `qa_database::qa_i10_pm_db_in_tests_fails_correctly` |
| I10.3 | A new MongoDB / DynamoDB / Redis connection | Save it | The editor gets that engine's starter statement (`find` / `scan` / `scan` keys) | unit test `database::model::tests::starters_and_friendly_errors` |
| I11.1–I11.5 | Shop fixture (`dev`, `prod` red) | Open Connections in the rail, environment `prod`; click Test on rows | A tree: groups by kind with counts ("Databases (3)"), one row per connection with a status dot, name, kind and Test and Edit icons; a working row gets a green dot and "Connected in N ms" on hover; a dead server a red cross with the driver message; a missing credential an amber dot ("Sign in needed"); an unreadable file shows a red cross and no Test | `I11.1-list`, `I11.3-dead` |
| I11.6–I11.7 | Same, in `dev` | Click a group's Test; click Test all; fold a group; select `prod` in the title bar | A group's Test fills only that group; Test all fills every row; a folded group hides its rows; switching the environment tests every connection again without a click | `I11.6-test-all` |
| I11.8 | Same | Click + | A dialog with tabs Databases, Messaging, Storage, Logs & traces, Browser; each tab lists its products; choosing one opens its form (databases: the Database window's) | `I11.8-picker` |
| I11.9 | A collection with no connections | Open Connections | "No connections yet" with + to add one | `I11.9-empty` |
| I11.10 | Full testenv (live), environment `qa` | Click Test all | Every database and broker connects; the wrong-password and down rows fail with the driver message | `I11.10-live` |
| I11.11 | QA collection + `prod` (red), `orders` | `--qa`: open Connections; Test orders; Test all; fold Databases; select `prod` | A green dot on orders; every testable row has a result; the group folds; the switch tests every connection again | `list`, `tested`, `folded`, `env-switched` |
| I11.12 | Empty QA project; SQLite file, Rigel's own SMTP capture server, ShopKit Postgres and Redis if up | `--qa`: for each database kind in the + picker (PostgreSQL, MySQL, SQL Server, SQLite, MongoDB, Redis, DynamoDB): click +, pick the product, fill the form, Save; then Test all and hover a green and a red dot | Each row appears under Databases with the count one higher; every testable row has a result; the reachable ShopKit PostgreSQL and Redis are green, the rest red with the driver message | `db-<kind>-picker`, `db-<kind>-form`, `db-<kind>-saved`, `sidebar-all`, `test-all`, `tooltip-green`, `tooltip-red` |
| I11.13 | Same | Same for messaging (AMQP, Kafka, MQTT, NATS, Redis, Email (SMTP)) | Rows under Messaging; Kafka (ShopKit) and mailer (the case's own SMTP server) are green when reachable | `msg-<kind>-picker`, `msg-<kind>-form`, `msg-<kind>-saved`, `test-all`, tooltips |
| I11.14 | Same | Same for storage (S3, MinIO, R2, GCS) and logs & traces (Loki, Jaeger) | Rows under Storage and Logs & traces; no server runs, every testable row has a result (red) | `storage-<kind>-picker`, `logs-<kind>-form`, `test-all`, tooltips |
| I11.15 | Same | Every kind above written the way Save writes it (fast), window 1280x1000: Connections section, Test all, hover a green and a red dot | One sidebar with all four groups open and 19 rows; Test all gives every testable row a result | `sidebar-all`, `test-all`, `tooltip-green`, `tooltip-red` |
