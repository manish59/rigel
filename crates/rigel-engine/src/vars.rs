//! `{{variable}}` interpolation and dynamic variables.

use rigel_script::VariableScopes;

mod dynamic;

pub use dynamic::NAMES as DYNAMIC_NAMES;
pub(crate) use dynamic::{Draw, generate as generate_dynamic};

/// Maximum nesting depth when a variable's value contains more variables.
const MAX_DEPTH: usize = 10;

/// Replace `{{name}}` with its value from `vars`. Unknown names are left
/// untouched so the user can see what failed to resolve. Values may
/// reference other variables (up to [`MAX_DEPTH`] levels).
///
/// Each call has a budget ([`MAX_SUBSTITUTIONS`], [`MAX_OUTPUT_BYTES`]); once
/// exhausted, remaining `{{…}}` tokens are left literal.
pub fn interpolate(text: &str, vars: &VariableScopes) -> String {
    if text.contains("{%")
        && let Some(out) = crate::template::render_blocks(text, vars)
    {
        return out;
    }
    if !text.contains("{{") {
        return text.to_owned();
    }
    let mut budget = Budget {
        substitutions: MAX_SUBSTITUTIONS,
        bytes: MAX_OUTPUT_BYTES,
    };
    let mut out = String::with_capacity(text.len());
    interpolate_depth(text, vars, 0, &mut budget, &mut out);
    out
}

/// Maximum variable substitutions per [`interpolate`] call.
const MAX_SUBSTITUTIONS: usize = 10_000;
/// Maximum output size per [`interpolate`] call.
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

struct Budget {
    substitutions: usize,
    bytes: usize,
}

impl Budget {
    fn exhausted(&self) -> bool {
        self.substitutions == 0 || self.bytes == 0
    }
}

/// Append `s` to `out`, charging the byte budget (literal text is always
/// kept, but the budget saturates at zero).
fn emit(out: &mut String, s: &str, budget: &mut Budget) {
    out.push_str(s);
    budget.bytes = budget.bytes.saturating_sub(s.len());
}

fn interpolate_depth(
    text: &str,
    vars: &VariableScopes,
    depth: usize,
    budget: &mut Budget,
    out: &mut String,
) {
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        if budget.exhausted() {
            break;
        }
        emit(out, &rest[..start], budget);
        let after = &rest[start + 2..];
        let Some(end) = find_close(after) else {
            emit(out, &rest[start..], budget);
            return;
        };
        let name = after[..end].trim();
        // `{{` inside the name means the first `{{` was literal text.
        if name.is_empty() || name.contains("{{") || !braces_balanced(name) {
            emit(out, "{{", budget);
            rest = after;
            continue;
        }
        match lookup(name, vars) {
            Some(value) => {
                budget.substitutions -= 1;
                if depth < MAX_DEPTH {
                    interpolate_depth(&value, vars, depth + 1, budget, out);
                } else {
                    emit(out, &value, budget);
                }
            }
            None => {
                emit(out, "{{", budget);
                emit(out, &after[..end], budget);
                emit(out, "}}", budget);
            }
        }
        rest = &after[end + 2..];
    }
    // Remaining text (including unexpanded tokens when the budget ran out).
    emit(out, rest, budget);
}

/// Byte offset in `after` (the text following `{{`) of the closing `}}`.
/// Braces inside the expression (dict literals such as `{"a": 1}`) and
/// quoted strings inside them are skipped, so `{{ {"a":1}|tojson }}` closes
/// at the end. Falls back to the first `}}` when the braces never balance.
pub(crate) fn find_close(after: &str) -> Option<usize> {
    match scan_braces(after, true) {
        Scan::Close(i) => Some(i),
        _ => after.find("}}"),
    }
}

/// True when every `}` in `name` closes an earlier `{` (quotes inside
/// braces are skipped) and no brace is left open.
pub(crate) fn braces_balanced(name: &str) -> bool {
    matches!(scan_braces(name, false), Scan::End(0))
}

enum Scan {
    /// A `}}` at depth zero starts here.
    Close(usize),
    /// A `}` with no matching `{`.
    Stray,
    /// Reached the end at this depth.
    End(usize),
}

fn scan_braces(text: &str, stop_at_close: bool) -> Scan {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 1;
            } else if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' if depth > 0 => quote = Some(b),
                b'{' => depth += 1,
                b'}' if depth > 0 => depth -= 1,
                b'}' if stop_at_close && bytes.get(i + 1) == Some(&b'}') => {
                    return Scan::Close(i);
                }
                b'}' => return Scan::Stray,
                _ => {}
            }
        }
        i += 1;
    }
    Scan::End(depth)
}

fn lookup(name: &str, vars: &VariableScopes) -> Option<String> {
    if let Some(dynamic) = name.strip_prefix('$') {
        return dynamic_var(dynamic);
    }
    vars.resolve(name)
        .map(str::to_owned)
        .or_else(|| crate::template::eval_expression(name, vars))
}

fn random_u128() -> u128 {
    crate::template::seeded_u128().unwrap_or_else(|| uuid::Uuid::new_v4().as_u128())
}

/// Postman-style dynamic variables (`{{$guid}}`, `{{$randomEmail}}`, ...).
/// [`DYNAMIC_NAMES`] lists every supported name. Values come from the run's
/// seeded stream when there is one (`--seed`), so seeded runs repeat.
pub fn dynamic_var(name: &str) -> Option<String> {
    let now_ms = crate::template::current_now_ms();
    Some(match name {
        "guid" | "randomUUID" => match crate::template::seeded_u128() {
            // Version 4, variant 1 bits set so seeded ids are valid UUIDs.
            Some(bits) => uuid::Builder::from_random_bytes(bits.to_be_bytes())
                .into_uuid()
                .to_string(),
            None => uuid::Uuid::new_v4().to_string(),
        },
        "runId" => crate::template::current_run_id()?,
        "timestamp" => now_ms.div_euclid(1000).to_string(),
        "isoTimestamp" => iso8601(now_ms),
        _ if DYNAMIC_NAMES.contains(&name) => {
            // One draw from the (possibly seeded) stream seeds this value.
            let mut rng = dynamic::SplitMix(random_u128() as u64);
            dynamic::generate(name, &mut rng, now_ms)?
        }
        _ => return None,
    })
}

/// Format milliseconds since the Unix epoch as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
pub(crate) fn iso8601(ms: i64) -> String {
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
    fn dict_literals_inside_braces() {
        let v = scopes();
        assert_eq!(interpolate(r#"{{ {"a":1}|tojson }}"#, &v), r#"{"a":1}"#);
        assert_eq!(
            interpolate(r#"x {{ {"a":{"b":"}}"}}|tojson }} {{id}}"#, &v),
            r#"x {"a":{"b":"}}"}} 42"#
        );
        // Stray closing braces still leave the token literal.
        assert_eq!(interpolate("{{ a } }}", &v), "{{ a } }}");
    }

    #[test]
    fn self_reference_terminates() {
        let mut v = VariableScopes::default();
        v.local.insert("a".into(), "x{{a}}".into());
        let out = interpolate("{{a}}", &v);
        assert!(out.starts_with("xxxxxxxxxx"));
    }

    #[test]
    fn exponential_expansion_is_bounded() {
        let mut v = VariableScopes::default();
        v.local
            .insert("a".into(), "{{a}}{{a}}{{a}}{{a}}{{a}}{{a}}".into());
        let start = std::time::Instant::now();
        let out = interpolate("{{a}}", &v);
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        assert!(out.len() <= MAX_OUTPUT_BYTES);
        assert!(out.contains("{{a}}"));
    }

    #[test]
    fn substitution_count_is_bounded() {
        let mut v = VariableScopes::default();
        v.local.insert("x".into(), "y".into());
        let out = interpolate(&"{{x}}".repeat(MAX_SUBSTITUTIONS + 5), &v);
        assert_eq!(out.matches('y').count(), MAX_SUBSTITUTIONS);
        assert_eq!(out.matches("{{x}}").count(), 5);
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
