//! Side-by-side environment diff.

use rigel_app_core::state::variables::MASK;
use rigel_model::Variable;

/// How a variable differs between two environments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    /// Only in the right environment.
    Added,
    /// Only in the left environment.
    Removed,
    /// In both with different values.
    Changed,
    /// Identical.
    Same,
}

/// One row of the diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRow {
    /// Variable name.
    pub key: String,
    /// Left value (masked for secrets).
    pub left: Option<String>,
    /// Right value (masked for secrets).
    pub right: Option<String>,
    /// Classification.
    pub kind: DiffKind,
}

/// Counts per kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffSummary {
    /// Rows only on the right.
    pub added: usize,
    /// Rows only on the left.
    pub removed: usize,
    /// Rows that differ.
    pub changed: usize,
    /// Identical rows.
    pub same: usize,
}

/// Diff the enabled variables of two environments, sorted by name.
/// Secret values are compared but never returned in clear.
pub fn diff_envs(left: &[Variable], right: &[Variable]) -> Vec<DiffRow> {
    let find = |set: &[Variable], k: &str| set.iter().rfind(|v| v.enabled && v.key == k).cloned();
    let mut keys: Vec<&str> = left
        .iter()
        .chain(right)
        .filter(|v| v.enabled)
        .map(|v| v.key.as_str())
        .collect();
    keys.sort_unstable();
    keys.dedup();
    let show = |v: &Variable| {
        if v.secret && !v.value.is_empty() {
            MASK.to_owned()
        } else {
            v.value.clone()
        }
    };
    keys.into_iter()
        .map(|k| {
            let (l, r) = (find(left, k), find(right, k));
            let kind = match (&l, &r) {
                (Some(_), None) => DiffKind::Removed,
                (None, Some(_)) => DiffKind::Added,
                (Some(a), Some(b)) if a.value != b.value => DiffKind::Changed,
                _ => DiffKind::Same,
            };
            DiffRow {
                key: k.to_owned(),
                left: l.as_ref().map(show),
                right: r.as_ref().map(show),
                kind,
            }
        })
        .collect()
}

/// Count rows by kind.
pub fn summarize(rows: &[DiffRow]) -> DiffSummary {
    let mut s = DiffSummary::default();
    for r in rows {
        match r.kind {
            DiffKind::Added => s.added += 1,
            DiffKind::Removed => s.removed += 1,
            DiffKind::Changed => s.changed += 1,
            DiffKind::Same => s.same += 1,
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(k: &str, val: &str, secret: bool, enabled: bool) -> Variable {
        Variable {
            description: Default::default(),
            key: k.into(),
            value: val.into(),
            secret,
            enabled,
            ..Default::default()
        }
    }

    #[test]
    fn classifies_rows() {
        let a = vec![
            v("host", "a", false, true),
            v("gone", "1", false, true),
            v("same", "s", false, true),
        ];
        let b = vec![
            v("host", "b", false, true),
            v("new", "2", false, true),
            v("same", "s", false, true),
        ];
        let rows = diff_envs(&a, &b);
        let kinds: Vec<_> = rows.iter().map(|r| (r.key.as_str(), r.kind)).collect();
        assert_eq!(
            kinds,
            vec![
                ("gone", DiffKind::Removed),
                ("host", DiffKind::Changed),
                ("new", DiffKind::Added),
                ("same", DiffKind::Same)
            ]
        );
        assert_eq!(
            summarize(&rows),
            DiffSummary {
                added: 1,
                removed: 1,
                changed: 1,
                same: 1
            }
        );
    }

    #[test]
    fn secrets_are_masked_but_compared() {
        let rows = diff_envs(&[v("t", "one", true, true)], &[v("t", "two", true, true)]);
        assert_eq!(rows[0].kind, DiffKind::Changed);
        assert_eq!(rows[0].left.as_deref(), Some(MASK));
        assert_eq!(rows[0].right.as_deref(), Some(MASK));
    }

    #[test]
    fn disabled_variables_do_not_count() {
        let rows = diff_envs(&[v("x", "1", false, false)], &[]);
        assert!(rows.is_empty());
    }
}
