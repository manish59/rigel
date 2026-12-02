# Task: Git + GitHub integration (clone, discover, pull/update, commit/push)

## Goal
A team keeps its API collections in a Git repo. A Rigel user can:
1. **Clone** a repo by URL, or pick one from their GitHub account, and see every collection inside it.
2. **Update**: pull the team's changes and see *which requests* were added, changed or removed, not just a list of files.
3. **Share**: commit and push local edits, on a branch if they want.
4. Do the same from the CLI, which the desktop app will later call as a library.

## You own
- A new crate `crates/rigel-vcs/` (lib), with its tests.
- `crates/rigel-cli/src/main.rs`: **add** new subcommands only, without changing existing ones.
- Root `Cargo.toml`: add the member dependency line `rigel-vcs = { path = "crates/rigel-vcs" }` and any allowed new deps. Add lines only.

## Design decisions (already made)
- **Use the system `git` binary** through `std::process::Command` / `tokio::process`, with no libgit2 and no gix for network operations. Industry practice (VS Code, GitHub Desktop) is to reuse the user's own git, which gives credential helpers, SSH agent, `.gitconfig`, proxies and enterprise CA setups for free.
  - Always pass `-c core.quotepath=off` and use porcelain/`-z` formats.
  - Never interpolate user input into a shell string; pass arguments only.
  - Reject repo URLs and refs that start with `-`, to prevent option injection.
- If `git` is missing, return a clear error explaining how to install it.
- **The GitHub API** (listing repos) uses `reqwest` with a token. Look for the token in this order: `GITHUB_TOKEN`, `GH_TOKEN`, then the output of `gh auth token` if `gh` is installed. Support GitHub Enterprise through a base URL (`--github-url https://ghe.corp/api/v3`). Paginate with the `Link` header. Never log or print the token.

## API (`rigel-vcs`)
- `clone(url, dest, opts: CloneOpts{branch, depth}) -> Result<Repo>`.
- `Repo::open(path)`.
- `repo.status() -> Status`: branch, ahead/behind, and changed files grouped by collection.
- `discover(repo_root) -> Vec<FoundCollection>`. It finds:
  1. Every Rigel collection: each directory with a `rigel.toml`, skipping `.git`, `target` and `node_modules`.
  2. Every **Postman collection JSON** in the repo (`*.postman_collection.json`, or any `*.json` whose `info.schema` contains `getpostman.com`), so a user can import it in one step.
  3. OpenAPI files (`openapi.{yaml,yml,json}`, or files with a `openapi:`/`swagger:` key) for a later importer.
- `repo.pull() -> PullResult`.
  - Fetch, then fast-forward if possible.
  - If the branches have diverged, return a `Diverged` result. The caller chooses rebase or merge; do not decide for them.
  - If the working tree has local changes, refuse with a clear message, or stash them when `opts.autostash` is set.
  - The result includes a **request-level change summary**: the old and new trees are parsed with `rigel_model::fs::load_collection`, and requests are matched by path, giving added, removed and modified (method, URL, headers, body, scripts or auth changed) per collection. Renames are detected when a removed and an added request have the same content.
- `repo.commit(message, paths: Option<Vec>)`, `repo.push(set_upstream)`, `repo.create_branch(name)`, `repo.checkout(name)`.
- `github::list_repos(token, base_url, filter) -> Vec<RepoInfo>`, covering the user's repos and their orgs' repos.

## CLI (new subcommands)
- `rigel clone <url|owner/repo> [dir] [--branch]` clones the repo and prints the collections it found. When run on a terminal, it offers to import any Postman JSON found: `rigel import` it into `<dir>/<name>/`.
- `rigel pull [dir]` prints the request-level change summary.
- `rigel status [dir]`.
- `rigel push [dir] -m "msg" [--branch name]`: if `--branch` is given, create and push that branch, then print the "open a pull request" URL that GitHub returns.
- `rigel repos [--org X] [--github-url]` lists GitHub repos and marks the ones that contain Rigel or Postman collections. That check uses the GitHub code-search or contents API; if it is too slow, skip the marking and say so in your report.
- `owner/repo` shorthand expands to `https://github.com/owner/repo.git`.

## Tests (no network)
- Create **local bare repos** in a temp dir with the real `git` binary to act as "GitHub": clone, commit, push and pull between two clones.
- Request-level diff: add, modify, delete and rename across a pull.
- Divergence detection, refusal on a dirty tree, and autostash.
- Discovery finds Rigel collections, Postman JSON and OpenAPI files, and skips `.git`.
- Option injection is rejected, for example a URL of `--upload-pack=evil`.
- GitHub listing against wiremock, including pagination via `Link` and a GHE base URL.
- Skip git tests cleanly, with a printed note, if `git` is unavailable.

## Done when
The quality gates in `/CLAUDE.md` pass. Report the API surface, the CLI
examples, the test count and any judgment calls.
