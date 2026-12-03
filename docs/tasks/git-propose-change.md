# Git: detect changes, create a pull request (simple)

Status: planned, after the desktop beta. Owner decision 2026-12-03: **do not reinvent GitHub
screens in the app.** Review, comments, approval and merge happen on GitHub; the app links there.

## Flow

1. A collection cloned from a git host knows its remote and default branch.
2. Edits show a badge in the sidebar: "N changes".
3. One panel: changed requests with checkboxes (stage) and a short per-request diff, a branch
   name (prefilled, e.g. `rigel/update-orders-api`), a commit message, and one button:
   **Create pull request** = create branch, commit, push, open the PR against the default branch.
4. Rigel shows the PR link; clicking opens it in the browser.
5. "Pull latest" updates from the default branch, with a clear message on conflict.
6. Direct push to the default branch only when the repo allows it; PR is the default.

## Out of scope

In-app PR list, PR review, comments, approvals, changed-files view, merge buttons. Existing
PR code in `rigel-vcs` and the CLI stays; the desktop UI shows "Open on GitHub" instead.

## Reuses

`rigel-vcs` status, diff, commit, push, PR creation (GitHub; others later). See ADR 0019.
