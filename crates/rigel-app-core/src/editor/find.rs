//! Find / replace over a rope without whole-document work for interactive ops.
//!
//! The matcher scans the rope in windows (default 256 KiB, with 64 bytes of
//! left context so `\b` / `^` behave) and never materializes the whole text,
//! except for the explicit [`replace_all_text`] action.

use super::buffer::Buffer;
use regex::{Regex, RegexBuilder};
use std::ops::Range;

/// Find options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindOptions {
    /// Case-sensitive matching.
    pub match_case: bool,
    /// Match whole words only.
    pub whole_word: bool,
    /// Treat the pattern as a regular expression.
    pub regex: bool,
    /// Restrict to the selections active when the query was made.
    pub in_selection: bool,
}

impl Default for FindOptions {
    fn default() -> Self {
        Self {
            match_case: true,
            whole_word: false,
            regex: false,
            in_selection: false,
        }
    }
}

/// Errors from building a query or running a stale cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindError {
    /// The pattern is empty.
    EmptyPattern,
    /// The regex failed to compile.
    InvalidRegex(String),
    /// The buffer changed since the cursor was created.
    Stale,
}

impl std::fmt::Display for FindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FindError::EmptyPattern => write!(f, "empty search pattern"),
            FindError::InvalidRegex(e) => write!(f, "invalid regex: {e}"),
            FindError::Stale => write!(f, "document changed since the search started"),
        }
    }
}

impl std::error::Error for FindError {}

/// A match as a char range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    /// Start char offset.
    pub start: usize,
    /// End char offset (exclusive).
    pub end: usize,
}

/// A compiled pattern.
#[derive(Debug, Clone)]
pub struct Matcher {
    re: Regex,
    regex_mode: bool,
}

const WINDOW: usize = 256 * 1024;
const PRE_CONTEXT: usize = 64;
const MAX_TAIL: usize = 64 * 1024 * 1024;

impl Matcher {
    /// Compile a pattern with options.
    pub fn new(pattern: &str, opts: FindOptions) -> Result<Self, FindError> {
        if pattern.is_empty() {
            return Err(FindError::EmptyPattern);
        }
        let mut src = if opts.regex {
            pattern.to_string()
        } else {
            regex::escape(pattern)
        };
        if opts.whole_word {
            if opts.regex {
                src = format!(r"\b(?:{src})\b");
            } else {
                let is_w = |c: char| c.is_alphanumeric() || c == '_';
                let first = pattern.chars().next().is_some_and(is_w);
                let last = pattern.chars().next_back().is_some_and(is_w);
                src = format!(
                    "{}{}{}",
                    if first { r"\b" } else { "" },
                    src,
                    if last { r"\b" } else { "" }
                );
            }
        }
        let re = RegexBuilder::new(&src)
            .case_insensitive(!opts.match_case)
            .multi_line(opts.regex)
            .size_limit(32 * 1024 * 1024)
            .build()
            .map_err(|e| FindError::InvalidRegex(e.to_string()))?;
        Ok(Self {
            re,
            regex_mode: opts.regex,
        })
    }

    /// Visit matches whose start lies in `[from, to)` (bytes); text may extend to
    /// `hard_end` so matches can complete. `sink` returns false to stop.
    /// Returns the byte offset to resume from.
    fn scan(
        &self,
        buf: &Buffer,
        mut from: usize,
        to: usize,
        hard_end: usize,
        sink: &mut dyn FnMut(usize, usize) -> bool,
    ) -> usize {
        let mut tail = 8192usize;
        let mut prev_end: Option<usize> = None;
        let mut resume = from;
        'outer: loop {
            if from >= to {
                return resume.max(to.min(hard_end)).max(from);
            }
            let ps = buf.floor_boundary(from.saturating_sub(PRE_CONTEXT));
            let te = buf.floor_boundary((to + tail).min(hard_end));
            let at_end = te >= hard_end;
            let text = buf.byte_slice_string(ps..te);
            let mut at = from - ps;
            loop {
                if at > text.len() {
                    break;
                }
                let Some(m) = self.re.find_at(&text, at) else {
                    break;
                };
                if m.start() + ps >= to {
                    break;
                }
                if !at_end && m.end() == text.len() && tail < MAX_TAIL {
                    // Might be cut short by the window; widen and retry from here.
                    tail *= 4;
                    from = m.start() + ps;
                    continue 'outer;
                }
                let (s, e) = (m.start() + ps, m.end() + ps);
                if m.is_empty() && prev_end == Some(m.start() + ps) {
                    // Skip an empty match glued to the previous match.
                    at = next_char_end(&text, m.start());
                    if at > text.len() {
                        break;
                    }
                    continue;
                }
                let keep = sink(s, e);
                prev_end = Some(e);
                resume = resume.max(e);
                if !keep {
                    return if m.is_empty() {
                        next_char_end(&text, m.end()) + ps
                    } else {
                        e
                    };
                }
                at = if m.is_empty() {
                    next_char_end(&text, m.end())
                } else {
                    m.end()
                };
            }
            return resume.max(to);
        }
    }

    /// Replacement text for a match (expands `$1` in regex mode).
    fn expand(&self, hay: &str, m_start: usize, replacement: &str) -> String {
        if self.regex_mode && replacement.contains('$') {
            if let Some(c) = self.re.captures_at(hay, m_start) {
                let mut out = String::new();
                c.expand(replacement, &mut out);
                return out;
            }
        }
        replacement.to_string()
    }
}

fn next_char_end(text: &str, i: usize) -> usize {
    match text[i.min(text.len())..].chars().next() {
        Some(c) => i + c.len_utf8(),
        None => text.len() + 1,
    }
}

/// A pattern plus the scope (selections) it was created under.
#[derive(Debug, Clone)]
pub struct FindQuery {
    matcher: Matcher,
    /// Char ranges to restrict to; `None` means the whole document.
    scope: Option<Vec<Range<usize>>>,
}

impl FindQuery {
    /// Compile `pattern`; `scope` (char ranges) applies when `opts.in_selection`.
    pub fn new(
        pattern: &str,
        opts: FindOptions,
        scope: Option<Vec<Range<usize>>>,
    ) -> Result<Self, FindError> {
        let scope = if opts.in_selection {
            let v: Vec<_> = scope
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.start < r.end)
                .collect();
            if v.is_empty() { None } else { Some(v) }
        } else {
            None
        };
        Ok(Self {
            matcher: Matcher::new(pattern, opts)?,
            scope,
        })
    }

    /// The compiled matcher.
    pub fn matcher(&self) -> &Matcher {
        &self.matcher
    }

    /// Scope as byte intervals.
    fn intervals(&self, buf: &Buffer) -> Vec<Range<usize>> {
        match &self.scope {
            None => std::iter::once(0..buf.len_bytes()).collect(),
            Some(v) => v
                .iter()
                .map(|r| buf.char_to_byte(r.start)..buf.char_to_byte(r.end))
                .collect(),
        }
    }

    fn to_match(buf: &Buffer, s: usize, e: usize) -> Match {
        Match {
            start: buf.byte_to_char(s),
            end: buf.byte_to_char(e),
        }
    }

    fn first_in(&self, buf: &Buffer, from: usize, iv: &Range<usize>) -> Option<(usize, usize)> {
        let mut pos = from.max(iv.start);
        while pos < iv.end || (pos == iv.end && iv.start == iv.end) {
            let to = buf.floor_boundary((pos + WINDOW).min(iv.end));
            let to = if to <= pos { iv.end } else { to };
            let mut found = None;
            self.matcher.scan(buf, pos, to, iv.end, &mut |s, e| {
                found = Some((s, e));
                false
            });
            if found.is_some() {
                return found;
            }
            if to >= iv.end {
                break;
            }
            pos = to;
        }
        None
    }

    /// First match starting at or after char offset `from`; wraps when asked.
    pub fn next(&self, buf: &Buffer, from: usize, wrap: bool) -> Option<Match> {
        let fb = buf.char_to_byte(from);
        let ivs = self.intervals(buf);
        for iv in &ivs {
            if iv.end < fb {
                continue;
            }
            if let Some((s, e)) = self.first_in(buf, fb, iv) {
                return Some(Self::to_match(buf, s, e));
            }
        }
        if wrap {
            for iv in &ivs {
                if let Some((s, e)) = self.first_in(buf, iv.start, iv) {
                    return Some(Self::to_match(buf, s, e));
                }
            }
        }
        None
    }

    fn last_before(
        &self,
        buf: &Buffer,
        before: usize,
        iv: &Range<usize>,
    ) -> Option<(usize, usize)> {
        let mut hi = before.min(iv.end);
        // For an exclusive upper bound on match *start*: matches with start < hi.
        while hi > iv.start {
            let lo = buf.floor_boundary(hi.saturating_sub(WINDOW).max(iv.start));
            let mut last = None;
            self.matcher.scan(buf, lo, hi, iv.end, &mut |s, e| {
                last = Some((s, e));
                true
            });
            if last.is_some() {
                return last;
            }
            if lo == iv.start {
                break;
            }
            hi = lo;
        }
        None
    }

    /// Last match starting strictly before char offset `from`; wraps when asked.
    pub fn prev(&self, buf: &Buffer, from: usize, wrap: bool) -> Option<Match> {
        let fb = buf.char_to_byte(from);
        let ivs = self.intervals(buf);
        for iv in ivs.iter().rev() {
            if iv.start >= fb {
                continue;
            }
            if let Some((s, e)) = self.last_before(buf, fb, iv) {
                return Some(Self::to_match(buf, s, e));
            }
        }
        if wrap {
            for iv in ivs.iter().rev() {
                if let Some((s, e)) = self.last_before(buf, iv.end, iv) {
                    return Some(Self::to_match(buf, s, e));
                }
            }
        }
        None
    }

    /// Start a resumable scan of the whole scope.
    pub fn cursor(&self, buf: &Buffer) -> FindCursor {
        let ivs = self.intervals(buf);
        FindCursor {
            query: self.clone(),
            rev: buf.revision(),
            pos: ivs.first().map(|r| r.start).unwrap_or(0),
            ivs,
            iv_idx: 0,
            count: 0,
            done: false,
        }
    }

    /// The first `n` matches, fast.
    pub fn first_matches(&self, buf: &Buffer, n: usize) -> Vec<Match> {
        let mut cur = self.cursor(buf);
        let mut out = Vec::with_capacity(n.min(4096));
        while out.len() < n && !cur.is_done() {
            let _ = cur.advance(buf, WINDOW, Some(n - out.len()), Some(&mut out));
        }
        out
    }

    /// Replace every match; returns `(new_text, count)` or `None` when nothing matched.
    /// Whole-document action: materializes the text once.
    pub fn replace_all_text(&self, buf: &Buffer, replacement: &str) -> Option<(String, usize)> {
        let text = buf.to_text();
        let ivs = self.intervals(buf);
        let expand = self.matcher.regex_mode && replacement.contains('$');
        let mut out = String::with_capacity(text.len());
        let mut last = 0usize;
        let mut count = 0usize;
        for iv in &ivs {
            if expand {
                let hay = &text[iv.clone()];
                for caps in self.matcher.re.captures_iter(hay) {
                    let Some(m) = caps.get(0) else { continue };
                    out.push_str(&text[last..iv.start + m.start()]);
                    caps.expand(replacement, &mut out);
                    last = iv.start + m.end();
                    count += 1;
                }
            } else {
                let hay = &text[iv.clone()];
                for m in self.matcher.re.find_iter(hay) {
                    out.push_str(&text[last..iv.start + m.start()]);
                    out.push_str(replacement);
                    last = iv.start + m.end();
                    count += 1;
                }
            }
        }
        if count == 0 {
            return None;
        }
        out.push_str(&text[last..]);
        Some((out, count))
    }

    /// Replacement for the match at `m` (expands `$1` in regex mode).
    pub fn replacement_for(&self, buf: &Buffer, m: Match, replacement: &str) -> String {
        if !(self.matcher.regex_mode && replacement.contains('$')) {
            return replacement.to_string();
        }
        let bs = buf.char_to_byte(m.start);
        let ps = buf.floor_boundary(bs.saturating_sub(PRE_CONTEXT));
        let te = buf.floor_boundary((buf.char_to_byte(m.end) + 8192).min(buf.len_bytes()));
        let text = buf.byte_slice_string(ps..te);
        self.matcher.expand(&text, bs - ps, replacement)
    }
}

/// Resumable whole-scope counter / enumerator.
#[derive(Debug, Clone)]
pub struct FindCursor {
    query: FindQuery,
    rev: u64,
    ivs: Vec<Range<usize>>,
    iv_idx: usize,
    pos: usize,
    count: usize,
    done: bool,
}

impl FindCursor {
    /// Matches counted so far.
    pub fn count(&self) -> usize {
        self.count
    }

    /// True when the whole scope has been scanned.
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Scan up to `budget` bytes (or until `max_matches`), counting and optionally
    /// collecting matches. Returns the number of matches found in this step.
    pub fn advance(
        &mut self,
        buf: &Buffer,
        budget: usize,
        max_matches: Option<usize>,
        mut out: Option<&mut Vec<Match>>,
    ) -> Result<usize, FindError> {
        if buf.revision() != self.rev {
            return Err(FindError::Stale);
        }
        let mut found = 0usize;
        let mut scanned = 0usize;
        while !self.done && scanned < budget {
            let Some(iv) = self.ivs.get(self.iv_idx).cloned() else {
                self.done = true;
                break;
            };
            if self.pos >= iv.end {
                self.iv_idx += 1;
                if let Some(n) = self.ivs.get(self.iv_idx) {
                    self.pos = n.start;
                } else {
                    self.done = true;
                }
                continue;
            }
            let to = buf.floor_boundary((self.pos + WINDOW).min(iv.end));
            let to = if to <= self.pos { iv.end } else { to };
            let limit = max_matches.map(|m| m.saturating_sub(found));
            let mut taken = 0usize;
            let resume = self
                .query
                .matcher
                .scan(buf, self.pos, to, iv.end, &mut |s, e| {
                    taken += 1;
                    if let Some(o) = out.as_deref_mut() {
                        o.push(FindQuery::to_match(buf, s, e));
                    }
                    limit.is_none_or(|l| taken < l)
                });
            scanned += resume.saturating_sub(self.pos).max(1);
            self.pos = resume.max(self.pos);
            found += taken;
            self.count += taken;
            if max_matches.is_some_and(|m| found >= m) {
                break;
            }
        }
        Ok(found)
    }

    /// Scan to completion (explicit whole-document counting).
    pub fn finish(&mut self, buf: &Buffer) -> Result<usize, FindError> {
        while !self.done {
            self.advance(buf, 16 * 1024 * 1024, None, None)?;
        }
        Ok(self.count)
    }
}
