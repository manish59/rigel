# 7. Working with git

Rigel has no team server to sign up for. A team's collections live in a git repository the team
owns, and git is the collaboration layer: branches, pull requests, reviewers, history
(see [ADR 0019](../decisions/0019-git-native-team-mode.md)). Because every request is its own
small TOML file, Rigel can diff and merge **per request and per field**, not per line.

Example: [`examples/tutorials/07-git`](../../examples/tutorials/07-git), a two-request "Team API".
Everything below was run in a fresh local repository; no GitHub account is needed until the pull
request step.

## Clone

```sh
rigel clone owner/repo              # GitHub shorthand
rigel clone https://git.example.com/team/api-tests.git
rigel clone ~/src/team-api team-api-copy   # any git URL or path works
```

```text
Cloned into /.../team-api-copy
Found:
  rigel    .  (Tutorial 07: Team API)
  openapi  api.yaml  (api.yaml)
```

Rigel lists the collections and specs it found. **Desktop:** **GitHub: sign in**, then
**GitHub: browse repositories**, or open a cloned folder with Cmd+O.

## Edit and see what changed

Change a request on a branch (here Ada adds a page size):

```diff
-url = "{{base}}/teams/1/members"
+url = "{{base}}/teams/1/members?limit=50"
```

```sh
rigel git status
rigel git diff
```

```text
On ada/members-limit
.:
  modified   teams/02-members.req.toml
```

```text
.:
  ~ GET Team members (teams/02-members.req.toml) [url]
```

The diff names the request and the fields that changed (`url`), so a reviewer sees "the members
request's URL changed" rather than a line diff. Compare any two revisions with
`rigel git diff --from main --to my-branch`. **Desktop:** **Git: toggle panel** and **Git:
review changes (semantic diff, staging)**.

## Merge conflicts, per field

Meanwhile Grace changed the same request on `main`: a different page size **and** the `Accept`
header. Merging Ada's branch:

```sh
git switch main
rigel git merge ada/members-limit
```

```text
1 conflict(s):
teams/02-members.req.toml :: url
    base:   "{{base}}/teams/1/members"
    ours:   "{{base}}/teams/1/members?limit=20"
    theirs: "{{base}}/teams/1/members?limit=50"
Resolve with: rigel git resolve <file> --field <field> --take ours|theirs
```

Only `url` conflicts. Grace's header change touched a different field of the same file, so it
merged on its own (plain `git merge` would have reported the whole file). Resolve and finish:

```sh
rigel git resolve teams/02-members.req.toml --field url --take theirs
rigel git merge --continue
```

```text
teams/02-members.req.toml: resolved and staged
All conflicts resolved. Run `rigel git merge --continue`.
```

```text
Merge committed (55fb7536ee).
```

The merged file has Ada's URL and Grace's header:

```toml
url = "{{base}}/teams/1/members?limit=50"
...
value = "application/vnd.team+json"
```

`rigel git resolve ... --value '"{{base}}/teams/1/members?limit=30"'` sets a custom value
(JSON); `rigel git merge --abort` gives up. `rigel git pull` fetches and merges the same way.
**Desktop:** **Git: merge and resolve conflicts** shows base, ours and theirs per field.

## Pull requests

```sh
rigel push -m "members: page size 50" --branch ada/members-limit   # commit, push, print the PR URL
rigel git pr create --title "Members page size 50"
rigel git pr list
rigel git pr show 42                 # changed requests, comments per file, checks
```

These talk to GitHub (also GitLab, Azure DevOps, Bitbucket via `--provider`) with your own
account's permissions. **Desktop:** **GitHub: pull requests**.

## Keep secrets out of the repo

- Secret variables have `secret = true` and no value in the file
  ([tutorial 1](01-getting-started.md#secrets-never-land-in-git)).
- Run history (`.rigel/runs/`) is local and not meant to be committed.
- `rigel scan secrets .` before you push:

```text
0 finding(s) in .
```

## Run the example

```sh
cd examples/tutorials/07-git
rigel mock --from api.yaml --port 4010     # terminal 1
rigel run . -e local --trust               # terminal 2: 2 requests, 4 tests
```

Next: [Import, export, proxy and load](08-import-export-load.md).
