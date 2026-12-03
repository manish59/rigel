# 0019: Git-native team mode; the team server is paused

**Status:** accepted (2026-12-03). Supersedes ADR 0010 for now: work on the team server stops.
Its existing crates and tests stay in the repository and keep passing, but no new server work is
done and the server and enterprise rows leave the 1.0 scope. The git host is the shared layer
(storage, review, history, permissions) between team members.

## Context

Companies have many teams, each maintaining its own API collections. Most of what a
collaboration server would provide (sign-in, SSO, permissions, review and approval, history,
audit, comments, notifications, CI runs) is already provided by the git host every company
uses: GitHub (or GitLab, Azure DevOps, Bitbucket). Building those again in a Rigel server is
weeks of work, and every company would then have to deploy, secure and trust one more service.
The product rule "integrate, don't rebuild" points the other way.

## Decision

- **A team's collections live in a git repository the team owns.** Collaboration is git:
  branches, pull requests, required reviewers, CODEOWNERS, branch protection, commit history.
  Accountability is the commit and review record: who changed which request, when, why and who
  approved it.
- **Identity and permissions come from the git host**: the user signs in to GitHub (device flow
  or `gh`) and Rigel acts with that user's permissions. Rigel adds no accounts and no roles of
  its own for team mode.
- **No org-wide repository browsing.** The user starts a collection from scratch or clones one
  by URL (or `owner/repo`). Rigel does not list or index an organization's repositories.
- **Secrets never enter the repo.** Environments hold secret references (vault, cloud secret
  managers, 1Password, keychain) resolved on each machine. Commits are checked by the secret
  scanner before they are made.
- **The desktop app hides git for people who don't use it.** "Propose change" creates a branch,
  commits, pushes and opens a pull request in one action. Review, comments, approval and merge
  happen on the git host: the app does not rebuild those screens and links to the pull request
  instead (owner decision 2026-12-03; see `docs/tasks/git-propose-change.md`).
- **Failures become tickets in one click.** The user sees a built-in **Create issue** dialog:
  on first use it asks for the tracker (Jira or GitHub), site URL, project and an API token
  (stored in the OS keychain); afterwards it opens pre-filled (title, description, type,
  priority, labels) and the user edits and clicks Create. The result shows the ticket key and
  link. Under the dialog, the ticket is created by an ordinary request in the collection, so
  teams can see and extend the exact call ("Advanced") and any other tracker with a REST API
  works by editing that request. Owner decision 2026-12-03: the polished dialog is the primary
  experience; the request is the mechanism. The collection names its ticket request in
  `rigel.toml`:

  ```toml
  [issues]
  create = "tickets/create-jira-issue.req.toml"  # the request Rigel sends
  key    = "$.key"                                # JSONPath of the ticket id in the response
  link   = "https://acme.atlassian.net/browse/{{ticket.key}}"
  find   = "tickets/find-open-issue.req.toml"    # optional duplicate check
  ```

  - "Create issue" on a failed request, test or run renders that request with `{{issue.title}}`,
    `{{issue.description}}` (request, redacted headers, status, scrubbed body excerpt, failed
    assertions, a `curl` reproduction, run id, Rigel version), `{{issue.labels}}` and
    `{{issue.fingerprint}}`. All of it passes through the secret scanner, and environment values
    are never included. The user sees the rendered request before it is sent.
  - Any tracker with a REST API works: Jira, GitHub, GitLab, Linear, ServiceNow, Azure Boards, an
    internal system. Auth is the request's own auth with secrets from the environment or keychain.
  - Rigel ships templates that add a working ticket request for common trackers (Jira Cloud,
    Jira Data Center, GitHub Issues, GitLab Issues).
  - With `find`, Rigel searches by fingerprint first and offers to comment on an open ticket
    instead of creating a duplicate.
  - The ticket key and link are stored with the run and shown on the request.
- **CI is the git host's CI**: a Rigel GitHub Action (and GitLab template) runs collections on
  pull requests and posts the result as a check and a comment.
- **The team server is paused.** Dashboards across many repositories, monitoring inside private
  networks or a central secret broker would justify reviving it, if a company needs them.

## Consequences

- The near-term "team" backlog becomes: Propose change (one click; see
  `docs/tasks/git-propose-change.md`), pre-commit secret check, Create issue (a ticket request plus templates),
  the Rigel GitHub Action. Server and enterprise rows (`srv.*`, `ent.*`, `gui.team-client`,
  `gui.server-account`, `gui.remote-runs`) leave the 1.0 scope.
- Real-time co-editing is out of scope; pull requests are the collaboration model.
- Teams on other git hosts get git-level collaboration everywhere, and PR and issue features as
  each host is supported.
