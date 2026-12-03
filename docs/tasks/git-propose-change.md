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

## Conflicts

- Different requests (files) and different fields of one request merge automatically
  (`rigel-vcs` per-field merge).
- A conflict = both sides changed the same field. It surfaces on "Pull latest", or when the
  host reports the PR branch conflicts; then the user runs "Pull latest" and afterwards
  "Update pull request" (push to the same branch).
- The request gets a conflict mark; opening it shows only the conflicting fields, side by side,
  with Keep mine / Keep theirs / Edit per field. Continue is enabled when none remain.
- Never write `<<<<<<<` markers into collection files. Cancel restores the pre-pull state.
  Plain TOML files mean external tools (VS Code, git CLI) also work.

## Out of scope

In-app PR list, PR review, comments, approvals, changed-files view, merge buttons. Existing
PR code in `rigel-vcs` and the CLI stays; the desktop UI shows "Open on GitHub" instead.

## Reuses

`rigel-vcs` status, diff, commit, push, PR creation (GitHub; others later). See ADR 0019.
