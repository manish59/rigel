//! Freezing a validation protocol with a git tag (ADR 0041, `docs/validation.md`).
//!
//! A *freeze* is an annotated git tag on the commit of a reviewed and approved protocol.
//! The tag message carries a marker line, the requirement and test counts and a digest of
//! `requirements.toml`, the collection files, the test files and the report templates under
//! `reports/` (their git blob ids), so the tag says what was approved, report layout included
//! (ADR 0045). Rigel uses the user's own `git` command and only ever creates
//! tags: it never commits, pushes or changes the tree. A protocol run records the freeze tag
//! of its commit in the evidence.
//!
//! Everything here is blocking (it spawns `git`): call it from `spawn_blocking` in async
//! code. Git reads the repository's configuration, so callers use it only for projects the
//! user trusts, as for [`crate::protocol::git_state`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, Stdio};

use rigel_model::fs::{COLLECTION_FILE, FOLDER_FILE};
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
    /// The tag object's id (it changes if the tag is moved or recreated).
    pub object: String,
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
    /// Why part of the answer is missing (a git command failed): the status is then unknown.
    pub error: Option<String>,
    /// `HEAD`, when known.
    pub head: Option<String>,
    /// The base of the comparison: the freeze tag on `HEAD`, else the newest freeze tag
    /// (by tag date) that is an ancestor of `HEAD`. `None` when never frozen.
    pub latest: Option<FreezeTag>,
    /// A freeze tag that points at `HEAD` (the newest when several do).
    pub frozen_tag: Option<String>,
    /// The object id of that tag.
    pub frozen_object: Option<String>,
    /// The protocol digest stored in that tag.
    pub frozen_sha256: Option<String>,
    /// The protocol on disk no longer matches the digest stored in the tag at `HEAD`.
    pub digest_mismatch: bool,
    /// Requirement, test and report-template files changed since the base tag, committed or
    /// not (relative to the project root). Empty when never frozen.
    pub changed: Vec<String>,
}

impl FreezeStatus {
    /// `HEAD` carries a freeze tag, nothing in the protocol changed since, the digest matches
    /// and git answered every question.
    pub fn is_frozen(&self) -> bool {
        self.git_error.is_none()
            && self.error.is_none()
            && self.frozen_tag.is_some()
            && self.changed.is_empty()
            && !self.digest_mismatch
    }

    /// One plain line: `Frozen: <tag>`, `Changed since <tag>: N files` or `Never frozen`.
    pub fn headline(&self) -> String {
        if let Some(e) = &self.git_error {
            return format!("Not frozen ({e})");
        }
        if let Some(e) = &self.error {
            return format!("Freeze status unknown: {e}");
        }
        match (&self.latest, &self.frozen_tag) {
            (_, Some(t)) if self.is_frozen() => format!("Frozen: {t}"),
            (_, Some(t)) if self.digest_mismatch && self.changed.is_empty() => {
                format!("Frozen: {t}, but the protocol does not match the digest in the tag")
            }
            (Some(l), _) => format!(
                "Changed since {}: {} file{}",
                l.name,
                self.changed.len(),
                if self.changed.len() == 1 { "" } else { "s" }
            ),
            _ => "Never frozen".to_owned(),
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
    /// SHA-256 (hex) over the git blob ids of `requirements.toml`, the collection files and
    /// every test file at `HEAD`.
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

fn under(path: &str, prefix: &str) -> bool {
    prefix.is_empty() || path.starts_with(&format!("{prefix}/"))
}

/// `path -> blob id` of everything below the project folder at `rev`.
fn tree_blobs(root: &Path, rev: &str) -> Result<BTreeMap<String, String>, String> {
    let out = git_out(root, &["ls-tree", "-r", "-z", rev, "--", "."])?;
    let mut map = BTreeMap::new();
    for rec in out.split('\0').filter(|r| !r.is_empty()) {
        let (meta, path) = rec
            .split_once('\t')
            .ok_or_else(|| "git ls-tree gave an unexpected line".to_owned())?;
        let id = meta.split(' ').nth(2).unwrap_or_default();
        map.insert(path.to_owned(), id.to_owned());
    }
    Ok(map)
}

/// Hash the protocol of the project at `root`: the git blob ids at `HEAD` of
/// `requirements.toml`, every collection and folder file, every test file and every file under
/// `reports/` (report templates and what they include, ADR 0045). Blob ids make
/// the digest the same on every checkout, whatever the line-ending settings.
pub fn digest(root: &Path) -> Result<ProtocolDigest, String> {
    let requirements =
        rigel_model::validation::load_requirements(root).map_err(|e| e.to_string())?;
    let mut tests: Vec<String> = Vec::new();
    let mut prefixes = Vec::new();
    for dir in find_collections(root) {
        let coll = rigel_model::fs::load_collection(&dir).map_err(|e| e.to_string())?;
        let prefix = rel_prefix(root, &dir);
        tests.extend(
            trace::test_items(&coll, &prefix)
                .into_iter()
                .map(|t| t.path),
        );
        prefixes.push(prefix);
    }
    let blobs = tree_blobs(root, "HEAD")?;
    let mut files: BTreeSet<String> = tests.iter().cloned().collect();
    files.insert(REQUIREMENTS_FILE.to_owned());
    for p in blobs.keys() {
        let name = p.rsplit('/').next().unwrap_or(p);
        if ((name == COLLECTION_FILE || name == FOLDER_FILE)
            && prefixes.iter().any(|x| under(p, x)))
            || under(p, REPORTS_DIR)
        {
            files.insert(p.clone());
        }
    }
    let mut all = Sha256::new();
    for f in &files {
        all.update(f.as_bytes());
        all.update([0]);
        all.update(blobs.get(f).map_or("-", String::as_str).as_bytes());
        all.update(b"\n");
    }
    tests.sort();
    tests.dedup();
    Ok(ProtocolDigest {
        sha256: hex(&all.finalize()),
        requirements: requirements.len(),
        tests: tests.len(),
    })
}

/// Check a tag name: `[A-Za-z0-9._/-]` only, git's ref-name rules, not `HEAD`, and nothing
/// that git could read as an option.
pub fn validate_tag_name(root: &Path, name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 200 {
        return Err("the tag name must be 1 to 200 characters".into());
    }
    if name.starts_with('-') {
        return Err("the tag name must not start with `-`".into());
    }
    if name == "HEAD" {
        return Err("`HEAD` cannot be a tag name".into());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c))
        || name.contains("..")
        || name.contains("//")
        || name.starts_with('/')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.ends_with(".lock")
        || name.split('/').any(|c| c.starts_with('.'))
    {
        return Err(format!(
            "`{name}` is not a valid tag name: use letters, digits and . _ - / only, with no \
             `..`, no leading dot in a part and no trailing `.lock`"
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

/// Stdout of a git command that must succeed.
fn git_out(root: &Path, args: &[&str]) -> Result<String, String> {
    let o = git(root, args).map_err(|_| "git not installed".to_owned())?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// Every freeze tag of the repository, newest first.
///
/// The listing uses fields that cannot hold control characters (ref names cannot); the
/// message is read separately with `git cat-file tag` and only the block after the last
/// marker line counts.
fn freeze_tags(root: &Path) -> Result<Vec<FreezeTag>, String> {
    let format = "--format=%(refname:strip=2)%1f%(objecttype)%1f%(objectname)%1f%(*objectname)%1f%(taggerdate:unix)%1e";
    let out = git_out(root, &["for-each-ref", format, "refs/tags"])?;
    let mut tags = Vec::new();
    for rec in out.split('\x1e') {
        let mut f = rec.trim_start_matches('\n').split('\x1f');
        let (Some(name), Some(kind), Some(object), Some(commit), Some(date)) =
            (f.next(), f.next(), f.next(), f.next(), f.next())
        else {
            continue;
        };
        if kind != "tag" || commit.is_empty() {
            continue;
        }
        let Ok(raw) = git_out(root, &["cat-file", "tag", object]) else {
            continue;
        };
        let body = raw.split_once("\n\n").map_or("", |(_, b)| b);
        if let Some(t) = parse_tag(name, object, commit, date, body) {
            tags.push(t);
        }
    }
    tags.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.name.cmp(&a.name)));
    Ok(tags)
}

fn parse_tag(name: &str, object: &str, commit: &str, date: &str, body: &str) -> Option<FreezeTag> {
    let lines: Vec<&str> = body.lines().collect();
    let at = lines.iter().rposition(|l| *l == MARKER)?;
    let mut tag = FreezeTag {
        name: name.to_owned(),
        object: object.to_owned(),
        commit: commit.to_owned(),
        date: date.trim().parse().unwrap_or(0),
        message: lines[..at].join("\n").trim().to_owned(),
        requirements: None,
        tests: None,
        sha256: None,
    };
    for line in &lines[at + 1..] {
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
    Some(tag)
}

/// Folder of the project's report templates (ADR 0045), part of the protocol.
pub const REPORTS_DIR: &str = "reports";

/// Files of the protocol (requirements, everything inside a collection, report templates)
/// among `paths`.
fn protocol_files(prefixes: &[String], paths: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = paths
        .into_iter()
        .filter(|p| !p.is_empty() && p != ".rigel" && !p.starts_with(".rigel/"))
        .filter(|p| {
            p == REQUIREMENTS_FILE || under(p, REPORTS_DIR) || prefixes.iter().any(|x| under(p, x))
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

/// The files of the protocol changed since `base`, committed or not. Collections are taken
/// from both the current tree and `base`, so a deleted collection still counts.
fn changed_since(root: &Path, base: &str) -> Result<Vec<String>, String> {
    let mut prefixes: Vec<String> = find_collections(root)
        .iter()
        .map(|d| rel_prefix(root, d))
        .collect();
    for p in tree_blobs(root, base)?.keys() {
        if let Some(dir) = p.strip_suffix(COLLECTION_FILE)
            && (dir.is_empty() || dir.ends_with('/'))
        {
            prefixes.push(dir.trim_end_matches('/').to_owned());
        }
    }
    let mut paths = nul_list(&git_out(
        root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            "--relative",
            base,
            "--",
            ".",
        ],
    )?);
    paths.extend(nul_list(&git_out(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            ".",
        ],
    )?));
    Ok(protocol_files(&prefixes, paths))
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
    let mut st = FreezeStatus {
        head: (!head.is_empty()).then_some(head.clone()),
        ..Default::default()
    };
    if let Err(e) = fill(root, &head, &mut st) {
        st.error = Some(e);
    }
    st
}

fn fill(root: &Path, head: &str, st: &mut FreezeStatus) -> Result<(), String> {
    let tags = freeze_tags(root)?;
    let merged: BTreeSet<String> = git_out(
        root,
        &[
            "for-each-ref",
            "--merged",
            "HEAD",
            "--format=%(refname:strip=2)",
            "refs/tags",
        ],
    )?
    .lines()
    .map(str::to_owned)
    .collect();
    let at_head = tags.iter().find(|t| t.commit == head).cloned();
    let base = at_head
        .clone()
        .or_else(|| tags.iter().find(|t| merged.contains(&t.name)).cloned());
    if let Some(t) = &at_head {
        st.frozen_tag = Some(t.name.clone());
        st.frozen_object = Some(t.object.clone());
        st.frozen_sha256 = t.sha256.clone();
    }
    if let Some(b) = &base {
        st.changed = changed_since(root, &b.commit)?;
    }
    st.latest = base;
    // With files changed the answer is already "not frozen"; the digest matters when none did.
    if st.changed.is_empty()
        && let Some(stored) = &st.frozen_sha256
    {
        st.digest_mismatch = digest(root)?.sha256 != *stored;
    }
    Ok(())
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

/// A message may not smuggle in control characters or lines that look like the freeze block.
fn check_message(m: &str) -> Result<(), String> {
    if m.len() > MAX_MESSAGE {
        return Err(format!("the message is longer than {MAX_MESSAGE} bytes"));
    }
    if m.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err("the message must not contain control characters".into());
    }
    let reserved = ["Requirements:", "Tests:", "Protocol-SHA256:"];
    if m.lines()
        .any(|l| l.trim() == MARKER || reserved.iter().any(|r| l.trim_start().starts_with(r)))
    {
        return Err(
            "the message must not contain a line that starts with `Requirements:`, `Tests:` or \
             `Protocol-SHA256:`, or the freeze marker: Rigel writes those itself"
                .into(),
        );
    }
    Ok(())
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
        check_message(m).map_err(refuse)?;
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
        reasons.push(match state.reason.as_deref() {
            Some(r) if r != "uncommitted changes" => format!(
                "the tree is not clean ({r}): commit them or remove them from .gitignore, so \
                 the tag freezes exactly what was reviewed"
            ),
            _ => "the project has uncommitted changes: commit (or discard) them, so the tag \
                  freezes exactly what was reviewed"
                .to_owned(),
        });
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
        push_command: format!("git push origin refs/tags/{tag}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn have_git() -> bool {
        tool_present(Command::new("git").arg("--version").output().is_ok(), "git")
    }

    /// Whether `tool` can run (`found`). A missing tool fails the test when `RIGEL_REQUIRE_TOOLS`
    /// names it (CI lists the tools its runners have); otherwise it prints a skip note that
    /// `cargo test` shows, so a missing tool is never a silent pass (RIGEL-AUDIT-056).
    fn tool_present(found: bool, tool: &str) -> bool {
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

    fn run(dir: &Path, args: &[&str]) {
        let o = Command::new("git")
            .arg("-C")
            .arg(dir)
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
        for (k, v) in [
            ("user.name", "T"),
            ("user.email", "t@example.com"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ] {
            run(p, &["config", k, v]);
        }
        run(p, &["add", "-A"]);
        run(p, &["commit", "-q", "-m", "init"]);
        Some(d)
    }

    #[test]
    fn tag_names_are_checked() {
        let d = tempfile::tempdir().unwrap();
        for bad in [
            "", "-x", "--force", "a b", "a..b", "a:b", "x.lock", "a~1", "/a", "HEAD", "a\u{e9}",
            ".hidden", "a//b",
        ] {
            assert!(validate_tag_name(d.path(), bad).is_err(), "{bad}");
        }
        assert!(validate_tag_name(d.path(), "protocol-v1").is_ok());
        assert!(validate_tag_name(d.path(), "release/v1.0").is_ok());
    }

    #[test]
    fn messages_cannot_forge_the_block() {
        assert!(check_message("approved\nby QA").is_ok());
        assert!(check_message("x\nProtocol-SHA256: abc").is_err());
        assert!(check_message("x\nRigel-Protocol-Freeze: 1").is_err());
        assert!(check_message("x\u{1b}[31m").is_err());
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
        assert_eq!(out.push_command, "git push origin refs/tags/protocol-v1");
        let s = status(p);
        assert!(s.is_frozen(), "{s:?}");
        assert_eq!(s.headline(), "Frozen: protocol-v1");
        let l = s.latest.unwrap();
        assert_eq!(l.message, "approved by QA");
        assert_eq!(l.sha256.as_deref(), Some(out.sha256.as_str()));
        // The same tag again, or a dirty tree, is refused.
        assert!(freeze(p, "protocol-v1", None).is_err());
        let f = "collections/api/health.req.toml";
        std::fs::write(p.join(f), "# changed\n").unwrap();
        let e = freeze(p, "protocol-v2", None).unwrap_err();
        assert!(e.to_string().contains("uncommitted"), "{e}");
        let s = status(p);
        assert_eq!(s.changed, vec![f.to_owned()]);
        assert!(!s.is_frozen());
        assert!(s.headline().starts_with("Changed since protocol-v1"));
    }

    #[test]
    fn deleted_and_committed_changes_count_and_later_commits_use_the_ancestor_tag() {
        let Some(d) = project() else { return };
        let p = d.path();
        freeze(p, "protocol-v1", None).unwrap();
        run(p, &["rm", "-q", "collections/api/health.req.toml"]);
        run(p, &["commit", "-q", "-m", "drop the test"]);
        let s = status(p);
        assert_eq!(s.frozen_tag, None);
        assert_eq!(s.latest.as_ref().unwrap().name, "protocol-v1");
        assert_eq!(
            s.changed,
            vec!["collections/api/health.req.toml".to_owned()]
        );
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
