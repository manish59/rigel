//! The two names of the scripting API. `rigel` is Rigel's own name and the one
//! Rigel writes; `pm` is the same object, kept so Postman scripts run unchanged.
//!
//! [`to_pm`] rewrites `rigel.` to `pm.` in script text: for export to Postman
//! (which only knows `pm`) and for readers that parse script text written in
//! terms of `pm.` (summaries, coverage).
//!
//! It is a token-level rewrite, not a parser. It changes the identifier `rigel`
//! directly followed by `.` when it is not itself a member (`pm.rigel.send`
//! keeps its `rigel`) and not part of a longer name (`myrigel.x`). Text inside
//! string literals (`'...'`, `"..."`, JavaScript template literals) and comments
//! (`//` / `/* */` in JavaScript, `#` in Python) is left alone. Known limits: a
//! JavaScript regular-expression literal holding a quote can throw the string
//! tracking off for the rest of its line, code inside a template literal's
//! `${...}` is not rewritten, and an alias (`const r = rigel; r.test(...)`) is
//! not followed.

use std::borrow::Cow;

/// Rigel's own name for the scripting API.
pub const RIGEL: &str = "rigel";
/// The Postman-compatible name of the same object.
pub const PM: &str = "pm";

/// `code` with every `rigel.` API reference written as `pm.` (see the module
/// docs for what is and is not rewritten). `python` picks the comment syntax.
pub fn to_pm(code: &str, python: bool) -> Cow<'_, str> {
    to_pm_at(code, python).0
}

/// [`to_pm`], plus the byte offsets in `code` of each `rigel.` it rewrote (each
/// rewrite makes the text 3 bytes shorter), for mapping positions back.
pub fn to_pm_at(code: &str, python: bool) -> (Cow<'_, str>, Vec<usize>) {
    let mut at = Vec::new();
    if !code.contains("rigel.") {
        return (Cow::Borrowed(code), at);
    }
    let b = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut last = 0;
    let mut i = 0;
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80;
    while i < b.len() {
        let c = b[i];
        // Comments.
        if (python && c == b'#') || (!python && c == b'/' && b.get(i + 1) == Some(&b'/')) {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if !python && c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(b.len());
            continue;
        }
        // String literals (a JavaScript template literal is skipped whole).
        if c == b'"' || c == b'\'' || (!python && c == b'`') {
            i += 1;
            while i < b.len() && b[i] != c {
                // A plain string ends at a line end (unterminated: stop tracking).
                if b[i] == b'\n' && c != b'`' {
                    break;
                }
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
            continue;
        }
        if c == b'r' && b[i..].starts_with(b"rigel.") {
            let before = if i == 0 { None } else { Some(b[i - 1]) };
            let member_or_longer = before.is_some_and(|p| ident(p) || p == b'.');
            if !member_or_longer {
                out.push_str(&code[last..i]);
                out.push_str("pm.");
                at.push(i);
                i += "rigel.".len();
                last = i;
                continue;
            }
        }
        i += 1;
    }
    if at.is_empty() {
        return (Cow::Borrowed(code), at);
    }
    out.push_str(&code[last..]);
    (Cow::Owned(out), at)
}

#[cfg(test)]
mod tests {
    use super::to_pm;

    #[test]
    fn rewrites_the_api_name_only() {
        assert_eq!(
            to_pm("rigel.test('a', () => rigel.expect(1).to.eql(1));", false),
            "pm.test('a', () => pm.expect(1).to.eql(1));"
        );
        assert_eq!(to_pm("pm.test('x', f)", false), "pm.test('x', f)");
        // `pm.rigel` is a member; `rigel.rigel.send` keeps the inner one.
        assert_eq!(to_pm("pm.rigel.send('a')", false), "pm.rigel.send('a')");
        assert_eq!(to_pm("rigel.rigel.send('a')", false), "pm.rigel.send('a')");
        assert_eq!(
            to_pm("myrigel.x; _rigel.y; $rigel.z", false),
            "myrigel.x; _rigel.y; $rigel.z"
        );
        assert_eq!(
            to_pm("(rigel.db)\n[rigel.redis]", false),
            "(pm.db)\n[pm.redis]"
        );
    }

    #[test]
    fn leaves_strings_and_comments_alone() {
        assert_eq!(
            to_pm(
                r#"rigel.test("rigel.send works", () => {}); // rigel.x"#,
                false
            ),
            r#"pm.test("rigel.send works", () => {}); // rigel.x"#
        );
        assert_eq!(
            to_pm(
                "/* rigel.a */ rigel.b `rigel.c` 'it\\'s rigel.d' rigel.e",
                false
            ),
            "/* rigel.a */ pm.b `rigel.c` 'it\\'s rigel.d' pm.e"
        );
        assert_eq!(
            to_pm(
                "rigel.test('a', f)  # rigel.b\nx = 'rigel.c'\nrigel.d",
                true
            ),
            "pm.test('a', f)  # rigel.b\nx = 'rigel.c'\npm.d"
        );
        // `//` is floor division in Python, not a comment.
        assert_eq!(to_pm("a = 4 // 2; rigel.x", true), "a = 4 // 2; pm.x");
        // An unterminated string stops at the line end.
        assert_eq!(to_pm("x = 'oops\nrigel.y", true), "x = 'oops\npm.y");
    }

    #[test]
    fn reports_where_it_rewrote() {
        let (t, at) = super::to_pm_at("a; rigel.x('rigel.y'); rigel.z", false);
        assert_eq!(t, "a; pm.x('rigel.y'); pm.z");
        assert_eq!(at, vec![3, 23]);
    }

    #[test]
    fn unchanged_text_is_borrowed() {
        assert!(matches!(
            to_pm("pm.test('a', f)", false),
            std::borrow::Cow::Borrowed(_)
        ));
        assert!(matches!(
            to_pm("'rigel.x'", false),
            std::borrow::Cow::Borrowed(_)
        ));
    }
}
