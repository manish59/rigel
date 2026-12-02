//! The command palette: fuzzy search with scoring and ranking.

use super::commands::{COMMANDS, Context};

/// One ranked palette result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteHit {
    /// Command id.
    pub id: &'static str,
    /// Title (display text is `category: title`; `matched` indexes into it).
    pub title: &'static str,
    /// Category label.
    pub category: &'static str,
    /// Match score, higher is better.
    pub score: i32,
    /// Char indices matched in `"{category}: {title}"`, for highlighting.
    pub matched: Vec<usize>,
    /// False when the command's `when` does not hold in the given context.
    pub enabled: bool,
}

/// Palette state: remembers recently used commands to rank them first.
#[derive(Debug, Clone, Default)]
pub struct Palette {
    recent: Vec<&'static str>,
}

const MAX_RECENT: usize = 20;

impl Palette {
    /// A palette with no history.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that a command ran (most recent first).
    pub fn record_use(&mut self, id: &'static str) {
        self.recent.retain(|r| *r != id);
        self.recent.insert(0, id);
        self.recent.truncate(MAX_RECENT);
    }

    /// Search commands. An empty query lists recent commands, then the rest in
    /// registry order. Disabled commands sort after enabled ones.
    pub fn search(&self, query: &str, ctx: Context) -> Vec<PaletteHit> {
        let mut hits: Vec<PaletteHit> = COMMANDS
            .iter()
            .filter_map(|spec| {
                let text = format!("{}: {}", spec.category, spec.title);
                let (score, matched) = if query.trim().is_empty() {
                    (0, vec![])
                } else {
                    fuzzy_match(query, &text)?
                };
                let recent_bonus = self
                    .recent
                    .iter()
                    .position(|r| *r == spec.id)
                    .map(|p| (MAX_RECENT - p) as i32)
                    .unwrap_or(0);
                Some(PaletteHit {
                    id: spec.id,
                    title: spec.title,
                    category: spec.category,
                    score: score + recent_bonus,
                    matched,
                    enabled: spec.when.matches(ctx),
                })
            })
            .collect();
        hits.sort_by(|a, b| {
            b.enabled
                .cmp(&a.enabled)
                .then(b.score.cmp(&a.score))
                .then(a.title.len().cmp(&b.title.len()))
        });
        hits
    }
}

fn is_boundary(prev: Option<char>, cur: char) -> bool {
    match prev {
        None => true,
        Some(p) => !p.is_alphanumeric() || (p.is_lowercase() && cur.is_uppercase()),
    }
}

/// Subsequence fuzzy match. Returns the best score and matched char indices,
/// or `None` if `query` is not a subsequence of `text` (case-insensitive,
/// spaces in the query are ignored).
pub fn fuzzy_match(query: &str, text: &str) -> Option<(i32, Vec<usize>)> {
    let q: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if q.is_empty() {
        return Some((0, vec![]));
    }
    let t: Vec<char> = text.chars().collect();
    let tl: Vec<char> = t
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let (m, n) = (q.len(), t.len());
    if m > n {
        return None;
    }
    const NEG: i32 = i32::MIN / 2;
    // best[i][j]: best score with q[i] matched at t[j]; from[i][j]: previous j.
    let mut best = vec![vec![NEG; n]; m];
    let mut from = vec![vec![usize::MAX; n]; m];
    for i in 0..m {
        // Running max of best[i-1][k] for k < j-1.
        let mut run_best = NEG;
        let mut run_idx = usize::MAX;
        for j in 0..n {
            if i > 0 && j >= 2 && best[i - 1][j - 2] > run_best {
                run_best = best[i - 1][j - 2];
                run_idx = j - 2;
            }
            if tl[j] != q[i] {
                continue;
            }
            let boundary = is_boundary(if j > 0 { Some(t[j - 1]) } else { None }, t[j]);
            let mut base = 1 + if boundary { 8 } else { 0 };
            if i == 0 {
                // Matches near the start of the title part score higher.
                base += if j == 0 { 6 } else { 0 };
                best[i][j] = base - (j as i32).min(10);
                continue;
            }
            let mut cand = NEG;
            let mut prev = usize::MAX;
            if j >= 1 && best[i - 1][j - 1] > NEG {
                cand = best[i - 1][j - 1] + 6; // consecutive
                prev = j - 1;
            }
            if run_best > NEG && run_best - 1 > cand {
                cand = run_best - 1; // gap penalty
                prev = run_idx;
            }
            if cand > NEG {
                best[i][j] = cand + base;
                from[i][j] = prev;
            }
        }
    }
    let (mut j, score) = (0..n)
        .map(|j| (j, best[m - 1][j]))
        .max_by_key(|(_, s)| *s)?;
    if score <= NEG {
        return None;
    }
    let mut idx = vec![0; m];
    for i in (0..m).rev() {
        idx[i] = j;
        if i > 0 {
            j = from[i][j];
        }
    }
    Some((score, idx))
}
