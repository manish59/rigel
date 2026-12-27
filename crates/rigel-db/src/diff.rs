//! Result-set diff: compare two query results row by row, keyed by chosen columns.
//!
//! Rows pair up by the values of the key columns; paired rows are compared on the columns
//! both results share. Errors name columns, never values.

use indexmap::IndexMap;
use serde::Serialize;

use crate::core::{DbError, DbResult, DbValue, QueryResult};

/// One changed cell.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CellChange {
    /// Column name.
    pub column: String,
    /// Value on the left.
    pub left: DbValue,
    /// Value on the right.
    pub right: DbValue,
}

/// A row present on both sides whose values differ.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChangedRow {
    /// Key values, in the order of the key columns.
    pub key: Vec<DbValue>,
    /// The cells that differ.
    pub changes: Vec<CellChange>,
}

/// Differences between two results.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ResultDiff {
    /// Key columns used.
    pub key_columns: Vec<String>,
    /// Columns compared (present on both sides, not keys).
    pub compared_columns: Vec<String>,
    /// Columns only the left result has.
    pub only_left_columns: Vec<String>,
    /// Columns only the right result has.
    pub only_right_columns: Vec<String>,
    /// Rows only on the right (full rows, in the right result's column order).
    pub added: Vec<Vec<DbValue>>,
    /// Rows only on the left (full rows, in the left result's column order).
    pub removed: Vec<Vec<DbValue>>,
    /// Rows on both sides that differ.
    pub changed: Vec<ChangedRow>,
    /// Rows on both sides that are equal.
    pub unchanged: usize,
    /// Rows whose key repeats within one side (only the first is compared).
    pub duplicate_keys: usize,
    /// Either input was cut at its row cap, so the diff may be incomplete.
    pub incomplete: bool,
}

impl ResultDiff {
    /// True when nothing differs (columns included).
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.changed.is_empty()
            && self.only_left_columns.is_empty()
            && self.only_right_columns.is_empty()
    }
}

fn index_of(r: &QueryResult, name: &str) -> Option<usize> {
    r.columns.iter().position(|c| c.name == name)
}

/// A hashable identity for a key tuple (type-tagged so `1` and `'1'` differ).
fn key_id(row: &[DbValue], idx: &[usize]) -> String {
    let mut s = String::new();
    for &i in idx {
        match row.get(i) {
            Some(v) => s.push_str(&format!("{v:?}")),
            None => s.push_str("<missing>"),
        }
        s.push('\u{1f}');
    }
    s
}

fn keyed<'a>(
    r: &'a QueryResult,
    idx: &[usize],
    dups: &mut usize,
) -> IndexMap<String, &'a Vec<DbValue>> {
    let mut m = IndexMap::with_capacity(r.rows.len());
    for row in &r.rows {
        if m.insert(key_id(row, idx), row).is_some() {
            *dups += 1;
        }
    }
    m
}

/// Diff `left` against `right`, pairing rows by the `keys` columns.
///
/// Fails when `keys` is empty or a key column is missing from either result.
pub fn diff_results(
    left: &QueryResult,
    right: &QueryResult,
    keys: &[String],
) -> DbResult<ResultDiff> {
    if keys.is_empty() {
        return Err(DbError::Config("choose at least one key column".into()));
    }
    let mut lk = Vec::new();
    let mut rk = Vec::new();
    for k in keys {
        match (index_of(left, k), index_of(right, k)) {
            (Some(l), Some(r)) => {
                lk.push(l);
                rk.push(r);
            }
            _ => {
                return Err(DbError::Config(format!(
                    "key column \u{60}{k}\u{60} is not in both results"
                )));
            }
        }
    }
    let compared: Vec<(String, usize, usize)> = left
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| !keys.contains(&c.name))
        .filter_map(|(li, c)| index_of(right, &c.name).map(|ri| (c.name.clone(), li, ri)))
        .collect();
    let mut diff = ResultDiff {
        key_columns: keys.to_vec(),
        compared_columns: compared.iter().map(|(n, _, _)| n.clone()).collect(),
        only_left_columns: left
            .columns
            .iter()
            .filter(|c| index_of(right, &c.name).is_none())
            .map(|c| c.name.clone())
            .collect(),
        only_right_columns: right
            .columns
            .iter()
            .filter(|c| index_of(left, &c.name).is_none())
            .map(|c| c.name.clone())
            .collect(),
        incomplete: left.truncated || right.truncated,
        ..ResultDiff::default()
    };
    let lmap = keyed(left, &lk, &mut diff.duplicate_keys);
    let rmap = keyed(right, &rk, &mut diff.duplicate_keys);
    for (id, lrow) in &lmap {
        let Some(rrow) = rmap.get(id) else {
            diff.removed.push((*lrow).clone());
            continue;
        };
        let changes: Vec<CellChange> = compared
            .iter()
            .filter_map(|(name, li, ri)| {
                let (l, r) = (lrow.get(*li)?, rrow.get(*ri)?);
                (l != r).then(|| CellChange {
                    column: name.clone(),
                    left: l.clone(),
                    right: r.clone(),
                })
            })
            .collect();
        if changes.is_empty() {
            diff.unchanged += 1;
        } else {
            diff.changed.push(ChangedRow {
                key: lk.iter().filter_map(|&i| lrow.get(i).cloned()).collect(),
                changes,
            });
        }
    }
    for (id, rrow) in &rmap {
        if !lmap.contains_key(id) {
            diff.added.push((*rrow).clone());
        }
    }
    Ok(diff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Column;

    fn result(cols: &[&str], rows: Vec<Vec<DbValue>>) -> QueryResult {
        QueryResult {
            columns: cols
                .iter()
                .map(|n| Column {
                    name: (*n).into(),
                    type_name: "TEXT".into(),
                })
                .collect(),
            rows,
            truncated: false,
            elapsed_ms: 0,
        }
    }

    fn t(s: &str) -> DbValue {
        DbValue::Text(s.into())
    }

    fn keys(k: &[&str]) -> Vec<String> {
        k.iter().map(|s| (*s).into()).collect()
    }

    #[test]
    fn finds_added_removed_changed_and_unchanged() {
        let l = result(
            &["id", "name", "age"],
            vec![
                vec![DbValue::Int(1), t("a"), DbValue::Int(1)],
                vec![DbValue::Int(2), t("b"), DbValue::Int(2)],
                vec![DbValue::Int(3), t("c"), DbValue::Int(3)],
            ],
        );
        let r = result(
            &["id", "age", "name"],
            vec![
                vec![DbValue::Int(3), DbValue::Int(3), t("c")],
                vec![DbValue::Int(2), DbValue::Int(20), t("b")],
                vec![DbValue::Int(4), DbValue::Int(4), t("d")],
            ],
        );
        let d = diff_results(&l, &r, &keys(&["id"])).unwrap();
        assert_eq!(d.unchanged, 1);
        assert_eq!(d.removed, [vec![DbValue::Int(1), t("a"), DbValue::Int(1)]]);
        assert_eq!(d.added, [vec![DbValue::Int(4), DbValue::Int(4), t("d")]]);
        assert_eq!(d.changed.len(), 1);
        assert_eq!(d.changed[0].key, [DbValue::Int(2)]);
        assert_eq!(
            d.changed[0].changes,
            [CellChange {
                column: "age".into(),
                left: DbValue::Int(2),
                right: DbValue::Int(20)
            }]
        );
        assert_eq!(d.compared_columns, ["name", "age"]);
        assert!(!d.is_empty());
    }

    #[test]
    fn composite_keys_and_type_tagged_identity() {
        let l = result(
            &["a", "b", "v"],
            vec![vec![DbValue::Int(1), t("x"), t("1")]],
        );
        let r = result(
            &["a", "b", "v"],
            vec![
                vec![t("1"), t("x"), t("1")],
                vec![DbValue::Int(1), t("x"), t("2")],
            ],
        );
        let d = diff_results(&l, &r, &keys(&["a", "b"])).unwrap();
        assert_eq!(d.added.len(), 1); // '1' (text) is not 1 (int)
        assert_eq!(d.changed.len(), 1);
        assert_eq!(d.changed[0].key, [DbValue::Int(1), t("x")]);
    }

    #[test]
    fn column_differences_duplicates_and_truncation() {
        let mut l = result(
            &["id", "only_l"],
            vec![vec![DbValue::Int(1), t("x")], vec![DbValue::Int(1), t("y")]],
        );
        l.truncated = true;
        let r = result(&["id", "only_r"], vec![vec![DbValue::Int(1), t("z")]]);
        let d = diff_results(&l, &r, &keys(&["id"])).unwrap();
        assert_eq!(d.only_left_columns, ["only_l"]);
        assert_eq!(d.only_right_columns, ["only_r"]);
        assert_eq!(d.duplicate_keys, 1);
        assert!(d.incomplete);
        assert_eq!(d.unchanged, 1);
    }

    #[test]
    fn identical_results_are_empty_and_bad_keys_error_without_values() {
        let l = result(&["id"], vec![vec![t("secret-value")]]);
        let d = diff_results(&l, &l.clone(), &keys(&["id"])).unwrap();
        assert!(d.is_empty());
        let err = diff_results(&l, &l, &keys(&["nope"]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("nope") && !err.contains("secret-value"));
        assert!(diff_results(&l, &l, &[]).is_err());
    }
}
