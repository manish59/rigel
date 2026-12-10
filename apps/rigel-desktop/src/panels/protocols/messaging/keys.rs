//! Redis keys for testing: a typed, read-only view (string, hash, list, set, sorted set,
//! stream) with TTL, and a before/after diff of chosen keys or patterns around a send.
//!
//! Everything here only reads. Every command goes through [`super::model::guard`] with
//! writes off, so a production connection is never written to. The diff text is shown in
//! a pane that masks the connection's secrets.

use std::collections::BTreeMap;

use rigel_queues::redis_client::RedisClient;
use serde_json::Value;

use super::model::{Form, guard};

/// Most keys one snapshot reads (patterns stop here).
pub const MAX_KEYS: usize = 100;
/// Most characters kept of one value.
pub const PREVIEW_CHARS: usize = 300;
/// Most elements read from a list, set or sorted set.
const ELEMENTS: usize = 50;
/// Keys asked of SCAN per round trip.
const SCAN_COUNT: &str = "200";
/// Most SCAN round trips for one pattern.
const MAX_SCANS: usize = 50;

/// The type of a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyKind {
    /// Plain string.
    String,
    /// Hash.
    Hash,
    /// List.
    List,
    /// Set.
    Set,
    /// Sorted set.
    ZSet,
    /// Stream.
    Stream,
    /// A type this view does not read (JSON, modules).
    Other(String),
}

impl KeyKind {
    /// From the reply of `TYPE`; `None` when the key does not exist.
    pub fn from_type(t: &str) -> Option<KeyKind> {
        Some(match t {
            "none" | "" => return None,
            "string" => KeyKind::String,
            "hash" => KeyKind::Hash,
            "list" => KeyKind::List,
            "set" => KeyKind::Set,
            "zset" => KeyKind::ZSet,
            "stream" => KeyKind::Stream,
            other => KeyKind::Other(other.to_owned()),
        })
    }

    /// Name shown in the view.
    pub fn name(&self) -> &str {
        match self {
            KeyKind::String => "string",
            KeyKind::Hash => "hash",
            KeyKind::List => "list",
            KeyKind::Set => "set",
            KeyKind::ZSet => "zset",
            KeyKind::Stream => "stream",
            KeyKind::Other(o) => o,
        }
    }

    /// The read command that returns the value, and the one that returns its size.
    fn commands(&self, key: &str) -> Option<(Vec<String>, &'static str)> {
        let k = key.to_owned();
        let last = (ELEMENTS - 1).to_string();
        Some(match self {
            KeyKind::String => (vec!["GET".into(), k], "STRLEN"),
            KeyKind::Hash => (vec!["HGETALL".into(), k], "HLEN"),
            KeyKind::List => (vec!["LRANGE".into(), k, "0".into(), last], "LLEN"),
            KeyKind::Set => (
                vec![
                    "SSCAN".into(),
                    k,
                    "0".into(),
                    "COUNT".into(),
                    ELEMENTS.to_string(),
                ],
                "SCARD",
            ),
            KeyKind::ZSet => (
                vec!["ZRANGE".into(), k, "0".into(), last, "WITHSCORES".into()],
                "ZCARD",
            ),
            KeyKind::Stream => (
                vec![
                    "XREVRANGE".into(),
                    k,
                    "+".into(),
                    "-".into(),
                    "COUNT".into(),
                    "3".into(),
                ],
                "XLEN",
            ),
            KeyKind::Other(_) => return None,
        })
    }
}

/// How long a key has to live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ttl {
    /// No expiry.
    Persistent,
    /// Milliseconds left.
    Ms(u64),
}

impl Ttl {
    /// From the reply of `PTTL` (-1: no expiry; -2 never reaches here).
    pub fn from_pttl(n: i64) -> Ttl {
        u64::try_from(n).map_or(Ttl::Persistent, Ttl::Ms)
    }

    /// `no expiry`, `45 s`, `2 min`, `3 h`, `2 d`.
    pub fn text(self) -> String {
        match self {
            Ttl::Persistent => "no expiry".into(),
            Ttl::Ms(ms) => {
                let s = ms / 1000;
                match s {
                    0 => format!("{ms} ms"),
                    1..=119 => format!("{s} s"),
                    120..=7199 => format!("{} min", s / 60),
                    7200..=172_799 => format!("{} h", s / 3600),
                    _ => format!("{} d", s / 86_400),
                }
            }
        }
    }
}

/// One key as read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInfo {
    /// The key.
    pub key: String,
    /// Its type.
    pub kind: KeyKind,
    /// Time to live.
    pub ttl: Ttl,
    /// Elements (or bytes, for a string).
    pub size: u64,
    /// The value as short text, the same for equal values.
    pub value: String,
}

/// Split the "keys to watch" field into keys and patterns.
pub fn split_patterns(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in text.split(|c: char| c == ',' || c == '\n' || c.is_whitespace()) {
        let p = p.trim();
        if !p.is_empty() && !out.iter().any(|o| o == p) {
            out.push(p.to_owned());
        }
    }
    out
}

/// True when `p` holds glob characters and needs SCAN.
pub fn is_pattern(p: &str) -> bool {
    p.contains(['*', '?', '['])
}

fn clip(s: String) -> String {
    if s.chars().count() <= PREVIEW_CHARS {
        return s;
    }
    let mut t: String = s.chars().take(PREVIEW_CHARS).collect();
    t.push('…');
    t
}

/// The value as stable short text. Hashes are sorted by field and sets by member, so two
/// reads of the same data give the same text.
pub fn render_value(kind: &KeyKind, reply: &Value) -> String {
    let text = match (kind, reply) {
        (_, Value::Null) => String::new(),
        (KeyKind::String, Value::String(s)) => s.clone(),
        (KeyKind::Hash, Value::Object(o)) => {
            let sorted: BTreeMap<&String, &Value> = o.iter().collect();
            serde_json::to_string(&sorted).unwrap_or_default()
        }
        (KeyKind::Hash, Value::Array(a)) => {
            // RESP2: a flat field, value, field, value list.
            let sorted: BTreeMap<String, String> = a
                .chunks(2)
                .filter_map(|c| Some((scalar(c.first()?), scalar(c.get(1)?))))
                .collect();
            serde_json::to_string(&sorted).unwrap_or_default()
        }
        (KeyKind::Set, Value::Array(a)) => {
            // SSCAN: [cursor, [members]].
            let mut m: Vec<String> = a
                .get(1)
                .and_then(Value::as_array)
                .map(|m| m.iter().map(scalar).collect())
                .unwrap_or_default();
            m.sort();
            serde_json::to_string(&m).unwrap_or_default()
        }
        (KeyKind::ZSet, Value::Array(a)) => zset_text(a),
        (KeyKind::Stream, Value::Array(a)) => {
            // Newest entries: [[id, [field, value, ...]], ...]
            let ids: Vec<String> = a.iter().filter_map(|e| e.get(0).map(scalar)).collect();
            format!("newest ids {}", ids.join(", "))
        }
        (_, other) => other.to_string(),
    };
    clip(text)
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `member=score` pairs from a flat list (RESP2) or a list of pairs (RESP3).
fn zset_text(a: &[Value]) -> String {
    let pairs: Vec<String> = if a.first().is_some_and(Value::is_array) {
        a.iter()
            .filter_map(|p| Some(format!("{}={}", scalar(p.get(0)?), scalar(p.get(1)?))))
            .collect()
    } else {
        a.chunks(2)
            .filter_map(|c| Some(format!("{}={}", scalar(c.first()?), scalar(c.get(1)?))))
            .collect()
    };
    pairs.join(", ")
}

/// One difference between two snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The key did not exist before.
    Added(KeyInfo),
    /// The key is gone.
    Removed(KeyInfo),
    /// The value changed.
    Changed {
        /// Key.
        key: String,
        /// Value before.
        before: String,
        /// Value after.
        after: String,
    },
    /// Only the expiry changed (a new TTL was set, or it was removed).
    Expiry {
        /// Key.
        key: String,
        /// Before.
        before: Ttl,
        /// After.
        after: Ttl,
    },
}

/// What changed between `before` and `after`, in key order. A TTL that merely counted
/// down is not a change: it only shows when an expiry was set or removed, or when it grew.
pub fn diff(before: &[KeyInfo], after: &[KeyInfo]) -> Vec<Change> {
    let b: BTreeMap<&str, &KeyInfo> = before.iter().map(|k| (k.key.as_str(), k)).collect();
    let a: BTreeMap<&str, &KeyInfo> = after.iter().map(|k| (k.key.as_str(), k)).collect();
    let mut out = Vec::new();
    for (key, new) in &a {
        match b.get(key) {
            None => out.push(Change::Added((*new).clone())),
            Some(old) => {
                if old.kind != new.kind || old.value != new.value {
                    out.push(Change::Changed {
                        key: (*key).to_owned(),
                        before: format!("{}: {}", old.kind.name(), old.value),
                        after: format!("{}: {}", new.kind.name(), new.value),
                    });
                } else if expiry_changed(old.ttl, new.ttl) {
                    out.push(Change::Expiry {
                        key: (*key).to_owned(),
                        before: old.ttl,
                        after: new.ttl,
                    });
                }
            }
        }
    }
    for (key, old) in &b {
        if !a.contains_key(key) {
            out.push(Change::Removed((*old).clone()));
        }
    }
    out.sort_by(|x, y| change_key(x).cmp(change_key(y)));
    out
}

fn change_key(c: &Change) -> &str {
    match c {
        Change::Added(k) | Change::Removed(k) => &k.key,
        Change::Changed { key, .. } | Change::Expiry { key, .. } => key,
    }
}

fn expiry_changed(before: Ttl, after: Ttl) -> bool {
    match (before, after) {
        (Ttl::Persistent, Ttl::Persistent) => false,
        (Ttl::Ms(b), Ttl::Ms(a)) => a > b,
        _ => true,
    }
}

/// One line of text per change, for the "Key changes" pane.
pub fn change_lines(changes: &[Change]) -> Vec<(String, String)> {
    changes
        .iter()
        .map(|c| match c {
            Change::Added(k) => (
                format!("+ {}", k.key),
                format!(
                    "new {} ({}), {}\n{}",
                    k.kind.name(),
                    k.size,
                    k.ttl.text(),
                    k.value
                ),
            ),
            Change::Removed(k) => (
                format!("- {}", k.key),
                format!("deleted {} ({})\n{}", k.kind.name(), k.size, k.value),
            ),
            Change::Changed { key, before, after } => (
                format!("~ {key}"),
                format!("before  {before}\nafter   {after}"),
            ),
            Change::Expiry { key, before, after } => (
                format!("~ {key}"),
                format!("expiry {} -> {}", before.text(), after.text()),
            ),
        })
        .collect()
}

/// Run one read command with writes off.
async fn read(c: &RedisClient, args: Vec<String>) -> Result<Value, String> {
    guard(&args, false)?;
    c.command(&args).await.map_err(|e| format!("{e:#}"))
}

/// Keys named by `patterns`: plain keys as typed, patterns through SCAN. At most
/// [`MAX_KEYS`], sorted and without repeats.
async fn expand(c: &RedisClient, patterns: &[String]) -> Result<Vec<String>, String> {
    let mut keys: Vec<String> = Vec::new();
    for p in patterns {
        if !is_pattern(p) {
            keys.push(p.clone());
            continue;
        }
        let mut cursor = "0".to_owned();
        for _ in 0..MAX_SCANS {
            let args = vec![
                "SCAN".into(),
                cursor.clone(),
                "MATCH".into(),
                p.clone(),
                "COUNT".into(),
                SCAN_COUNT.into(),
            ];
            let reply = read(c, args).await?;
            cursor = reply.get(0).map(scalar).unwrap_or_else(|| "0".into());
            if let Some(found) = reply.get(1).and_then(Value::as_array) {
                keys.extend(found.iter().map(scalar));
            }
            if cursor == "0" || keys.len() >= MAX_KEYS * 4 {
                break;
            }
        }
    }
    keys.sort();
    keys.dedup();
    keys.truncate(MAX_KEYS);
    Ok(keys)
}

/// Read the keys named by `patterns` (keys and glob patterns). Keys that do not exist are
/// left out, which is how a diff sees them appear and disappear.
pub async fn snapshot(form: Form, patterns: Vec<String>) -> Result<Vec<KeyInfo>, String> {
    let cfg = form.redis_config()?;
    let c = RedisClient::connect(&cfg)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let mut out = Vec::new();
    for key in expand(&c, &patterns).await? {
        let t = read(&c, vec!["TYPE".into(), key.clone()]).await?;
        let Some(kind) = KeyKind::from_type(&scalar(&t)) else {
            continue;
        };
        let ttl = match read(&c, vec!["PTTL".into(), key.clone()]).await? {
            Value::Number(n) => n.as_i64().unwrap_or(-1),
            _ => -1,
        };
        if ttl == -2 {
            continue; // expired between TYPE and PTTL
        }
        let (size, value) = match kind.commands(&key) {
            Some((get, len)) => {
                let reply = read(&c, get).await?;
                let size = read(&c, vec![len.into(), key.clone()])
                    .await?
                    .as_u64()
                    .unwrap_or(0);
                (size, render_value(&kind, &reply))
            }
            None => (0, "(not shown)".into()),
        };
        out.push(KeyInfo {
            key,
            kind,
            ttl: Ttl::from_pttl(ttl),
            size,
            value,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn info(key: &str, kind: KeyKind, ttl: Ttl, value: &str) -> KeyInfo {
        KeyInfo {
            key: key.into(),
            kind,
            ttl,
            size: 1,
            value: value.into(),
        }
    }

    #[test]
    fn types_map_and_a_missing_key_is_none() {
        assert_eq!(KeyKind::from_type("zset"), Some(KeyKind::ZSet));
        assert_eq!(KeyKind::from_type("stream"), Some(KeyKind::Stream));
        assert_eq!(KeyKind::from_type("none"), None);
        assert_eq!(
            KeyKind::from_type("ReJSON-RL"),
            Some(KeyKind::Other("ReJSON-RL".into()))
        );
    }

    #[test]
    fn ttl_reads_in_plain_units() {
        assert_eq!(Ttl::from_pttl(-1), Ttl::Persistent);
        assert_eq!(Ttl::from_pttl(45_000).text(), "45 s");
        assert_eq!(Ttl::from_pttl(300_000).text(), "5 min");
        assert_eq!(Ttl::from_pttl(7_200_000).text(), "2 h");
        assert_eq!(Ttl::from_pttl(3 * 86_400_000).text(), "3 d");
        assert_eq!(Ttl::from_pttl(250).text(), "250 ms");
        assert_eq!(Ttl::Persistent.text(), "no expiry");
    }

    #[test]
    fn patterns_split_and_dedupe() {
        assert_eq!(
            split_patterns("cart:1, cart:*\n cart:1  user:?"),
            vec!["cart:1", "cart:*", "user:?"]
        );
        assert!(split_patterns("  ,\n").is_empty());
        assert!(is_pattern("cart:*"));
        assert!(!is_pattern("cart:1"));
    }

    #[test]
    fn values_render_the_same_whatever_the_server_order() {
        let a = render_value(&KeyKind::Hash, &json!({"b": "2", "a": "1"}));
        let b = render_value(&KeyKind::Hash, &json!(["a", "1", "b", "2"]));
        assert_eq!(a, b);
        let s1 = render_value(&KeyKind::Set, &json!(["0", ["y", "x"]]));
        let s2 = render_value(&KeyKind::Set, &json!(["0", ["x", "y"]]));
        assert_eq!(s1, s2);
        assert_eq!(
            render_value(&KeyKind::ZSet, &json!(["a", "1", "b", "2"])),
            "a=1, b=2"
        );
        assert_eq!(
            render_value(&KeyKind::ZSet, &json!([["a", 1.5], ["b", 2.0]])),
            "a=1.5, b=2.0"
        );
        assert_eq!(
            render_value(
                &KeyKind::Stream,
                &json!([["2-0", ["f", "v"]], ["1-0", ["f", "v"]]])
            ),
            "newest ids 2-0, 1-0"
        );
        assert_eq!(render_value(&KeyKind::String, &Value::Null), "");
    }

    #[test]
    fn long_values_are_cut() {
        let v = render_value(&KeyKind::String, &json!("x".repeat(1000)));
        assert_eq!(v.chars().count(), PREVIEW_CHARS + 1);
        assert!(v.ends_with('…'));
    }

    #[test]
    fn diff_finds_added_removed_changed_and_expiry() {
        let before = vec![
            info("a", KeyKind::String, Ttl::Persistent, "1"),
            info("b", KeyKind::String, Ttl::Persistent, "x"),
            info("c", KeyKind::String, Ttl::Persistent, "same"),
            info("d", KeyKind::String, Ttl::Persistent, "same"),
            info("e", KeyKind::String, Ttl::Ms(60_000), "same"),
        ];
        let after = vec![
            info("a", KeyKind::String, Ttl::Persistent, "2"),
            info("c", KeyKind::String, Ttl::Persistent, "same"),
            info("d", KeyKind::String, Ttl::Ms(30_000), "same"),
            info("e", KeyKind::String, Ttl::Ms(59_000), "same"),
            info("f", KeyKind::List, Ttl::Persistent, "[]"),
        ];
        let ch = diff(&before, &after);
        let names: Vec<&str> = ch.iter().map(change_key).collect();
        assert_eq!(names, ["a", "b", "d", "f"], "c and e did not change");
        assert!(matches!(&ch[0], Change::Changed { before, after, .. }
            if before == "string: 1" && after == "string: 2"));
        assert!(matches!(&ch[1], Change::Removed(_)));
        assert!(matches!(
            &ch[2],
            Change::Expiry {
                after: Ttl::Ms(30_000),
                ..
            }
        ));
        assert!(matches!(&ch[3], Change::Added(_)));
    }

    #[test]
    fn a_ttl_that_was_refreshed_counts_as_a_change() {
        assert!(expiry_changed(Ttl::Ms(1_000), Ttl::Ms(60_000)));
        assert!(!expiry_changed(Ttl::Ms(60_000), Ttl::Ms(59_000)));
        assert!(expiry_changed(Ttl::Ms(5), Ttl::Persistent));
    }

    #[test]
    fn a_type_change_is_a_change() {
        let b = [info("k", KeyKind::String, Ttl::Persistent, "1")];
        let a = [info("k", KeyKind::List, Ttl::Persistent, "1")];
        assert_eq!(diff(&b, &a).len(), 1);
    }

    #[test]
    fn change_lines_name_the_key_and_what_happened() {
        let ch = diff(&[], &[info("cart:1", KeyKind::Hash, Ttl::Ms(60_000), "{}")]);
        let l = change_lines(&ch);
        assert_eq!(l[0].0, "+ cart:1");
        assert!(l[0].1.contains("new hash"));
        assert!(l[0].1.contains("60 s"));
    }

    #[test]
    fn only_reads_pass_the_guard() {
        for kind in [
            KeyKind::String,
            KeyKind::Hash,
            KeyKind::List,
            KeyKind::Set,
            KeyKind::ZSet,
            KeyKind::Stream,
        ] {
            let (get, len) = kind.commands("k").unwrap();
            assert!(guard(&get, false).is_ok(), "{get:?}");
            assert!(guard(&[len.to_owned(), "k".into()], false).is_ok());
        }
        assert!(guard(&["SCAN".into(), "0".into()], false).is_ok());
        assert!(guard(&["TYPE".into(), "k".into()], false).is_ok());
        assert!(guard(&["PTTL".into(), "k".into()], false).is_ok());
        assert!(KeyKind::Other("x".into()).commands("k").is_none());
    }
}
