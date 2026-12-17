//! `rigel.evidence.publish(key, value)` (ADR 0045): a test script hands a JSON value to the
//! step's evidence record, so a report template can show computed findings without the
//! script writing files.
//!
//! The scripts check keys and size as they publish; [`merge`] checks again on the engine side,
//! so a script that bypasses its prelude cannot store more.

use std::collections::BTreeMap;

use serde_json::Value;

/// Most bytes of JSON one request (step) may publish, all keys together.
pub const PUBLISH_CAP: usize = 256 * 1024;
/// Longest key.
pub const KEY_MAX: usize = 64;

/// A key is 1 to 64 characters of `A-Z a-z 0-9 _ . -`, not starting with `.` or `-`.
pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= KEY_MAX
        && !key.starts_with(['.', '-'])
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// JSON size of the published values (keys included).
pub fn size(values: &BTreeMap<String, Value>) -> usize {
    values
        .iter()
        .map(|(k, v)| k.len() + serde_json::to_string(v).map_or(0, |s| s.len()))
        .sum()
}

/// Add `new` to `into` (a later value for a key replaces the earlier one). Invalid keys are
/// dropped and reported; past [`PUBLISH_CAP`] in total nothing more is added and the error
/// says so.
pub fn merge(
    into: &mut BTreeMap<String, Value>,
    new: BTreeMap<String, Value>,
) -> Result<(), String> {
    let mut err = None;
    for (k, v) in new {
        if !valid_key(&k) {
            err.get_or_insert_with(|| {
                format!(
                    "rigel.evidence.publish: invalid key {k:?} (1-{KEY_MAX} characters of \
                     A-Z a-z 0-9 _ . -)"
                )
            });
            continue;
        }
        let old = into.insert(k.clone(), v);
        if size(into) > PUBLISH_CAP {
            match old {
                Some(o) => into.insert(k, o),
                None => into.remove(&k),
            };
            err.get_or_insert_with(|| {
                format!(
                    "rigel.evidence.publish: more than {} KiB published for this step",
                    PUBLISH_CAP / 1024
                )
            });
        }
    }
    err.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys() {
        for k in ["a", "rule.outcome", "count_2", "x-y"] {
            assert!(valid_key(k), "{k}");
        }
        for k in ["", ".a", "-a", "a b", "a/b", "ä", &"k".repeat(65)] {
            assert!(!valid_key(k), "{k}");
        }
    }

    #[test]
    fn merge_caps_and_replaces() {
        let mut m = BTreeMap::new();
        merge(&mut m, BTreeMap::from([("a".into(), json!(1))])).unwrap();
        merge(&mut m, BTreeMap::from([("a".into(), json!(2))])).unwrap();
        assert_eq!(m["a"], json!(2));
        let big = json!("x".repeat(PUBLISH_CAP));
        let e = merge(&mut m, BTreeMap::from([("b".into(), big)])).unwrap_err();
        assert!(e.contains("256 KiB"), "{e}");
        assert!(!m.contains_key("b"));
        let e = merge(&mut m, BTreeMap::from([("bad key".into(), json!(1))])).unwrap_err();
        assert!(e.contains("invalid key"), "{e}");
    }
}
