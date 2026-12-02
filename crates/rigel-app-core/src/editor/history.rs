//! Grouped undo/redo transactions.

use super::selection::Selections;
use ropey::Rope;

/// Typing within this window of the previous keystroke coalesces into one step.
pub const COALESCE_MS: u64 = 500;

/// One primitive buffer change.
#[derive(Debug, Clone)]
pub(crate) enum Op {
    /// Replace `removed` with `inserted` at char offset `at`.
    Edit {
        at: usize,
        removed: String,
        inserted: String,
    },
    /// Whole-document swap (O(1) memory thanks to rope sharing).
    Swap { before: Rope, after: Rope },
}

/// A group of ops undone/redone together.
#[derive(Debug, Clone)]
pub(crate) struct Transaction {
    pub ops: Vec<Op>,
    pub sel_before: Selections,
    pub sel_after: Selections,
    pub typing: bool,
    pub last_ms: u64,
}

/// Undo/redo stacks.
#[derive(Debug, Default, Clone)]
pub struct History {
    pub(crate) undo: Vec<Transaction>,
    pub(crate) redo: Vec<Transaction>,
    sealed: bool,
}

fn same_sel(a: &Selections, b: &Selections) -> bool {
    a.len() == b.len()
        && a.all()
            .iter()
            .zip(b.all())
            .all(|(x, y)| x.anchor == y.anchor && x.head == y.head)
}

impl History {
    /// Stop the next typing edit from merging into the previous step.
    pub fn seal(&mut self) {
        self.sealed = true;
    }

    /// Number of undo steps.
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// Number of redo steps.
    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    pub(crate) fn record(&mut self, tx: Transaction) {
        self.redo.clear();
        if tx.typing && !self.sealed {
            if let Some(last) = self.undo.last_mut() {
                if last.typing
                    && tx.last_ms.saturating_sub(last.last_ms) <= COALESCE_MS
                    && same_sel(&last.sel_after, &tx.sel_before)
                {
                    let single = tx.ops.len() == 1;
                    for op in tx.ops {
                        if single {
                            push_merging(&mut last.ops, op);
                        } else {
                            last.ops.push(op);
                        }
                    }
                    last.sel_after = tx.sel_after;
                    last.last_ms = tx.last_ms;
                    return;
                }
            }
        }
        self.sealed = false;
        self.undo.push(tx);
    }
}

fn push_merging(ops: &mut Vec<Op>, op: Op) {
    if let (
        Some(Op::Edit {
            at: pat,
            removed: prem,
            inserted: pins,
        }),
        Op::Edit {
            at,
            removed,
            inserted,
        },
    ) = (ops.last_mut(), &op)
    {
        if prem.is_empty() && removed.is_empty() && *at == *pat + pins.chars().count() {
            pins.push_str(inserted);
            return;
        }
    }
    ops.push(op);
}
