# Suite O: Version control (removed) (git panel, semantic diff, merge, pull requests)

> **Removed.** In-app git is gone (ADR 0030 update: git through the user's own tools). `--qa=O*`
> is no longer run and its driver (`apps/rigel-desktop/src/qa/o.rs`) was deleted; the cases below
> are kept for history only.

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Every case uses **local repositories only**: the case's copy of the test collection is made a
git repository, and its remote is a bare repository in the case's temp folder reached by a
`file://` URL. A "teammate" is a second clone of that bare repository. No network, no real
repositories and no credentials are used. The runner gives each case its own
`GIT_CONFIG_GLOBAL` (user "Rigel QA", `qa@example.test`, default branch `main`) and
`GIT_TERMINAL_PROMPT=0`. Screenshots: `$OUT/<ID>/`.

## O1 Git panel

### O1.1 Clone a collection by URL (file://)

- **Preconditions:** welcome screen; a bare repository holding the test collection
- **Steps:** Type the `file://` URL in the welcome screen's clone field; click **Clone**; close the collection; type `https://user:secret@example.test/repo.git`; click **Clone**.
- **Expected:** The repository is cloned into the app's data folder (`workspaces/`) and its collection opens (restricted, branch `main` in the status bar); the URL with an embedded password is refused before git runs and opens nothing.
- **Automated:** `--qa=O1.1` (`apps/rigel-desktop/src/qa/o.rs`)
- **Screenshots:** `01-url.png`, `02-cloned.png`, `03-refused.png`

### O1.2 Request changes, commit and push

- **Steps:** Open `01-health`; change its URL; ⌘S; open the Git panel (⌘K "Git: toggle panel"); type a commit message; **Commit**; **Push**.
- **Expected:** The panel shows branch `main`, the changed request and 1 file to commit; Commit says "Committed"; Push says "Pushed"; the bare repository's log has the commit.
- **Automated:** `--qa=O1.2`
- **Screenshots:** `01-changes.png`, `02-committed.png`, `03-pushed.png`

### O1.3 Pull shows the incoming request changes

- **Steps:** The teammate changes `01-health`'s URL and pushes; click **Pull**; click **Pull** again.
- **Expected:** "Pulled; N request change(s)" with the request listed under it; the file has the teammate's change; the second pull says up to date.
- **Automated:** `--qa=O1.3`
- **Screenshots:** `01-before.png`, `02-pulled.png`

### O1.4 Create and switch branches

- **Steps:** Type `feature/qa` in the branch field; **Create**; click the `main` chip.
- **Expected:** The panel and git are on `feature/qa`, then back on `main`.
- **Automated:** `--qa=O1.4`
- **Screenshots:** `01-created.png`, `02-switched.png`

### O1.5 Diverged pull, then rebase

- **Steps:** The teammate pushes a change to `05-echo-delete`; commit a change to `01-health` locally; **Pull**; **Rebase**.
- **Expected:** Pull reports diverged branches and offers Rebase and Merge; Rebase says "Integrated"; the log has the local commit on top of the teammate's.
- **Automated:** `--qa=O1.5`
- **Screenshots:** `01-diverged.png`, `02-rebased.png`

### O1.6 A folder that is not a repository

- **Preconditions:** the test collection without `.git`
- **Steps:** Open the Git panel; **Refresh**.
- **Expected:** "This collection is not inside a git repository."; only Review changes and Refresh are offered (no Commit, Pull, Push or branch Create).
- **Automated:** `--qa=O1.6`
- **Screenshots:** `01-not-a-repo.png`

## O2 Review changes and merge

### O2.1 Field-level diff, stage, commit

- **Steps:** Change `01-health`'s method to POST outside the app; ⌘K "Git: review changes…"; click the file; **Stage**; type a message; **Commit**.
- **Expected:** The diff names the changed field (`method`, GET → POST); staging moves it; the commit lands in git with the message.
- **Automated:** `--qa=O2.1`
- **Screenshots:** `01-diff.png`, `02-staged.png`, `03-committed.png`

### O2.2 Compare two revisions

- **Steps:** Tag `v1`, change `01-health`'s URL and commit; Review changes → **Compare**; type `HEAD~1` and `HEAD`, **Compare**; then `HEAD~1..HEAD`, then `--output=x` in the first field, **Compare** each; then `v1` and `main`, **Compare**; click Working, Staged, Unstaged.
- **Expected:** `HEAD~1` against `HEAD` shows the `url` change (revision expressions such as `HEAD~1`, `HEAD^`, `main~2`, short SHAs and `HEAD@{1}` are accepted); a range is refused ("is a range") and a value starting with `-` is refused; `v1..main` shows the `url` change; the other views open.
- **Automated:** `--qa=O2.2`
- **Screenshots:** `01-expression.png`, `02-refused.png`, `03-compare.png`, `04-working.png`

### O2.3 Per-field conflict resolver, then continue

- **Preconditions:** branch `other` sets `01-health` to PUT, `main` to POST
- **Steps:** ⌘K "Git: merge and resolve conflicts"; click the `other` branch; click the conflicted file; **Use theirs**; **Continue merge**.
- **Expected:** One conflict on `method` (base GET, ours POST, theirs PUT); Use theirs settles it; Continue creates a merge commit with two parents; the file has PUT and keeps its docs and test script.
- **Automated:** `--qa=O2.3`
- **Screenshots:** `01-merge-tab.png`, `02-conflict.png`, `03-resolved.png`, `04-merged.png`

### O2.4 Continue with an open conflict; abort

- **Steps:** As O2.3 up to the conflict; click **Continue merge**; click **Abort merge**.
- **Expected:** Continue is disabled ("Resolve every conflict first") and the merge stays in progress; Abort ends it and the file is back to POST.
- **Automated:** `--qa=O2.4`
- **Screenshots:** `01-merge-tab.png`, `02-refused.png`, `03-aborted.png`

## O3 Pull requests

### O3.1 Provider APIs (automated, crate level)

- **Expected:** GitHub, GitLab, Azure DevOps and Bitbucket listing, review comments and publish
  flows are tested against local mock servers (`wiremock`) in `crates/rigel-vcs` (provider
  tests, `tests/vcs.rs`) and `rigel-cli` (`e2e_publish_tests`); errors never contain the token.
- **Automated:** `cargo nextest run -p rigel-vcs -p rigel-cli` (685 tests with the other P4 crates, all pass)

### O3.2 Pull requests in the app (manual)

The desktop's **Publish** and **Open pull request** buttons talk to GitHub only; GitLab, Azure
DevOps and Bitbucket are in the CLI (`rigel git pr …`). These need a real account and are manual.

## Manual checklist

- [ ] O-man.1 Clone a real repository by `owner/repo` and by an HTTPS URL (Git credential helper).
- [ ] O-man.2 Push to a protected branch: the error is shown and the work stays committed.
- [ ] O-man.3 **Publish** a new branch and **Open pull request** on GitHub; the PR opens in the browser.
- [ ] O-man.4 Review a GitHub pull request from the app: file list, comments, approve.
- [ ] O-man.5 `rigel git pr list` / `review` against GitLab, Azure DevOps and Bitbucket test projects.
- [ ] O-man.6 Windows with `core.autocrlf=true`: see `docs/windows-checklist.md` section 7.
