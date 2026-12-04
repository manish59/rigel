//! View-model of the JSON tree: flattening a `serde_json::Value` into rows
//! for a virtualized list, expansion state, JSONPath strings. Pure and unit
//! tested; `tree.rs` renders it.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::Value;

/// Children shown per container before a "... n more" row.
pub const MAX_CHILDREN: usize = 1000;
/// Containers opened by "Expand all" (keeps the row count bounded).
pub const MAX_EXPAND_ALL: usize = 20_000;

/// One step of a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seg {
    /// Object member.
    Key(String),
    /// Array element.
    Idx(usize),
}

fn is_ident(k: &str) -> bool {
    !k.is_empty()
        && k.chars().enumerate().all(|(i, c)| {
            c == '_' || c == '$' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())
        })
}

/// JSONPath of `segs` (`$.a[0]['b c']`).
pub fn path_string(segs: &[Seg]) -> String {
    let mut out = String::from("$");
    for s in segs {
        match s {
            Seg::Idx(i) => {
                out.push('[');
                out.push_str(&i.to_string());
                out.push(']');
            }
            Seg::Key(k) if is_ident(k) => {
                out.push('.');
                out.push_str(k);
            }
            Seg::Key(k) => {
                out.push_str("['");
                for c in k.chars() {
                    if c == '\'' || c == '\\' {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push_str("']");
            }
        }
    }
    out
}

/// What a row shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Object with this many members.
    Object(usize),
    /// Array with this many items.
    Array(usize),
    /// String.
    Str,
    /// Number.
    Num,
    /// `true` / `false`.
    Bool,
    /// `null`.
    Null,
    /// "... n more" placeholder.
    More(usize),
}

/// One visible line of the tree.
#[derive(Debug, Clone)]
pub struct Row {
    /// Nesting depth (0 = root).
    pub depth: usize,
    /// Path from the root.
    pub segs: Vec<Seg>,
    /// Member name, `[i]`, or `root`.
    pub label: String,
    /// Value category.
    pub kind: Kind,
    /// Short preview of a scalar (empty for containers).
    pub preview: String,
    /// Whether the container is open.
    pub open: bool,
}

impl Row {
    /// Containers can be expanded.
    pub fn expandable(&self) -> bool {
        matches!(self.kind, Kind::Object(n) | Kind::Array(n) if n > 0)
    }
}

/// Expansion state plus the flattened rows.
pub struct TreeModel {
    /// Shared with the tree view's parsed document: no deep copy of a large response.
    root: Arc<Value>,
    open: HashSet<String>,
    rows: Vec<Row>,
}

fn kind_of(v: &Value) -> Kind {
    match v {
        Value::Object(m) => Kind::Object(m.len()),
        Value::Array(a) => Kind::Array(a.len()),
        Value::String(_) => Kind::Str,
        Value::Number(_) => Kind::Num,
        Value::Bool(_) => Kind::Bool,
        Value::Null => Kind::Null,
    }
}

fn preview_of(v: &Value) -> String {
    match v {
        Value::String(s) => {
            let cut: String = s.chars().take(240).collect();
            let more = if cut.len() < s.len() { "..." } else { "" };
            format!("\"{}{}\"", cut.replace('\n', "\\n"), more)
        }
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_owned(),
        _ => String::new(),
    }
}

impl TreeModel {
    /// A model over `root`, with only the root open.
    pub fn new(root: impl Into<Arc<Value>>) -> Self {
        let mut m = Self {
            root: root.into(),
            open: HashSet::new(),
            rows: Vec::new(),
        };
        m.open.insert(path_string(&[]));
        m.rebuild();
        m
    }

    /// Visible rows.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The value at `segs`.
    pub fn resolve(&self, segs: &[Seg]) -> Option<&Value> {
        let mut v: &Value = &self.root;
        for s in segs {
            v = match (s, v) {
                (Seg::Key(k), Value::Object(m)) => m.get(k)?,
                (Seg::Idx(i), Value::Array(a)) => a.get(*i)?,
                _ => return None,
            };
        }
        Some(v)
    }

    /// Text copied by "Copy value": strings unquoted, containers as pretty JSON.
    pub fn value_text(&self, segs: &[Seg]) -> Option<String> {
        Some(match self.resolve(segs)? {
            Value::String(s) => s.clone(),
            v => serde_json::to_string_pretty(v).ok()?,
        })
    }

    /// Open or close the container at `segs`.
    pub fn toggle(&mut self, segs: &[Seg]) {
        let k = path_string(segs);
        if !self.open.remove(&k) {
            self.open.insert(k);
        }
        self.rebuild();
    }

    /// Close everything except the root.
    pub fn collapse_all(&mut self) {
        self.open.clear();
        self.open.insert(path_string(&[]));
        self.rebuild();
    }

    /// Open every container (up to [`MAX_EXPAND_ALL`]); returns whether it stopped early.
    pub fn expand_all(&mut self) -> bool {
        fn walk(v: &Value, path: &mut Vec<Seg>, out: &mut HashSet<String>, budget: &mut usize) {
            let kids: Vec<(Seg, &Value)> = match v {
                Value::Object(m) => m.iter().map(|(k, v)| (Seg::Key(k.clone()), v)).collect(),
                Value::Array(a) => a
                    .iter()
                    .take(MAX_CHILDREN)
                    .enumerate()
                    .map(|(i, v)| (Seg::Idx(i), v))
                    .collect(),
                _ => return,
            };
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            out.insert(path_string(path));
            for (s, c) in kids {
                path.push(s);
                walk(c, path, out, budget);
                path.pop();
            }
        }
        let mut open = HashSet::new();
        let mut budget = MAX_EXPAND_ALL;
        walk(&self.root, &mut Vec::new(), &mut open, &mut budget);
        self.open = open;
        self.rebuild();
        budget == 0
    }

    fn rebuild(&mut self) {
        let mut rows = Vec::new();
        let mut path = Vec::new();
        self.walk("root".into(), &self.root, &mut path, &mut rows);
        self.rows = rows;
    }

    fn walk(&self, label: String, v: &Value, path: &mut Vec<Seg>, rows: &mut Vec<Row>) {
        let kind = kind_of(v);
        let open = self.open.contains(&path_string(path)) && !matches!(kind_of(v), Kind::Str);
        rows.push(Row {
            depth: path.len(),
            segs: path.clone(),
            label,
            kind,
            preview: preview_of(v),
            open: open && matches!(kind, Kind::Object(n) | Kind::Array(n) if n > 0),
        });
        if !open {
            return;
        }
        match v {
            Value::Object(m) => {
                for (i, (k, c)) in m.iter().enumerate() {
                    if i >= MAX_CHILDREN {
                        self.more(path, m.len() - MAX_CHILDREN, rows);
                        break;
                    }
                    path.push(Seg::Key(k.clone()));
                    self.walk(k.clone(), c, path, rows);
                    path.pop();
                }
            }
            Value::Array(a) => {
                for (i, c) in a.iter().enumerate() {
                    if i >= MAX_CHILDREN {
                        self.more(path, a.len() - MAX_CHILDREN, rows);
                        break;
                    }
                    path.push(Seg::Idx(i));
                    self.walk(format!("[{i}]"), c, path, rows);
                    path.pop();
                }
            }
            _ => {}
        }
    }

    fn more(&self, path: &[Seg], n: usize, rows: &mut Vec<Row>) {
        rows.push(Row {
            depth: path.len() + 1,
            segs: path.to_vec(),
            label: format!("... {n} more (use the filter above)"),
            kind: Kind::More(n),
            preview: String::new(),
            open: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model() -> TreeModel {
        TreeModel::new(json!({"a": {"b": [1, "x", null]}, "c d": true, "e": []}))
    }

    #[test]
    fn root_open_children_collapsed() {
        let m = model();
        let labels: Vec<_> = m.rows().iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["root", "a", "c d", "e"]);
        assert!(m.rows()[0].open && m.rows()[0].expandable());
        assert!(!m.rows()[3].expandable(), "empty array has nothing to open");
    }

    #[test]
    fn toggle_and_expand_all() {
        let mut m = model();
        m.toggle(&[Seg::Key("a".into())]);
        assert_eq!(m.rows().len(), 5);
        m.toggle(&[Seg::Key("a".into()), Seg::Key("b".into())]);
        assert_eq!(m.rows().len(), 8);
        m.collapse_all();
        assert_eq!(m.rows().len(), 4);
        assert!(!m.expand_all());
        assert_eq!(m.rows().len(), 8);
    }

    #[test]
    fn paths_quote_odd_keys() {
        let segs = [
            Seg::Key("a".into()),
            Seg::Idx(0),
            Seg::Key("b c".into()),
            Seg::Key("it's".into()),
        ];
        assert_eq!(path_string(&segs), "$.a[0]['b c']['it\\'s']");
        assert_eq!(path_string(&[]), "$");
    }

    #[test]
    fn copy_value_texts() {
        let m = model();
        let b = [Seg::Key("a".into()), Seg::Key("b".into())];
        assert_eq!(
            m.value_text(&[b[0].clone(), b[1].clone(), Seg::Idx(1)])
                .unwrap(),
            "x"
        );
        assert!(m.value_text(&b).unwrap().contains("null"));
        assert!(m.value_text(&[Seg::Key("zz".into())]).is_none());
    }

    #[test]
    fn long_arrays_are_capped() {
        let m = TreeModel::new(Value::Array((0..3000).map(Value::from).collect()));
        assert_eq!(m.rows().len(), 1 + MAX_CHILDREN + 1);
        assert!(matches!(m.rows().last().unwrap().kind, Kind::More(2000)));
    }

    #[test]
    fn scalar_root() {
        let m = TreeModel::new(json!("hi"));
        assert_eq!(m.rows().len(), 1);
        assert_eq!(m.rows()[0].preview, "\"hi\"");
    }
}
