# 1. Getting started

You will install Rigel, send a first request, save it in a collection, switch environments and
keep a secret out of git. About 10 minutes.

Example: [`examples/tutorials/01-getting-started`](../../examples/tutorials/01-getting-started)

## Install

Prebuilt from the latest GitHub release. macOS and Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.ps1 | iex
```

Or with Homebrew (macOS and Linux): `brew install manish59/tap/rigel`.

This installs the desktop app (`~/Applications/Rigel.app` on macOS, an app-menu entry on Linux)
and the `rigel` CLI in `~/.local/bin`. Every download is checked against the release's
`SHA256SUMS`. Want only the CLI? `... | sh -s -- --cli-only`. On Windows it goes to
`%LOCALAPPDATA%\Programs\Rigel` with a Start menu entry; an `.msi` is also on the
[releases page](https://github.com/manish59/rigel/releases) (see
[install-windows.md](../install-windows.md)). Building from source is in the
main [README](../../README.md#install).

## Start a local API to play with

The tutorial folder has `api.yaml`, a tiny OpenAPI spec for a "Notes" API. Rigel can serve it
as a mock, so you have something real to call:

```sh
cd examples/tutorials/01-getting-started
rigel mock --from api.yaml --validate --port 4010
```

```text
OpenAPI: api.yaml
warning: no `servers` defined; baseUrl defaults to http://localhost
validating requests against api.yaml
METHOD  PATH    EXAMPLE STATUS
GET     /health 200     200
GET     /notes  200     200
POST    /notes  201     201
mocking 3 example(s) on http://127.0.0.1:4010
```

Leave it running and open a second terminal. (Desktop: **Mock: open servers** in the command
palette, Cmd+Alt+S, then **Mock from file…** and pick `api.yaml`.)

## Your first request

**Desktop.** Press **Cmd+N** for a new request, type `http://127.0.0.1:4010/health` in the URL
bar and press **Cmd+Enter**. The response, status, size and timing appear on the right.

**CLI.** `rigel send` is curl with assertions:

```sh
rigel send GET http://127.0.0.1:4010/health --expect status=200 --expect 'json $.status = ok'
```

```text
200 OK · 28 ms · 42 B
{
  "status": "ok",
  "version": "1.0.0"
}
expect ok: status=200
expect ok: json $.status = ok
```

## Save it in a collection

A collection is a folder of plain TOML files, one per request, so it diffs and reviews well in
git. The example already holds three requests:

```
01-getting-started/
  rigel.toml                    # name, collection-wide auth (an API key header)
  environments/local.toml       # base URL, and the api_key secret (no value)
  notes/01-health.req.toml      # one request per file
  notes/02-list-notes.req.toml
  notes/03-create-note.req.toml
```

```toml
# notes/03-create-note.req.toml
name = "Create a note"
seq = 3
method = "POST"
url = "{{base}}/notes"

[body]
type = "json"
text = '''
{ "title": "Try Rigel", "done": false }
'''

[scripts.tests]
code = '''
rigel.test("created (201)", () => rigel.response.to.have.status(201));
rigel.test("has an id", () => rigel.expect(rigel.response.json().id).to.be.a("number"));
'''
```

**Desktop.** **File > Open folder…** (Cmd+O) and pick `examples/tutorials/01-getting-started`.
To save a new request, press **Cmd+S** and choose a folder; Rigel writes the `.req.toml` file.
Start your own collection with `rigel new my-api`.

![The getting-started collection open in Rigel](img/01-collection.png)

## Start from scratch

**No folder at all.** **Just start** on the welcome screen (or "Just start" in the Cmd+K
palette) opens a blank **Untitled** request with the cursor in the URL field and a sidebar that
reads "Unsaved scratch requests". Send works and environments apply as usual;
nothing is written to a folder of yours. Scratch requests are kept in the app's own data
directory, so quitting does not ask about them and they come back next time (the welcome card
then reads **Resume scratch**). Press **Cmd+S** to keep them: Rigel asks for a new collection
(the dialog below) or **Existing collection…**, moves every scratch request into it and opens
it.

**A new, empty collection.** To begin with nothing pre-filled but a folder, choose
**New collection…** on the welcome screen (also **File > New Collection…** or
**New collection** in the Cmd+K palette, even with another collection open). Give it a name (default "My API") and a location (default
`~/Documents/Rigel`, created if missing; imports made with no collection open go there
too). Inside an open project the collection goes in its `collections/`; otherwise Rigel creates
the project `<location>/<name as a slug>/` (`rigel-project.toml`, an empty `local`
environment, a `.gitignore` for local state) with the collection in
`collections/<name as a slug>/`: no sample requests, no example data. See
[Projects and environments](../environments.md). A folder that already exists and is not empty is refused, so
nothing is overwritten. Tick **Initialize git repository** to run `git init` and add a
`.gitattributes` that keeps `*.toml` files at LF line endings on every OS.

You made the collection, so it opens trusted, with an empty sidebar ("No requests yet") and one
blank **Untitled** request with the cursor in the URL field. Type a URL, press **Cmd+Enter** to
send and **Cmd+S** to save it into the collection. From the terminal, `rigel new my-api` writes
a collection with two example requests instead.

## Environments and variables

`{{base}}` comes from `environments/local.toml`. Add `staging.toml` next to it with another
`base` and switch with `-e staging` (CLI) or the environment picker in the top bar (desktop).
Override one value for a single run with `--env-var base=http://127.0.0.1:5000`.

Lookup order for `{{name}}`: run values (set by scripts) > data file row > environment.
There are no collection variables or globals. `rigel env use staging` selects the environment
a run uses without `-e` (saved in `rigel-project.toml`). See [Projects and environments](../environments.md).

## Secrets never land in git

`api_key` is declared in the environment with `secret = true` and an empty value:

```toml
[[variables]]
key = "api_key"
value = ""
secret = true
```

The value lives outside the repository:

- **Desktop:** **Edit environments and variables…** (command palette), type the value; it is
  stored in the OS keychain, and shown masked everywhere.
- **CLI / CI:** an environment variable named `RIGEL_SECRET_<KEY>`:

```sh
RIGEL_SECRET_API_KEY=demo-key rigel run . -e local --trust
```

```text
Rigel · Tutorial 01: Getting started · env: local

→ notes / Health check
  GET http://127.0.0.1:4010/health [200 OK, 42 B, 8 ms]
  ✓ status is 200
  ✓ service says ok

→ notes / List notes
  GET http://127.0.0.1:4010/notes [200 OK, 133 B, 2 ms]
  ✓ status is 200
  ✓ two notes

→ notes / Create a note
  POST http://127.0.0.1:4010/notes [201 Created, 54 B, 1 ms]
  ✓ created (201)
  ✓ has an id

                executed  failed
  iterations           1       0
  requests             3       0
  tests                6       0

  total run duration: 36 ms
  seed: 4034110505 · run id: 76ce025f
  ✓ all passed
```

A secret can also be a reference to a secret manager (`vault://...`, `aws-sm://...`,
`keychain://...`, `env://NAME`); see [secrets.md](../secrets.md). `rigel scan secrets .` checks
a folder for anything that looks like a committed credential.

## Trust

A collection you cloned or imported runs **restricted** until you trust it: requests are sent,
but no scripts (so no tests) run:

```text
warning: workspace not trusted: scripts are skipped and request-level proxy/TLS overrides and file reads are disabled. Trust it with `rigel trust .` (or pass --trust for this run only)
```

`rigel trust .` trusts it for good; `--trust` (or `RIGEL_TRUST=1` in CI) trusts one run. The
desktop shows a "Trust this collection" banner.

Next: [Templates in depth](02-templates.md).
