//! Merge a branch (or the upstream) and resolve conflicts field by field.
//!
//! Git does the merge. Files git cannot merge are re-merged semantically
//! (see `semantic`); what stays conflicted is reported as a list of
//! [`Conflict`]s, one per field, and settled with [`Repo::resolve_conflict`].

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;
use serde_json::Value as Json;

use crate::git::{Repo, validate_ref};
use crate::semantic::{self, FieldConflict};
use crate::{Result, VcsError};

/// One conflict: a field of a TOML file, or (empty `field`) a whole file.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Conflict {
    /// Path relative to the repo root.
    pub file: String,
    /// Field path such as `url` or `headers[Authorization].value`; empty for a whole-file conflict.
    pub field: String,
    /// Value in the common ancestor (`null` when absent).
    pub base: Option<Json>,
    /// Value on the current branch.
    pub ours: Option<Json>,
    /// Value on the branch being merged.
    pub theirs: Option<Json>,
}

/// Result of [`Repo::merge`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum MergeOutcome {
    /// Nothing to merge.
    UpToDate,
    /// Merged and committed.
    Merged {
        /// The commit now at HEAD.
        commit: String,
        /// Files git could not merge but the semantic merge settled.
        auto_resolved: Vec<String>,
    },
    /// Conflicts remain; settle them with [`Repo::resolve_conflict`], then [`Repo::merge_continue`].
    Conflicted {
        /// Unresolved conflicts.
        conflicts: Vec<Conflict>,
        /// Files git could not merge but the semantic merge settled.
        auto_resolved: Vec<String>,
    },
}

/// How to settle one conflict.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolution {
    /// Keep the current branch's value.
    Ours,
    /// Take the merged branch's value.
    Theirs,
    /// Restore the common ancestor's value.
    Base,
    /// Use this value (a string for a whole-file conflict).
    Custom(Json),
}

/// Result of [`Repo::resolve_conflict`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolveOutcome {
    /// The file that was resolved.
    pub file: String,
    /// Conflicts still open in this file.
    pub remaining: Vec<Conflict>,
    /// The file is fully resolved and staged.
    pub file_resolved: bool,
    /// No conflicted file is left; call [`Repo::merge_continue`].
    pub merge_ready: bool,
}

type Stages = [Option<String>; 3];

struct Prepared {
    merged: toml::Value,
    conflicts: Vec<FieldConflict>,
    base: toml::Value,
    ours: toml::Value,
    theirs: toml::Value,
}

fn to_json(v: &Option<toml::Value>) -> Option<Json> {
    v.as_ref().and_then(|v| serde_json::to_value(v).ok())
}

fn io_err(path: &Path, source: std::io::Error) -> VcsError {
    VcsError::Io {
        path: path.to_owned(),
        source,
    }
}

fn invalid(what: &'static str, reason: impl Into<String>) -> VcsError {
    VcsError::Invalid {
        what,
        reason: reason.into(),
    }
}

impl Repo {
    /// True while a merge is waiting to be completed or aborted.
    pub fn merge_in_progress(&self) -> bool {
        self.try_text(&["rev-parse", "-q", "--verify", "MERGE_HEAD"])
            .is_some()
    }

    /// Merge `branch` into the current branch.
    pub fn merge(&self, branch: &str) -> Result<MergeOutcome> {
        validate_ref("branch", branch)?;
        let dirty = self.dirty_tracked()?;
        if !dirty.is_empty() {
            return Err(VcsError::Dirty(dirty));
        }
        if self.merge_in_progress() {
            return Err(invalid("merge", "a merge is already in progress"));
        }
        let before = self.rev("HEAD").ok();
        match self.run(&["merge", "--no-edit", "--end-of-options", branch]) {
            Ok(_) => {
                let after = self.rev("HEAD")?;
                if before.as_deref() == Some(after.as_str()) {
                    Ok(MergeOutcome::UpToDate)
                } else {
                    Ok(MergeOutcome::Merged {
                        commit: after,
                        auto_resolved: Vec::new(),
                    })
                }
            }
            Err(e) => {
                let unmerged = self.unmerged()?;
                if unmerged.is_empty() {
                    return Err(e);
                }
                self.settle(unmerged)
            }
        }
    }

    /// Fetch, then merge the upstream branch, reporting conflicts per field.
    pub fn pull_merge(&self) -> Result<MergeOutcome> {
        self.upstream_name()?;
        self.run(&["fetch", "--prune"])?;
        self.merge_upstream_fetched()
    }

    /// Merge the upstream branch as last fetched (no network).
    pub fn merge_upstream_fetched(&self) -> Result<MergeOutcome> {
        let up = self.upstream_name()?;
        self.merge(&up)
    }

    fn upstream_name(&self) -> Result<String> {
        self.try_text(&["rev-parse", "--abbrev-ref", "@{u}"])
            .ok_or(VcsError::NoUpstream)
    }

    /// Unresolved conflicts of the merge in progress.
    pub fn conflicts(&self) -> Result<Vec<Conflict>> {
        let resolved = self.load_resolved();
        let mut out = Vec::new();
        for (file, stages) in self.unmerged()? {
            out.extend(self.file_conflicts(&file, &stages, &resolved)?);
        }
        Ok(out)
    }

    /// Settle one conflict (`field` as listed by [`Repo::conflicts`]) and stage the file once none remain.
    pub fn resolve_conflict(
        &self,
        file: &str,
        field: &str,
        how: Resolution,
    ) -> Result<ResolveOutcome> {
        let unmerged = self.unmerged()?;
        let stages = unmerged
            .get(file)
            .ok_or_else(|| invalid("file", format!("{file:?} has no merge conflict")))?;
        let prepared = if field.is_empty() {
            None
        } else {
            self.prepare(file, stages)
        };
        let remaining = match prepared {
            Some(p) => {
                let path = semantic::parse_path(field)
                    .ok_or_else(|| invalid("field", format!("{field:?}")))?;
                let rendered: Vec<String> = p
                    .conflicts
                    .iter()
                    .map(|c| semantic::render_path(&c.path))
                    .collect();
                if !rendered.iter().any(|r| r == field) {
                    return Err(invalid(
                        "field",
                        format!("{file} has no conflict at {field:?}"),
                    ));
                }
                let chosen = match how {
                    Resolution::Ours => semantic::get_path(&p.ours, &path).cloned(),
                    Resolution::Theirs => semantic::get_path(&p.theirs, &path).cloned(),
                    Resolution::Base => semantic::get_path(&p.base, &path).cloned(),
                    Resolution::Custom(j) => Some(
                        toml::Value::try_from(j).map_err(|e| invalid("value", e.to_string()))?,
                    ),
                };
                let abs = self.root().join(file);
                let mut doc = std::fs::read_to_string(&abs)
                    .ok()
                    .and_then(|t| toml::from_str::<toml::Value>(&t).ok())
                    .unwrap_or_else(|| p.merged.clone());
                if !semantic::set_path(&mut doc, &path, chosen) {
                    return Err(invalid("field", format!("cannot set {field:?} in {file}")));
                }
                let text = semantic::render(file, &doc).map_err(|e| invalid("value", e))?;
                std::fs::write(&abs, text).map_err(|e| io_err(&abs, e))?;
                let mut resolved = self.load_resolved();
                resolved
                    .entry(file.to_owned())
                    .or_default()
                    .push(field.to_owned());
                self.save_resolved(&resolved);
                self.file_conflicts(file, stages, &resolved)?
            }
            None => {
                self.resolve_whole_file(file, stages, how)?;
                Vec::new()
            }
        };
        let file_resolved = remaining.is_empty();
        if file_resolved {
            // A removed file cannot be added; `rm` stages the deletion instead.
            if self.root().join(file).exists() {
                self.run(&["add", "--", file])?;
            }
            let mut resolved = self.load_resolved();
            resolved.remove(file);
            self.save_resolved(&resolved);
        }
        let merge_ready = file_resolved && self.unmerged()?.is_empty();
        Ok(ResolveOutcome {
            file: file.to_owned(),
            remaining,
            file_resolved,
            merge_ready,
        })
    }

    /// Commit the merge once every conflict is resolved; returns the commit id.
    pub fn merge_continue(&self) -> Result<String> {
        if !self.merge_in_progress() {
            return Err(invalid("merge", "no merge is in progress"));
        }
        let left = self.unmerged()?;
        if !left.is_empty() {
            let names: Vec<&str> = left.keys().map(String::as_str).collect();
            return Err(invalid(
                "merge",
                format!("unresolved conflicts in {}", names.join(", ")),
            ));
        }
        self.run(&["commit", "--no-edit"])?;
        self.clear_resolved();
        self.rev("HEAD")
    }

    /// Abandon the merge in progress and restore the previous state.
    pub fn merge_abort(&self) -> Result<()> {
        self.run(&["merge", "--abort"])?;
        self.clear_resolved();
        Ok(())
    }

    // -- internals ---------------------------------------------------------

    fn unmerged(&self) -> Result<BTreeMap<String, Stages>> {
        let out = self.run_ro(&["ls-files", "-u", "-z"])?;
        let mut map: BTreeMap<String, Stages> = BTreeMap::new();
        for rec in String::from_utf8_lossy(&out.stdout).split('\0') {
            let Some((meta, path)) = rec.split_once('\t') else {
                continue;
            };
            let mut it = meta.split(' ');
            let (_mode, oid, stage) = (it.next(), it.next(), it.next());
            let (Some(oid), Some(stage)) = (oid, stage.and_then(|s| s.parse::<usize>().ok()))
            else {
                continue;
            };
            if (1..=3).contains(&stage) && !path.split('/').any(|c| c == "..") {
                map.entry(path.to_owned()).or_default()[stage - 1] = Some(oid.to_owned());
            }
        }
        Ok(map)
    }

    fn blob(&self, oid: &str) -> Result<String> {
        let out = self.run_ro(&["cat-file", "blob", oid])?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn prepare(&self, file: &str, stages: &Stages) -> Option<Prepared> {
        if !semantic::is_semantic_file(file) {
            return None;
        }
        let parse = |oid: &Option<String>| -> Option<toml::Value> {
            match oid {
                Some(o) => toml::from_str(&self.blob(o).ok()?).ok(),
                None => None,
            }
        };
        let ours = parse(&stages[1])?;
        let theirs = parse(&stages[2])?;
        let base = match &stages[0] {
            Some(_) => parse(&stages[0])?,
            None => toml::Value::Table(toml::Table::new()),
        };
        let (merged, conflicts) = semantic::merge3(&base, &ours, &theirs);
        Some(Prepared {
            merged,
            conflicts,
            base,
            ours,
            theirs,
        })
    }

    fn whole_file_conflict(&self, file: &str, stages: &Stages) -> Result<Conflict> {
        let text = |oid: &Option<String>| -> Result<Option<Json>> {
            oid.as_ref()
                .map(|o| self.blob(o).map(Json::String))
                .transpose()
        };
        Ok(Conflict {
            file: file.to_owned(),
            field: String::new(),
            base: text(&stages[0])?,
            ours: text(&stages[1])?,
            theirs: text(&stages[2])?,
        })
    }

    fn file_conflicts(
        &self,
        file: &str,
        stages: &Stages,
        resolved: &BTreeMap<String, Vec<String>>,
    ) -> Result<Vec<Conflict>> {
        let Some(p) = self.prepare(file, stages) else {
            return Ok(vec![self.whole_file_conflict(file, stages)?]);
        };
        let done = resolved.get(file);
        Ok(p.conflicts
            .into_iter()
            .map(|c| (semantic::render_path(&c.path), c))
            .filter(|(f, _)| !done.is_some_and(|d| d.contains(f)))
            .map(|(field, c)| Conflict {
                file: file.to_owned(),
                field,
                base: to_json(&c.base),
                ours: to_json(&c.ours),
                theirs: to_json(&c.theirs),
            })
            .collect())
    }

    /// After a failed `git merge`: settle what the semantic merge can, report the rest.
    fn settle(&self, unmerged: BTreeMap<String, Stages>) -> Result<MergeOutcome> {
        let mut auto = Vec::new();
        let mut conflicts = Vec::new();
        self.clear_resolved();
        for (file, stages) in &unmerged {
            let Some(p) = self.prepare(file, stages) else {
                conflicts.push(self.whole_file_conflict(file, stages)?);
                continue;
            };
            let Ok(text) = semantic::render(file, &p.merged) else {
                conflicts.push(self.whole_file_conflict(file, stages)?);
                continue;
            };
            let abs = self.root().join(file);
            std::fs::write(&abs, text).map_err(|e| io_err(&abs, e))?;
            if p.conflicts.is_empty() {
                self.run(&["add", "--", file])?;
                auto.push(file.clone());
            } else {
                conflicts.extend(self.file_conflicts(file, stages, &BTreeMap::new())?);
            }
        }
        if conflicts.is_empty() {
            self.run(&["commit", "--no-edit"])?;
            return Ok(MergeOutcome::Merged {
                commit: self.rev("HEAD")?,
                auto_resolved: auto,
            });
        }
        Ok(MergeOutcome::Conflicted {
            conflicts,
            auto_resolved: auto,
        })
    }

    fn resolve_whole_file(&self, file: &str, stages: &Stages, how: Resolution) -> Result<()> {
        let abs = self.root().join(file);
        let side = |i: usize, flag: &str| -> Result<()> {
            if stages[i].is_some() {
                self.run(&["checkout", flag, "--", file]).map(|_| ())
            } else {
                self.run(&["rm", "-f", "--", file]).map(|_| ())
            }
        };
        match how {
            Resolution::Ours => side(1, "--ours"),
            Resolution::Theirs => side(2, "--theirs"),
            Resolution::Base => match &stages[0] {
                Some(oid) => std::fs::write(&abs, self.blob(oid)?).map_err(|e| io_err(&abs, e)),
                None => self.run(&["rm", "-f", "--", file]).map(|_| ()),
            },
            Resolution::Custom(Json::String(s)) => {
                std::fs::write(&abs, s).map_err(|e| io_err(&abs, e))
            }
            Resolution::Custom(_) => Err(invalid(
                "value",
                "a whole-file conflict takes a string (the new file content)",
            )),
        }
    }

    fn resolved_path(&self) -> Option<std::path::PathBuf> {
        self.try_text(&["rev-parse", "--absolute-git-dir"])
            .map(|d| Path::new(&d).join("rigel-merge.json"))
    }

    fn load_resolved(&self) -> BTreeMap<String, Vec<String>> {
        self.resolved_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_resolved(&self, map: &BTreeMap<String, Vec<String>>) {
        if let Some(p) = self.resolved_path()
            && let Ok(b) = serde_json::to_vec(map)
        {
            let _ = std::fs::write(p, b);
        }
    }

    fn clear_resolved(&self) {
        if let Some(p) = self.resolved_path() {
            let _ = std::fs::remove_file(p);
        }
    }
}
