# 0019: Git-native team mode; the team server is optional

**Status:** accepted (2026-12-03). Narrows ADR 0010: the server and enterprise rows stay in the
catalog, but teams are no longer expected to run a Rigel server to collaborate.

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
  commits, pushes and opens a pull request in one action. Reviewers see the per-field request
  diff and can approve, comment or request changes inside Rigel.
- **Failures become tickets in one click.** From a failed request, test or run, "Create issue"
  files a ticket in the team's tracker (GitHub Issues or Jira first; GitLab, Linear and Azure
  Boards later), configured per collection:
  - The ticket carries the request (method, URL, redacted headers), the response status and a
    scrubbed body excerpt, the failed assertions, the environment *name* (never values), a
    `curl` reproduction, the run id and the Rigel version. Everything passes through the secret
    scanner, and the user sees a preview before anything is created.
  - Auth: the GitHub sign-in Rigel already has; Jira Cloud with an API token or OAuth 2.0
    (stored in the OS keychain), Jira Data Center with a personal access token.
  - Duplicates: a fingerprint of request and failure is stored in the ticket; if an open ticket
    has it, Rigel offers to comment on that ticket instead of opening a new one.
  - The ticket link is stored with the run and shown on the request.
  - Without credentials, Rigel falls back to opening the tracker's new-issue page prefilled.
- **CI is the git host's CI**: a Rigel GitHub Action (and GitLab template) runs collections on
  pull requests and posts the result as a check and a comment.
- **The team server becomes optional**: it is for what git cannot do, such as dashboards across
  many repositories, monitoring inside private networks and a central secret broker. It is built
  when a company needs those, not before.

## Consequences

- The near-term "team" backlog becomes: Propose change (one click), PR review actions in the
  app, CODEOWNERS view, pre-commit secret check, Create issue (GitHub, Jira), the Rigel GitHub
  Action. Server rows such as web UI, sync, comments, review, history and notifications move
  behind real demand.
- Real-time co-editing is out of scope; pull requests are the collaboration model.
- Teams on other git hosts get git-level collaboration everywhere, and PR and issue features as
  each host is supported.
