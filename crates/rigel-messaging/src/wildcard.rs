//! Wildcard matching for MQTT topic filters, NATS subjects and AMQP topic-exchange binding
//! keys, with a preview that shows which sample names a pattern would catch. Pure functions:
//! nothing here touches a broker.

use serde::Serialize;

use crate::{MessagingError, Result};

/// Longest pattern or name accepted (the MQTT limit).
const MAX_LEN: usize = 65_535;
/// AMQP routing and binding keys are short strings on the wire.
const AMQP_MAX_LEN: usize = 255;

/// Which broker's wildcard rules to apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WildcardKind {
    /// MQTT: levels split by `/`, `+` one level, `#` the rest (also the parent level).
    Mqtt,
    /// NATS: tokens split by `.`, `*` one token, `>` one or more trailing tokens.
    Nats,
    /// AMQP topic exchange: words split by `.`, `*` exactly one word, `#` zero or more.
    Amqp,
}

impl WildcardKind {
    fn sep(self) -> char {
        match self {
            Self::Mqtt => '/',
            Self::Nats | Self::Amqp => '.',
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Mqtt => "MQTT topic filter",
            Self::Nats => "NATS subject",
            Self::Amqp => "AMQP binding key",
        }
    }

    fn max_len(self) -> usize {
        match self {
            Self::Amqp => AMQP_MAX_LEN,
            Self::Mqtt | Self::Nats => MAX_LEN,
        }
    }
}

/// Which names a pattern catches, in input order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WildcardPreview {
    /// Names the pattern matches.
    pub matched: Vec<String>,
    /// Names it does not match.
    pub unmatched: Vec<String>,
}

/// Check a pattern against the broker's syntax rules.
pub fn validate(kind: WildcardKind, pattern: &str) -> Result<()> {
    let bad = |why: &str| Err(MessagingError::Config(format!("{}: {why}", kind.name())));
    if pattern.is_empty() {
        return bad("must not be empty");
    }
    if pattern.len() > kind.max_len() {
        return bad("is too long");
    }
    if pattern.contains('\0')
        || pattern.chars().any(char::is_whitespace) && kind != WildcardKind::Mqtt
    {
        return bad("contains a NUL or whitespace character");
    }
    let parts: Vec<&str> = pattern.split(kind.sep()).collect();
    let last = parts.len() - 1;
    for (i, part) in parts.iter().enumerate() {
        if kind != WildcardKind::Mqtt && part.is_empty() {
            return bad("has an empty token");
        }
        let multi = match kind {
            WildcardKind::Mqtt => "#",
            WildcardKind::Nats => ">",
            WildcardKind::Amqp => "#",
        };
        let single = match kind {
            WildcardKind::Mqtt => "+",
            WildcardKind::Nats | WildcardKind::Amqp => "*",
        };
        let has_wild = part.contains(single) || part.contains(multi);
        if has_wild && *part != single && *part != multi {
            return bad("a wildcard must be a whole level or token");
        }
        // Only MQTT and NATS force the multi-level wildcard to the end.
        if *part == multi && i != last && kind != WildcardKind::Amqp {
            return bad(&format!("'{multi}' must be the last level"));
        }
    }
    Ok(())
}

/// True when `name` matches `pattern` under `kind`'s rules. Invalid patterns never match, and
/// neither do names that cannot be published: MQTT topics with wildcards or NUL, NATS
/// subjects with empty or wildcard tokens, whitespace or NUL, AMQP keys over 255 bytes. Only
/// AMQP allows the empty name (the empty routing key).
pub fn matches(kind: WildcardKind, pattern: &str, name: &str) -> bool {
    if validate(kind, pattern).is_err()
        || name.len() > kind.max_len()
        || name.is_empty() && kind != WildcardKind::Amqp
    {
        return false;
    }
    let p: Vec<&str> = pattern.split(kind.sep()).collect();
    // The empty routing key has no words, not one empty word.
    let n: Vec<&str> = if name.is_empty() {
        Vec::new()
    } else {
        name.split(kind.sep()).collect()
    };
    match kind {
        WildcardKind::Mqtt => {
            if name.contains(['+', '#', '\0']) {
                return false;
            }
            // `$SYS/...` topics are not matched by a leading wildcard.
            if name.starts_with('$') && (p[0] == "+" || p[0] == "#") {
                return false;
            }
            mqtt_levels(&p, &n)
        }
        WildcardKind::Nats => {
            !name.contains(|c: char| c == '\0' || c.is_whitespace())
                && !n.iter().any(|t| matches!(*t, "" | "*" | ">"))
                && nats_tokens(&p, &n)
        }
        WildcardKind::Amqp => amqp_words(&p, &n),
    }
}

// All three matchers are iterative: names come from brokers and users, and recursing per level
// overflows the stack.

fn mqtt_levels(p: &[&str], n: &[&str]) -> bool {
    for (i, level) in p.iter().enumerate() {
        // Also matches the parent: "a/#" matches "a".
        if *level == "#" {
            return true;
        }
        if !n.get(i).is_some_and(|name| *level == "+" || level == name) {
            return false;
        }
    }
    p.len() == n.len()
}

fn nats_tokens(p: &[&str], n: &[&str]) -> bool {
    for (i, token) in p.iter().enumerate() {
        let Some(name) = n.get(i) else {
            return false;
        };
        if *token == ">" {
            return true;
        }
        if *token != "*" && token != name {
            return false;
        }
    }
    p.len() == n.len()
}

/// Greedy glob match over words: only the last `#` ever needs to take more, so the work is at
/// most pattern words times name words.
fn amqp_words(p: &[&str], n: &[&str]) -> bool {
    let (mut i, mut j) = (0, 0);
    // Pattern position after the last `#`, and the name position it has consumed up to.
    let mut retry: Option<(usize, usize)> = None;
    while j < n.len() {
        match p.get(i) {
            Some(&"#") => {
                i += 1;
                retry = Some((i, j));
            }
            Some(&word) if word == "*" || word == n[j] => {
                i += 1;
                j += 1;
            }
            _ => {
                let Some((after, taken)) = retry else {
                    return false;
                };
                (i, j) = (after, taken + 1);
                retry = Some((after, taken + 1));
            }
        }
    }
    p[i.min(p.len())..].iter().all(|word| *word == "#")
}

/// Split `names` into those `pattern` matches and those it does not. Fails when the pattern
/// itself is invalid, so a typo is reported instead of "matches nothing".
pub fn preview<S: AsRef<str>>(
    kind: WildcardKind,
    pattern: &str,
    names: &[S],
) -> Result<WildcardPreview> {
    validate(kind, pattern)?;
    let mut out = WildcardPreview::default();
    for n in names {
        let n = n.as_ref();
        if matches(kind, pattern, n) {
            out.matched.push(n.to_owned());
        } else {
            out.unmatched.push(n.to_owned());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::WildcardKind::*;
    use super::*;

    #[test]
    fn mqtt_spec_examples() {
        assert!(matches(
            Mqtt,
            "sport/tennis/player1/#",
            "sport/tennis/player1"
        ));
        assert!(matches(
            Mqtt,
            "sport/tennis/player1/#",
            "sport/tennis/player1/ranking"
        ));
        assert!(matches(Mqtt, "sport/+", "sport/tennis"));
        assert!(!matches(Mqtt, "sport/+", "sport"));
        assert!(matches(Mqtt, "+/+", "/finance"));
        assert!(matches(Mqtt, "/+", "/finance"));
        assert!(!matches(Mqtt, "+", "/finance"));
        assert!(matches(Mqtt, "#", "a/b/c"));
        assert!(!matches(Mqtt, "a/b", "a/b/c"));
        assert!(!matches(Mqtt, "a/b/c", "a/b"));
    }

    #[test]
    fn mqtt_dollar_topics_need_an_explicit_prefix() {
        assert!(!matches(Mqtt, "#", "$SYS/broker/load"));
        assert!(!matches(Mqtt, "+/broker/load", "$SYS/broker/load"));
        assert!(matches(Mqtt, "$SYS/#", "$SYS/broker/load"));
    }

    #[test]
    fn mqtt_topic_names_with_wildcards_never_match() {
        assert!(!matches(Mqtt, "#", "a/+/b"));
        assert!(!matches(Mqtt, "a/+", "a/#"));
    }

    #[test]
    fn nats_subjects() {
        assert!(matches(Nats, "orders.*", "orders.new"));
        assert!(!matches(Nats, "orders.*", "orders.new.eu"));
        assert!(!matches(Nats, "orders.*", "orders"));
        assert!(matches(Nats, "orders.>", "orders.new.eu"));
        assert!(!matches(Nats, "orders.>", "orders"));
        assert!(matches(Nats, "*.new.>", "orders.new.eu.1"));
        assert!(matches(Nats, "a.b", "a.b"));
    }

    #[test]
    fn amqp_topic_exchange_examples() {
        // From the RabbitMQ tutorial: "*.orange.*" and "lazy.#".
        assert!(matches(Amqp, "*.orange.*", "quick.orange.rabbit"));
        assert!(!matches(Amqp, "*.orange.*", "quick.orange.male.rabbit"));
        assert!(matches(Amqp, "lazy.#", "lazy"));
        assert!(matches(Amqp, "lazy.#", "lazy.pink.rabbit"));
        assert!(matches(Amqp, "#", "anything.at.all"));
        assert!(matches(Amqp, "a.#.z", "a.z"));
        assert!(matches(Amqp, "a.#.z", "a.b.c.z"));
        assert!(!matches(Amqp, "a.#.z", "a.b.c"));
        assert!(!matches(Amqp, "*", "a.b"));
    }

    #[test]
    fn invalid_patterns_are_rejected() {
        for (k, p) in [
            (Mqtt, ""),
            (Mqtt, "a/#/b"),
            (Mqtt, "a/b#"),
            (Mqtt, "a+/b"),
            (Nats, "a..b"),
            (Nats, "a.>.b"),
            (Nats, "a.b>"),
            (Nats, "a. b"),
            (Amqp, "a.*b"),
            (Amqp, ".a"),
        ] {
            assert!(validate(k, p).is_err(), "{p:?} should be invalid");
            assert!(!matches(k, p, "a"), "{p:?} must not match");
        }
        assert!(validate(Mqtt, "/").is_ok());
        assert!(validate(Mqtt, "a/b c").is_ok());
        assert!(validate(Amqp, "#.a.#").is_ok());
    }

    #[test]
    fn preview_partitions_in_order_and_reports_bad_patterns() {
        let names = ["home/kitchen/temp", "home/kitchen/light", "office/temp"];
        let p = preview(Mqtt, "home/+/temp", &names).unwrap();
        assert_eq!(p.matched, ["home/kitchen/temp"]);
        assert_eq!(p.unmatched, ["home/kitchen/light", "office/temp"]);
        let e = preview(Mqtt, "home/#/temp", &names)
            .unwrap_err()
            .to_string();
        assert!(e.contains("last level"), "{e}");
    }

    #[test]
    fn repeated_hashes_do_not_backtrack_exponentially() {
        let pattern = format!("{}z", "#.".repeat(12));
        let name = vec!["a"; 100].join(".");
        let t = std::time::Instant::now();
        assert!(!matches(Amqp, &pattern, &name));
        assert!(t.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn very_deep_names_do_not_overflow_the_stack() {
        let deep = vec!["a"; 32_000].join(".");
        assert!(matches(Nats, &deep, &deep));
        let topic = vec!["a"; 32_000].join("/");
        assert!(matches(Mqtt, &topic, &topic));
    }

    #[test]
    fn published_names_are_checked() {
        for name in ["a b", "a.*", "a.>", "a..b", ".a", "a.", "a\0"] {
            assert!(!matches(Nats, ">", name), "{name:?}");
        }
        assert!(matches(Nats, "a.*", "a.b*"), "not a whole-token wildcard");
        assert!(!matches(Mqtt, "#", "a/\0"));
        assert!(matches(Amqp, "#", ""));
        assert!(!matches(Amqp, "*", ""));
        assert!(!matches(Amqp, "a.#", ""));
    }
}
