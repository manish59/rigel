//! Reading a Compose file safely: bounded YAML parsing, Docker's merge rules for override
//! files, `.env` files and `${VAR}` interpolation.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::ComposeError;

/// The largest compose, override or `.env` file read (bytes).
pub const MAX_FILE_BYTES: usize = 1 << 20;

/// The longest text one interpolated value may grow to (bytes).
pub const MAX_VALUE_BYTES: usize = 64 << 10;

/// The most text all interpolated values of one read may add up to (bytes).
pub const MAX_TOTAL_BYTES: usize = 8 << 20;

/// An interpolated value grew past [`MAX_VALUE_BYTES`], or all of them past
/// [`MAX_TOTAL_BYTES`] (a chain of variables that each repeat the last one).
#[derive(Debug)]
pub(super) struct TooMuch;

/// The variable names that had no value anywhere (they became `{{NAME}}`).
#[derive(Default)]
pub(super) struct Unresolved(RefCell<BTreeSet<String>>);

impl Unresolved {
    pub(super) fn record(&self, name: &str) {
        self.0.borrow_mut().insert(name.to_owned());
    }

    pub(super) fn names(&self) -> BTreeSet<String> {
        self.0.borrow().clone()
    }
}

/// Sequence keys of a service that an override file adds to (the others are replaced).
const APPENDED: &[&str] = &["ports", "expose", "env_file", "profiles"];

/// Overwrite a string's bytes with zeros and empty it (best effort: the compiler is told
/// not to drop the writes, but copies made earlier are not reached).
pub(super) fn wipe(s: &mut String) {
    let mut bytes = std::mem::take(s).into_bytes();
    bytes.fill(0);
    std::hint::black_box(&bytes);
}

/// Overwrite every string of a parsed document or tree (keys too) and empty it.
pub(super) fn wipe_value(v: &mut Value) {
    match std::mem::take(v) {
        Value::String(mut s) => wipe(&mut s),
        Value::Array(a) => a.into_iter().for_each(|mut x| wipe_value(&mut x)),
        Value::Object(m) => {
            for (k, mut x) in m {
                let mut k = k;
                wipe(&mut k);
                wipe_value(&mut x);
            }
        }
        _ => {}
    }
}

/// A parsed document or service whose strings are overwritten on drop (best effort).
pub(super) struct ScrubbedValue(pub Value);

impl std::ops::Deref for ScrubbedValue {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.0
    }
}

impl std::ops::DerefMut for ScrubbedValue {
    fn deref_mut(&mut self) -> &mut Value {
        &mut self.0
    }
}

impl Drop for ScrubbedValue {
    fn drop(&mut self) {
        wipe_value(&mut self.0);
    }
}

/// Text read from a file that may hold passwords; its bytes are overwritten on drop (best
/// effort, see [`wipe`]).
pub struct Scrubbed(String);

impl Scrubbed {
    /// Wrap `s`.
    pub fn new(s: String) -> Self {
        Self(s)
    }

    /// The text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::ops::Deref for Scrubbed {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl Drop for Scrubbed {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// `.env` values, overwritten on drop (best effort, see [`wipe`]).
pub(super) struct ScrubbedMap(pub BTreeMap<String, String>);

impl std::ops::Deref for ScrubbedMap {
    type Target = BTreeMap<String, String>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ScrubbedMap {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for ScrubbedMap {
    fn drop(&mut self) {
        self.0.values_mut().for_each(wipe);
    }
}

/// Parse YAML with hard limits: depth, node count, anchors and alias expansion.
pub(super) fn parse_yaml(text: &str, what: &str) -> Result<Value, ComposeError> {
    if text.len() > MAX_FILE_BYTES {
        return Err(ComposeError::TooBig(what.to_owned()));
    }
    let mut budget = serde_saphyr::Budget::default();
    budget.max_depth = 24;
    budget.max_nodes = 50_000;
    budget.max_events = 200_000;
    budget.max_aliases = 200;
    budget.max_anchors = 200;
    budget.max_merge_keys = 200;
    budget.max_documents = 1;
    // Many services may merge the same anchor (`<<: *common`).
    budget.alias_anchor_ratio_multiplier = super::MAX_SERVICES;
    budget.max_recorded_anchor_events = 50_000;
    budget.max_recorded_anchor_bytes = 2 << 20;
    budget.max_total_scalar_bytes = 4 << 20;
    let mut options = serde_saphyr::Options::default();
    options.budget = Some(budget);
    options.alias_limits.max_total_replayed_events = 50_000;
    options.alias_limits.max_replay_stack_depth = 8;
    // One anchor may be used by every service (`x-common: &c` and `<<: *c`).
    options.alias_limits.max_alias_expansions_per_anchor = super::MAX_SERVICES;
    serde_saphyr::from_str_with_options::<Value>(text, options).map_err(|e| {
        use serde_saphyr::Error as E;
        let e = e.without_snippet();
        if matches!(
            e,
            E::Budget { .. }
                | E::AliasReplayCounterOverflow { .. }
                | E::AliasReplayLimitExceeded { .. }
                | E::AliasExpansionLimitExceeded { .. }
                | E::AliasReplayStackDepthExceeded { .. }
                | E::AliasError { .. }
        ) {
            return ComposeError::Bomb(what.to_owned());
        }
        // Only the place, never the parser's text: it can quote a scalar, which may be a
        // password.
        let at = match e.location() {
            Some(l) if l.line() > 0 => format!("line {}, column {}", l.line(), l.column()),
            _ => "an unknown place".to_owned(),
        };
        ComposeError::Yaml(what.to_owned(), at)
    })
}

/// Parse a `.env` file: `KEY=value`, `export KEY=value`, quotes, comments. Later lines may
/// refer to earlier ones with `${NAME}`.
pub(super) fn parse_dotenv(
    text: &str,
    spent: &mut usize,
    unresolved: &Unresolved,
) -> Result<BTreeMap<String, String>, TooMuch> {
    parse_dotenv_with(text, &|_| None, spent, unresolved)
}

/// Like [`parse_dotenv`], with `outer` answering names the file does not define itself (an
/// `env_file` reads the project `.env`, as Docker does). A value over [`MAX_VALUE_BYTES`] or
/// a total over [`MAX_TOTAL_BYTES`] (counted in `spent`) is refused.
pub(super) fn parse_dotenv_with(
    text: &str,
    outer: &dyn Fn(&str) -> Option<String>,
    spent: &mut usize,
    unresolved: &Unresolved,
) -> Result<BTreeMap<String, String>, TooMuch> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((key, rest)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        {
            continue;
        }
        let rest = rest.trim_start();
        let lookup = |n: &str| {
            out.get(n).cloned().or_else(|| outer(n)).or_else(|| {
                unresolved.record(n);
                None
            })
        };
        let value = if let Some(r) = rest.strip_prefix('\'') {
            r.split('\'').next().unwrap_or("").to_owned()
        } else if let Some(r) = rest.strip_prefix('"') {
            expand(&unescape_double(r), &lookup, spent)?
        } else {
            let cut = rest
                .match_indices('#')
                .find(|(i, _)| *i == 0 || rest[..*i].ends_with(char::is_whitespace))
                .map_or(rest, |(i, _)| &rest[..i]);
            expand(cut.trim_end(), &lookup, spent)?
        };
        out.insert(key.to_owned(), value);
    }
    Ok(out)
}

/// Interpolate `s`, refusing a result over the budgets.
pub(super) fn expand(
    s: &str,
    vars: &dyn Fn(&str) -> Option<String>,
    spent: &mut usize,
) -> Result<String, TooMuch> {
    let over = Cell::new(false);
    let r = interpolate_capped(s, vars, 0, &over);
    *spent = spent.saturating_add(r.len());
    if over.get() || r.len() > MAX_VALUE_BYTES || *spent > MAX_TOTAL_BYTES {
        return Err(TooMuch);
    }
    Ok(r)
}

/// The text of a double-quoted `.env` value up to the closing quote, escapes resolved.
fn unescape_double(r: &str) -> String {
    let mut s = String::new();
    let mut chars = r.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                Some('n') => s.push('\n'),
                Some('t') => s.push('\t'),
                Some('r') => s.push('\r'),
                Some('$') => s.push_str("$$"),
                Some(o) => s.push(o),
                None => s.push('\\'),
            },
            c => s.push(c),
        }
    }
    s
}

/// Parse an `env_file`: the same format as `.env`.
pub(super) fn parse_env_file(
    text: &str,
    outer: &dyn Fn(&str) -> Option<String>,
    spent: &mut usize,
    unresolved: &Unresolved,
) -> Result<Vec<(String, String)>, TooMuch> {
    Ok(parse_dotenv_with(text, outer, spent, unresolved)?
        .into_iter()
        .collect())
}

/// Replace `$$`, `$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR-default}`, `${VAR:+alt}`,
/// `${VAR+alt}`, `${VAR:?err}` and `${VAR?err}`. A variable with no value (and no default)
/// becomes `{{VAR}}`: a Rigel variable the person fills in. The process environment is
/// never read.
pub fn interpolate(s: &str, vars: &dyn Fn(&str) -> Option<String>, depth: u8) -> String {
    interpolate_capped(s, vars, depth, &Cell::new(false))
}

/// [`interpolate`] that stops growing its result past [`MAX_VALUE_BYTES`] and says so in
/// `over`.
fn interpolate_capped(
    s: &str,
    vars: &dyn Fn(&str) -> Option<String>,
    depth: u8,
    over: &Cell<bool>,
) -> String {
    if depth > 8 || !s.contains('$') {
        return s.to_owned();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if out.len() > MAX_VALUE_BYTES {
            over.set(true);
            break;
        }
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        match chars.get(i + 1) {
            Some('$') => {
                out.push('$');
                i += 2;
            }
            Some('{') => match closing_brace(&chars, i + 2) {
                Some(end) => {
                    let inner: String = chars[i + 2..end].iter().collect();
                    out.push_str(&expand_braced(&inner, vars, depth, over));
                    i = end + 1;
                }
                None => {
                    // No closing brace anywhere after this point: the rest is literal.
                    // Stopping here keeps a long run of `${` linear.
                    out.extend(&chars[i..]);
                    break;
                }
            },
            Some(c) if c.is_ascii_alphabetic() || *c == '_' => {
                let mut j = i + 1;
                while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
                let name: String = chars[i + 1..j].iter().collect();
                out.push_str(&match vars(&name) {
                    Some(v) => v,
                    None => format!("{{{{{name}}}}}"),
                });
                i = j;
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    out
}

/// Index of the `}` that closes a `${` whose content starts at `from` (nesting counted).
fn closing_brace(chars: &[char], from: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = from;
    while i < chars.len() {
        match chars[i] {
            '$' if chars.get(i + 1) == Some(&'{') => {
                depth += 1;
                i += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn expand_braced(
    inner: &str,
    vars: &dyn Fn(&str) -> Option<String>,
    depth: u8,
    over: &Cell<bool>,
) -> String {
    let name_end = inner
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(inner.len());
    let (name, op) = inner.split_at(name_end);
    if name.is_empty() {
        return format!("${{{inner}}}");
    }
    let value = vars(name);
    let non_empty = value.as_deref().is_some_and(|v| !v.is_empty());
    let unresolved = || format!("{{{{{name}}}}}");
    let arg = |n: usize| interpolate_capped(&op[n..], vars, depth + 1, over);
    match op {
        "" => value.unwrap_or_else(unresolved),
        _ if op.starts_with(":-") => {
            if non_empty {
                value.unwrap_or_default()
            } else {
                arg(2)
            }
        }
        _ if op.starts_with('-') => value.unwrap_or_else(|| arg(1)),
        _ if op.starts_with(":?") => {
            if non_empty {
                value.unwrap_or_default()
            } else {
                unresolved()
            }
        }
        _ if op.starts_with('?') => value.unwrap_or_else(unresolved),
        _ if op.starts_with(":+") => {
            if non_empty {
                arg(2)
            } else {
                String::new()
            }
        }
        _ if op.starts_with('+') => {
            if value.is_some() {
                arg(1)
            } else {
                String::new()
            }
        }
        _ => format!("${{{inner}}}"),
    }
}

/// Interpolate every string value of `v` (not the keys).
pub(super) fn interpolate_tree(
    v: &mut Value,
    vars: &dyn Fn(&str) -> Option<String>,
    spent: &mut usize,
) -> Result<(), TooMuch> {
    match v {
        Value::String(s) => {
            if s.contains('$') {
                let mut old = std::mem::replace(s, expand(s, vars, spent)?);
                wipe(&mut old);
            }
        }
        Value::Array(a) => {
            for x in a {
                interpolate_tree(x, vars, spent)?;
            }
        }
        Value::Object(o) => {
            for x in o.values_mut() {
                interpolate_tree(x, vars, spent)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// A scalar as text (numbers and booleans too); `None` for null, lists and maps.
pub(super) fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Turn `environment` (a `KEY=value` list or a map) into a map; `KEY` alone has no value
/// and is dropped. `env_file` becomes a list of paths.
pub(super) fn normalize_service(svc: &mut Value) {
    let Some(o) = svc.as_object_mut() else {
        return;
    };
    if let Some(env) = o.get_mut("environment") {
        let mut m = Map::new();
        match env {
            Value::Array(a) => {
                for item in a.iter() {
                    if let Some(t) = scalar_text(item)
                        && let Some((k, v)) = t.split_once('=')
                    {
                        m.insert(k.trim().to_owned(), Value::String(v.to_owned()));
                    }
                }
            }
            Value::Object(src) => {
                for (k, v) in src.iter() {
                    if let Some(t) = scalar_text(v) {
                        m.insert(k.clone(), Value::String(t));
                    }
                }
            }
            _ => {}
        }
        *env = Value::Object(m);
    }
    if let Some(ef) = o.get_mut("env_file") {
        let path_of = |m: &Map<String, Value>| m.get("path").cloned().filter(Value::is_string);
        let paths: Vec<Value> = match ef {
            Value::String(s) => vec![Value::String(s.clone())],
            Value::Array(a) => a
                .iter()
                .filter_map(|x| match x {
                    Value::String(s) => Some(Value::String(s.clone())),
                    Value::Object(m) => path_of(m),
                    _ => None,
                })
                .collect(),
            Value::Object(m) => path_of(m).into_iter().collect(),
            _ => Vec::new(),
        };
        *ef = Value::Array(paths);
    }
}

/// Merge an override file's service into the base one the way `docker compose` does:
/// maps merge by key, `ports`, `expose`, `env_file` and `profiles` are added to, everything
/// else (including `command`) is replaced.
pub(super) fn merge_service(base: &mut Value, over: Value) {
    let (Some(b), Value::Object(o)) = (base.as_object_mut(), over) else {
        return;
    };
    for (k, v) in o {
        match (b.get_mut(&k), v) {
            (Some(Value::Array(ba)), Value::Array(oa)) if APPENDED.contains(&k.as_str()) => {
                for x in oa {
                    if !ba.contains(&x) {
                        ba.push(x);
                    }
                }
            }
            (Some(Value::Object(bm)), Value::Object(om)) => {
                for (mk, mv) in om {
                    bm.insert(mk, mv);
                }
            }
            (_, v) => {
                b.insert(k, v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn interpolation_follows_compose() {
        let vars = |n: &str| match n {
            "A" => Some("a".to_owned()),
            "EMPTY" => Some(String::new()),
            _ => None,
        };
        assert_eq!(interpolate("x-${A}-$A", &vars, 0), "x-a-a");
        assert_eq!(interpolate("${NOPE:-fb}", &vars, 0), "fb");
        assert_eq!(interpolate("${EMPTY:-fb}", &vars, 0), "fb");
        assert_eq!(interpolate("${EMPTY-fb}", &vars, 0), "");
        assert_eq!(interpolate("${A:-${NOPE:-deep}}", &vars, 0), "a");
        assert_eq!(interpolate("${NOPE:-${A}}", &vars, 0), "a");
        assert_eq!(interpolate("${A:+yes}", &vars, 0), "yes");
        assert_eq!(interpolate("${NOPE:+yes}", &vars, 0), "");
        assert_eq!(interpolate("pa$$word", &vars, 0), "pa$word");
        assert_eq!(interpolate("${NOPE}", &vars, 0), "{{NOPE}}");
        assert_eq!(interpolate("$NOPE", &vars, 0), "{{NOPE}}");
        assert_eq!(interpolate("${NOPE:?must be set}", &vars, 0), "{{NOPE}}");
        assert_eq!(interpolate("cost $5 ${open", &none, 0), "cost $5 ${open");
    }

    #[test]
    fn an_unclosed_brace_is_literal_and_fast() {
        let big = "${".repeat(200_000);
        let t = std::time::Instant::now();
        assert_eq!(interpolate(&big, &none, 0), big);
        assert_eq!(interpolate("a ${open $B", &none, 0), "a ${open $B");
        assert!(t.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn exponential_dotenv_chains_are_refused_not_expanded() {
        let mut text = String::from("A0=xxxxxxxxxxxxxxxx\n");
        for i in 1..40 {
            text.push_str(&format!("A{i}=${{A{}}}${{A{}}}\n", i - 1, i - 1));
        }
        let t = std::time::Instant::now();
        assert!(parse_dotenv(&text, &mut 0, &Unresolved::default()).is_err());
        assert!(t.elapsed() < std::time::Duration::from_secs(2));
        // Many references to one big value stay under the total budget or are refused.
        let big = "y".repeat(60 << 10);
        let mut text = format!("B={big}\n");
        for i in 0..200 {
            text.push_str(&format!("C{i}=${{B}}\n"));
        }
        assert!(parse_dotenv(&text, &mut 0, &Unresolved::default()).is_err());
    }

    #[test]
    fn env_files_see_the_outer_variables() {
        let outer = |n: &str| (n == "P").then(|| "from-dotenv".to_owned());
        let m = parse_dotenv_with(
            "A=${P}\nB=${Q:-d}\n",
            &outer,
            &mut 0,
            &Unresolved::default(),
        )
        .unwrap();
        assert_eq!(m["A"], "from-dotenv");
        assert_eq!(m["B"], "d");
    }

    #[test]
    fn dotenv_reads_quotes_comments_and_references() {
        let m = parse_dotenv(
            "# c\nA=1\nexport B = two # note\nC=\"x y\\n$A\"\nD='lit $A'\nE=a#b\nbad line\nF=${A}${B}\n",
            &mut 0,
            &Unresolved::default(),
        )
        .unwrap();
        assert_eq!(m["A"], "1");
        assert_eq!(m["B"], "two");
        assert_eq!(m["C"], "x y\n1");
        assert_eq!(m["D"], "lit $A");
        assert_eq!(m["E"], "a#b");
        assert_eq!(m["F"], "1two");
    }

    #[test]
    fn environment_lists_and_maps_become_one_shape() {
        let mut v =
            serde_json::json!({"environment": ["A=1", "B", "C=x=y"], "env_file": ".env.db"});
        normalize_service(&mut v);
        assert_eq!(v["environment"], serde_json::json!({"A": "1", "C": "x=y"}));
        assert_eq!(v["env_file"], serde_json::json!([".env.db"]));
        let mut v = serde_json::json!({"environment": {"A": 1, "B": null, "C": true}});
        normalize_service(&mut v);
        assert_eq!(v["environment"], serde_json::json!({"A": "1", "C": "true"}));
    }

    #[test]
    fn overrides_add_ports_and_replace_the_rest() {
        let mut base = serde_json::json!({
            "image": "redis", "ports": ["6379:6379"], "command": "a",
            "environment": {"A": "1", "B": "2"}
        });
        merge_service(
            &mut base,
            serde_json::json!({
                "ports": ["6380:6379"], "command": "b", "environment": {"B": "3"}
            }),
        );
        assert_eq!(base["ports"], serde_json::json!(["6379:6379", "6380:6379"]));
        assert_eq!(base["command"], "b");
        assert_eq!(base["environment"], serde_json::json!({"A": "1", "B": "3"}));
    }
}
