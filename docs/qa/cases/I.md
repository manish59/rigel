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

> **Connections v2 (ADR 0027, 2026-12-04):** a connection has Default values and per-environment
> overrides (`[env.<name>]`); the editor has tabs `Default | <each environment> | + environment`;
> the title-bar environment picks the values. I1.7–I1.13 cover it (I1.7–I1.10 also as `--qa` cases in
> `apps/rigel-desktop/src/qa/i.rs`: `scripts/qa/run.sh I1.7 I1.8 I1.9 I1.10`) and as gpui tests in
> `e2e_tests/qa_conn_envs.rs`. Older files (no sections, `environments = [...]`, `{{var}}`)
> behave as before.

Screenshots of the `--qa` cases go to `docs/qa/screens/<id>/` (`scripts/qa/run.sh`).

| ID | Preconditions | Steps | Expected | Screenshots |
|---|---|---|---|---|
| I1.1 | Trusted temp collection | Open Database, click New, pick PostgreSQL, fill name, host and password, click Save | `connections/databases/<name>.toml` is written with no password in it; the password is in the keychain | `I1.1-new-form`, `I1.1-saved` |
| I1.2 | I1.1 | Right-click the connection, choose Edit, change the host, click Save | The host changes and the password is kept | `I1.2-edit` |
| I1.3 | I1.1 | Right-click, choose Duplicate | `<name>-copy` appears | `I1.3-duplicate` |
| I1.4 | I1.3 | Right-click, choose Delete, confirm | A dialog asks first; then the file is removed | `I1.4-delete-dialog` |
| I1.5 | Empty form | Click Save with no name | A field error is shown and nothing is written | `I1.5-name-error` |
| I1.6 | A recent collection with connections | Click Copy from, pick a connection, click Save | The form is filled without credentials; Save writes the file here | `I1.6-copy-picker` |
| I1.7 | Trusted collection with `local`, `prod` (red) and `staging` | Open Database, click New, pick SQLite, type a name and a file on Default, click the `prod` tab, type another file, click Save | Tabs Default, local (active first), prod (red dot), staging, + environment; the prod tab shows the production note and greyed inherited values; the typed file is bold with Reset to default; the file has the Default `database` and `[env.prod] database`, no `[env.local]` | `01-default-tab`, `02-prod-tab`, `03-saved` |
| I1.8 | `orders`: Default file (row `local-row`), `[env.prod]` file (row `prod-row`) | In `local` Run `SELECT name FROM who`; switch the title bar to `prod`; Run again; Run `DELETE FROM who`; click Read-only (Writes allowed); Run the DELETE; type `orders`; Run write | local shows `local-row`, prod shows `prod-row` (same connection name); the first DELETE is refused (production is read-only); the second asks for the typed name, then deletes | `01-local`, `02-prod`, `03-prod-read-only`, `04-confirm`, `05-prod-written` |
| I1.9 | `orders` with only `[env.local]`; a DB item using it | Switch to `staging`, open the item, click Run | "`orders` isn't set up for staging" under the bar and on the Connection sub-tab with **Add staging values** and **Pick another connection**; nothing connects (never local's file); Add staging values opens the editor on the staging tab | `01-not-set-up`, `02-add-values` |
| I1.10 | `storage/files.toml`: minio, Default endpoint + `bucket` + `secret_key_var`, `[env.prod] endpoint` | Collection settings → Integrations, click **Edit environments…**, click `prod`, click `staging`, type an endpoint, Save | The same editor as databases (tabs, production note, prod's endpoint bold with Reset to default); the file gains `[env.staging] endpoint`, keeps prod's, Default's and the keys the form does not show | `01-storage-default`, `02-storage-prod`, `03-storage-staging` |
| I1.11 | Messaging connection (AMQP) | `+ New connection` in a messaging tab: Default URL and password, `prod` tab URL and password, + environment `staging`, switch on **Declare queue if missing**, Save | `connections/messaging/<name>.toml` has Default `url`, `declare = true`, `[env.prod] url`, an empty `[env.staging]`; the keychain has the password for the active environment, prod's own for prod, Default's for staging; nothing secret in the file | gpui test `tests_conn_envs::editor_tabs_save_sections_and_test_uses_the_shown_tab` |
| I1.12 | Messaging connection with only `[env.dev]` | Switch to `prod`, pick it | "`orders` isn't set up for prod" with **Add prod values** (opens the editor on the prod tab) and **Pick another connection**; never dev's URL | gpui test `tests_conn_envs::not_set_up_offers_add_values_and_pick_another` |
| I1.13 | Redis console, `prod`, Allow writes on | Run `SET k v` | Asks for `prod` typed first (writes in production always confirm, for every kind) | gpui test `tests_conn_envs::production_console_writes_ask_for_the_environment_name` |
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
| I11.1–I11.5 | Shop fixture (`dev`, `prod` red; Billing recent) | Open Connections in `prod`; click Test in cells | A grid: rows = Shop's connections only, columns = environments with the active one first and prod in the production colour; a working cell shows ✓ N ms; a dead server ✗ with the driver message; a missing credential 🔒 Sign in; a cell the connection isn't set up for shows "— not set up" with no Test; an unreadable file spans its row with the parse error | `I11.1-grid`, `I11.3-dead` |
| I11.6–I11.7 | Same, in `dev` | Click Test all; click Test every environment; add a file; click Refresh | Test all fills the active column only; Test every environment fills the others; the summary counts them; Refresh clears results and re-reads | `I11.6-test-all` |
| I11.8 | Same | Look for Billing's connections | Not listed (the grid is the open collection only; copy one with "Copy from another collection…" in the New connection form) | — |
| I11.9 | A collection with no connections | Open Connections | The empty state is shown | `I11.9-empty` |
| I11.10 | Full testenv (live), environment `qa` | Click Test all | Every database and broker connects; the wrong-password and down rows fail with the driver message | `I11.10-live` |
| I11.11 | QA collection + `prod` (red), `staging`, `orders` (Default + `[env.prod]`), `staging-only` | `--qa`: open Connections; Test orders in prod; Test all; Test every environment | Columns local (Active), prod, staging; ✓ in the prod cell; "— not set up" cells have no Test; every set-up cell has a result | `01-grid` … `04-test-every` |
