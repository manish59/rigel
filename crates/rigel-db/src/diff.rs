//! Result-set diff: compare two query results row by row, keyed by chosen columns.
//!
//! Rows pair up by the values of the key columns; paired rows are compared on the columns
//! both results share. Errors name columns, never values.

use indexmap::IndexMap;
use indexmap::map::Entry;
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
    /// True when nothing differs (columns included) and every row could be compared: rows
    /// with a repeated key are not compared, so their presence is not "no difference".
    pub fn is_empty(&self) -> bool {
        self.duplicate_keys == 0
            && self.added.is_empty()
            && self.removed.is_empty()
            && self.changed.is_empty()
            && self.only_left_columns.is_empty()
            && self.only_right_columns.is_empty()
    }
}

fn index_of(r: &QueryResult, name: &str) -> Option<usize> {
    r.columns.iter().position(|c| c.name == name)
}

/// Every column as (name, which of that name it is, position), so repeated names (two joined
/// `id` columns) stay apart.
fn occurrences(r: &QueryResult) -> IndexMap<(&str, usize), usize> {
    let mut seen: IndexMap<&str, usize> = IndexMap::new();
    r.columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let n = seen.entry(c.name.as_str()).or_default();
            *n += 1;
            ((c.name.as_str(), *n), i)
        })
        .collect()
}

/// Equality of two cells, where NaN equals NaN.
fn same(l: &DbValue, r: &DbValue) -> bool {
    match (l, r) {
        (DbValue::Float(a), DbValue::Float(b)) => a == b || (a.is_nan() && b.is_nan()),
        (DbValue::Array(a), DbValue::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        _ => l == r,
    }
}

/// Append a type-tagged identity of one cell (`1` and `'1'` differ, `-0.0` and `0.0` do not).
fn push_id(s: &mut String, v: Option<&DbValue>) {
    match v {
        Some(DbValue::Float(f)) if *f == 0.0 => s.push_str("Float(0.0)"),
        Some(v) => s.push_str(&format!("{v:?}")),
        None => s.push_str("<missing>"),
    }
    s.push('\u{1f}');
}

/// Rows by identity; the first row of a repeated key wins.
///
/// A key containing NULL identifies nothing (NULL is not equal to NULL), so such rows are never
/// duplicates of each other: they pair only with a row that also agrees on every compared column.
fn keyed<'a>(
    r: &'a QueryResult,
    idx: &[usize],
    compared: &[usize],
    dups: &mut usize,
) -> IndexMap<String, &'a Vec<DbValue>> {
    let mut m = IndexMap::with_capacity(r.rows.len());
    let mut null_rows: IndexMap<String, usize> = IndexMap::new();
    for row in &r.rows {
        let mut id = String::new();
        for &i in idx {
            push_id(&mut id, row.get(i));
        }
        if idx.iter().any(|&i| row.get(i) == Some(&DbValue::Null)) {
            for &i in compared {
                push_id(&mut id, row.get(i));
            }
            let n = null_rows.entry(id.clone()).or_default();
            *n += 1;
            // `\u{1e}` keeps these apart from every ordinary identity.
            id.push_str(&format!("\u{1e}{n}"));
        }
        match m.entry(id) {
            Entry::Vacant(e) => {
                e.insert(row);
            }
            Entry::Occupied(_) => *dups += 1,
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
    let lcols = occurrences(left);
    let rcols = occurrences(right);
    let compared: Vec<(String, usize, usize)> = lcols
        .iter()
        .filter(|((name, _), _)| !keys.iter().any(|k| k == name))
        .filter_map(|(id, &li)| rcols.get(id).map(|&ri| (id.0.to_owned(), li, ri)))
        .collect();
    let only = |a: &IndexMap<(&str, usize), usize>, b: &IndexMap<(&str, usize), usize>| {
        a.keys()
            .filter(|id| !b.contains_key(*id))
            .map(|id| id.0.to_owned())
            .collect()
    };
    let mut diff = ResultDiff {
        key_columns: keys.to_vec(),
        compared_columns: compared.iter().map(|(n, _, _)| n.clone()).collect(),
        only_left_columns: only(&lcols, &rcols),
        only_right_columns: only(&rcols, &lcols),
        incomplete: left.truncated || right.truncated,
        ..ResultDiff::default()
    };
    let lc: Vec<usize> = compared.iter().map(|c| c.1).collect();
    let rc: Vec<usize> = compared.iter().map(|c| c.2).collect();
    let lmap = keyed(left, &lk, &lc, &mut diff.duplicate_keys);
    let rmap = keyed(right, &rk, &rc, &mut diff.duplicate_keys);
    for (id, lrow) in &lmap {
        let Some(rrow) = rmap.get(id) else {
            diff.removed.push((*lrow).clone());
            continue;
        };
        let changes: Vec<CellChange> = compared
            .iter()
            .filter_map(|(name, li, ri)| {
                let (l, r) = (lrow.get(*li)?, rrow.get(*ri)?);
                (!same(l, r)).then(|| CellChange {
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
    fn the_first_of_a_repeated_key_is_compared_and_the_diff_is_not_empty() {
        let l = result(
            &["id", "v"],
            vec![vec![DbValue::Int(1), t("a")], vec![DbValue::Int(1), t("b")]],
        );
        let r = result(&["id", "v"], vec![vec![DbValue::Int(1), t("a")]]);
        let d = diff_results(&l, &r, &keys(&["id"])).unwrap();
        assert_eq!((d.unchanged, d.changed.len(), d.duplicate_keys), (1, 0, 1));
        assert!(!d.is_empty());
    }

    #[test]
    fn repeated_column_names_are_paired_in_order() {
        let l = result(
            &["id", "v", "v"],
            vec![vec![DbValue::Int(1), t("a"), t("b")]],
        );
        let d = diff_results(&l, &l.clone(), &keys(&["id"])).unwrap();
        assert_eq!((d.unchanged, d.changed.len()), (1, 0));
        let r = result(&["id", "v"], vec![vec![DbValue::Int(1), t("a")]]);
        let d = diff_results(&l, &r, &keys(&["id"])).unwrap();
        assert_eq!(d.only_left_columns, ["v"]);
        assert_eq!((d.unchanged, d.changed.len()), (1, 0));
    }

    #[test]
    fn nan_and_negative_zero_equal_themselves() {
        let l = result(
            &["id", "v"],
            vec![
                vec![DbValue::Float(0.0), DbValue::Float(f64::NAN)],
                vec![DbValue::Float(f64::NAN), DbValue::Float(1.0)],
            ],
        );
        let mut r = l.clone();
        r.rows[0][0] = DbValue::Float(-0.0);
        let d = diff_results(&l, &r, &keys(&["id"])).unwrap();
        assert_eq!(d.unchanged, 2);
        assert!(d.is_empty(), "{d:?}");
    }

    #[test]
    fn null_keys_never_collapse_into_one_row() {
        let l = result(
            &["id", "v"],
            vec![
                vec![DbValue::Null, t("a")],
                vec![DbValue::Null, t("b")],
                vec![DbValue::Null, t("b")],
            ],
        );
        let d = diff_results(&l, &l.clone(), &keys(&["id"])).unwrap();
        assert_eq!((d.unchanged, d.duplicate_keys), (3, 0));
        assert!(d.is_empty());
        let r = result(
            &["id", "v"],
            vec![vec![DbValue::Null, t("b")], vec![DbValue::Null, t("c")]],
        );
        let d = diff_results(&l, &r, &keys(&["id"])).unwrap();
        assert_eq!(
            (
                d.unchanged,
                d.removed.len(),
                d.added.len(),
                d.duplicate_keys
            ),
            (1, 2, 1, 0)
        );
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
