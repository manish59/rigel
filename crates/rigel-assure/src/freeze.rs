//! Freezing a validation protocol with a git tag (ADR 0041, `docs/validation.md`).
//!
//! A *freeze* is an annotated git tag on the commit of a reviewed and approved protocol.
//! The tag message carries a marker line, the requirement and test counts and a SHA-256 of
//! `requirements.toml` and the test files, so the tag says what was approved. Rigel uses the
//! user's own `git` command and only ever creates tags: it never commits, pushes or changes
//! the tree. A protocol run records the freeze tag of its commit in the evidence.
//!
//! Everything here is blocking (it spawns `git`): call it from `spawn_blocking` in async
//! code. Git reads the repository's configuration, so callers use it only for projects the
//! user trusts, as for [`crate::protocol::git_state`].

use std::path::Path;
use std::process::{Command, Stdio};

use rigel_model::project::find_collections;
use rigel_model::validation::REQUIREMENTS_FILE;
use rigel_workspace::validate::Level;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::protocol::git_state;
use crate::trace::{self, UNTESTED_REQUIREMENT};

/// The line that marks an annotated tag as a Rigel protocol freeze.
pub const MARKER: &str = "Rigel-Protocol-Freeze: 1";

/// Longest tag message accepted.
const MAX_MESSAGE: usize = 4000;
/// Problems listed in a refusal before "and N more".
const MAX_LISTED: usize = 10;

/// A freeze tag found in the repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreezeTag {
    /// Tag name.
    pub name: String,
    /// The commit the tag points at.
    pub commit: String,
    /// When the tag was created (Unix seconds); 0 when unknown.
    pub date: i64,
    /// The person's message (without the marker block), possibly empty.
    pub message: String,
    /// Number of requirements at the freeze, when the tag records it.
    pub requirements: Option<usize>,
    /// Number of tests at the freeze, when the tag records it.
    pub tests: Option<usize>,
    /// Protocol digest recorded in the tag.
    pub sha256: Option<String>,
}

/// Where the protocol stands against its freeze tags.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreezeStatus {
    /// Why git gave no answer: `git not installed` or `not a git repository`.
    pub git_error: Option<String>,
    /// `HEAD`, when known.
    pub head: Option<String>,
    /// The newest freeze tag (by tag date), `None` when never frozen.
    pub latest: Option<FreezeTag>,
    /// A freeze tag that points at `HEAD` (the newest when several do).
    pub frozen_tag: Option<String>,
    /// Requirement and test files changed since the latest freeze, committed or not
    /// (relative to the project root). Empty when never frozen.
    pub changed: Vec<String>,
}

impl FreezeStatus {
    /// `HEAD` carries a freeze tag and nothing in the protocol changed since.
    pub fn is_frozen(&self) -> bool {
        self.frozen_tag.is_some() && self.changed.is_empty()
    }

    /// One plain line: `Frozen: <tag>`, `Changed since <tag>: N files` or `Never frozen`.
    pub fn headline(&self) -> String {
        match (&self.latest, &self.frozen_tag) {
            (_, Some(t)) if self.changed.is_empty() => format!("Frozen: {t}"),
            (Some(l), _) => format!(
                "Changed since {}: {} file{}",
                l.name,
                self.changed.len(),
                if self.changed.len() == 1 { "" } else { "s" }
            ),
            _ => self.git_error.clone().map_or_else(
                || "Never frozen".to_owned(),
                |e| format!("Not frozen ({e})"),
            ),
        }
    }
}

/// What a successful [`freeze`] created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FreezeOutcome {
    /// Tag name.
    pub tag: String,
    /// The frozen commit.
    pub commit: String,
    /// Requirements frozen.
    pub requirements: usize,
    /// Tests frozen.
    pub tests: usize,
    /// Protocol digest.
    pub sha256: String,
    /// The command that publishes the tag.
    pub push_command: String,
}

/// Why a freeze was refused, one plain sentence each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreezeRefusal {
    /// The reasons; never empty.
    pub reasons: Vec<String>,
}

impl std::fmt::Display for FreezeRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reasons.join("\n"))
    }
}

impl std::error::Error for FreezeRefusal {}

fn refuse(reason: impl Into<String>) -> FreezeRefusal {
    FreezeRefusal {
        reasons: vec![reason.into()],
    }
}

/// The protocol digest and counts of the project as it is on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolDigest {
    /// SHA-256 (hex) over `requirements.toml` and every test file.
    pub sha256: String,
    /// Requirements.
    pub requirements: usize,
    /// Tests (items with a `[validation]` table and manual steps).
    pub tests: usize,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn rel_prefix(root: &Path, dir: &Path) -> String {
    dir.strip_prefix(root)
        .map(|p| {
            p.components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default()
}

/// Hash `requirements.toml` and the test files of the project at `root`.
///
/// Each file contributes `path NUL sha256(file) LF`, in path order, so renaming or editing
/// any of them changes the digest.
pub fn digest(root: &Path) -> Result<ProtocolDigest, String> {
    let requirements =
        rigel_model::validation::load_requirements(root).map_err(|e| e.to_string())?;
    let mut tests: Vec<String> = Vec::new();
    for dir in find_collections(root) {
        let coll = rigel_model::fs::load_collection(&dir).map_err(|e| e.to_string())?;
        let prefix = rel_prefix(root, &dir);
        tests.extend(
            trace::test_items(&coll, &prefix)
                .into_iter()
                .map(|t| t.path),
        );
    }
    tests.sort();
    tests.dedup();
    let mut files = vec![REQUIREMENTS_FILE.to_owned()];
    files.extend(tests.iter().cloned());
    let mut all = Sha256::new();
    for f in &files {
        let bytes = std::fs::read(root.join(f)).unwrap_or_default();
        all.update(f.as_bytes());
        all.update([0]);
        all.update(hex(&Sha256::digest(&bytes)).as_bytes());
        all.update(b"\n");
    }
    Ok(ProtocolDigest {
        sha256: hex(&all.finalize()),
        requirements: requirements.len(),
        tests: tests.len(),
    })
}

/// Check a tag name: git's ref-name rules, and nothing that git could read as an option.
pub fn validate_tag_name(root: &Path, name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 200 {
        return Err("the tag name must be 1 to 200 characters".into());
    }
    if name.starts_with('-') {
        return Err("the tag name must not start with `-`".into());
    }
    if name
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
        || name.contains("..")
        || name.contains("@{")
        || name == "@"
        || name.starts_with('/')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.ends_with(".lock")
    {
        return Err(format!(
            "`{name}` is not a valid tag name (no spaces, and none of ~ ^ : ? * [ \\ .. @{{)"
        ));
    }
    // Git has the final word, when it can answer at all.
    match git(root, &["check-ref-format", &format!("refs/tags/{name}")]) {
        Ok(o) if !o.status.success() => Err(format!("`{name}` is not a valid git tag name")),
        _ => Ok(()),
    }
}

fn git(root: &Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
}

fn git_ok(root: &Path, args: &[&str]) -> Option<String> {
    git(root, args)
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Every freeze tag of the repository, newest first.
fn freeze_tags(root: &Path) -> Vec<FreezeTag> {
    let format = "--format=%(refname:strip=2)%1f%(objecttype)%1f%(*objectname)%1f%(taggerdate:unix)%1f%(contents)%1e";
    let Some(out) = git_ok(root, &["for-each-ref", format, "refs/tags"]) else {
        return Vec::new();
    };
    let mut tags: Vec<FreezeTag> = out
        .split('\x1e')
        .filter_map(|rec| {
            let mut f = rec.trim_start_matches('\n').split('\x1f');
            let (name, kind, commit, date, body) =
                (f.next()?, f.next()?, f.next()?, f.next()?, f.next()?);
            if kind != "tag" || commit.is_empty() || !body.lines().any(|l| l.trim() == MARKER) {
                return None;
            }
            Some(parse_tag(name, commit, date, body))
        })
        .collect();
    tags.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.name.cmp(&a.name)));
    tags
}

fn parse_tag(name: &str, commit: &str, date: &str, body: &str) -> FreezeTag {
    let mut tag = FreezeTag {
        name: name.to_owned(),
        commit: commit.to_owned(),
        date: date.trim().parse().unwrap_or(0),
        message: String::new(),
        requirements: None,
        tests: None,
        sha256: None,
    };
    let (head, block) = body.split_once(MARKER).unwrap_or((body, ""));
    tag.message = head.trim().to_owned();
    for line in block.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            match k.trim() {
                "Requirements" => tag.requirements = v.parse().ok(),
                "Tests" => tag.tests = v.parse().ok(),
                "Protocol-SHA256" => tag.sha256 = Some(v.to_owned()),
                _ => {}
            }
        }
    }
    tag
}

/// Files of the protocol (requirements and everything inside a collection) among `paths`.
fn protocol_files(root: &Path, paths: Vec<String>) -> Vec<String> {
    let prefixes: Vec<String> = find_collections(root)
        .iter()
        .map(|d| rel_prefix(root, d))
        .collect();
    let mut out: Vec<String> = paths
        .into_iter()
        .filter(|p| !p.is_empty() && p != ".rigel" && !p.starts_with(".rigel/"))
        .filter(|p| {
            p == REQUIREMENTS_FILE
                || prefixes
                    .iter()
                    .any(|x| x.is_empty() || p.starts_with(&format!("{x}/")))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

fn nul_list(s: &str) -> Vec<String> {
    s.split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The freeze state of the project at `root`. Blocking.
pub fn status(root: &Path) -> FreezeStatus {
    let head = match git(root, &["rev-parse", "HEAD"]) {
        Err(_) => {
            return FreezeStatus {
                git_error: Some("git not installed".into()),
                ..Default::default()
            };
        }
        Ok(o) if !o.status.success() => {
            return FreezeStatus {
                git_error: Some("not a git repository".into()),
                ..Default::default()
            };
        }
        Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
    };
    let tags = freeze_tags(root);
    let frozen_tag = tags
        .iter()
        .find(|t| t.commit == head)
        .map(|t| t.name.clone());
    let latest = tags.into_iter().next();
    let mut changed = Vec::new();
    if let Some(l) = &latest {
        let mut paths = git_ok(
            root,
            &[
                "diff",
                "--name-only",
                "-z",
                "--relative",
                &l.commit,
                "--",
                ".",
            ],
        )
        .map(|s| nul_list(&s))
        .unwrap_or_default();
        paths.extend(
            git_ok(
                root,
                &[
                    "ls-files",
                    "--others",
                    "--exclude-standard",
                    "-z",
                    "--",
                    ".",
                ],
            )
            .map(|s| nul_list(&s))
            .unwrap_or_default(),
        );
        changed = protocol_files(root, paths);
    }
    FreezeStatus {
        git_error: None,
        head: (!head.is_empty()).then_some(head),
        latest,
        frozen_tag,
        changed,
    }
}

/// Everything that stops this protocol from being frozen, as plain sentences.
fn blocking_problems(root: &Path) -> Vec<String> {
    let mut report = rigel_workspace::validate::validate(root);
    report.problems.extend(trace::project_problems(root));
    report.problems.dedup();
    let blocking: Vec<String> = report
        .problems
        .iter()
        .filter(|p| p.level == Level::Error || p.code == UNTESTED_REQUIREMENT)
        .map(|p| {
            let at = p.line.map_or(p.file.clone(), |l| format!("{}:{l}", p.file));
            format!("{at}: {} ({})", p.message, p.hint)
        })
        .collect();
    let more = blocking.len().saturating_sub(MAX_LISTED);
    let mut out: Vec<String> = blocking.into_iter().take(MAX_LISTED).collect();
    if more > 0 {
        out.push(format!("and {more} more problem(s): run `rigel validate`"));
    }
    out
}

/// Freeze the protocol: create the annotated tag `tag` on `HEAD`. Blocking.
///
/// Refused (with every reason) unless the working tree is clean (`.rigel` aside), the tag
/// does not exist, the project validates and every requirement has a test. Nothing is pushed.
pub fn freeze(
    root: &Path,
    tag: &str,
    message: Option<&str>,
) -> Result<FreezeOutcome, FreezeRefusal> {
    let tag = tag.trim();
    validate_tag_name(root, tag).map_err(refuse)?;
    let message = message.map(str::trim).filter(|m| !m.is_empty());
    if let Some(m) = message {
        if m.len() > MAX_MESSAGE {
            return Err(refuse(format!(
                "the message is longer than {MAX_MESSAGE} bytes"
            )));
        }
        if m.contains('\0') {
            return Err(refuse("the message must not contain NUL characters"));
        }
    }
    let state = git_state(root);
    let Some(commit) = state.commit.clone() else {
        return Err(refuse(format!(
            "freezing needs git: {}",
            state.reason.as_deref().unwrap_or("no commit found")
        )));
    };
    let mut reasons = Vec::new();
    if !state.clean_tree {
        reasons.push(
            "the project has uncommitted changes: commit (or discard) them, so the tag freezes \
             exactly what was reviewed"
                .to_owned(),
        );
    }
    if git(
        root,
        &["rev-parse", "-q", "--verify", &format!("refs/tags/{tag}")],
    )
    .is_ok_and(|o| o.status.success())
    {
        reasons.push(format!(
            "the tag `{tag}` already exists: a frozen protocol is never moved, pick a new name"
        ));
    }
    reasons.extend(blocking_problems(root));
    let d = match digest(root) {
        Ok(d) => d,
        Err(e) => {
            reasons.push(format!("the protocol does not load: {e}"));
            return Err(FreezeRefusal { reasons });
        }
    };
    if d.requirements == 0 {
        reasons.push("the project has no requirements: there is nothing to freeze".to_owned());
    }
    if !reasons.is_empty() {
        return Err(FreezeRefusal { reasons });
    }
    let mut text = message.unwrap_or("Rigel protocol freeze").to_owned();
    text.push_str(&format!(
        "\n\n{MARKER}\nRequirements: {}\nTests: {}\nProtocol-SHA256: {}\n",
        d.requirements, d.tests, d.sha256
    ));
    let out = git(
        root,
        &[
            "tag",
            "-a",
            "--cleanup=verbatim",
            "-m",
            &text,
            "--",
            tag,
            "HEAD",
        ],
    )
    .map_err(|_| refuse("git not installed"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(refuse(
            if err.contains("tell me who you are") || err.contains("empty ident") {
                "git does not know who you are: set `git config user.name` and `user.email`, \
                 then freeze again"
                    .to_owned()
            } else {
                format!("git could not create the tag: {}", err.trim())
            },
        ));
    }
    Ok(FreezeOutcome {
        tag: tag.to_owned(),
        commit,
        requirements: d.requirements,
        tests: d.tests,
        sha256: d.sha256,
        push_command: format!("git push origin {tag}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn have_git() -> bool {
        Command::new("git").arg("--version").output().is_ok()
    }

    fn run(dir: &Path, args: &[&str]) {
        let o = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }

    /// A committed project with one requirement and one test that verifies it.
    fn project() -> Option<tempfile::TempDir> {
        if !have_git() {
            return None;
        }
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        std::fs::write(p.join("rigel-project.toml"), "name = \"demo\"\n").unwrap();
        std::fs::write(
            p.join("requirements.toml"),
            "[[requirement]]\nid = \"REQ-1\"\ntext = \"Health works\"\nrisk = \"low\"\n",
        )
        .unwrap();
        let c = p.join("collections/api");
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join("rigel.toml"), "name = \"api\"\n").unwrap();
        std::fs::write(
            c.join("health.req.toml"),
            "name = \"health\"\nmethod = \"GET\"\nurl = \"http://localhost/health\"\n\n\
             [validation]\nverifies = [\"REQ-1\"]\nphase = \"OQ\"\nexpected = \"200\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(p.join("environments")).unwrap();
        std::fs::write(p.join("environments/local.toml"), "name = \"local\"\n").unwrap();
        run(p, &["init", "-q"]);
        run(p, &["add", "-A"]);
        run(p, &["commit", "-q", "-m", "init"]);
        Some(d)
    }

    #[test]
    fn tag_names_are_checked() {
        let d = tempfile::tempdir().unwrap();
        for bad in [
            "", "-x", "--force", "a b", "a..b", "a:b", "x.lock", "a~1", "/a",
        ] {
            assert!(validate_tag_name(d.path(), bad).is_err(), "{bad}");
        }
        assert!(validate_tag_name(d.path(), "protocol-v1").is_ok());
        assert!(validate_tag_name(d.path(), "release/v1.0").is_ok());
    }

    #[test]
    fn freezes_and_reports_status() {
        let Some(d) = project() else { return };
        let p = d.path();
        assert_eq!(status(p).headline(), "Never frozen");
        let out = match freeze(p, "protocol-v1", Some("approved by QA")) {
            Ok(o) => o,
            Err(e) => panic!("{e}"),
        };
        assert_eq!((out.requirements, out.tests), (1, 1));
        assert_eq!(out.push_command, "git push origin protocol-v1");
        let s = status(p);
        assert!(s.is_frozen(), "{s:?}");
        assert_eq!(s.headline(), "Frozen: protocol-v1");
        let l = s.latest.unwrap();
        assert_eq!(l.message, "approved by QA");
        assert_eq!(l.sha256.as_deref(), Some(out.sha256.as_str()));
        // The same tag again, or a dirty tree, is refused.
        assert!(freeze(p, "protocol-v1", None).is_err());
        std::fs::write(p.join("collections/api/health.req.toml"), "# changed\n").unwrap();
        let e = freeze(p, "protocol-v2", None).unwrap_err();
        assert!(e.to_string().contains("uncommitted"), "{e}");
        let s = status(p);
        assert_eq!(
            s.changed,
            vec!["collections/api/health.req.toml".to_owned()]
        );
        assert!(s.headline().starts_with("Changed since protocol-v1"));
    }

    #[test]
    fn refuses_untested_requirements_and_bad_names() {
        let Some(d) = project() else { return };
        let p = d.path();
        let mut r = std::fs::read_to_string(p.join("requirements.toml")).unwrap();
        r.push_str("\n[[requirement]]\nid = \"REQ-2\"\ntext = \"Orders\"\nrisk = \"low\"\n");
        std::fs::write(p.join("requirements.toml"), r).unwrap();
        run(p, &["commit", "-qam", "more"]);
        let e = freeze(p, "protocol-v1", None).unwrap_err();
        assert!(e.to_string().contains("REQ-2"), "{e}");
        assert!(freeze(p, "--delete", None).is_err());
    }

    #[test]
    fn plain_tags_and_other_tags_are_not_freezes() {
        let Some(d) = project() else { return };
        let p = d.path();
        run(p, &["tag", "light"]);
        run(p, &["tag", "-a", "-m", "release", "annotated"]);
        let s = status(p);
        assert!(s.latest.is_none() && s.frozen_tag.is_none());
    }

    #[test]
    fn no_repository_is_said_plainly() {
        if !have_git() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let s = status(d.path());
        assert!(s.git_error.is_some());
        assert!(freeze(d.path(), "v1", None).is_err());
    }
}
