//! Staging: per file and per hunk, plus the staged/unstaged view of the
//! working tree.

use serde::Serialize;

use crate::git::Repo;
use crate::{Result, VcsError};

/// A changed file with its staged and unstaged state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkChange {
    /// Path relative to the repo root.
    pub path: String,
    /// `added`, `modified`, `deleted` or `renamed` when staged.
    pub staged: Option<&'static str>,
    /// Same, for changes not yet staged (untracked files count as `added`).
    pub unstaged: Option<&'static str>,
    /// The file has merge conflicts.
    pub conflicted: bool,
}

/// One hunk of a file's diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hunk {
    /// Position in the file's diff (0-based).
    pub index: usize,
    /// The `@@ -a,b +c,d @@` line.
    pub header: String,
    /// First line in the old file.
    pub old_start: u32,
    /// First line in the new file.
    pub new_start: u32,
    /// Context, `+` and `-` lines, each without its trailing newline.
    pub lines: Vec<String>,
}

fn kind_name(code: char) -> Option<&'static str> {
    match code {
        'A' => Some("added"),
        'D' => Some("deleted"),
        'R' | 'C' => Some("renamed"),
        '.' | ' ' => None,
        _ => Some("modified"),
    }
}

fn parse_start(spec: &str) -> u32 {
    spec.trim_start_matches(['-', '+'])
        .split(',')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// Split a unified diff of one file into its header and hunks.
fn split_hunks(diff: &str) -> (String, Vec<Hunk>) {
    let mut header = String::new();
    let mut hunks: Vec<Hunk> = Vec::new();
    for line in diff.lines() {
        if line.starts_with("@@") {
            let mut it = line.split_whitespace();
            let (_, old, new) = (it.next(), it.next(), it.next());
            hunks.push(Hunk {
                index: hunks.len(),
                header: line.to_owned(),
                old_start: old.map_or(0, parse_start),
                new_start: new.map_or(0, parse_start),
                lines: Vec::new(),
            });
        } else if let Some(h) = hunks.last_mut() {
            h.lines.push(line.to_owned());
        } else {
            header.push_str(line);
            header.push('\n');
        }
    }
    (header, hunks)
}

impl Repo {
    /// Every changed file with its staged and unstaged state.
    pub fn work_changes(&self) -> Result<Vec<WorkChange>> {
        let out = self.run_ro(&["status", "--porcelain=v2", "-z", "--untracked-files=all"])?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut parts = text.split('\0');
        let mut changes = Vec::new();
        while let Some(rec) = parts.next() {
            if let Some(p) = rec.strip_prefix("? ") {
                changes.push(WorkChange {
                    path: p.to_owned(),
                    staged: None,
                    unstaged: Some("added"),
                    conflicted: false,
                });
            } else if rec.starts_with("1 ") || rec.starts_with("2 ") || rec.starts_with("u ") {
                let fields = match &rec[..1] {
                    "1" => 9,
                    "2" => 10,
                    _ => 11,
                };
                let mut it = rec.splitn(fields, ' ');
                let xy: Vec<char> = it.nth(1).unwrap_or("..").chars().collect();
                let path = it.last().unwrap_or("").to_owned();
                if rec.starts_with("2 ") {
                    parts.next();
                }
                let conflicted = rec.starts_with("u ");
                changes.push(WorkChange {
                    path,
                    staged: if conflicted {
                        None
                    } else {
                        xy.first().copied().and_then(kind_name)
                    },
                    unstaged: if conflicted {
                        Some("modified")
                    } else {
                        xy.get(1).copied().and_then(kind_name)
                    },
                    conflicted,
                });
            }
        }
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(changes)
    }

    /// Commit exactly what is staged; returns the new commit id.
    pub fn commit_staged(&self, message: &str) -> Result<String> {
        if message.trim().is_empty() {
            return Err(VcsError::Invalid {
                what: "commit message",
                reason: "must not be empty".into(),
            });
        }
        // `--quiet` exits 0 when nothing is staged.
        if self.run_ro(&["diff", "--cached", "--quiet"]).is_ok() {
            return Err(VcsError::NothingToCommit);
        }
        self.run(&["commit", "-m", message])?;
        self.rev("HEAD")
    }

    /// The best common ancestor of two revisions.
    pub fn merge_base(&self, a: &str, b: &str) -> Result<String> {
        crate::git::validate_rev("revision", a, false)?;
        crate::git::validate_rev("revision", b, false)?;
        self.text(&["merge-base", a, b])
    }

    /// Stage whole files (additions, edits and deletions).
    pub fn stage_paths(&self, paths: &[String]) -> Result<()> {
        self.pathspec_cmd(&["add", "-A", "--"], paths)
    }

    /// Remove whole files from the index, keeping the working tree.
    pub fn unstage_paths(&self, paths: &[String]) -> Result<()> {
        if self.rev("HEAD").is_err() {
            return self.pathspec_cmd(&["rm", "--cached", "-q", "-r", "--"], paths);
        }
        self.pathspec_cmd(&["restore", "--staged", "--"], paths)
    }

    fn pathspec_cmd(&self, head: &[&str], paths: &[String]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut args: Vec<&str> = head.to_vec();
        args.extend(paths.iter().map(String::as_str));
        self.run(&args).map(|_| ())
    }

    fn hunk_diff(&self, path: &str, staged: bool) -> Result<String> {
        let mut args = vec!["diff", "--no-ext-diff", "--no-color", "-U3"];
        if staged {
            args.push("--cached");
        }
        args.extend(["--", path]);
        Ok(String::from_utf8_lossy(&self.run_ro(&args)?.stdout).into_owned())
    }

    /// Hunks of the unstaged (`staged = false`) or staged diff of one file.
    pub fn hunks(&self, path: &str, staged: bool) -> Result<Vec<Hunk>> {
        Ok(split_hunks(&self.hunk_diff(path, staged)?).1)
    }

    /// Stage one hunk of the working-tree diff, or unstage one hunk of the staged diff.
    pub fn apply_hunk(&self, path: &str, index: usize, staged: bool) -> Result<()> {
        let diff = self.hunk_diff(path, staged)?;
        let (header, hunks) = split_hunks(&diff);
        let h = hunks.get(index).ok_or_else(|| VcsError::Invalid {
            what: "hunk",
            reason: format!("{path} has no hunk {index}; it changed, refresh the diff"),
        })?;
        let mut patch = header;
        patch.push_str(&h.header);
        patch.push('\n');
        for l in &h.lines {
            patch.push_str(l);
            patch.push('\n');
        }
        let mut args = vec!["apply", "--cached", "--recount", "--whitespace=nowarn"];
        if staged {
            args.push("--reverse");
        }
        args.push("-");
        self.run_stdin(&args, patch.as_bytes()).map(|_| ())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let run = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .status()
                .is_ok_and(|s| s.success())
        };
        // A repo-local identity: the code under test commits with the repo's config.
        let ok = run(args)
            && (args.first() != Some(&"init")
                || args.contains(&"--bare")
                || (run(&["config", "user.name", "t"]) && run(&["config", "user.email", "t@t"])));
        assert!(ok, "git {args:?} failed");
    }

    fn have_git() -> bool {
        tool_present(Command::new("git").arg("--version").output().is_ok(), "git")
    }

    /// Whether `tool` can run (`found`). A missing tool fails the test when `RIGEL_REQUIRE_TOOLS`
    /// names it (CI lists the tools its runners have); otherwise it prints a skip note that
    /// `cargo test` shows, so a missing tool is never a silent pass (RIGEL-AUDIT-056).
    pub(crate) fn tool_present(found: bool, tool: &str) -> bool {
        if found {
            return true;
        }
        let required = std::env::var("RIGEL_REQUIRE_TOOLS").unwrap_or_default();
        assert!(
            !required.split([' ', ',']).any(|t| t == tool),
            "{tool} is not installed, but RIGEL_REQUIRE_TOOLS lists it"
        );
        // Straight to the stderr handle: libtest hides `eprintln!` output of passing tests.
        use std::io::Write as _;
        let _ = writeln!(
            std::io::stderr(),
            "SKIPPED, not run: {tool} is not installed"
        );
        false
    }

    fn repo_with(text: &str) -> (tempfile::TempDir, Repo) {
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(d.path().join("rigel.toml"), "name = \"c\"\n").unwrap();
        std::fs::write(d.path().join("a.req.toml"), text).unwrap();
        git(d.path(), &["add", "."]);
        git(d.path(), &["commit", "-q", "-m", "init"]);
        let r = Repo::open(d.path()).unwrap();
        (d, r)
    }

    const BASE: &str = "name = \"A\"\nmethod = \"GET\"\nurl = \"http://x/1\"\n\n# pad 1\n# pad 2\n# pad 3\n# pad 4\n# pad 5\n# pad 6\n# pad 7\n# pad 8\n\n[docs]\ntext = \"one\"\n";

    #[test]
    fn stage_and_unstage_a_file() {
        if !have_git() {
            return;
        }
        let (d, r) = repo_with(BASE);
        std::fs::write(d.path().join("a.req.toml"), BASE.replace("GET", "POST")).unwrap();
        std::fs::write(d.path().join("new.req.toml"), "name = \"N\"\n").unwrap();
        let ch = r.work_changes().unwrap();
        let a = ch.iter().find(|c| c.path == "a.req.toml").unwrap();
        assert_eq!((a.staged, a.unstaged), (None, Some("modified")));
        let n = ch.iter().find(|c| c.path == "new.req.toml").unwrap();
        assert_eq!(n.unstaged, Some("added"));
        r.stage_paths(&["a.req.toml".into()]).unwrap();
        let a = r
            .work_changes()
            .unwrap()
            .into_iter()
            .find(|c| c.path == "a.req.toml")
            .unwrap();
        assert_eq!((a.staged, a.unstaged), (Some("modified"), None));
        r.unstage_paths(&["a.req.toml".into()]).unwrap();
        let a = r
            .work_changes()
            .unwrap()
            .into_iter()
            .find(|c| c.path == "a.req.toml")
            .unwrap();
        assert_eq!((a.staged, a.unstaged), (None, Some("modified")));
    }

    #[test]
    fn stage_one_hunk_leaves_the_other_unstaged_and_reverses() {
        if !have_git() {
            return;
        }
        let (d, r) = repo_with(BASE);
        // Two edits far apart: two hunks.
        let edited = BASE.replace("GET", "POST").replace("\"one\"", "\"two\"");
        std::fs::write(d.path().join("a.req.toml"), &edited).unwrap();
        let hunks = r.hunks("a.req.toml", false).unwrap();
        assert_eq!(hunks.len(), 2, "{hunks:?}");
        r.apply_hunk("a.req.toml", 0, false).unwrap();
        let staged = r.hunks("a.req.toml", true).unwrap();
        assert_eq!(staged.len(), 1);
        assert!(staged[0].lines.iter().any(|l| l == "+method = \"POST\""));
        let rest = r.hunks("a.req.toml", false).unwrap();
        assert_eq!(rest.len(), 1);
        assert!(rest[0].lines.iter().any(|l| l == "+text = \"two\""));
        // Working tree untouched.
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.req.toml")).unwrap(),
            edited
        );
        r.apply_hunk("a.req.toml", 0, true).unwrap();
        assert!(r.hunks("a.req.toml", true).unwrap().is_empty());
        assert_eq!(r.hunks("a.req.toml", false).unwrap().len(), 2);
    }

    #[test]
    fn commit_staged_commits_only_the_index() {
        if !have_git() {
            return;
        }
        let (d, r) = repo_with(BASE);
        std::fs::write(d.path().join("a.req.toml"), BASE.replace("GET", "POST")).unwrap();
        std::fs::write(d.path().join("b.req.toml"), "name = \"B\"\n").unwrap();
        assert!(matches!(
            r.commit_staged("nothing"),
            Err(VcsError::NothingToCommit)
        ));
        assert!(r.commit_staged("  ").is_err());
        r.stage_paths(&["b.req.toml".into()]).unwrap();
        r.commit_staged("add b").unwrap();
        let left = r.work_changes().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].path, "a.req.toml");
        assert_eq!(left[0].unstaged, Some("modified"));
    }

    #[test]
    fn stale_hunk_index_is_an_error() {
        if !have_git() {
            return;
        }
        let (d, r) = repo_with(BASE);
        std::fs::write(d.path().join("a.req.toml"), BASE.replace("GET", "PUT")).unwrap();
        assert!(r.apply_hunk("a.req.toml", 5, false).is_err());
    }

    #[test]
    fn file_diffs_cover_working_staged_and_revs() {
        use crate::fielddiff::DiffSource;
        if !have_git() {
            return;
        }
        let (d, r) = repo_with(BASE);
        std::fs::write(d.path().join("a.req.toml"), BASE.replace("GET", "POST")).unwrap();
        let wt = r.file_diffs(&DiffSource::WorkingTree).unwrap();
        assert_eq!(wt.len(), 1);
        assert_eq!(wt[0].kind, "request");
        assert_eq!(wt[0].fields.len(), 1);
        assert_eq!(wt[0].fields[0].path, "method");
        assert_eq!(wt[0].fields[0].after.as_deref(), Some("POST"));
        assert!(wt[0].raw.contains("+method = \"POST\""));
        assert!(r.file_diffs(&DiffSource::Staged).unwrap().is_empty());
        r.stage_paths(&["a.req.toml".into()]).unwrap();
        assert_eq!(r.file_diffs(&DiffSource::Staged).unwrap().len(), 1);
        assert!(r.file_diffs(&DiffSource::Unstaged).unwrap().is_empty());
        let first = r.rev("HEAD").unwrap();
        git(d.path(), &["commit", "-q", "-m", "post"]);
        let revs = r
            .file_diffs(&DiffSource::Revs {
                old: first,
                new: "HEAD".into(),
            })
            .unwrap();
        assert_eq!(revs[0].fields[0].before.as_deref(), Some("GET"));
        assert!(
            r.file_diffs(&DiffSource::Revs {
                old: "--output=x".into(),
                new: "HEAD".into()
            })
            .is_err()
        );
    }

    #[test]
    fn checks_out_a_pull_request_head_and_refuses_when_dirty() {
        if !have_git() {
            return;
        }
        let (d, r) = repo_with(BASE);
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let url = remote.path().to_string_lossy().into_owned();
        git(d.path(), &["remote", "add", "origin", &url]);
        git(d.path(), &["push", "-q", "origin", "main"]);
        git(d.path(), &["switch", "-q", "-c", "feat"]);
        std::fs::write(d.path().join("a.req.toml"), BASE.replace("GET", "PUT")).unwrap();
        git(d.path(), &["commit", "-q", "-am", "feat"]);
        git(d.path(), &["push", "-q", "origin", "feat:refs/pull/7/head"]);
        git(d.path(), &["switch", "-q", "main"]);
        std::fs::write(d.path().join("a.req.toml"), BASE.replace("GET", "DELETE")).unwrap();
        assert!(matches!(
            r.checkout_pr(7, "refs/pull/7/head"),
            Err(VcsError::Dirty(_))
        ));
        git(d.path(), &["checkout", "--", "a.req.toml"]);
        assert_eq!(r.checkout_pr(7, "refs/pull/7/head").unwrap(), "pr-7");
        assert_eq!(r.current_branch().as_deref(), Some("pr-7"));
        assert!(
            std::fs::read_to_string(d.path().join("a.req.toml"))
                .unwrap()
                .contains("PUT")
        );
        assert!(r.checkout_pr(7, "--upload-pack=x").is_err());
    }
}
