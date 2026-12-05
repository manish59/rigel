//! Git and GitHub integration: clone, discover collections, pull with a
//! request-level change summary, commit and push.
//!
//! Git operations shell out to the user's own `git` binary (arguments only,
//! never a shell string) so credential helpers, SSH agents and proxies work.
//! All git functions are blocking; async callers should use `spawn_blocking`.

mod diff;
mod discover;
mod fielddiff;
mod git;
pub mod github;
pub mod github_auth;
mod merge;
pub mod provider;
pub mod publish;
pub mod review;
mod semantic;
mod stage;

pub use diff::{ChangeSummary, CollectionChanges, Modified, RenamedRequest, RequestRef};
pub use discover::{CollectionKind, FoundCollection, discover};
pub use fielddiff::{DiffSource, FieldChange, FileDiff, field_changes};
pub use git::{
    ChangeKind, CloneOpts, CollectionStatus, FileChange, PullOpts, PullResult, PushResult, Repo,
    Status, Strategy, clone, expand_repo_url, init, validate_rev,
};
pub use merge::{Conflict, MergeOutcome, Resolution, ResolveOutcome};
pub use stage::{Hunk, WorkChange};

use std::path::PathBuf;
use thiserror::Error;

/// Errors from git and GitHub operations.
#[derive(Debug, Error)]
pub enum VcsError {
    /// The `git` executable could not be started.
    #[error(
        "git was not found. Install it (https://git-scm.com/downloads, `brew install git`, \
         `apt install git`) and make sure it is on your PATH"
    )]
    GitMissing,
    /// Input that could be misused as a git option or is otherwise invalid.
    #[error("invalid {what}: {reason}")]
    Invalid { what: &'static str, reason: String },
    /// A git command exited unsuccessfully.
    #[error("git {command} failed: {stderr}")]
    Git { command: String, stderr: String },
    /// The path is not inside a git repository.
    #[error("{0} is not inside a git repository")]
    NotARepo(PathBuf),
    /// The current branch has no upstream to pull from.
    #[error("the current branch has no upstream; push it with --set-upstream first")]
    NoUpstream,
    /// Tracked files have uncommitted changes.
    #[error(
        "you have uncommitted changes ({} file(s)); commit them or pull with autostash: {}",
        .0.len(), .0.join(", ")
    )]
    Dirty(Vec<String>),
    /// Nothing to commit.
    #[error("nothing to commit")]
    NothingToCommit,
    /// git does not know the commit author (`user.name` / `user.email` unset).
    #[error(
        "git needs your name and email for commits. Set them with: \
         git config user.name \"Your Name\" && git config user.email \"you@example.com\" \
         (add --global to use them in every repository)"
    )]
    IdentityUnknown,
    /// Rebase or merge hit conflicts and was aborted.
    #[error("{strategy} hit conflicts and was aborted; resolve manually")]
    Conflict { strategy: &'static str },
    /// Filesystem error.
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// GitHub API error.
    #[error("GitHub API: {0}")]
    GitHub(String),
    /// Error from a hosting provider's API.
    #[error("{provider} API: {message}")]
    Provider {
        /// Provider name.
        provider: &'static str,
        /// What went wrong (never contains credentials).
        message: String,
    },
}

/// True when `msg` (an error's text) says git needs the commit author's name and email.
pub fn is_identity_error(msg: &str) -> bool {
    const MARKS: [&str; 4] = [
        "git needs your name and email",
        "Author identity unknown",
        "Please tell me who you are",
        "empty ident name",
    ];
    MARKS.iter().any(|m| msg.contains(m))
}

/// Convenience result alias.
pub type Result<T> = std::result::Result<T, VcsError>;
