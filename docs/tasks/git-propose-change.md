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

## Conflicts (resolved on the git host, not in the app)

- Rigel auto-merges what is safe: different requests (files) and different fields of one
  request (`rigel-vcs` per-field merge). Most pulls never show a conflict.
- A real conflict (both sides changed the same field) is **not resolved in the app**:
  - "Pull latest": Rigel aborts the merge, leaves the user's work untouched and explains that
    the PR will show the conflict on GitHub.
  - On a pull request the host reports as conflicting: Rigel shows "This pull request has
    conflicts" and a **Resolve on GitHub** button (opens the host's conflict editor). Afterwards
    "Pull latest" brings in the result.
  - When the host can't resolve on the web (rename/delete vs edit), Rigel shows the git
    commands to run locally.
- Never write `<<<<<<<` markers into the working collection; Rigel always leaves files loadable.
- Later, only if users ask: an in-app per-field resolver (Keep mine / Keep theirs / Edit),
  reusing the existing merge engine.

## Out of scope

In-app PR list, PR review, comments, approvals, changed-files view, merge buttons. Existing
PR code in `rigel-vcs` and the CLI stays; the desktop UI shows "Open on GitHub" instead.

## Reuses

`rigel-vcs` status, diff, commit, push, PR creation (GitHub; others later). See ADR 0019.
