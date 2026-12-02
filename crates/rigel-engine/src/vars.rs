//! `{{variable}}` interpolation and dynamic variables.

use std::time::{SystemTime, UNIX_EPOCH};

use rigel_script::VariableScopes;

/// Maximum nesting depth when a variable's value contains more variables.
const MAX_DEPTH: usize = 10;

/// Replace `{{name}}` with its value from `vars`. Unknown names are left
/// untouched so the user can see what failed to resolve. Values may
/// reference other variables (up to [`MAX_DEPTH`] levels).
pub fn interpolate(text: &str, vars: &VariableScopes) -> String {
    interpolate_depth(text, vars, 0)
}

fn interpolate_depth(text: &str, vars: &VariableScopes, depth: usize) -> String {
    if !text.contains("{{") {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = after[..end].trim();
        // `{{` inside the name means the first `{{` was literal text.
        if name.is_empty() || name.contains("{{") || name.contains('}') {
            out.push_str("{{");
            rest = after;
            continue;
        }
        match lookup(name, vars) {
            Some(value) if depth < MAX_DEPTH => {
                out.push_str(&interpolate_depth(&value, vars, depth + 1))
            }
            Some(value) => out.push_str(&value),
            None => {
                out.push_str("{{");
                out.push_str(&after[..end]);
                out.push_str("}}");
            }
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

fn lookup(name: &str, vars: &VariableScopes) -> Option<String> {
    if let Some(dynamic) = name.strip_prefix('$') {
        return dynamic_var(dynamic);
    }
    vars.resolve(name).map(str::to_owned)
}

fn random_u128() -> u128 {
    uuid::Uuid::new_v4().as_u128()
}

/// Postman-style dynamic variables (`{{$guid}}` etc.).
pub fn dynamic_var(name: &str) -> Option<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Some(match name {
        "guid" | "randomUUID" => uuid::Uuid::new_v4().to_string(),
        "timestamp" => now.as_secs().to_string(),
        "isoTimestamp" => iso8601(now.as_millis() as i64),
        "randomInt" => (random_u128() % 1001).to_string(),
        "randomBoolean" => random_u128().is_multiple_of(2).to_string(),
        "randomAlphaNumeric" => {
            const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
            (CHARS[(random_u128() % CHARS.len() as u128) as usize] as char).to_string()
        }
        _ => return None,
    })
}

/// Format milliseconds since the Unix epoch as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
fn iso8601(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes() -> VariableScopes {
        let mut v = VariableScopes::default();
        v.globals.insert("host".into(), "global.example".into());
        v.environment.insert("host".into(), "env.example".into());
        v.environment
            .insert("base".into(), "https://{{host}}/v1".into());
        v.local.insert("id".into(), "42".into());
        v
    }

    #[test]
    fn precedence_and_nesting() {
        let v = scopes();
        assert_eq!(
            interpolate("{{base}}/users/{{ id }}", &v),
            "https://env.example/v1/users/42"
        );
    }

    #[test]
    fn unknown_and_malformed_are_kept() {
        let v = scopes();
        assert_eq!(
            interpolate("{{missing}} {{ }} {{id", &v),
            "{{missing}} {{ }} {{id"
        );
        assert_eq!(interpolate("{{{{id}}}}", &v), "{{42}}");
    }

    #[test]
    fn self_reference_terminates() {
        let mut v = VariableScopes::default();
        v.local.insert("a".into(), "x{{a}}".into());
        let out = interpolate("{{a}}", &v);
        assert!(out.starts_with("xxxxxxxxxx"));
    }

    #[test]
    fn dynamic_vars() {
        let v = VariableScopes::default();
        assert_eq!(interpolate("{{$guid}}", &v).len(), 36);
        assert!(interpolate("{{$timestamp}}", &v).parse::<u64>().unwrap() > 1_600_000_000);
        assert!(interpolate("{{$randomInt}}", &v).parse::<u32>().unwrap() <= 1000);
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(1_709_210_096_789), "2024-02-29T12:34:56.789Z");
    }
}
