//! Wildcard matching for MQTT topic filters, NATS subjects and AMQP topic-exchange binding
//! keys, with a preview that shows which sample names a pattern would catch. Pure functions:
//! nothing here touches a broker.

use serde::Serialize;

use crate::{MessagingError, Result};

/// Longest pattern or name accepted (the MQTT limit).
const MAX_LEN: usize = 65_535;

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
    if pattern.len() > MAX_LEN {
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

/// True when `name` matches `pattern` under `kind`'s rules. Invalid patterns and, for MQTT,
/// topic names that contain wildcards never match.
pub fn matches(kind: WildcardKind, pattern: &str, name: &str) -> bool {
    if validate(kind, pattern).is_err() || name.is_empty() || name.len() > MAX_LEN {
        return false;
    }
    let p: Vec<&str> = pattern.split(kind.sep()).collect();
    let n: Vec<&str> = name.split(kind.sep()).collect();
    match kind {
        WildcardKind::Mqtt => {
            if n.iter().any(|l| l.contains('+') || l.contains('#')) {
                return false;
            }
            // `$SYS/...` topics are not matched by a leading wildcard.
            if name.starts_with('$') && (p[0] == "+" || p[0] == "#") {
                return false;
            }
            mqtt_levels(&p, &n)
        }
        WildcardKind::Nats => nats_tokens(&p, &n),
        WildcardKind::Amqp => amqp_words(&p, &n),
    }
}

fn mqtt_levels(p: &[&str], n: &[&str]) -> bool {
    match (p.first(), n.first()) {
        (Some(&"#"), _) => true,
        (Some(&"+"), Some(_)) => mqtt_levels(&p[1..], &n[1..]),
        (Some(a), Some(b)) if a == b => mqtt_levels(&p[1..], &n[1..]),
        // "a/#" also matches "a".
        (Some(a), None) => *a == "#",
        (None, None) => true,
        _ => false,
    }
}

fn nats_tokens(p: &[&str], n: &[&str]) -> bool {
    match (p.first(), n.first()) {
        (Some(&">"), Some(_)) => true,
        (Some(&"*"), Some(_)) => nats_tokens(&p[1..], &n[1..]),
        (Some(a), Some(b)) if a == b => nats_tokens(&p[1..], &n[1..]),
        (None, None) => true,
        _ => false,
    }
}

fn amqp_words(p: &[&str], n: &[&str]) -> bool {
    match p.first() {
        None => n.is_empty(),
        Some(&"#") => (0..=n.len()).any(|skip| amqp_words(&p[1..], &n[skip..])),
        Some(&"*") => !n.is_empty() && amqp_words(&p[1..], &n[1..]),
        Some(a) => n.first() == Some(a) && amqp_words(&p[1..], &n[1..]),
    }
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
}
