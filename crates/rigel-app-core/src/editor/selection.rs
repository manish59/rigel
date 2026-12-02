//! Multi-cursor selections and motion.

use super::buffer::{Buffer, Position};

/// One selection: `anchor` is fixed, `head` is the moving caret (char offsets).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    /// Fixed end.
    pub anchor: usize,
    /// Caret end.
    pub head: usize,
    /// Preferred column kept across vertical moves.
    pub goal_col: Option<usize>,
}

impl Selection {
    /// Caret with no extent.
    pub fn caret(at: usize) -> Self {
        Self {
            anchor: at,
            head: at,
            goal_col: None,
        }
    }

    /// Selection from `anchor` to `head`.
    pub fn new(anchor: usize, head: usize) -> Self {
        Self {
            anchor,
            head,
            goal_col: None,
        }
    }

    /// Lower end.
    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }

    /// Upper end.
    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }

    /// True when there is no extent.
    pub fn is_caret(&self) -> bool {
        self.anchor == self.head
    }
}

/// Cursor motions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Movement {
    /// One grapheme left.
    Left,
    /// One grapheme right.
    Right,
    /// One line up (keeps goal column).
    Up,
    /// One line down (keeps goal column).
    Down,
    /// Previous word start.
    WordLeft,
    /// Next word start.
    WordRight,
    /// Start of line.
    LineStart,
    /// End of line.
    LineEnd,
    /// Start of document.
    DocStart,
    /// End of document.
    DocEnd,
    /// Up by N lines.
    PageUp(usize),
    /// Down by N lines.
    PageDown(usize),
}

/// A non-empty, sorted, non-overlapping set of selections with a primary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selections {
    sels: Vec<Selection>,
    primary: usize,
}

impl Default for Selections {
    fn default() -> Self {
        Self::single(Selection::caret(0))
    }
}

impl Selections {
    /// A single selection.
    pub fn single(s: Selection) -> Self {
        Self {
            sels: vec![s],
            primary: 0,
        }
    }

    /// Build from many (sorted/merged); the last given becomes primary.
    pub fn from_vec(v: Vec<Selection>) -> Self {
        let mut s = Self {
            primary: v.len().saturating_sub(1),
            sels: if v.is_empty() {
                vec![Selection::caret(0)]
            } else {
                v
            },
        };
        s.normalize();
        s
    }

    /// All selections in ascending order.
    pub fn all(&self) -> &[Selection] {
        &self.sels
    }

    /// Number of selections.
    pub fn len(&self) -> usize {
        self.sels.len()
    }

    /// Never empty; provided for API symmetry.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// The primary selection.
    pub fn primary(&self) -> Selection {
        self.sels[self.primary.min(self.sels.len() - 1)]
    }

    /// Add a selection (e.g. alt-click) and make it primary.
    pub fn add(&mut self, s: Selection) {
        self.sels.push(s);
        self.primary = self.sels.len() - 1;
        self.normalize();
    }

    /// Collapse to just the primary selection.
    pub fn collapse_to_primary(&mut self) {
        let p = self.primary();
        self.sels = vec![p];
        self.primary = 0;
    }

    /// Clamp all offsets to `len` and renormalize.
    pub fn clamp(&mut self, len: usize) {
        for s in &mut self.sels {
            s.anchor = s.anchor.min(len);
            s.head = s.head.min(len);
        }
        self.normalize();
    }

    pub(crate) fn replace_all(&mut self, v: Vec<Selection>, primary: usize) {
        self.sels = if v.is_empty() {
            vec![Selection::caret(0)]
        } else {
            v
        };
        self.primary = primary.min(self.sels.len() - 1);
        self.normalize();
    }

    /// Sort and merge overlapping/touching-selection pairs (carets at same spot merge).
    fn normalize(&mut self) {
        if self.sels.len() < 2 {
            self.primary = 0;
            return;
        }
        let prim = self.sels[self.primary.min(self.sels.len() - 1)];
        let mut v = std::mem::take(&mut self.sels);
        v.sort_by_key(|s| (s.start(), s.end()));
        let mut out: Vec<Selection> = Vec::with_capacity(v.len());
        let mut primary = 0;
        for s in v {
            if let Some(last) = out.last_mut() {
                let overlap = s.start() < last.end()
                    || (s.start() == last.end()
                        && s.is_caret() == last.is_caret()
                        && (s.is_caret()));
                if overlap {
                    let (a, b) = (last.start().min(s.start()), last.end().max(s.end()));
                    if last.head >= last.anchor {
                        last.anchor = a;
                        last.head = b;
                    } else {
                        last.anchor = b;
                        last.head = a;
                    }
                    if s == prim {
                        primary = out.len() - 1;
                    }
                    continue;
                }
            }
            if s == prim {
                primary = out.len();
            }
            out.push(s);
        }
        self.sels = out;
        self.primary = primary;
    }

    /// Apply a motion to every selection; `extend` keeps the anchor.
    pub fn apply_motion(&mut self, buf: &Buffer, m: Movement, extend: bool) {
        for s in &mut self.sels {
            let (head, goal) = move_head(buf, *s, m, extend);
            s.head = head;
            s.goal_col = goal;
            if !extend {
                s.anchor = head;
            }
        }
        self.normalize();
    }
}

fn move_head(buf: &Buffer, s: Selection, m: Movement, extend: bool) -> (usize, Option<usize>) {
    let h = s.head;
    // Plain left/right with an extent collapses to the edge.
    if !extend && !s.is_caret() {
        match m {
            Movement::Left => return (s.start(), None),
            Movement::Right => return (s.end(), None),
            _ => {}
        }
    }
    match m {
        Movement::Left => (buf.prev_grapheme(h), None),
        Movement::Right => (buf.next_grapheme(h), None),
        Movement::WordLeft => (buf.prev_word(h), None),
        Movement::WordRight => (buf.next_word(h), None),
        Movement::LineStart => (buf.line_start(buf.char_to_line(h)), None),
        Movement::LineEnd => (buf.line_end(buf.char_to_line(h)), None),
        Movement::DocStart => (0, None),
        Movement::DocEnd => (buf.len_chars(), None),
        Movement::Up => vertical(buf, s, -1),
        Movement::Down => vertical(buf, s, 1),
        Movement::PageUp(n) => vertical(buf, s, -(n as isize)),
        Movement::PageDown(n) => vertical(buf, s, n as isize),
    }
}

fn vertical(buf: &Buffer, s: Selection, dy: isize) -> (usize, Option<usize>) {
    let p = buf.position(s.head);
    let goal = s.goal_col.unwrap_or(p.col);
    let last = buf.len_lines() as isize - 1;
    let target = p.line as isize + dy;
    if target < 0 {
        return (0, Some(goal));
    }
    if target > last {
        return (buf.len_chars(), Some(goal));
    }
    let off = buf.offset(Position {
        line: target as usize,
        col: goal,
    });
    (off, Some(goal))
}
