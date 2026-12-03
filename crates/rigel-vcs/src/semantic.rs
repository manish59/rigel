//! Field-by-field three-way merge of Rigel TOML files.
//!
//! Tables merge key by key; arrays of tables that carry a unique `key` or
//! `name` (headers, params, variables, examples) merge element by element.
//! A conflict exists only where both sides changed the same field to
//! different values.

use toml::{Table, Value};

/// One step of a path into a TOML document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Seg {
    /// A table key.
    Key(String),
    /// An array element identified by its `key`/`name` value.
    Item(String),
}

/// A field both sides changed differently.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FieldConflict {
    pub path: Vec<Seg>,
    pub base: Option<Value>,
    pub ours: Option<Value>,
    pub theirs: Option<Value>,
}

/// Render a path as `headers[Authorization].value`.
pub(crate) fn render_path(path: &[Seg]) -> String {
    let mut out = String::new();
    for seg in path {
        match seg {
            Seg::Key(k) => {
                if !out.is_empty() {
                    out.push('.');
                }
                for c in k.chars() {
                    if matches!(c, '.' | '[' | ']' | '\\') {
                        out.push('\\');
                    }
                    out.push(c);
                }
            }
            Seg::Item(id) => {
                out.push('[');
                for c in id.chars() {
                    if matches!(c, ']' | '\\') {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push(']');
            }
        }
    }
    out
}

/// Parse the output of [`render_path`].
pub(crate) fn parse_path(s: &str) -> Option<Vec<Seg>> {
    let mut segs = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars();
    let mut have_key = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                cur.push(chars.next()?);
                have_key = true;
            }
            '.' => {
                if have_key {
                    segs.push(Seg::Key(std::mem::take(&mut cur)));
                    have_key = false;
                }
            }
            '[' => {
                if have_key {
                    segs.push(Seg::Key(std::mem::take(&mut cur)));
                    have_key = false;
                }
                let mut id = String::new();
                loop {
                    match chars.next()? {
                        '\\' => id.push(chars.next()?),
                        ']' => break,
                        c => id.push(c),
                    }
                }
                segs.push(Seg::Item(id));
            }
            c => {
                cur.push(c);
                have_key = true;
            }
        }
    }
    if have_key {
        segs.push(Seg::Key(cur));
    }
    (!segs.is_empty()).then_some(segs)
}

fn id_of<'a>(v: &'a Value, field: &str) -> Option<&'a str> {
    v.as_table()?.get(field)?.as_str()
}

/// The identity field shared by all elements of the three arrays, if any.
fn identity_field(arrays: &[Option<&Vec<Value>>]) -> Option<&'static str> {
    'field: for field in ["key", "name"] {
        let mut any = false;
        for arr in arrays.iter().flatten() {
            let mut seen = std::collections::HashSet::new();
            for el in arr.iter() {
                match id_of(el, field) {
                    Some(id) if seen.insert(id) => any = true,
                    _ => continue 'field,
                }
            }
        }
        if any {
            return Some(field);
        }
    }
    None
}

fn find_item<'a>(arr: &'a [Value], id: &str) -> Option<(usize, &'a Value)> {
    arr.iter()
        .enumerate()
        .find(|(_, el)| ["key", "name"].iter().any(|f| id_of(el, f) == Some(id)))
}

/// Value at `path`, if present.
pub(crate) fn get_path<'a>(root: &'a Value, path: &[Seg]) -> Option<&'a Value> {
    let mut node = root;
    for seg in path {
        node = match seg {
            Seg::Key(k) => node.as_table()?.get(k)?,
            Seg::Item(id) => find_item(node.as_array()?, id)?.1,
        };
    }
    Some(node)
}

/// Set (`Some`) or remove (`None`) the value at `path`, creating parents.
pub(crate) fn set_path(node: &mut Value, path: &[Seg], val: Option<Value>) -> bool {
    let Some((seg, rest)) = path.split_first() else {
        return false;
    };
    match seg {
        Seg::Key(k) => {
            let Some(t) = node.as_table_mut() else {
                return false;
            };
            if rest.is_empty() {
                match val {
                    Some(v) => {
                        t.insert(k.clone(), v);
                    }
                    None => {
                        t.remove(k);
                    }
                }
                return true;
            }
            if !t.contains_key(k) {
                if val.is_none() {
                    return true;
                }
                let child = if matches!(rest.first(), Some(Seg::Item(_))) {
                    Value::Array(Vec::new())
                } else {
                    Value::Table(Table::new())
                };
                t.insert(k.clone(), child);
            }
            t.get_mut(k).is_some_and(|c| set_path(c, rest, val))
        }
        Seg::Item(id) => {
            let Some(arr) = node.as_array_mut() else {
                return false;
            };
            let field = if arr.iter().any(|e| id_of(e, "key").is_some()) {
                "key"
            } else if arr.iter().any(|e| id_of(e, "name").is_some()) {
                "name"
            } else {
                "key"
            };
            let idx = find_item(arr, id).map(|(i, _)| i);
            if rest.is_empty() {
                match (idx, val) {
                    (Some(i), Some(v)) => arr[i] = v,
                    (Some(i), None) => {
                        arr.remove(i);
                    }
                    (None, Some(v)) => arr.push(v),
                    (None, None) => {}
                }
                return true;
            }
            let i = match idx {
                Some(i) => i,
                None if val.is_none() => return true,
                None => {
                    let mut t = Table::new();
                    t.insert(field.to_owned(), Value::String(id.clone()));
                    arr.push(Value::Table(t));
                    arr.len() - 1
                }
            };
            set_path(&mut arr[i], rest, val)
        }
    }
}

fn merge_value(
    path: &mut Vec<Seg>,
    b: Option<&Value>,
    o: Option<&Value>,
    t: Option<&Value>,
    out: &mut Vec<FieldConflict>,
) -> Option<Value> {
    if o == t {
        return o.cloned();
    }
    if o == b {
        return t.cloned();
    }
    if t == b {
        return o.cloned();
    }
    match (o, t) {
        (Some(Value::Table(ot)), Some(Value::Table(tt))) => {
            let empty = Table::new();
            let bt = b.and_then(Value::as_table).unwrap_or(&empty);
            let mut merged = Table::new();
            let keys = ot
                .keys()
                .chain(tt.keys().filter(|k| !ot.contains_key(*k)))
                .cloned();
            for k in keys {
                path.push(Seg::Key(k.clone()));
                let r = merge_value(path, bt.get(&k), ot.get(&k), tt.get(&k), out);
                path.pop();
                if let Some(v) = r {
                    merged.insert(k, v);
                }
            }
            Some(Value::Table(merged))
        }
        (Some(Value::Array(oa)), Some(Value::Array(ta))) => {
            let ba = b.and_then(Value::as_array);
            let Some(field) = identity_field(&[ba, Some(oa), Some(ta)]) else {
                out.push(conflict(path, b, o, t));
                return o.cloned();
            };
            let none: Vec<Value> = Vec::new();
            let ba = ba.unwrap_or(&none);
            let ids = |a: &[Value]| -> Vec<String> {
                a.iter()
                    .filter_map(|e| id_of(e, field).map(str::to_owned))
                    .collect()
            };
            let (oi, ti) = (ids(oa), ids(ta));
            let mut merged = Vec::new();
            for id in oi.iter().chain(ti.iter().filter(|i| !oi.contains(i))) {
                let pick = |a: &[Value]| a.iter().find(|e| id_of(e, field) == Some(id)).cloned();
                let (be, oe, te) = (pick(ba), pick(oa), pick(ta));
                path.push(Seg::Item(id.clone()));
                let r = merge_value(path, be.as_ref(), oe.as_ref(), te.as_ref(), out);
                path.pop();
                if let Some(v) = r {
                    merged.push(v);
                }
            }
            Some(Value::Array(merged))
        }
        _ => {
            out.push(conflict(path, b, o, t));
            o.cloned()
        }
    }
}

fn conflict(
    path: &[Seg],
    b: Option<&Value>,
    o: Option<&Value>,
    t: Option<&Value>,
) -> FieldConflict {
    FieldConflict {
        path: path.to_vec(),
        base: b.cloned(),
        ours: o.cloned(),
        theirs: t.cloned(),
    }
}

/// Three-way merge; conflicting fields keep "ours" in the result.
pub(crate) fn merge3(base: &Value, ours: &Value, theirs: &Value) -> (Value, Vec<FieldConflict>) {
    let mut out = Vec::new();
    let merged = merge_value(
        &mut Vec::new(),
        Some(base),
        Some(ours),
        Some(theirs),
        &mut out,
    );
    (merged.unwrap_or_else(|| Value::Table(Table::new())), out)
}

/// Whether `file` is a Rigel TOML file merged field by field.
pub(crate) fn is_semantic_file(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    name.ends_with(".req.toml")
        || name == "folder.toml"
        || name == "rigel.toml"
        || (name.ends_with(".toml") && file.split('/').rev().nth(1) == Some("environments"))
}

fn typed<T>(v: &Value) -> Option<String>
where
    T: serde::Serialize + serde::de::DeserializeOwned,
{
    let t: T = v.clone().try_into().ok()?;
    let s = toml::to_string_pretty(&t).ok()?;
    let back: Value = toml::from_str(&s).ok()?;
    (back == *v).then_some(s)
}

/// Serialize in Rigel's canonical layout when lossless, else generically.
pub(crate) fn render(file: &str, v: &Value) -> Result<String, String> {
    let name = file.rsplit('/').next().unwrap_or(file);
    let canonical = if name.ends_with(".req.toml") {
        typed::<rigel_model::Request>(v)
    } else if name == "folder.toml" {
        typed::<rigel_model::FolderMeta>(v)
    } else if name == "rigel.toml" {
        typed::<rigel_model::CollectionMeta>(v)
    } else {
        typed::<rigel_model::Environment>(v)
    };
    match canonical {
        Some(s) => Ok(s),
        None => toml::to_string_pretty(v).map_err(|e| e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Value {
        toml::from_str(s).unwrap()
    }

    #[test]
    fn disjoint_field_changes_merge() {
        let base = p("method='GET'\nurl='/a'\n");
        let ours = p("method='GET'\nurl='/b'\n");
        let theirs = p("method='POST'\nurl='/a'\n");
        let (m, c) = merge3(&base, &ours, &theirs);
        assert!(c.is_empty());
        assert_eq!(m, p("method='POST'\nurl='/b'\n"));
    }

    #[test]
    fn same_field_different_values_conflict() {
        let base = p("url='/a'\n");
        let (m, c) = merge3(&base, &p("url='/b'\n"), &p("url='/c'\n"));
        assert_eq!(c.len(), 1);
        assert_eq!(render_path(&c[0].path), "url");
        assert_eq!(m, p("url='/b'\n"));
        // The same change on both sides is not a conflict.
        assert!(
            merge3(&base, &p("url='/b'\n"), &p("url='/b'\n"))
                .1
                .is_empty()
        );
    }

    #[test]
    fn headers_merge_by_key() {
        let base = p("[[headers]]\nkey='A'\nvalue='1'\n[[headers]]\nkey='B'\nvalue='1'\n");
        let ours = p(
            "[[headers]]\nkey='A'\nvalue='2'\n[[headers]]\nkey='B'\nvalue='1'\n[[headers]]\nkey='C'\nvalue='x'\n",
        );
        let theirs = p("[[headers]]\nkey='A'\nvalue='1'\n[[headers]]\nkey='D'\nvalue='y'\n");
        let (m, c) = merge3(&base, &ours, &theirs);
        assert!(c.is_empty(), "{c:?}");
        let keys: Vec<_> = m["headers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["key"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(keys, ["A", "C", "D"]); // B removed by theirs, A updated by ours
        assert_eq!(m["headers"][0]["value"].as_str(), Some("2"));
    }

    #[test]
    fn header_value_conflict_names_the_header() {
        let base = p("[[headers]]\nkey='A'\nvalue='1'\n");
        let ours = p("[[headers]]\nkey='A'\nvalue='2'\n");
        let theirs = p("[[headers]]\nkey='A'\nvalue='3'\n");
        let (_, c) = merge3(&base, &ours, &theirs);
        assert_eq!(c.len(), 1);
        assert_eq!(render_path(&c[0].path), "headers[A].value");
        assert_eq!(parse_path("headers[A].value").unwrap(), c[0].path);
    }

    #[test]
    fn delete_versus_edit_conflicts() {
        let base = p("docs='x'\nurl='/a'\n");
        let (_, c) = merge3(&base, &p("url='/a'\n"), &p("docs='y'\nurl='/a'\n"));
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].ours, None);
    }

    #[test]
    fn set_and_get_path_round_trip() {
        let mut v = p("[[headers]]\nkey='A'\nvalue='1'\n");
        let path = parse_path("headers[A].value").unwrap();
        assert!(set_path(&mut v, &path, Some(Value::String("9".into()))));
        assert_eq!(get_path(&v, &path).and_then(Value::as_str), Some("9"));
        let item = parse_path("headers[A]").unwrap();
        assert!(set_path(&mut v, &item, None));
        assert!(get_path(&v, &path).is_none());
    }

    #[test]
    fn path_escaping() {
        let segs = vec![
            Seg::Key("a.b".into()),
            Seg::Key("c".into()),
            Seg::Item("x]y".into()),
        ];
        assert_eq!(parse_path(&render_path(&segs)).unwrap(), segs);
    }

    #[test]
    fn semantic_file_detection() {
        assert!(is_semantic_file("api/users/get.req.toml"));
        assert!(is_semantic_file("api/rigel.toml"));
        assert!(is_semantic_file("api/environments/dev.toml"));
        assert!(!is_semantic_file("Cargo.toml"));
    }
}
