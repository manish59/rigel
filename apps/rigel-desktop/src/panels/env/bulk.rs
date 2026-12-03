//! Bulk edit for variable tables.
//!
//! One variable per line: `key: value`. A disabled row starts with `// `, a
//! secret row with `@secret `. Secret values show as the mask; leaving the
//! mask in place keeps the stored value.

use rigel_app_core::state::variables::MASK;
use rigel_model::Variable;

/// Render variables as bulk text (secret values masked).
pub fn to_bulk(vars: &[Variable]) -> String {
    let mut out = String::new();
    for (i, v) in vars.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if !v.enabled {
            out.push_str("// ");
        }
        if v.secret {
            out.push_str("@secret ");
        }
        out.push_str(&v.key);
        out.push_str(": ");
        out.push_str(if v.secret && !v.value.is_empty() {
            MASK
        } else {
            &v.value
        });
    }
    out
}

/// Parse bulk text. `old` supplies the real value of a secret whose text is
/// still the mask.
pub fn from_bulk(text: &str, old: &[Variable]) -> Vec<Variable> {
    let mut out = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.trim().is_empty() {
            continue;
        }
        let (enabled, body) = match line.trim_start().strip_prefix("//") {
            Some(rest) => (false, rest.trim_start()),
            None => (true, line.trim_start()),
        };
        let (secret, body) = match body.strip_prefix("@secret") {
            Some(rest) if rest.starts_with(char::is_whitespace) => (true, rest.trim_start()),
            _ => (false, body),
        };
        let (key, value) = match body.find(':') {
            Some(i) => {
                let v = &body[i + 1..];
                (body[..i].trim(), v.strip_prefix(' ').unwrap_or(v))
            }
            None => (body.trim(), ""),
        };
        if key.is_empty() {
            continue;
        }
        let value = if secret && value == MASK {
            old.iter()
                .find(|o| o.key == key)
                .map(|o| o.value.clone())
                .unwrap_or_default()
        } else {
            value.to_owned()
        };
        // Choices and notes are not part of the text form: keep them by name.
        let prev = old.iter().find(|o| o.key == key);
        out.push(Variable {
            description: prev.and_then(|o| o.description.clone()),
            key: key.to_owned(),
            value,
            secret,
            enabled,
            choices: prev.map(|o| o.choices.clone()).unwrap_or_default(),
            multi: prev.is_some_and(|o| o.multi),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(k: &str, val: &str, secret: bool, enabled: bool) -> Variable {
        Variable {
            description: Default::default(),
            key: k.into(),
            value: val.into(),
            secret,
            enabled,
            ..Default::default()
        }
    }

    #[test]
    fn round_trip_with_flags() {
        let vars = vec![
            v("host", "https://x.io:8080", false, true),
            v("old", "1", false, false),
            v("token", "s3cret", true, true),
            v("empty", "", false, true),
        ];
        let text = to_bulk(&vars);
        assert!(!text.contains("s3cret"));
        assert_eq!(from_bulk(&text, &vars), vars);
    }

    #[test]
    fn editing_secret_replaces_value() {
        let old = vec![v("token", "a", true, true)];
        let got = from_bulk("@secret token: brand-new", &old);
        assert_eq!(got[0].value, "brand-new");
        assert!(got[0].secret);
    }

    #[test]
    fn tolerant_parsing() {
        let got = from_bulk("\n  a:1\r\n// b : 2\nnovalue\n: x\n", &[]);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0], v("a", "1", false, true));
        assert_eq!(got[1], v("b", "2", false, false));
        assert_eq!(got[2], v("novalue", "", false, true));
    }
}
