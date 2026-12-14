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
use crate::panels::protocols::model::mask;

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
/// Strings longer than this many bytes are read with GETRANGE, not GET.
pub const STRING_LIMIT: u64 = 2048;
/// Keys read at the same time (one connection carries them all).
const PARALLEL: usize = 16;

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

    /// The read command that returns the value, and the one that returns its size. A big
    /// string or hash (`size` over the limit) is read in a bounded way.
    fn commands(&self, key: &str, size: u64) -> Option<(Vec<String>, &'static str)> {
        let k = key.to_owned();
        let last = (ELEMENTS - 1).to_string();
        Some(match self {
            KeyKind::String if size > STRING_LIMIT => (
                vec![
                    "GETRANGE".into(),
                    k,
                    "0".into(),
                    (STRING_LIMIT - 1).to_string(),
                ],
                "STRLEN",
            ),
            KeyKind::String => (vec!["GET".into(), k], "STRLEN"),
            KeyKind::Hash if size > ELEMENTS as u64 => (
                vec![
                    "HSCAN".into(),
                    k,
                    "0".into(),
                    "COUNT".into(),
                    ELEMENTS.to_string(),
                ],
                "HLEN",
            ),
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
    /// Fingerprint of the whole reply before it was cut for display.
    pub digest: u64,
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
    clip(render_full(kind, reply))
}

/// Fingerprint of a reply: its full text, and for a stream the whole reply (the text only
/// names the newest ids).
pub fn digest(kind: &KeyKind, reply: &Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    render_full(kind, reply).hash(&mut h);
    if *kind == KeyKind::Stream {
        reply.to_string().hash(&mut h);
    }
    h.finish()
}

fn render_full(kind: &KeyKind, reply: &Value) -> String {
    match (kind, reply) {
        (_, Value::Null) => String::new(),
        (KeyKind::String, Value::String(s)) => s.clone(),
        (KeyKind::Hash, Value::Object(o)) => {
            let sorted: BTreeMap<&String, &Value> = o.iter().collect();
            serde_json::to_string(&sorted).unwrap_or_default()
        }
        (KeyKind::Hash, Value::Array(a)) => {
            // HSCAN: [cursor, [field, value, ...]]; RESP2 HGETALL: a flat list.
            let a: &[Value] = match a.as_slice() {
                [_, Value::Array(inner)] => inner,
                flat => flat,
            };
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
    }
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

/// One line telling what a read found, never a bare "no keys" after a cut-short scan.
pub fn snapshot_note(s: &Snapshot) -> String {
    match (s.keys.len(), s.truncated) {
        (0, false) => "No matching keys.".to_owned(),
        (0, true) => {
            "No keys found before the scan stopped. Narrow the pattern or type the key.".to_owned()
        }
        (n, true) => format!(
            "Showing {n} keys. More may match, or the scan stopped early. Narrow the pattern."
        ),
        (n, false) => format!("{n} key(s)"),
    }
}

/// The changes between two snapshots, and whether the list is partial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff {
    /// What changed, in key order.
    pub changes: Vec<Change>,
    /// A snapshot did not cover every matching key, so added and removed keys are not
    /// listed (only keys read both times are compared).
    pub partial: bool,
}

/// A snapshot: the keys read, and whether more keys matched than were read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Keys read, sorted.
    pub keys: Vec<KeyInfo>,
    /// The scan stopped early or more than [`MAX_KEYS`] keys matched.
    pub truncated: bool,
}

/// Compare two snapshots. A partial snapshot only compares keys read both times, so keys
/// that merely fell outside the window are not reported as added or removed.
pub fn diff_snapshots(before: &Snapshot, after: &Snapshot) -> Diff {
    let partial = before.truncated || after.truncated;
    if !partial {
        return Diff {
            changes: diff(&before.keys, &after.keys),
            partial,
        };
    }
    let both = |a: &[KeyInfo], other: &[KeyInfo]| -> Vec<KeyInfo> {
        a.iter()
            .filter(|k| other.iter().any(|o| o.key == k.key))
            .cloned()
            .collect()
    };
    Diff {
        changes: diff(
            &both(&before.keys, &after.keys),
            &both(&after.keys, &before.keys),
        ),
        partial,
    }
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
                if old.kind != new.kind || old.size != new.size || old.digest != new.digest {
                    out.push(Change::Changed {
                        key: (*key).to_owned(),
                        before: format!("{} ({}): {}", old.kind.name(), old.size, old.value),
                        after: format!("{} ({}): {}", new.kind.name(), new.size, new.value),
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
/// [`MAX_KEYS`], sorted and without repeats. The flag is true when the list is not
/// everything that matched (the scan stopped early or there were more keys).
async fn expand(c: &RedisClient, patterns: &[String]) -> Result<(Vec<String>, bool), String> {
    let mut keys: Vec<String> = Vec::new();
    let mut truncated = false;
    for p in patterns {
        if !is_pattern(p) {
            keys.push(p.clone());
            continue;
        }
        let mut cursor = "0".to_owned();
        let mut done = false;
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
            if cursor == "0" {
                done = true;
                break;
            }
            if keys.len() >= MAX_KEYS * 4 {
                break;
            }
        }
        truncated |= !done;
    }
    keys.sort();
    keys.dedup();
    if keys.len() > MAX_KEYS {
        truncated = true;
        keys.truncate(MAX_KEYS);
    }
    Ok((keys, truncated))
}

/// Read one key: its type and expiry together, then its size and value together.
/// `None` when it does not exist.
async fn read_key(c: &RedisClient, key: String) -> Result<Option<KeyInfo>, String> {
    let (t, ttl) = futures_util::future::join(
        read(c, vec!["TYPE".into(), key.clone()]),
        read(c, vec!["PTTL".into(), key.clone()]),
    )
    .await;
    let Some(kind) = KeyKind::from_type(&scalar(&t?)) else {
        return Ok(None);
    };
    let ttl = ttl?.as_i64().unwrap_or(-1);
    if ttl == -2 {
        return Ok(None); // expired between TYPE and PTTL
    }
    let (size, reply) = match kind.commands(&key, 0) {
        None => (0, None),
        Some((_, len)) => {
            let size_cmd = vec![len.to_owned(), key.clone()];
            match kind {
                // A big string or hash is read in a bounded way, which needs the size first.
                KeyKind::String | KeyKind::Hash => {
                    let size = read(c, size_cmd).await?.as_u64().unwrap_or(0);
                    let (get, _) = kind.commands(&key, size).unwrap_or_default();
                    (size, Some(read(c, get).await?))
                }
                _ => {
                    let (get, _) = kind.commands(&key, 0).unwrap_or_default();
                    let (size, reply) =
                        futures_util::future::join(read(c, size_cmd), read(c, get)).await;
                    (size?.as_u64().unwrap_or(0), Some(reply?))
                }
            }
        }
    };
    let (value, digest) = match &reply {
        Some(r) => (render_value(&kind, r), digest(&kind, r)),
        None => ("(not shown)".into(), 0),
    };
    Ok(Some(KeyInfo {
        key,
        kind,
        ttl: Ttl::from_pttl(ttl),
        size,
        value,
        digest,
    }))
}

/// Read the keys named by `patterns` (keys and glob patterns). Keys that do not exist are
/// left out, which is how a diff sees them appear and disappear.
pub async fn snapshot(form: Form, patterns: Vec<String>) -> Result<Snapshot, String> {
    use futures_util::StreamExt;
    // The policy's host rules, as for every other Redis action (RIGEL-AUDIT-080).
    super::session::check_form(&form).await?;
    let cfg = form.redis_config()?;
    let secrets = form.secrets();
    let c = RedisClient::connect(&cfg)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let (names, truncated) = expand(&c, &patterns).await?;
    let c = &c;
    let mut keys: Vec<KeyInfo> = futures_util::stream::iter(names)
        .map(|k| read_key(c, k))
        .buffer_unordered(PARALLEL)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect();
    // Secrets never reach the screen, the keys view or the diff.
    for k in &mut keys {
        k.value = mask(&k.value, &secrets);
        k.key = mask(&k.key, &secrets);
    }
    keys.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(Snapshot { keys, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RIGEL-AUDIT-080: watching keys asks the policy before connecting.
    #[tokio::test]
    async fn key_snapshots_follow_the_policy() {
        let _ws = crate::panels::safety::connect::tests::deny_evil();
        let mut f = Form::new(crate::panels::protocols::messaging::model::Source::Redis);
        f.apply_connection(&"url = \"redis://evil.example:6379\"\n".parse().unwrap())
            .unwrap();
        let e = match snapshot(f, vec!["k*".into()]).await {
            Err(e) => e,
            Ok(_) => panic!("connected"),
        };
        assert!(e.contains("refused by policy"), "{e}");
    }

    /// RIGEL-AUDIT-081: the key watch checks the address it dials (no `[hosts]` aliases
    /// apply here): `localhost` passes a `deny_cidrs` rule by name but resolves to
    /// loopback. Port 1 on this machine: nothing outside it is dialed.
    #[tokio::test(flavor = "multi_thread")]
    async fn key_snapshots_follow_the_address_rules() {
        use crate::panels::safety::connect::tests::{DENY_LOCAL_CIDRS, address_rules};
        let _ws = address_rules(DENY_LOCAL_CIDRS);
        let mut f = Form::new(crate::panels::protocols::messaging::model::Source::Redis);
        f.apply_connection(&"url = \"redis://localhost:1\"\n".parse().unwrap())
            .unwrap();
        let e = match snapshot(f, vec!["k*".into()]).await {
            Err(e) => e,
            Ok(_) => panic!("connected"),
        };
        assert!(e.contains("refused by policy"), "{e}");
    }
    use serde_json::json;

    fn info(key: &str, kind: KeyKind, ttl: Ttl, value: &str) -> KeyInfo {
        KeyInfo {
            key: key.into(),
            kind,
            ttl,
            size: 1,
            value: value.into(),
            digest: value.bytes().map(u64::from).sum(),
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
            if before == "string (1): 1" && after == "string (1): 2"));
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
    fn big_strings_and_hashes_are_read_in_a_bounded_way() {
        let cmd = |k: &KeyKind, n| k.commands("k", n).unwrap().0[0].clone();
        assert_eq!(cmd(&KeyKind::String, 10), "GET");
        assert_eq!(cmd(&KeyKind::String, STRING_LIMIT), "GET");
        assert_eq!(cmd(&KeyKind::String, STRING_LIMIT + 1), "GETRANGE");
        assert_eq!(cmd(&KeyKind::Hash, 10), "HGETALL");
        assert_eq!(cmd(&KeyKind::Hash, 1000), "HSCAN");
        let hscan = KeyKind::Hash.commands("k", 1000).unwrap().0;
        assert!(hscan.contains(&"COUNT".to_owned()));
        let range = KeyKind::String.commands("k", 1 << 20).unwrap().0;
        assert_eq!(range[3], (STRING_LIMIT - 1).to_string());
    }

    #[test]
    fn an_hscan_reply_renders_like_hgetall() {
        let a = render_value(&KeyKind::Hash, &json!(["0", ["b", "2", "a", "1"]]));
        let b = render_value(&KeyKind::Hash, &json!({"a": "1", "b": "2"}));
        assert_eq!(a, b);
    }

    #[test]
    fn a_change_past_the_preview_or_in_size_alone_is_found() {
        // Same cut text, different full reply.
        let long = |tail: &str| json!(format!("{}{tail}", "x".repeat(PREVIEW_CHARS + 10)));
        let (r1, r2) = (long("a"), long("b"));
        assert_eq!(
            render_value(&KeyKind::String, &r1),
            render_value(&KeyKind::String, &r2)
        );
        assert_ne!(digest(&KeyKind::String, &r1), digest(&KeyKind::String, &r2));
        // Same text and digest, different size.
        let mut a = info("k", KeyKind::List, Ttl::Persistent, "same");
        let mut b = a.clone();
        b.size = 99;
        assert_eq!(diff(&[a.clone()], &[b]).len(), 1);
        a.digest += 1;
        assert_eq!(diff(&[a.clone()], &[a.clone()]).len(), 0);
    }

    #[test]
    fn a_partial_snapshot_never_reports_added_or_removed_keys() {
        let k = |n: &str, v: &str| info(n, KeyKind::String, Ttl::Persistent, v);
        let before = Snapshot {
            keys: vec![k("a", "1"), k("b", "1")],
            truncated: true,
        };
        let after = Snapshot {
            keys: vec![k("a", "2"), k("c", "1")],
            truncated: false,
        };
        let d = diff_snapshots(&before, &after);
        assert!(d.partial);
        assert_eq!(d.changes.len(), 1, "only a, read both times, changed");
        let full = diff_snapshots(
            &Snapshot {
                truncated: false,
                ..before
            },
            &after,
        );
        assert!(!full.partial);
        assert_eq!(full.changes.len(), 3);
    }

    #[test]
    fn a_cut_short_read_is_never_reported_as_no_keys() {
        let none = Snapshot::default();
        assert_eq!(snapshot_note(&none), "No matching keys.");
        let cut = Snapshot {
            truncated: true,
            ..Snapshot::default()
        };
        assert!(snapshot_note(&cut).contains("scan stopped"));
        let some = Snapshot {
            keys: vec![info("k", KeyKind::String, Ttl::Persistent, "v")],
            truncated: true,
        };
        assert!(snapshot_note(&some).contains("More may match"));
        let all = Snapshot {
            truncated: false,
            ..some
        };
        assert_eq!(snapshot_note(&all), "1 key(s)");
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
            let (get, len) = kind.commands("k", 0).unwrap();
            assert!(guard(&get, false).is_ok(), "{get:?}");
            assert!(guard(&[len.to_owned(), "k".into()], false).is_ok());
        }
        assert!(guard(&["SCAN".into(), "0".into()], false).is_ok());
        assert!(guard(&["TYPE".into(), "k".into()], false).is_ok());
        assert!(guard(&["PTTL".into(), "k".into()], false).is_ok());
        assert!(KeyKind::Other("x".into()).commands("k", 0).is_none());
        // The bounded forms are reads too.
        for (kind, size) in [(KeyKind::String, 1 << 20), (KeyKind::Hash, 1 << 20)] {
            let (get, _) = kind.commands("k", size).unwrap();
            assert!(guard(&get, false).is_ok(), "{get:?}");
        }
    }
}
