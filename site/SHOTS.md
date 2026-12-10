# Screenshot shot list

Pictures the guide references but that do not exist yet (or whose old versions show an outdated
UI). Put each PNG in `site/src/images/`. Shoot on macOS, light theme unless noted, a window about
1360x860, version 0.9.0-beta.2 or newer. Never show a real secret or a personal path.

Unless noted, open `examples/cross-service-e2e/project` ("ShopKit"), environment `local`, with
its stack running (`./run.sh up`) and the secrets filled in with the demo values.

Already in the book (reused, still match the current UI): `mock-servers.png` (Mocks window, from
`docs/tutorials/img/06-mock-servers.png`) and `env-picker-sidebar.png` (Environments section, from
`docs/screenshots/navigation-rail/environments-light.png`).

Not reused because they show an outdated UI: `docs/desktop-*.png` (old "COLLECTION" sidebar, no rail),
`docs/tutorials/img/01-*.png`, `02-*.png` (old sidebar), `docs/screenshots/connections*/**`,
`database-form/**`, `database-reuse/**` and `navigation-rail/connections-*.png` (per-environment tabs,
grids or the pre-ADR 0038 list), and the Project/Collection toggle in `navigation-rail/collections-*.png`.

| # | File | Used on | What the window shows |
|---|---|---|---|
| 1 | `main-window.png` | introduction | ShopKit project open: Project tree expanded to `e2e / 04 Place an order` with a request selected, an HTTP request in the editor, response 201 with the Tests tab visible, title bar showing `ShopKit` and `local` |
| 2 | `welcome-screen.png` | getting-started/first-request | Welcome screen with no project open: New project, Open project, Clone from git, Import cards and the Recent list |
| 3 | `first-request.png` | getting-started/first-request | Scratch request `GET https://httpbin.org/get?hello=world` sent, 200 OK, Pretty view of the body |
| 4 | `layout-tour.png` | getting-started/tour | The main window (as 1) with numbered callouts: title bar, project menu, environment picker, rail, sidebar, request tabs, request editor, response |
| 5 | `project-tree.png` | concepts/project | Project tree only (crop of the sidebar): ShopKit, folders `e2e`, `fake-data`, `load`, with `e2e` expanded to its six folders |
| 6 | `connections-sidebar.png` | concepts/connections | Rail on Connections, all groups expanded: Databases (4: identity-db, catalog-db, orders-db, cache), Messaging (1: events), green status dots on every row, Test all and + buttons visible in the header |
| 7 | `new-project-dialog.png` | guides/create-project | New project dialog filled in: name `Shop`, a folder path under `~/Documents/Rigel`, template, base URL `http://localhost:3000` |
| 8 | `import-dialog.png` | guides/import | Import dialog with a Postman collection file chosen and its preview (requests found) |
| 9 | `env-editor.png` | guides/environments | Edit environments window: `local` and `staging` columns, keys `base_url`, `pg_host`, `pg_port`, a masked secret `SHOP_DB_PASSWORD`, and one key left empty and flagged as missing in `staging` |
| 10 | `env-duplicate.png` | guides/environments | Duplicate environment dialog with the three options Keys only, Keys and values, Empty |
| 11 | `secrets-editor.png` | guides/secrets | Environment editor, one secret variable with the secret toggle on and the value shown as dots |
| 12 | `new-connection-picker.png` | guides/connections | The + picker open on the Databases tab listing the products; tabs Databases, Messaging, Storage, Logs & traces, Browser visible |
| 13 | `connection-test-result.png` | guides/connections | Connections sidebar with the mouse over a green dot and the tooltip "Connected in 42 ms" (any real timing); one amber row and one red row visible too |
| 14 | `connection-form-postgres.png` | guides/connections | Postgres form: host `{{pg_host}}`, port `{{pg_port}}`, database `orders`, user `shop`, password from secret `SHOP_DB_PASSWORD` |
| 15 | `connection-form-kafka.png` | guides/connections | Kafka form with brokers `{{kafka_brokers}}` |
| 16 | `request-tests.png` | guides/scripts-and-tests | `e2e / 02 Signup... / 01-signup` open on the Scripts tab (Tests), the response Tests tab showing every test passing in green |
| 17 | `runner-setup.png` | guides/running | Runner window: target "Whole project" or the `02 Signup and email verification` folder, environment `local`, Run button |
| 18 | `runner-results.png` | guides/running | Runner results after a passing run: requests listed with their tests, totals, a timeline of database, Kafka and mail steps expanded on one request |
| 19 | `test-services-panel.png` | guides/capture, guides/test-services | Test services panel for ShopKit: Mail on (port 2525), SMS and Webhooks switches, status Running, the Copy buttons and Copy .env block |
| 20 | `capture-inbox-mail.png` | guides/capture, guides/signup-example | Capture inbox with a "Verify your ShopKit account" mail open on the Plain tab showing a six digit code and a verify link; the list, search box and Run chips visible |
| 21 | `capture-inbox-sms.png` | guides/capture | Capture inbox on an SMS item (Twilio) with a one-time code in the body. Send one with the SMS capture and `curl` to `/2010-04-01/Accounts/ACtest/Messages.json` if the example has none |
| 22 | `signup-run-results.png` | guides/signup-example | Runner or run inspector for `examples/e2e-signup` (open that folder as a project): Sign up and Verify steps, with db, mail wait and Kafka wait lines in the timeline, all passing |
| 23 | `load-test-results.png` | guides/load-testing | Load test window after a `checkout` or `browse` profile of ShopKit: tiles, latency chart, thresholds passing, per-request table |
| 24 | `shopkit-project.png` | connecting/shopkit | ShopKit project open with `e2e` expanded to its six folders and `04 Place an order` expanded to show its steps (HTTP, db, message icons) |
| 25 | `shopkit-run-timeline.png` | connecting/shopkit | Result of running `04 Place an order`: the step list with the timeline of HTTP, database, Kafka, Redis and mail calls for one step expanded |

Taken from the QA runs (2026-12-10): 17 of 25. Still to take (their image lines were removed from the pages until then): env-duplicate, test-services-panel, capture-inbox-mail, capture-inbox-sms, signup-run-results, load-test-results, shopkit-project, shopkit-run-timeline. Optional extras for a later pass: the Kafka window with a host-alias warning
(guides/host-aliases), the Mocks window's Record flow (guides/mocks), the Project settings sheet, and a dark
theme version of `main-window.png` for the landing page.
