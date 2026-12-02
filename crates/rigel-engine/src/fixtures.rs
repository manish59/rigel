//! Test fixtures: `fixtures/*.json|csv` files in a collection, served to
//! scripts by `pm.fixtures.get(name)`, plus per-run data supplied by the
//! embedder.
//!
//! Layout (relative to the collection root):
//!
//! ```text
//! fixtures/
//!   users.json          pm.fixtures.get("users")      -> parsed JSON
//!   plans.csv           pm.fixtures.get("plans")      -> [{header: value, ...}, ...]
//!   billing/cards.json  pm.fixtures.get("billing/cards")
//! ```

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

/// Largest fixture file read.
const MAX_FIXTURE_BYTES: u64 = 16 * 1024 * 1024;

/// Fixture directory name inside a collection.
pub const FIXTURES_DIR: &str = "fixtures";

/// A collection's fixtures plus per-run data. Parsed files are cached.
#[derive(Debug, Default)]
pub struct Fixtures {
    dir: Option<PathBuf>,
    extra: BTreeMap<String, Value>,
    cache: Mutex<HashMap<String, Value>>,
}

impl Fixtures {
    /// Fixtures under `<base_dir>/fixtures`, with `extra` (per-run setup
    /// data) taking precedence over files of the same name.
    pub fn new(base_dir: &Path, extra: BTreeMap<String, Value>) -> Self {
        let dir = base_dir.join(FIXTURES_DIR);
        Self {
            dir: dir.is_dir().then_some(dir),
            extra,
            cache: Mutex::default(),
        }
    }

    /// Whether there is anything to serve.
    pub fn is_empty(&self) -> bool {
        self.dir.is_none() && self.extra.is_empty()
    }

    /// The fixture `name` (no extension): per-run data first, then
    /// `<name>.json`, then `<name>.csv`.
    pub fn get(&self, name: &str) -> Result<Value, String> {
        if let Some(v) = self.extra.get(name) {
            return Ok(v.clone());
        }
        if let Some(v) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
        {
            return Ok(v.clone());
        }
        valid_name(name)?;
        let dir = self
            .dir
            .as_ref()
            .ok_or_else(|| format!("fixture {name:?} not found (no fixtures/ directory)"))?;
        for ext in ["json", "csv"] {
            let path = dir.join(format!("{name}.{ext}"));
            if !path.is_file() {
                continue;
            }
            let len = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
            if len > MAX_FIXTURE_BYTES {
                return Err(format!("fixture {name:?} is larger than 16 MB"));
            }
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("cannot read fixture {name:?}: {e}"))?;
            let value = if ext == "json" {
                serde_json::from_str(&text)
                    .map_err(|e| format!("fixture {name:?} is not valid JSON: {e}"))?
            } else {
                parse_csv(&text).map_err(|e| format!("fixture {name:?}: {e}"))?
            };
            self.cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(name.to_owned(), value.clone());
            return Ok(value);
        }
        Err(format!(
            "fixture {name:?} not found (looked for fixtures/{name}.json and .csv)"
        ))
    }

    /// Names of all fixtures, sorted.
    pub fn list(&self) -> Vec<String> {
        let mut out: Vec<String> = self.extra.keys().cloned().collect();
        if let Some(dir) = &self.dir {
            collect_names(dir, dir, &mut out);
        }
        out.sort();
        out.dedup();
        out
    }
}

fn valid_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && !name.starts_with('/')
        && name
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
    if ok {
        Ok(())
    } else {
        Err(format!("invalid fixture name {name:?}"))
    }
}

fn collect_names(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        // Symlinks are not followed, matching the collection loader.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            collect_names(root, &path, out);
        } else if matches!(
            path.extension().and_then(|x| x.to_str()),
            Some("json" | "csv")
        ) && let Ok(rel) = path.with_extension("").strip_prefix(root)
        {
            out.push(
                rel.components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/"),
            );
        }
    }
}

/// Parse RFC 4180 CSV with a header row into an array of string objects.
pub fn parse_csv(text: &str) -> Result<Value, String> {
    let rows = csv_rows(text.strip_prefix('\u{feff}').unwrap_or(text))?;
    let mut it = rows.into_iter();
    let Some(header) = it.next() else {
        return Ok(Value::Array(vec![]));
    };
    Ok(Value::Array(
        it.map(|row| {
            Value::Object(
                header
                    .iter()
                    .enumerate()
                    .map(|(i, h)| {
                        (
                            h.clone(),
                            Value::String(row.get(i).cloned().unwrap_or_default()),
                        )
                    })
                    .collect(),
            )
        })
        .collect(),
    ))
}

fn csv_rows(text: &str) -> Result<Vec<Vec<String>>, String> {
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        any = true;
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    field.push('"');
                    chars.next();
                }
                '"' => quoted = false,
                _ => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                // Skip blank lines.
                if !(row.len() == 1 && row[0].is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            _ => field.push(c),
        }
    }
    if quoted {
        return Err("unterminated quoted CSV field".into());
    }
    if any && (!field.is_empty() || !row.is_empty()) {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn csv_quotes_and_blank_lines() {
        let v = parse_csv("a,b\r\n1,\"x,\"\"y\"\"\"\r\n\r\n2,z").unwrap();
        assert_eq!(v, json!([{"a": "1", "b": "x,\"y\""}, {"a": "2", "b": "z"}]));
        assert!(parse_csv("a\n\"open").is_err());
        assert_eq!(parse_csv("").unwrap(), json!([]));
    }

    #[test]
    fn names_are_confined_to_the_directory() {
        for bad in ["../x", "/etc/passwd", "a/../b", "", "a//b", "a b"] {
            assert!(valid_name(bad).is_err(), "{bad}");
        }
        assert!(valid_name("billing/cards-2").is_ok());
    }

    #[test]
    fn files_extra_and_list() {
        let dir = tempfile::tempdir().unwrap();
        let fx = dir.path().join("fixtures");
        std::fs::create_dir_all(fx.join("sub")).unwrap();
        std::fs::write(fx.join("users.json"), r#"[{"id":1}]"#).unwrap();
        std::fs::write(fx.join("sub/plans.csv"), "name,price\nfree,0\n").unwrap();
        let mut extra = BTreeMap::new();
        extra.insert("seed".to_owned(), json!({"tenant": "t1"}));
        let f = Fixtures::new(dir.path(), extra);
        assert_eq!(f.get("users").unwrap(), json!([{"id": 1}]));
        assert_eq!(
            f.get("sub/plans").unwrap(),
            json!([{"name": "free", "price": "0"}])
        );
        assert_eq!(f.get("seed").unwrap(), json!({"tenant": "t1"}));
        assert!(f.get("nope").unwrap_err().contains("not found"));
        assert_eq!(f.list(), ["seed", "sub/plans", "users"]);
    }
}
