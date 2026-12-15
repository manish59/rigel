//! The system-`git` wrapper: clone, status, pull, commit, push, branches.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::diff::{ChangeSummary, diff_trees};
use crate::{Result, VcsError};

/// Options for [`clone`].
#[derive(Debug, Clone, Default)]
pub struct CloneOpts {
    /// Branch to check out instead of the remote default.
    pub branch: Option<String>,
    /// Shallow clone depth.
    pub depth: Option<u32>,
}

/// How a file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// Newly added to the index.
    Added,
    /// Modified.
    Modified,
    /// Deleted.
    Deleted,
    /// Renamed or copied.
    Renamed,
    /// Not tracked by git.
    Untracked,
    /// Unmerged (conflict).
    Conflicted,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// Path relative to the repo root.
    pub path: String,
    /// What happened to it.
    pub kind: ChangeKind,
}

/// Changed files belonging to one collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionStatus {
    /// Collection directory relative to the repo root (`.` for the root).
    pub collection: String,
    /// Changed files inside it.
    pub files: Vec<FileChange>,
}

/// Working-tree status.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    /// Current branch (`None` when detached).
    pub branch: Option<String>,
    /// Upstream branch, if configured.
    pub upstream: Option<String>,
    /// Commits ahead of upstream.
    pub ahead: u32,
    /// Commits behind upstream.
    pub behind: u32,
    /// Changed files grouped by the collection that contains them.
    pub collections: Vec<CollectionStatus>,
    /// Changed files outside any collection.
    pub other: Vec<FileChange>,
}

impl Status {
    /// True when there are no changed files.
    pub fn is_clean(&self) -> bool {
        self.collections.is_empty() && self.other.is_empty()
    }
}

/// Options for [`Repo::pull`].
#[derive(Debug, Clone, Copy, Default)]
pub struct PullOpts {
    /// Stash local changes, pull, then re-apply them.
    pub autostash: bool,
}

/// How to integrate diverged branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Rebase local commits onto upstream.
    Rebase,
    /// Create a merge commit.
    Merge,
}

/// Outcome of [`Repo::pull`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullResult {
    /// Nothing new upstream.
    UpToDate,
    /// Fast-forwarded to the upstream commit.
    Updated {
        /// Commits pulled in.
        commits: u32,
        /// Request-level changes.
        changes: ChangeSummary,
        /// Local changes were stashed and re-applied.
        stashed: bool,
        /// Re-applying the stash conflicted; the stash was kept.
        stash_conflict: bool,
    },
    /// Local and upstream both have new commits; the caller must choose.
    Diverged {
        /// Local commits not upstream.
        ahead: u32,
        /// Upstream commits not local.
        behind: u32,
        /// Request-level changes coming from upstream (since the merge base).
        incoming: ChangeSummary,
    },
}

/// Result of [`Repo::push`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushResult {
    /// Branch pushed.
    pub branch: String,
    /// "Open a pull request" URL GitHub printed, if any.
    pub pull_request_url: Option<String>,
}

/// Largest request/collection file read when diffing trees (they are tiny).
const MAX_BLOB_BYTES: u64 = 1024 * 1024;

/// Blobs read from a tree (path, bytes) plus warnings about skipped ones.
type BlobBatch = (Vec<(String, Vec<u8>)>, Vec<String>);

/// A local git repository.
#[derive(Debug, Clone)]
pub struct Repo {
    root: PathBuf,
}

fn base_command() -> Command {
    let mut c = Command::new("git");
    c.args([
        "-c",
        "core.quotepath=off",
        "-c",
        "protocol.ext.allow=never",
        // A hostile repo's config must not run a program just to show status.
        "-c",
        "core.fsmonitor=false",
    ])
    .env("LC_ALL", "C")
    .env("GIT_OPTIONAL_LOCKS", "0")
    .stdin(Stdio::null());
    c
}

/// Read-only commands also disable repo-local hooks. Mutating commands
/// (commit, push, ...) keep the user's hooks; `fetch` keeps the user's
/// credential helpers (overriding them would break normal logins).
fn ro_command() -> Command {
    let mut c = base_command();
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    c.args(["-c", &format!("core.hooksPath={null}")]);
    c
}

pub(crate) fn spawn_err(e: std::io::Error) -> VcsError {
    if e.kind() == std::io::ErrorKind::NotFound {
        VcsError::GitMissing
    } else {
        VcsError::Io {
            path: PathBuf::from("git"),
            source: e,
        }
    }
}

/// Strip `user:password@` from URLs in text so tokens never reach messages.
/// Over-redacts on purpose: everything up to the last `@` of a URL-like word.
pub(crate) fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || c == '\'' || c == '"')
            .unwrap_or(tail.len());
        rest = match tail[..end].rfind('@') {
            Some(at) => &tail[at + 1..],
            None => tail,
        };
    }
    out.push_str(rest);
    out
}

fn check_output(args: &[&str], out: Output) -> Result<Output> {
    if out.status.success() {
        return Ok(out);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let msg = if stderr.trim().is_empty() {
        String::from_utf8_lossy(&out.stdout).into_owned()
    } else {
        stderr.into_owned()
    };
    if crate::is_identity_error(&msg) {
        return Err(VcsError::IdentityUnknown);
    }
    Err(VcsError::Git {
        command: args.first().copied().unwrap_or("").to_owned(),
        stderr: redact(msg.trim()),
    })
}

fn no_dash(what: &'static str, value: &str) -> Result<()> {
    if value.is_empty() {
        return Err(VcsError::Invalid {
            what,
            reason: "must not be empty".into(),
        });
    }
    if value.starts_with('-') {
        return Err(VcsError::Invalid {
            what,
            reason: "must not start with '-' (looks like a git option)".into(),
        });
    }
    if value.chars().any(|c| c == '\0' || c == '\n' || c == '\r') {
        return Err(VcsError::Invalid {
            what,
            reason: "contains control characters".into(),
        });
    }
    Ok(())
}

fn validate_url(url: &str) -> Result<()> {
    no_dash("repository URL", url)?;
    if url.to_ascii_lowercase().starts_with("ext::") {
        return Err(VcsError::Invalid {
            what: "repository URL",
            reason: "the ext:: transport runs arbitrary commands and is not allowed".into(),
        });
    }
    let lower = url.to_ascii_lowercase();
    let http = lower.starts_with("http://") || lower.starts_with("https://");
    let embedded = match url.split_once("://") {
        Some((_, rest)) => {
            let authority = rest.split('/').next().unwrap_or("");
            let pw = authority
                .rsplit_once('@')
                .is_some_and(|(u, _)| u.contains(':'));
            // http(s): any '@' (even in a password containing '/') is suspect.
            pw || (http && rest.contains('@'))
        }
        None => false,
    };
    if embedded {
        return Err(VcsError::Invalid {
            what: "repository URL",
            reason: "must not embed credentials (they would leak into `ps` and \
                     .git/config); use a git credential helper, e.g. `gh auth setup-git`"
                .into(),
        });
    }
    Ok(())
}

pub(crate) fn validate_ref(what: &'static str, name: &str) -> Result<()> {
    no_dash(what, name)?;
    let bad = name.chars().any(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) || name.contains("..")
        || name.contains("@{")
        || name.ends_with('/')
        || name.ends_with(".lock")
        || name.ends_with('.');
    if bad {
        return Err(VcsError::Invalid {
            what,
            reason: format!("{name:?} is not a valid git ref name"),
        });
    }
    Ok(())
}

/// Check a revision typed where a commit is expected (compare and diff fields): a branch,
/// tag or commit id, plus `~N`, `^N` and `@{N}` / `@{-N}` / `@{upstream}` suffixes
/// (`HEAD~1`, `main^2`, `HEAD@{1}`, `abc1234`). Still refused: a leading `-` (a git
/// option), whitespace and control characters, `:` (a path), glob characters, and `..`
/// ranges unless `ranges` is true (then each side must be a revision). Branch names keep
/// the strict [`validate_ref`].
pub fn validate_rev(what: &'static str, rev: &str, ranges: bool) -> Result<()> {
    no_dash(what, rev)?;
    let invalid = || VcsError::Invalid {
        what,
        reason: format!("{rev:?} is not a valid revision"),
    };
    if rev.contains("..") {
        if !ranges {
            return Err(VcsError::Invalid {
                what,
                reason: format!("{rev:?} is a range; give one revision"),
            });
        }
        let (a, b) = rev
            .split_once("...")
            .or_else(|| rev.split_once(".."))
            .unwrap_or((rev, ""));
        if a.is_empty() && b.is_empty() {
            return Err(invalid());
        }
        // An empty side means HEAD (`main..`), as in git.
        for side in [a, b].into_iter().filter(|s| !s.is_empty()) {
            validate_rev(what, side, false)?;
        }
        return Ok(());
    }
    let bad_char = rev
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ':' | '?' | '*' | '[' | '\\'));
    if bad_char {
        return Err(invalid());
    }
    // The name: up to the first suffix character.
    let cut = rev.find(['~', '^', '@']).unwrap_or(rev.len());
    let (name, mut rest) = rev.split_at(cut);
    let name_ok = if name.is_empty() {
        rest.starts_with('@')
    } else {
        !name.ends_with('/')
            && !name.ends_with(".lock")
            && !name.ends_with('.')
            && !name.contains(['{', '}'])
    };
    if !name_ok {
        return Err(invalid());
    }
    // Suffixes: `~N`, `^N`, `@{…}`, and a lone `@` (HEAD).
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '~' | '^' => {
                let digits = rest.chars().take_while(char::is_ascii_digit).count();
                rest = &rest[digits..];
            }
            '@' if rest.is_empty() => {}
            '@' if rest.starts_with('{') => {
                let end = rest.find('}').ok_or_else(invalid)?;
                let inner = &rest[1..end];
                let body = inner.strip_prefix('-').unwrap_or(inner);
                if body.is_empty() || !body.chars().all(|c| c.is_ascii_alphanumeric()) {
                    return Err(invalid());
                }
                rest = &rest[end + 1..];
            }
            _ => return Err(invalid()),
        }
    }
    Ok(())
}

/// Expand `owner/repo` to a GitHub clone URL; other input is returned as is.
pub fn expand_repo_url(input: &str) -> String {
    let simple = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if let Some((owner, repo)) = input.split_once('/')
        && !input.starts_with('.')
        && simple(owner)
        && simple(repo)
        && !Path::new(input).exists()
    {
        return format!("https://github.com/{owner}/{repo}.git");
    }
    input.to_owned()
}

/// Clone `url` into `dest`.
pub fn clone(url: &str, dest: &Path, opts: &CloneOpts) -> Result<Repo> {
    validate_url(url)?;
    let mut args: Vec<String> = vec!["clone".into()];
    if let Some(b) = &opts.branch {
        validate_ref("branch", b)?;
        args.push("--branch".into());
        args.push(b.clone());
    }
    if let Some(d) = opts.depth {
        if d == 0 {
            return Err(VcsError::Invalid {
                what: "depth",
                reason: "must be at least 1".into(),
            });
        }
        args.push("--depth".into());
        args.push(d.to_string());
    }
    args.push("--".into());
    args.push(url.to_owned());
    args.push(dest.to_string_lossy().into_owned());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = base_command().args(&refs).output().map_err(spawn_err)?;
    check_output(&refs, out)?;
    Repo::open(dest)
}

/// Initialize a new git repository at `dir` (created if missing).
pub fn init(dir: &Path) -> Result<Repo> {
    let path = dir.to_string_lossy().into_owned();
    let args = ["init", "-q", "--", path.as_str()];
    let out = base_command().args(args).output().map_err(spawn_err)?;
    check_output(&args, out)?;
    Repo::open(dir)
}

impl Repo {
    /// Open the repository containing `path`.
    pub fn open(path: &Path) -> Result<Repo> {
        let out = ro_command()
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .map_err(spawn_err)?;
        if !out.status.success() {
            return Err(VcsError::NotARepo(path.to_owned()));
        }
        let top = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        Ok(Repo {
            root: PathBuf::from(top),
        })
    }

    /// Repository root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn run(&self, args: &[&str]) -> Result<Output> {
        self.exec(base_command(), args)
    }

    pub(crate) fn run_ro(&self, args: &[&str]) -> Result<Output> {
        self.exec(ro_command(), args)
    }

    fn exec(&self, mut cmd: Command, args: &[&str]) -> Result<Output> {
        let out = cmd
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .output()
            .map_err(spawn_err)?;
        check_output(args, out)
    }

    /// Run a mutating command with `input` on its standard input.
    pub(crate) fn run_stdin(&self, args: &[&str], input: &[u8]) -> Result<Output> {
        use std::io::Write;
        let mut child = base_command()
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(spawn_err)?;
        if let Some(mut stdin) = child.stdin.take() {
            let data = input.to_vec();
            // Write from a thread so a full pipe cannot deadlock against the output pipes.
            let writer = std::thread::spawn(move || stdin.write_all(&data));
            let out = child.wait_with_output().map_err(spawn_err)?;
            let _ = writer.join();
            return check_output(args, out);
        }
        let out = child.wait_with_output().map_err(spawn_err)?;
        check_output(args, out)
    }

    pub(crate) fn text(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.run_ro(args)?.stdout)
            .trim()
            .to_owned())
    }

    pub(crate) fn try_text(&self, args: &[&str]) -> Option<String> {
        self.text(args).ok().filter(|s| !s.is_empty())
    }

    /// Current branch name (`None` when detached).
    pub fn current_branch(&self) -> Option<String> {
        // Not `--short`: with a same-named tag it prints `heads/<name>`.
        self.try_text(&["symbolic-ref", "-q", "HEAD"])
            .and_then(|r| r.strip_prefix("refs/heads/").map(str::to_owned))
    }

    /// Working-tree status grouped by collection.
    pub fn status(&self) -> Result<Status> {
        self.status_with(false)
    }

    fn status_with(&self, ignore_dirty_submodules: bool) -> Result<Status> {
        let mut args = vec![
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ];
        if ignore_dirty_submodules {
            args.push("--ignore-submodules=dirty");
        }
        let out = self.run_ro(&args)?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut st = Status::default();
        let mut changes: Vec<FileChange> = Vec::new();
        let mut parts = text.split('\0');
        while let Some(rec) = parts.next() {
            if let Some(h) = rec.strip_prefix("# branch.head ") {
                st.branch = (h != "(detached)").then(|| h.to_owned());
            } else if let Some(u) = rec.strip_prefix("# branch.upstream ") {
                st.upstream = Some(u.to_owned());
            } else if let Some(ab) = rec.strip_prefix("# branch.ab ") {
                let mut it = ab.split_whitespace();
                st.ahead = it
                    .next()
                    .and_then(|s| s.trim_start_matches('+').parse().ok())
                    .unwrap_or(0);
                st.behind = it
                    .next()
                    .and_then(|s| s.trim_start_matches('-').parse().ok())
                    .unwrap_or(0);
            } else if let Some(p) = rec.strip_prefix("? ") {
                changes.push(FileChange {
                    path: p.to_owned(),
                    kind: ChangeKind::Untracked,
                });
            } else if rec.starts_with("1 ") || rec.starts_with("2 ") || rec.starts_with("u ") {
                let fields = match &rec[..1] {
                    "1" => 9,
                    "2" => 10,
                    _ => 11,
                };
                let mut it = rec.splitn(fields, ' ');
                let xy = it.nth(1).unwrap_or("..");
                let path = it.last().unwrap_or("").to_owned();
                let kind = if rec.starts_with("u ") {
                    ChangeKind::Conflicted
                } else if rec.starts_with("2 ") {
                    parts.next(); // original path follows as its own record
                    ChangeKind::Renamed
                } else if xy.contains('D') {
                    ChangeKind::Deleted
                } else if xy.contains('A') {
                    ChangeKind::Added
                } else {
                    ChangeKind::Modified
                };
                changes.push(FileChange { path, kind });
            }
        }
        let mut grouped: BTreeMap<String, Vec<FileChange>> = BTreeMap::new();
        for ch in changes {
            match self.collection_of(&ch.path) {
                Some(c) => grouped.entry(c).or_default().push(ch),
                None => st.other.push(ch),
            }
        }
        st.collections = grouped
            .into_iter()
            .map(|(collection, files)| CollectionStatus { collection, files })
            .collect();
        Ok(st)
    }

    /// Nearest ancestor directory (relative) containing `rigel.toml`.
    fn collection_of(&self, rel: &str) -> Option<String> {
        let mut dir = Path::new(rel).parent();
        while let Some(d) = dir {
            if self
                .root
                .join(d)
                .join(rigel_model::fs::COLLECTION_FILE)
                .is_file()
            {
                return Some(if d.as_os_str().is_empty() {
                    ".".to_owned()
                } else {
                    d.to_string_lossy().replace('\\', "/")
                });
            }
            dir = d.parent();
        }
        None
    }

    pub(crate) fn dirty_tracked(&self) -> Result<Vec<String>> {
        let st = self.status_with(true)?;
        Ok(st
            .collections
            .iter()
            .flat_map(|c| &c.files)
            .chain(&st.other)
            .filter(|f| f.kind != ChangeKind::Untracked)
            .map(|f| f.path.clone())
            .collect())
    }

    pub(crate) fn rev(&self, spec: &str) -> Result<String> {
        self.text(&["rev-parse", "--verify", "--end-of-options", spec])
    }

    fn upstream_rev(&self) -> Result<String> {
        self.rev("@{u}").map_err(|_| VcsError::NoUpstream)
    }

    fn counts(&self, upstream: &str) -> Result<(u32, u32)> {
        let range = format!("HEAD...{upstream}");
        let t = self.text(&["rev-list", "--left-right", "--count", &range])?;
        let mut it = t.split_whitespace().map(|n| n.parse().unwrap_or(0));
        Ok((it.next().unwrap_or(0), it.next().unwrap_or(0)))
    }

    /// Fetch, then fast-forward when possible; see [`PullResult`].
    pub fn pull(&self, opts: PullOpts) -> Result<PullResult> {
        self.upstream_rev()?;
        let dirty = self.dirty_tracked()?;
        if !dirty.is_empty() && !opts.autostash {
            return Err(VcsError::Dirty(dirty));
        }
        self.run(&["fetch", "--prune"])?;
        let up = self.upstream_rev()?;
        let (ahead, behind) = self.counts(&up)?;
        if behind == 0 {
            return Ok(PullResult::UpToDate);
        }
        let head = self.rev("HEAD")?;
        if ahead > 0 {
            let base = self.text(&["merge-base", &head, &up])?;
            let incoming = diff_trees(self, &base, &up);
            return Ok(PullResult::Diverged {
                ahead,
                behind,
                incoming,
            });
        }
        let changes = diff_trees(self, &head, &up);
        // Only pop a stash we created: `stash push` can exit 0 without
        // stashing (e.g. dirty submodule), and the user may own older stashes.
        let before = self.try_text(&["rev-parse", "-q", "--verify", "refs/stash"]);
        let mut created: Option<String> = None;
        if !dirty.is_empty() {
            self.run(&["stash", "push", "-m", "rigel-autostash"])?;
            let after = self.try_text(&["rev-parse", "-q", "--verify", "refs/stash"]);
            if after != before {
                created = after;
            }
        }
        let stashed = created.is_some();
        let merged = self.run(&["merge", "--ff-only", "--end-of-options", &up]);
        let mut stash_conflict = false;
        if let Some(sha) = &created {
            stash_conflict = self.run(&["stash", "apply", sha]).is_err();
            if !stash_conflict {
                self.drop_stash(sha);
            }
        }
        merged?;
        Ok(PullResult::Updated {
            commits: behind,
            changes,
            stashed,
            stash_conflict,
        })
    }

    /// Drop the stash entry whose commit is `sha`, wherever it now sits.
    fn drop_stash(&self, sha: &str) {
        let Ok(list) = self.text(&["stash", "list", "--format=%H"]) else {
            return;
        };
        if let Some(i) = list.lines().position(|l| l == sha) {
            let _ = self.run(&["stash", "drop", &format!("stash@{{{i}}}")]);
        }
    }

    /// Integrate diverged upstream commits with `strategy`; aborts on conflict.
    pub fn integrate(&self, strategy: Strategy) -> Result<()> {
        let up = self.upstream_rev()?;
        let dirty = self.dirty_tracked()?;
        if !dirty.is_empty() {
            return Err(VcsError::Dirty(dirty));
        }
        let (cmd, name): (&[&str], &'static str) = match strategy {
            Strategy::Rebase => (&["rebase", "--end-of-options"], "rebase"),
            Strategy::Merge => (&["merge", "--no-edit", "--end-of-options"], "merge"),
        };
        let mut args: Vec<&str> = cmd.to_vec();
        args.push(&up);
        if self.run(&args).is_err() {
            let _ = self.run(&[name, "--abort"]);
            return Err(VcsError::Conflict { strategy: name });
        }
        Ok(())
    }

    /// Stage `paths` (or everything) and commit; returns the new commit id.
    pub fn commit(&self, message: &str, paths: Option<&[PathBuf]>) -> Result<String> {
        if message.trim().is_empty() {
            return Err(VcsError::Invalid {
                what: "commit message",
                reason: "must not be empty".into(),
            });
        }
        let mut add: Vec<String> = vec!["add".into(), "-A".into(), "--".into()];
        match paths {
            Some(ps) => add.extend(ps.iter().map(|p| p.to_string_lossy().into_owned())),
            None => add.push(".".into()),
        }
        let refs: Vec<&str> = add.iter().map(String::as_str).collect();
        self.run(&refs)?;
        // `--quiet` exits 0 when nothing is staged.
        if self.run_ro(&["diff", "--cached", "--quiet"]).is_ok() {
            return Err(VcsError::NothingToCommit);
        }
        self.run(&["commit", "-m", message])?;
        self.rev("HEAD")
    }

    /// Set the commit author (`user.name`, `user.email`) for this repository,
    /// or for every repository of the user when `global`.
    pub fn set_identity(&self, name: &str, email: &str, global: bool) -> Result<()> {
        let name = name.trim();
        let email = email.trim();
        no_dash("name", name)?;
        no_dash("email", email)?;
        if !email.contains('@') {
            return Err(VcsError::Invalid {
                what: "email",
                reason: "must contain '@'".into(),
            });
        }
        let scope = if global { "--global" } else { "--local" };
        self.run(&["config", scope, "user.name", name])?;
        self.run(&["config", scope, "user.email", email])?;
        Ok(())
    }

    /// Push the current branch; `set_upstream` also records it as upstream.
    pub fn push(&self, set_upstream: bool) -> Result<PushResult> {
        let branch = self.current_branch().ok_or_else(|| VcsError::Invalid {
            what: "branch",
            reason: "HEAD is detached".into(),
        })?;
        let remote = self
            .try_text(&["config", "--get", &format!("branch.{branch}.remote")])
            .unwrap_or_else(|| "origin".into());
        let mut args = vec!["push"];
        if set_upstream {
            args.push("--set-upstream");
        }
        let refspec = format!("refs/heads/{branch}");
        args.extend(["--", &remote, &refspec]);
        let out = self.run(&args)?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        let pull_request_url = stderr.lines().find_map(|l| {
            let l = l.strip_prefix("remote:")?.trim();
            (l.starts_with("http") && l.contains("/pull/")).then(|| redact(l))
        });
        Ok(PushResult {
            branch,
            pull_request_url,
        })
    }

    /// Create `name` from HEAD and switch to it.
    pub fn create_branch(&self, name: &str) -> Result<()> {
        validate_ref("branch", name)?;
        self.run(&["switch", "-c", name]).map(|_| ())
    }

    /// Switch to an existing branch (or a remote one, creating a tracking branch).
    pub fn checkout(&self, name: &str) -> Result<()> {
        validate_ref("branch", name)?;
        self.run(&["switch", name]).map(|_| ())
    }

    /// Fetch a pull request head (`head_ref`, e.g. `refs/pull/7/head`) and switch to a local
    /// branch `pr-<number>` at it. Refuses when tracked files have uncommitted changes.
    pub fn checkout_pr(&self, number: u64, head_ref: &str) -> Result<String> {
        no_dash("pull request ref", head_ref)?;
        let dirty = self.dirty_tracked()?;
        if !dirty.is_empty() {
            return Err(VcsError::Dirty(dirty));
        }
        let branch = format!("pr-{number}");
        let hidden = format!("refs/rigel/pr/{number}/head");
        let spec = format!("+{head_ref}:{hidden}");
        self.run(&["fetch", "--no-tags", "--", "origin", &spec])?;
        self.run(&["switch", "-C", &branch, &hidden])?;
        Ok(branch)
    }

    /// `(path, blob id)` of regular `.toml` files in `rev`'s tree.
    /// Submodules (gitlinks), symlinks and non-blobs are excluded.
    pub(crate) fn tree_toml_blobs(&self, rev: &str) -> Result<Vec<(String, String)>> {
        let out = self.run_ro(&["ls-tree", "-r", "-z", rev])?;
        Ok(String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter_map(|rec| {
                let (meta, path) = rec.split_once('\t')?;
                let mut it = meta.split(' ');
                let (mode, kind, oid) = (it.next()?, it.next()?, it.next()?);
                (matches!(mode, "100644" | "100755") && kind == "blob" && path.ends_with(".toml"))
                    .then(|| (path.to_owned(), oid.to_owned()))
            })
            .collect())
    }

    /// Read blobs via `cat-file --batch`. Files over [`MAX_BLOB_BYTES`] are
    /// streamed past (never buffered) and reported in the warnings.
    pub(crate) fn read_blobs(&self, entries: &[(String, String)]) -> Result<BlobBatch> {
        use std::io::{BufRead, BufReader, Read, Write};
        let mut child = ro_command()
            .arg("-C")
            .arg(&self.root)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(spawn_err)?;
        let mut stdin = child.stdin.take();
        let specs: Vec<String> = entries.iter().map(|(_, oid)| format!("{oid}\n")).collect();
        let writer = std::thread::spawn(move || {
            if let Some(mut s) = stdin.take() {
                for spec in specs {
                    if s.write_all(spec.as_bytes()).is_err() {
                        break;
                    }
                }
            }
        });
        let io_err = |e| VcsError::Io {
            path: PathBuf::from("git cat-file"),
            source: e,
        };
        let proto = |m: &str| io_err(std::io::Error::other(format!("cat-file: {m}")));
        let mut reader = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| io_err(std::io::Error::other("no stdout")))?,
        );
        let mut files = Vec::with_capacity(entries.len());
        let mut warnings = Vec::new();
        for (path, _) in entries {
            let mut header = String::new();
            if reader.read_line(&mut header).map_err(io_err)? == 0 {
                return Err(proto("unexpected end of output"));
            }
            let parts: Vec<&str> = header.split_whitespace().collect();
            let size = match parts[..] {
                [_, "missing"] | [_, "ambiguous"] => {
                    warnings.push(format!("{path}: object missing"));
                    continue;
                }
                [_, _, size] => size.parse::<u64>().map_err(|_| proto("bad size"))?,
                _ => return Err(proto("unexpected header")),
            };
            // Always consume the whole body plus its trailing newline.
            let total = size.checked_add(1).ok_or_else(|| proto("size overflow"))?;
            if parts[1] != "blob" || size > MAX_BLOB_BYTES {
                if parts[1] == "blob" {
                    warnings.push(format!(
                        "{path}: skipped, larger than {MAX_BLOB_BYTES} bytes"
                    ));
                }
                std::io::copy(&mut (&mut reader).take(total), &mut std::io::sink())
                    .map_err(io_err)?;
                continue;
            }
            let mut buf = vec![0u8; total as usize];
            reader.read_exact(&mut buf).map_err(io_err)?;
            buf.pop();
            files.push((path.clone(), buf));
        }
        drop(reader);
        let _ = writer.join();
        let _ = child.wait();
        Ok((files, warnings))
    }

    /// Resolve `rev` to a full object id.
    pub(crate) fn resolve(&self, rev: &str) -> Result<String> {
        self.rev(rev)
    }

    /// Request-level changes between two revisions (branches, tags or commit ids).
    pub fn diff_revs(&self, old: &str, new: &str) -> Result<ChangeSummary> {
        validate_rev("revision", old, false)?;
        validate_rev("revision", new, false)?;
        Ok(diff_trees(self, old, new))
    }

    /// URL of the `origin` remote (credentials stripped), if configured.
    pub fn remote_url(&self) -> Option<String> {
        self.try_text(&["remote", "get-url", "origin"])
            .map(|u| redact(&u))
    }
}

#[cfg(test)]
mod tests {
    use super::{redact, validate_ref, validate_rev, validate_url};

    #[cfg(unix)]
    #[test]
    fn unknown_identity_becomes_a_clear_error() {
        use std::os::unix::process::ExitStatusExt;
        let out = std::process::Output {
            status: std::process::ExitStatus::from_raw(128 << 8),
            stdout: Vec::new(),
            stderr: b"Author identity unknown\n\n*** Please tell me who you are.\n".to_vec(),
        };
        let e = super::check_output(&["commit"], out).unwrap_err();
        assert!(matches!(e, crate::VcsError::IdentityUnknown));
        let msg = e.to_string();
        assert!(msg.contains("git config user.name") && msg.contains("--global"));
        assert!(crate::is_identity_error(&msg));
        assert!(!crate::is_identity_error("git push failed: rejected"));
    }

    #[test]
    fn init_creates_a_repository() {
        let found = std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok();
        if !crate::stage::tests::tool_present(found, "git") {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("new collection");
        let r = super::init(&dir).unwrap();
        assert!(dir.join(".git").exists());
        assert_eq!(
            std::fs::canonicalize(r.root()).unwrap(),
            std::fs::canonicalize(&dir).unwrap()
        );
    }

    #[test]
    fn set_identity_writes_repo_config_and_rejects_bad_input() {
        let d = tempfile::tempdir().unwrap();
        let ok = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(d.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .is_ok_and(|s| s.success());
        // `git init` fails only without git (a fresh temp dir): that is a skip, not a pass.
        if !crate::stage::tests::tool_present(ok, "git") {
            return;
        }
        let r = super::Repo::open(d.path()).unwrap();
        r.set_identity(" Ann ", "ann@example.com", false).unwrap();
        assert_eq!(r.text(&["config", "--local", "user.name"]).unwrap(), "Ann");
        assert_eq!(
            r.text(&["config", "--local", "user.email"]).unwrap(),
            "ann@example.com"
        );
        assert!(r.set_identity("", "a@b", false).is_err());
        assert!(r.set_identity("Ann", "nope", false).is_err());
        assert!(r.set_identity("--evil", "a@b", false).is_err());
    }

    #[test]
    fn redact_handles_odd_passwords() {
        for url in [
            "https://u:s3cr3t@host/x",
            "https://u:s3/cr3t@host/x",
            "https://u:s3@cr3t@host/x",
            "https://u:s3:cr3t@host/x",
        ] {
            let msg = format!("fatal: unable to access '{url}': boom");
            let r = redact(&msg);
            assert!(!r.contains("cr3t"), "{r}");
            assert!(r.contains("host/x") && r.contains("boom"), "{r}");
        }
        assert_eq!(
            redact("see https://github.com/a/b"),
            "see https://github.com/a/b"
        );
    }

    #[test]
    fn plain_urls_pass_validation() {
        for u in [
            "https://github.com/a/b.git",
            "git@github.com:a/b.git",
            "ssh://git@h/x",
            "/tmp/x.git",
        ] {
            assert!(validate_url(u).is_ok(), "{u}");
        }
    }

    #[test]
    fn revision_expressions_are_accepted() {
        for r in [
            "HEAD",
            "HEAD~1",
            "HEAD^",
            "HEAD^2",
            "HEAD~2^",
            "main~2",
            "origin/main^",
            "v1.2.0",
            "abc1234",
            "0123456789abcdef0123456789abcdef01234567",
            "HEAD@{1}",
            "@{-1}",
            "main@{upstream}",
            "@",
            "feature/x~3",
        ] {
            assert!(validate_rev("revision", r, false).is_ok(), "{r}");
        }
    }

    #[test]
    fn unsafe_revisions_are_refused() {
        for r in [
            "",
            "-n",
            "--output=/tmp/x",
            "-HEAD~1",
            "HEAD 1",
            " HEAD",
            "HEAD\n",
            "HEAD\t",
            "a\u{7}b",
            "HEAD:secret.txt",
            "main..dev",
            "main...dev",
            "HEAD~1..HEAD",
            "ma*n",
            "ma?n",
            "ma[n",
            "a\\b",
            "main/",
            "main.lock",
            "main.",
            "HEAD@{",
            "HEAD@{}",
            "HEAD@{a b}",
            "HEAD@{1}x",
            "HEAD~x",
            "ma{in",
        ] {
            assert!(validate_rev("revision", r, false).is_err(), "{r:?}");
        }
    }

    #[test]
    fn ranges_only_where_asked() {
        for r in ["main..dev", "main...dev", "HEAD~3..HEAD", "main..", "..dev"] {
            assert!(validate_rev("range", r, false).is_err(), "{r}");
            assert!(validate_rev("range", r, true).is_ok(), "{r}");
        }
        for r in ["..", "...", "main..-x", "-a..b", "a b..c", "a:b..c"] {
            assert!(validate_rev("range", r, true).is_err(), "{r}");
        }
    }

    #[test]
    fn branch_names_stay_strict() {
        for r in ["HEAD~1", "HEAD^", "HEAD@{1}", "main..dev", "-x", "a b"] {
            assert!(validate_ref("branch", r).is_err(), "{r}");
        }
        assert!(validate_ref("branch", "feature/x").is_ok());
    }
}
