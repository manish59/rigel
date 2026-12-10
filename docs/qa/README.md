# Desktop QA: functional cases, screenshots, results

This folder holds the functional test cases of the desktop app (suites A–P of
[`feature-inventory.md`](feature-inventory.md)), the test data, the screenshots each case
takes, and the latest results.

| Path | What |
|---|---|
| `cases/<A..P>.md` | One file per suite: every case with its ID, preconditions, test data, steps, expected result and screenshot names, plus a **manual checklist** for what a script cannot do (OS file dialogs, the system browser, the clipboard). |
| `screens/<case-id>/NN-<step>.png` | Window-only screenshots, 1600 px wide, light theme. Not committed (about 90 MB for a full run): `scripts/qa/run.sh all` makes them again. |
| `results.md`, `results-I-L.md`, `results-M-P.md` | The last runs: summary and one row per case. |
| `data/` | Synthetic fixtures (import formats, specs). `RIGEL_QA_DATA` points the app at it; the runner sets it. |
| `../../scripts/qa/install-variations.sh` | Suite P1: `install.sh` variations against a fake local release. |
| `../../scripts/qa/run.sh` | The runner. |
| `../../apps/rigel-desktop/src/qa/` | The driver (`--qa=<case-id>`) and the cases (`a.rs` … `o.rs`). |

Test data is the API test collection `testenv/api-server/collection` (63 requests against
`testenv/api-server/server.py`, credentials in its `environments/local.toml`). Cases that
need other files write them into their own temporary folder, or copy them from `data/`.
Suite O (in-app version control) was removed with the git panel; the runner still gives every
case its own empty git config, so a QA run never reads your identity or credential helpers.

## How a case runs

`scripts/qa/run.sh <case>`:

1. starts its own copy of `testenv/api-server` on a free port (never 18080);
2. for each case, makes fresh temporary settings, cache, data and collections directories
   (`RIGEL_CONFIG_DIR`, `RIGEL_CACHE_DIR`, `RIGEL_DATA_DIR`, `RIGEL_COLLECTIONS_DIR`, so
   new and imported collections never go to `~/Documents/Rigel`), copies the collection there,
   points `base_url` at its server, trusts the copy (`rigel trust`) and resets the server;
3. launches `rigel-desktop --qa=<case>` with `RIGEL_THEME=light`: a 1280x800 window at the
   top-left of the screen. In a QA run secrets live in memory (the keychain is never
   touched), the updater makes no network calls, and "Report a problem" never opens a
   browser;
4. the case drives the window **like a user**: it finds each button, tab, menu item or field
   by its element id in the drawn window, checks it is visible (inside the window, not
   clipped, not covered by an overlay), moves the mouse there and clicks, right-clicks,
   drags or scrolls with real mouse events sent to its own window, and types with key
   events. A control that is missing, hidden, clipped or does nothing fails the case;
5. after each step it saves a screenshot of its own window only
   (`screencapture -l <window>`), resized to 1600 px wide;
6. it writes `screens/<case>/result.txt` (PASS/FAIL and every check) and exits. Cases that
   test a restart exit with code 75 and the runner starts the app again with the same
   directories (screenshots of the second launch are numbered from 51).

The runner only kills the processes it started and deletes its temporary directories
(`KEEP=1` keeps them). Nothing is written to your Rigel settings, collections or keychain.
macOS only (the mouse events and screenshots use AppKit and `screencapture`).

## Run one case, a suite, everything

```sh
scripts/qa/run.sh list            # every case with its title
scripts/qa/run.sh C1.2            # one case
scripts/qa/run.sh C1.2 D2.7       # several
scripts/qa/run.sh D               # a whole suite
scripts/qa/run.sh all             # A–H (about 40 minutes)
```

Options (environment variables): `NOBUILD=1` reuses the last build, `RELEASE=1` uses a
release build, `OUT=<dir>` writes screenshots elsewhere (default `docs/qa/screens`),
`CASE_TIMEOUT=<s>` (default 240), `KEEP=1` keeps the temporary directories and the app log
(`<tmp>/<case>/app.log`).

Do not move the mouse over the QA window or type while a case runs: the case is using
the same window. Other windows are never clicked or captured.

## Add a case

1. Add a row to `cases/<suite>.md` (ID, steps, expected, screenshots).
2. Add the function to `apps/rigel-desktop/src/qa/<suite>.rs` and list it in `cases()`.
   Saved-request cases are one line in `qa_requests!`: open the request from the sidebar,
   click Send, expect the status and green script tests.
3. If a control has no id, give it one: use `crate::qa::idiv("my-id")` instead of
   `div().id("my-id")` (identical outside QA runs; in tests it is also the element's debug
   selector, so `cx.debug_bounds("my-id")` finds it).

## Reuse for tutorials

Screenshots are stable: same window size, light theme, same data (the server is reset
before each case, ids are fixed), and numbered in step order with the step name, e.g.
`screens/D2.7/01-basic-right.png`. The case files describe each step in plain words, so a
tutorial can take a case's steps and its pictures as they are. To refresh the pictures
after a UI change, run the suite again (`scripts/qa/run.sh D`); the old folder of each
case is replaced.

Dark-theme pictures: `RIGEL_THEME=dark` is honoured too (edit the runner's `RIGEL_THEME`).
