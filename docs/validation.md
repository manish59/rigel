# Validation protocols and evidence

Rigel can run a validation protocol and keep the proof (ADR 0041): requirements, the tests
that verify them (automated and manual), and an evidence folder a reviewer can check.

## Set up from an empty folder with your AI assistant

The assistant needs only Rigel's MCP server with `--profile validation` (or `--profile all`;
`rigel mcp` defaults to `--profile core` to keep tool context small). Register it once
(project-scope entries keep the portable `rigel mcp` command; user-scope installs for GUI
clients `antigravity`, `cursor` and `vscode` resolve `rigel` to an absolute path so macOS/desktop
apps without `~/.local/bin` on `PATH` can start it. The server finds the project by walking up
from the folder the client starts it in, like git, and starts without a project when there is
none):

| Client | Command | File written (`--write`) | Applies to |
|---|---|---|---|
| Claude Code | `rigel mcp install --client claude --profile validation` | `.mcp.json` in the project | this project |
| GitHub Copilot in VS Code | `rigel mcp install --client vscode --profile validation` | `.vscode/mcp.json` | this project |
| Gemini CLI | `rigel mcp install --client gemini --profile validation` | `.gemini/settings.json` | this project |
| Cursor | `rigel mcp install --client cursor --profile validation` | `.cursor/mcp.json` (`--scope user`: `~/.cursor/mcp.json`) | this project |
| Codex CLI | `rigel mcp install --client codex --profile validation` | `~/.codex/config.toml` (`--scope project`: `.codex/config.toml`) | every project |
| GitHub Copilot CLI | `rigel mcp install --client copilot --profile validation` | `~/.copilot/mcp-config.json` | every project |
| Antigravity (not part of `--client all`; check the path its MCP Servers screen shows) | `rigel mcp install --client antigravity --profile validation` | `~/.gemini/config/mcp_config.json` (`--scope project`: `.agents/mcp_config.json`) | every project |
| Any other client | `rigel mcp install --client generic` | nothing: prints the command | - |

Without `--write` the command only prints the snippet. With `--write` it prints the full path
it wrote and merges without losing other servers (Codex's TOML file: a new
`[mcp_servers.rigel]` table is appended as text, comments untouched; an existing one is
refused, never rewritten). A user-level file applies to every project, so one setup serves
all of them. `--trust` adds `--trust-project` (trust the project the server found: its scripts
run, and `run_protocol` becomes possible; each protocol run is still approved in the chat). It
is refused for a user-level file, because that would trust every project you open, including
cloned ones you have not read: use `--scope project --trust` (a per-repository file the client
asks you to approve). `rigel mcp --trust-project` also refuses a project at your home folder
or a filesystem root, and discovery never looks in or above your home folder. The `rigel trust` store is not used by
the MCP server.

Then, in an empty repository, tell your agent: **"set up Rigel validation for this repo"**.
It calls `validation_guide`, `create_project` (this folder only, never outside it; the session
serves the new project at once and sends `tools/list_changed`; every tool is listed from the
start, and the others answer "call create_project first" until then. If your client does not
show the tools after it, restart the MCP server. A project created in-session is trusted only
after the server restarts with `--trust-project`), `add_requirement`, `create_test_case` and
`create_cross_test` (both take `validation`: `verifies`, `phase`, `expected`),
`set_folder_order` (IQ, then OQ, then PQ) and `traceability` (rows list each test with its
phase), and stops for your review. Replies after a create call carry only a short summary of
the traceability problems touching the new item; the full list is the `traceability` tool.

## Ordering, trust, environment variables and freezing (for agents)

**Order of steps.** Folders run by `folder.toml` `seq` (`set_folder_order` or `folder_order`: IQ 1,
OQ 2, PQ 3), and inside a folder items run by item `seq`, ties by name. A sub-folder's `seq` and
the `seq` of the items next to it share ONE ordering inside their parent folder (Rigel sorts all
children by `seq`, then by name), so a folder with `seq = 2` runs after an item with `seq = 1`
and before one with `seq = 3`. `create_test_case`
appends: a new item gets the next `seq` after everything in its folder, so creation order is run
order. Create the automated steps first and a manual step that checks their result after them,
or pass `seq` (for example 10, 20, 30) to place one. `create_cross_test` runs its steps in the
order given.

**Writes.** Anything an agent starts outside `run_protocol` that changes data (a `POST`, `PUT`,
`PATCH` or `DELETE` request, a database write, a message publish) is put to you as a question in
the chat first; a folder run asks once and says how many writes it contains, and declining sends
nothing. The approval covers those methods, hosts and counts only: a script cannot write anywhere
else, and a write never follows a redirect to another origin. A client that cannot ask is refused, and the message names `--allow-agent-writes`, which
you can set yourself in the MCP config (`rigel mcp install --client <x> --allow-agent-writes
--write`) to let the agent write without asking. It is never the default. Production stays
read-only. `send_request` sends one request that is not saved and `delete_item` removes a test
file or a folder of tests (the files are under version control); `delete_item` replies with the
short traceability summary.

**Request bodies.** A body is a `[body]` table with `type` and the payload in `text` (there is no
`content` field):

```toml
name = "Create order"
method = "POST"
url = "{{base_url}}/orders"

[body]
type = "json"
text = '''
{"sku": "B-2", "quantity": 1}
'''
```

**Trust.** A project created in-session (`create_project`) is untrusted: its scripts do not run
and `run_protocol` and `protocol_status` are refused. The user restarts the MCP server with
`--trust-project`, for example by `rigel mcp install --client <x> --scope project --trust
--write`, and approves each protocol run in the chat.

**Environment variables.** `set_env_var` (env, key, value, optional description) writes a plain
variable into `environments/<env>.toml` and creates the environment when missing. It refuses
secret-looking keys or values, secret variables and production environments. Secrets are never
written by an agent: the person stores them in the vault/keychain with the Rigel app or
`rigel secrets`, and CI supplies `RIGEL_SECRET_*`. `project_overview` lists variable names (and
`secret_variables`) without values.

**Certificate sign-in.** A system that signs in with a certificate or private key instead of a
client secret (Entra ID app registrations, Google service accounts, Salesforce, Okta) uses
`[auth] type = "oauth2"` with `client_auth = "private_key_jwt"` (or `grant = "jwt_bearer"`)
and `client_key_var = "<SECRET_VARIABLE_NAME>"`: a bare name of a secret variable that holds
the PKCS#12 or PEM key, which the person stores; never write a key into a file (ADR 0044;
full example in `rigel://docs/file-format`). Evidence records which identity read the system
(client id, key thumbprint, scope), never the key or the token.

**Assertions.** `create_cross_test` steps accept `expect` entries `equals`, `not_equals`,
`equals_var`, `not_equals_var` (compare with a value saved by an earlier step, for example two
order ids that must differ), `distinct_from_vars` (the value differs from each listed saved
variable), `all_distinct_vars` (the listed saved variables are all different from each other),
`contains` and `exists`. Both distinct checks fail closed: a variable that was never saved, or a
missing response field, fails the step instead of passing. To check that several saved ids are
all different, end the test with a step whose `expect` is
`[{"all_distinct_vars": ["id_a", "id_b", "id_c", "id_d"]}]`; it needs no response field. `validate` also reports the project-level
traceability warnings that `rigel validate` shows.

**Freezing.** A person freezes the reviewed protocol (`rigel protocol freeze`, or the Requirements
screen). Agents cannot freeze; they can only read `protocol_status`.

## Everything over MCP (for agents, ADR 0048)

An agent with only Rigel's MCP server can build and check a whole protocol. Use the tools
below instead of the CLI, hand-written files or throwaway probe runs.

**Starting from the home folder.** When the server was started in your home folder,
`create_project` needs `dir`, a new folder below it such as `work/orders-validation` (relative,
no `..`, no hidden folders, no symlink leading out). The user is asked in the chat to confirm
the exact path before anything is written; a client that cannot ask is refused. A project at
the home folder itself or at a filesystem root is never created, and discovery never looks in
or above the home folder.

**Fields that look like secrets but are not.** The literal-secret check weighs the value as
well as the name: a short, low-information value under a paging name (`continuationToken`,
`nextPageToken`, `pageToken`, `cursor`, `next_cursor`, `skipToken`, `$skiptoken`), such as a
date and a counter (`2026-12-03%7C1`) or an offset, is not a credential. A random-looking
token under the same names is still refused. For any other false positive a **person** adds an
entry to `not-secret.toml` at the project root in review:

```toml partial
[[not_secret]]
path = "collections/tests/oq/list-runs.req.toml"   # file, relative to the project root
key = "session_page"                               # header, parameter, variable or auth field
reason = "opaque page number of the runs API, not a credential (reviewed by A. Reviewer)"
```

Agents never write this file (every write tool refuses it): if a field is refused and you are
sure it is not a secret, stop and ask the user to add the entry, saying why. `validate` lists
every entry in `overrides` (with `used: false` when it matched nothing). An override covers the
name check only; a value a provider detector recognises (AWS, GitHub, Stripe, a signed JWT, a
private key) is refused whatever the file says. Never move a value into a script to get past
the check.

**Cross-service test steps: `params` and `auth`.** `http` steps of `create_cross_test` take
`params` (query parameters, `[{"key": "page", "value": "2"}]`) and `auth` (the item `[auth]`
object), validated exactly like `create_item`:

```json
{"type": "http", "name": "List runs", "url": "{{base_url}}/runs",
 "params": [{"key": "continuationToken", "value": "{{cursor}}"}],
 "auth": {"type": "bearer", "token": "{{api_token}}"},
 "expect_status": 200, "save": [{"var": "cursor", "path": "next"}]}
```

`db` steps keep `params` as the SQL values (`["{{order_id}}"]`).

**Fixtures: Rigel's own test services for a run.** A folder can start a mock or a test
service for its run and stop it after, so a stateful scenario (a throttle that answers 429
once) starts fresh on every run, in `run`, `run_collection`, `prove`, `run_protocol`, `rigel run`
and `rigel prove` alike. Add `[[fixtures]]` to the folder's `folder.toml`:

```toml partial
[[fixtures]]
kind = "mock"                 # rigel mock: saved examples (a collection folder) or an OpenAPI file
source = "mocks/runs-api"     # relative to the project root, inside it
port = 4010                   # loopback port the environment's base_url points at (1024-65535)
faults = ["GET /runs=status:429@1"]   # optional, rigel mock --fault rules; @1 = first call only

[[fixtures]]
kind = "service"              # one service of `rigel services`
name = "mail"                 # mail, sms, webhooks or oidc (ports from services/services.toml)
```

Keys are exactly `kind`, `source`, `port`, `faults` (mock) and `kind`, `name` (service); any
other key, kind or value is an error in `validate` and refuses the run. Fixtures never start
other programs, and they start only in trusted projects (otherwise the run says they were not
started). A run's result lists the fixtures it used under `fixtures`; a protocol's evidence
lists them first under setup. Write the mock's examples with `create_item` in a collection
under `mocks/` (each item with `[[examples]]`). To explore against a fixture, call
`start_fixtures` (trusted projects; runs then reset it instead of starting their own),
`reset_fixtures` for a fresh state, and `stop_fixtures` when done.

**`prove` and `--folder`.** `rigel prove --folder <path or name>` scopes like `rigel run
--folder`; the positional path still works.

### Script sandbox

Test scripts run in a sandbox without files, processes or sockets (no `open()`); only the
modules in the allowed-module list below can be imported, and `validate` reports any other
import before a run.

Python check scripts may import only `json`, `rigel`, `sys`, `builtins`, `lib.<name>` and the
pure-computation standard modules `re`, `string`, `textwrap`, `difflib`, `unicodedata`,
`hashlib`, `hmac`, `base64`, `binascii`, `datetime`, `math`, `statistics`, `decimal`,
`fractions`, `itertools`, `functools`, `collections`, `operator`, `csv`, `urllib.parse`, `io`
(`StringIO`/`BytesIO`) and `time` (clock reads, no `sleep`) (ADR 0046; details in
`rigel://docs/file-format`). `rigel validate` reports any other import, and any `open(`, as
`script-import` / `script-open` before the protocol runs. `datetime.strptime` is not available:
use `datetime.fromisoformat` or `re`. Random values come from `rigel.faker`, not `random`.

## Project files

* `requirements.toml`: `[[requirement]]` with `id`, `text`, `risk`.
* Any item with a `[validation]` table (`verifies`, `risk`, `phase`, `expected`), and
  `*.manual.toml` items (`instructions`), are the steps of the protocol.
* `rigel validate .` checks that every requirement has a test and every cited id exists.

## `rigel protocol run`

```sh
rigel protocol run <project> --env qa --tester "Ada Lovelace" [--out <dir>] [--folder <path>] [--trust] [--policy FILE]
```

The collections that hold validation items run **in full and in their normal order**, the
way `rigel run` does (same trust rule, same connection policy and governance policy;
production stays read-only, writes are never enabled), so a login or setup request that sets
a variable still runs. Only items with `[validation]` (or, with `--folder`, those below it)
and manual items are **steps** in the evidence. Everything else that ran is listed under
`setup` (path, status) and in the report's "Setup steps"; a failing setup item is a deviation
of kind `setup-failed`. Manual steps are recorded as `pending` and completed with `sign-step`
or in the desktop app.

An automated step passes only when a check ran: a test of its own test script or of an
inherited (folder or collection) one passed and none failed. `expected` is plain text that
nothing compares with the response, so a step that ran without any check (no test script, or
only skipped tests) is recorded as `fail` with a deviation of kind `no-check`, and
`evidence.json` marks it `"no_check": true`.

Everything that can fail without losing results is done before the first request: loading
the project, resolving the environments, the policy preflight and creating the evidence
folder. An existing `--out` folder is refused before anything is sent.

Exit code: 0 when no step deviated (failed, errored, no check, not run, manual failed, setup failed),
1 on any deviation or policy refusal, 2 on a setup error. A clean run with manual steps
still pending exits 0 but prints `INCOMPLETE: N manual step(s) pending`, and the report's
verdict says INCOMPLETE. A run that leaves a requirement untested (no step of the run verifies
it) or that is limited with `--folder` is never a complete pass: it prints `INCOMPLETE:
requirement(s) not tested by this run: ...` or `PARTIAL RUN`, the report's verdict says
INCOMPLETE (never NO DEVIATIONS) and the exit code is 1. `evidence.json` records the folder as
`scope` (absent for a whole-protocol run) and the report shows a **Scope** row; the MCP
`run_protocol` verdict is `incomplete` with `scope` and `untested_requirements`. The evidence
path and the fingerprint are printed.

The evidence folder defaults to `<project>/.rigel/evidence/<UTC time>-<short commit>-<pid>/`
(retried with a counter when it exists). It is never overwritten.

| File | Content |
|---|---|
| `evidence.json` | protocol, commit, `clean_tree`, `dry_run` and its reason, personal overlay, `scope` (`--folder` runs only), `frozen_tag` / `latest_freeze_tag` / `changed_since_freeze`, policy file hash, environment, tester, `executed_via` (only when an MCP client started the run: `mcp:<client> <version> session <id>`; absent for a run the tester started directly), start/end (UTC), tool version, steps, setup, deviations, traceability |
| `report.html` | self-contained, printable report (inline CSS, content-security-policy, no external assets): header, traceability matrix, steps, setup steps, deviations, hash of `evidence.json` |
| `captures/<n>-<step>.json` | request (method, URL, masked headers, body up to 64 KiB) and response (headers, body up to 256 KiB) of each automated step, secrets masked |
| `log.jsonl` | append-only record of every write (what, who, when) |
| `screenshots/` | screenshots attached to manual steps |
| `SHA256SUMS` | SHA-256 of every other file, in `sha256sum` format; written last |

Secrets are masked with the same rules as stored runs: known secret values (including ones the
run learned later), credential headers and detected credentials.

What ran, and where, is recorded next to the free-text `tester` name (these fields are
additive: evidence written before them simply lacks them and still reads and verifies):

* `tool_build`: the git commit Rigel was built from (`unknown` for a build without git; a
  release pipeline sets `RIGEL_GIT_COMMIT`), and `executable_sha256`: the SHA-256 of the
  running Rigel executable, to compare with the binary you qualified.
* `targets`: the origins (`scheme://host:port`, user info dropped, secrets masked) every request
  of the run went to, setup included, so a `qa` environment that pointed somewhere else shows.
* `environment_sha256`: SHA-256 over the environments as applied (collection, environment name,
  variable names and non-secret values; secret and process-supplied values only as
  `<secret>` / `<process>`, so no secret enters the hash).
* `os_user` and `host`: the operating-system account and machine that ran Rigel. They are
  what the OS reports, not a verified identity.

The report shows them in its header.

### Dry runs

The commit is `git rev-parse HEAD` and the tree is clean when
`git status --porcelain --untracked-files=all` is empty (`.rigel/` is ignored). The evidence
says `"dry_run": true` and the report shows **DRY RUN - NOT EVIDENCE (reason)** when:

* there are uncommitted changes (`uncommitted changes`),
* the folder is not a git repository (`not a git repository`) or git is missing (`git not installed`),
* a personal environment overlay (`environments/.local`) was applied (`personal environment overlay applied`),
* git ignores a file the run loads (`protocol files ignored by git: <files>`): `git status` does
  not list ignored files, so an ignored item, script, data or environment file in a collection,
  in `environments/` (personal overlays aside), `requirements.toml` or `rigel-project.toml`
  would run on a tree that looks clean but is not what the commit holds. `.rigel/` folders and
  OS clutter (`.DS_Store`, `Thumbs.db`, `desktop.ini`) do not count. `clean_tree` is then
  false, and `freeze` and `--require-frozen` refuse for the same reason.

The evidence also records whether `.rigel/policy.toml` exists and its SHA-256. Commit first,
use a clean checkout without personal overlays, then run, to produce evidence.

## Freezing a protocol

An AI assistant can draft the requirements and tests, but a person approves them. The approval
is a **freeze**: an annotated git tag on the reviewed commit. Rigel uses your own `git`, only
creates tags, and never pushes.

```sh
rigel protocol freeze <project> --tag protocol-v1 [--message "approved by QA, ticket 123"]
rigel protocol status <project>
```

`freeze` refuses (and lists every reason) unless the working tree is clean (`.rigel/` aside, as
for a dry run), the tag does not exist yet, the project validates and every requirement has a
test (an unknown requirement id in a test also blocks it). The tag name follows
`git check-ref-format`, uses only letters, digits and `. _ - /`, and may not start with `-` or be `HEAD`. Then it creates the annotated tag on `HEAD`.
The tag message carries a marker line and the facts of the freeze:

```
approved by QA, ticket 123

Rigel-Protocol-Freeze: 1
Requirements: 12
Tests: 30
Protocol-SHA256: <sha256 over the git blob ids of requirements.toml, the collection files and the test files>
```

It prints `git push origin refs/tags/protocol-v1`; publish the tag yourself. On GitHub, add a tag
protection rule (or a ruleset) for the tag names you use and publish a release from the tag:
that makes the freeze tamper-resistant, because a local tag can be moved.

The flow: the AI drafts (a branch) -> people review the pull request -> merge ->
`rigel protocol freeze --tag protocol-v1` on the merge commit -> push the tag -> protected
tags on GitHub -> every run records the tag.

`status` compares `HEAD` with the freeze tag on it, or else the newest freeze tag (by tagger
date) that is an ancestor of `HEAD`. Only annotated tags with the marker line count. It shows
whether `HEAD` is that tag and the requirement and test files changed since it (committed,
uncommitted, deleted), or `Never frozen`. A tag whose stored digest no longer matches the
protocol is reported as not frozen. Freezing and `status` run `git` in the project, which reads the
repository's configuration, so the project must be trusted (`rigel trust`, or `--trust`).

In the evidence:

* `evidence.json` has `frozen_tag` (a freeze tag pointing at the run's commit, else `null`),
  `latest_freeze_tag` and `changed_since_freeze`.
* `report.html` shows **Frozen protocol: <tag>**, or **Not frozen: this commit has no freeze
  tag** with the latest tag and the changed files.
* `rigel protocol verify` prints `frozen protocol: <tag>`.
* `evidence.json` also records `frozen_tag_object` (the tag object id) and `frozen_sha256` (the stored digest); a mismatch with the protocol at run time is flagged.
* `rigel protocol run --require-frozen` refuses to run when the commit has no freeze tag, the tree is not clean, protocol files changed since the tag or the digest does not match.

The desktop Requirements screen shows the same status (`Frozen: <tag>`, `Changed since <tag>:
N files`, `Never frozen`) with a **Freeze...** button, and the evidence screen shows the tag.
The MCP server has a read-only `protocol_status` tool; agents cannot freeze, because the
freeze is the human approval.

## `rigel protocol sign-step`

```sh
rigel protocol sign-step <evidence-dir> <step-path> --result pass|fail --tester "Name" [--comment "..."] [--screenshot shot.png]
```

Records a manual step (time in UTC), copies the screenshot into the folder, updates
`evidence.json`, `report.html` and the traceability, appends to `log.jsonl` and rewrites
`SHA256SUMS` last. Before it changes anything it copies the current `SHA256SUMS` and
`evidence.json` to `history/NNN-SHA256SUMS` and `history/NNN-evidence.json` and logs the
fingerprint it replaces, so the fingerprint recorded when the run ended stays provable after
any number of signatures. A step that already has a result cannot be changed, and a folder that
fails verification is not modified. The folder is locked (`.lock`) while it changes, so two
testers never overwrite each other. The tester is the name as typed; this is not an electronic
signature (see [What a signature in Rigel is, and is not](#what-a-signature-in-rigel-is-and-is-not)).

## `rigel protocol verify`

```sh
rigel protocol verify <evidence-dir>
```

Re-hashes every file against `SHA256SUMS` and prints `OK` or each `MISMATCH`, `MISSING`,
`EXTRA`, `UNSAFE` (symlink or other non-regular entry, never followed) and `ERROR` file, then
`fingerprint: <sha256 of SHA256SUMS>`. Exit code 1 on any difference.

`OK` is file integrity only: it says the files are unchanged, not that the run passed or is
evidence. Verify therefore also prints, from `evidence.json`, `DRY RUN: NOT EVIDENCE (reason)`
for a dry run, `verdict: ...` (`NO DEVIATIONS`, `DEVIATIONS FOUND (n)`, `INCOMPLETE: ...`) and
`tester: <name> (name as typed)`; `--json` carries `dry_run`, `verdict` (`pass`, `fail`,
`incomplete`) and `verdict_text`. The MCP `verify_evidence` tool returns `integrity` (`OK` or
`MISMATCH`; the old name `result` is still returned with the same value) next to `verdict`, `dry_run` and `tester`. The exit
code stays the integrity result.

For a signed folder it also replays the signature history: each replaced manifest must hash to
the fingerprint the log names and still match the files that never change, and each signature
may change only its own manual step; a `report` line (`rigel protocol report`) may only add its
PDF. Every `sign-step` line in `log.jsonl`, the latest
included, must say what its manual record says: `who` is the record's tester, `at` its time and
`detail` its step, verdict and screenshot (any other change prints `HISTORY ...` and fails). It then
prints `run fingerprint: <sha256>`, the fingerprint the folder had when the run ended. Folders
signed by Rigel before 1.0 have no history and print `run fingerprint: unknown`.
`evidence.json`, `report.html` and `log.jsonl` must be listed, and so must every capture and
screenshot that `evidence.json` names: a capture deleted together with its manifest line prints
`MISSING <file> (named in evidence.json, not listed in SHA256SUMS)`. An `evidence.json` that
does not read as evidence is an `ERROR`, and a `report.html` written by another Rigel version
must still carry the SHA-256 of `evidence.json`. `sha256sum -c SHA256SUMS`
checks the listed files but does not notice extra files; `rigel protocol verify` does.

## `rigel protocol report`

```sh
rigel protocol report <evidence-dir> [--template reports/<name>.typ] [--pdfa]
```

Renders a PDF of an evidence folder in-process with [Typst](https://typst.app) (ADR 0045) and
adds it to the folder: `report.pdf` for the built-in report (what `report.html` shows: header,
freeze, verdict, traceability matrix, steps, setup, deviations and the SHA-256 of
`evidence.json`), `report-<name>.pdf` for a project template. A name that is taken gets
`-NNN` (the change number); a report never replaces a file. `--pdfa` writes PDF/A-2b for
archiving. The MCP tool `render_report` does the same.

**Provable like a signature.** The report takes the folder's lock, refuses a folder that fails
`verify`, keeps the current `SHA256SUMS` and `evidence.json` in `history/NNN-*` (the same
numbering as `sign-step`), writes the PDF, appends a `report` line to `log.jsonl` (template and
its SHA-256, the template-folder files it read and their SHA-256, Rigel version, output file and
its SHA-256, `pdfa`) and rewrites `SHA256SUMS` last. `rigel protocol verify` replays it with the
signatures: a report may only add its own PDF (a file the replaced manifest did not list, with
the hash its log line records) and `evidence.json` must be byte for byte the same before and
after, so a report can never change a step result.

**Reproducible.** The output depends only on the template, `evidence.json` and the Rigel
version: fonts are bundled (Libertinus Serif, SIL Open Font License 1.1), the document date and
`datetime.today()` are the run's end time, and nothing else reads a clock. A reviewer can render
the same folder again and compare hashes.

**Project templates** live in `reports/*.typ`. Everything under `reports/` is part of the
protocol freeze digest, so a frozen protocol fixes its report layout, and `rigel protocol
status` lists changed templates. A template reads only:

* `evidence.json` (`json("evidence.json")`) and the captures and screenshots it names
  (`json("captures/01-x.json")`, `image("screenshots/03-x.png")`);
* files in the template's own folder (for example `reports/lib/*.typ`, a logo), never through a
  symlink, never hidden files, never `..`. They are hashed into the log line;
* `sys.inputs`: `evidence-sha256`, `verdict` (`pass`, `fail`, `incomplete`), `verdict-text`,
  `freeze-line`, `frozen` (`"true"`/`"false"`), `scope`, `rigel-version`, `template`.

There is no network, no other file and no Typst package (`@preview/...` is refused: copy a
package next to the template and import it by relative path). Typst errors come back as
`reports/<name>.typ:<line>:<column>: error: ...`.

**Computed findings: `rigel.evidence.publish(key, value)`.** A test script (JavaScript or Python;
`pm.evidence.publish` is the same) attaches a JSON value to its step's record. The values appear
in `evidence.json` under the step's `published` (so they are hashed with everything else),
secrets masked. Keys are 1-64 characters of `A-Z a-z 0-9 _ . -`; a later value for the same key
replaces the earlier one; at most 256 KiB per step, beyond that the script gets an error and the
step fails. Scripts still cannot write files.

```js
const rows = rigel.response.json().rows;
rigel.evidence.publish("orders.count", rows.length);
rigel.evidence.publish("rule.R-7", { ok: rows.every((r) => r.total >= 0), checked: rows.length });
```

```python
rows = rigel.response.json()["rows"]
rigel.evidence.publish("orders.count", len(rows))
```

A complete template (`reports/summary.typ`):

```typst
// reports/summary.typ: a one-page validation summary.
#let ev = json("evidence.json")
#set document(title: "Validation summary: " + ev.protocol)
#set page(paper: "a4", numbering: "1 / 1")
#set text(size: 10pt)

= Validation summary: #ev.protocol

#table(
  columns: (auto, 1fr),
  [Commit], [#ev.commit],
  [Frozen], [#sys.inputs.at("freeze-line")],
  [Tester], [#ev.tester],
  [Run], [#ev.started to #ev.ended (UTC)],
  [Verdict], [*#sys.inputs.at("verdict-text")*],
)

== Requirements
#table(
  columns: (auto, 1fr, auto),
  [*Id*], [*Requirement*], [*Status*],
  ..ev.traceability.map(t => (
    t.requirement,
    ev.requirements.find(r => r.id == t.requirement).text,
    upper(t.status),
  )).flatten(),
)

== Findings
// Values a test published with rigel.evidence.publish(key, value).
#for s in ev.steps.filter(s => s.at("published", default: (:)).len() > 0) [
  *#s.name* (#upper(s.result)):
  #for (k, v) in s.published [ #k = #repr(v); ]
  \
]

SHA-256 of evidence.json: #raw(sys.inputs.at("evidence-sha256"))
```

## What the hashes do and do not prove

The hashes detect accidental or naive changes. They do **not** stop someone with write access
to the folder from changing the files and `SHA256SUMS` together. Record the fingerprint (the
SHA-256 of `SHA256SUMS`, printed by `run`, `sign-step`, `report` and `verify`) outside the folder: in the
change ticket, in a commit, or in write-once storage, right after the run. A reviewer compares it
with the `run fingerprint` that `rigel protocol verify` prints (the plain `fingerprint` once no
step has been signed). If it does not match, the folder was changed between the run and the first
signature, or its history was rewritten. The history does not stop someone with write access from
rewriting the run's own results before anyone records the fingerprint, or from changing the
latest manual record together with its log line and `SHA256SUMS` (nothing later in the folder
covers it); for that, record the latest fingerprint after each signature too, or keep the folder
in write-once storage.

### What a signature in Rigel is, and is not

"Sign", "signed" and "Signed by" in Rigel (the `sign-step` command, the report line
`Signed by <name> at <time>`, "signature history") mean one thing: a manual step result was
recorded, with the name given in `--tester` or in the app, typed as free text, and a UTC time.

It is **not** an electronic signature under 21 CFR Part 11 or a similar rule. Rigel does not
check who the tester is (no accounts, no password or second factor at signing), records no
meaning of the signature (such as review or approval), and does not bind the record to a
credential. Anyone who can run Rigel on the evidence folder can record a step under any name.
The hashes and the signature history detect changes to the folder (see below); they do not
prove identity, and the folder is not immutable storage.

If your process needs approvals that are attributable to a person, take them outside Rigel:
for example pull request reviews and protected tags on your git host, or your own document
system. Using Rigel, or its tests passing, does not by itself make a system or a process
compliant with Part 11, GxP or SOX; that depends on your own procedures and validation.

## Library API (`rigel_assure::protocol`)

* `run_protocol(ProtocolOptions) -> Result<ProtocolRun, String>` (async); `ProtocolOptions::new(root, tester)` starts restricted: set `trust = Trust::Full` once the project is trusted, `run_protocol` refuses anything else. `policy: Option<Arc<dyn PolicyHook>>` carries governance: `protocol_policy::GovernanceHook` is the shared implementation (CLI and desktop), and `protocols::Protocols` is the WebSocket/SSE/gRPC backend to pass as `protocols`. The desktop loads the project's policy the way its other sends do and refuses a "needs confirmation" decision (a run cannot ask); refused sends show on the evidence screen.
* `sign_step(dir, SignOptions) -> Result<Evidence, String>` (blocking).
* `add_report(dir, ReportOptions) -> Result<ReportOutcome, String>` (blocking, CPU-heavy) and `report_pdf::render(dir, template, pdfa)` (renders without writing); built with the `pdf` cargo feature (on in the `rigel` and desktop binaries).
* `verify(dir) -> Result<VerifyReport, String>` and `fingerprint(dir)` (blocking).
* `git_state(root) -> GitState` (blocking; git can run configured programs, so it only runs after the trust check).
