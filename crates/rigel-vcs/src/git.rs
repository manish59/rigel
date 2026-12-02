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

/// A local git repository.
#[derive(Debug, Clone)]
pub struct Repo {
    root: PathBuf,
}

fn base_command() -> Command {
    let mut c = Command::new("git");
    c.args(["-c", "core.quotepath=off", "-c", "protocol.ext.allow=never"])
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null());
    c
}

fn spawn_err(e: std::io::Error) -> VcsError {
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
pub(crate) fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || c == '/')
            .unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) => rest = &tail[at + 1..],
            None => rest = tail,
        }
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
    Ok(())
}

fn validate_ref(what: &'static str, name: &str) -> Result<()> {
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

impl Repo {
    /// Open the repository containing `path`.
    pub fn open(path: &Path) -> Result<Repo> {
        let out = base_command()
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

    fn run(&self, args: &[&str]) -> Result<Output> {
        let out = base_command()
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .output()
            .map_err(spawn_err)?;
        check_output(args, out)
    }

    fn text(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.run(args)?.stdout)
            .trim()
            .to_owned())
    }

    fn try_text(&self, args: &[&str]) -> Option<String> {
        self.text(args).ok().filter(|s| !s.is_empty())
    }

    /// Current branch name (`None` when detached).
    pub fn current_branch(&self) -> Option<String> {
        self.try_text(&["symbolic-ref", "--short", "-q", "HEAD"])
    }

    /// Working-tree status grouped by collection.
    pub fn status(&self) -> Result<Status> {
        let out = self.run(&[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ])?;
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

    fn dirty_tracked(&self) -> Result<Vec<String>> {
        let st = self.status()?;
        Ok(st
            .collections
            .iter()
            .flat_map(|c| &c.files)
            .chain(&st.other)
            .filter(|f| f.kind != ChangeKind::Untracked)
            .map(|f| f.path.clone())
            .collect())
    }

    fn rev(&self, spec: &str) -> Result<String> {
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
        let stashed = !dirty.is_empty();
        if stashed {
            self.run(&["stash", "push", "-m", "rigel-autostash"])?;
        }
        let merged = self.run(&["merge", "--ff-only", "--end-of-options", &up]);
        let mut stash_conflict = false;
        if stashed {
            stash_conflict = self.run(&["stash", "pop"]).is_err();
        }
        merged?;
        Ok(PullResult::Updated {
            commits: behind,
            changes,
            stashed,
            stash_conflict,
        })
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
        if self.run(&["diff", "--cached", "--quiet"]).is_ok() {
            return Err(VcsError::NothingToCommit);
        }
        self.run(&["commit", "-m", message])?;
        self.rev("HEAD")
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
        args.extend(["--", &remote, &branch]);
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

    /// Paths of `.toml` files in `rev`'s tree, for exporting collections.
    pub(crate) fn tree_toml_paths(&self, rev: &str) -> Result<Vec<String>> {
        let out = self.run(&["ls-tree", "-r", "-z", "--name-only", rev])?;
        Ok(String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|p| p.ends_with(".toml") && !p.contains('\n'))
            .map(str::to_owned)
            .collect())
    }

    /// Read many blobs from `rev` at once via `cat-file --batch`.
    pub(crate) fn read_blobs(&self, rev: &str, paths: &[String]) -> Result<Vec<(String, Vec<u8>)>> {
        use std::io::{BufRead, BufReader, Read, Write};
        let mut child = base_command()
            .arg("-C")
            .arg(&self.root)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(spawn_err)?;
        let mut stdin = child.stdin.take();
        let specs: Vec<String> = paths.iter().map(|p| format!("{rev}:{p}\n")).collect();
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
        let mut reader = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| io_err(std::io::Error::other("no stdout")))?,
        );
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            let mut header = String::new();
            if reader.read_line(&mut header).map_err(io_err)? == 0 {
                break;
            }
            let size = match header.split_whitespace().collect::<Vec<_>>()[..] {
                [_, "blob", size] => size.parse::<usize>().unwrap_or(0),
                _ => continue, // missing or not a blob
            };
            let mut buf = vec![0u8; size + 1];
            reader.read_exact(&mut buf).map_err(io_err)?;
            buf.pop();
            files.push((path.clone(), buf));
        }
        let _ = writer.join();
        let _ = child.wait();
        Ok(files)
    }

    /// Resolve `rev` to a full object id.
    pub(crate) fn resolve(&self, rev: &str) -> Result<String> {
        self.rev(rev)
    }
}
