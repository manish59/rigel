//! String-literal escaping for each target language.

/// How control characters are written in a double-quoted literal.
#[derive(Clone, Copy)]
pub(crate) enum Ctl {
    /// `\u00XX` (Python, JS, Go, Java, Kotlin, C#).
    U4,
    /// `\u{X}` (Rust, Swift, Dart).
    UBrace,
}

/// Double-quoted literal with C-style escapes. `dollar` escapes `$`
/// (Kotlin, Dart, where `$name` interpolates).
pub(crate) fn dq(s: &str, ctl: Ctl, dollar: bool) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '$' if dollar => o.push_str("\\$"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => match ctl {
                Ctl::U4 => o.push_str(&format!("\\u{:04x}", c as u32)),
                Ctl::UBrace => o.push_str(&format!("\\u{{{:x}}}", c as u32)),
            },
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// POSIX shell single-quoted literal.
pub(crate) fn sh(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Escape `"` for the Windows C runtime argv parser (`\"`, with the
/// backslashes before it doubled). Trailing backslashes are doubled when
/// the argument contains whitespace, since the runtime then sees it quoted.
pub(crate) fn msvcrt(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    let mut backslashes = 0usize;
    for c in s.chars() {
        match c {
            '\\' => {
                backslashes += 1;
                o.push('\\');
            }
            '"' => {
                o.push_str(&"\\".repeat(backslashes + 1));
                o.push('"');
                backslashes = 0;
            }
            c => {
                o.push(c);
                backslashes = 0;
            }
        }
    }
    if s.contains([' ', '\t']) {
        o.push_str(&"\\".repeat(backslashes));
    }
    o
}

/// PowerShell single-quoted literal (curly quotes also delimit strings).
pub(crate) fn ps(s: &str) -> String {
    let mut o = String::from("'");
    for c in s.chars() {
        match c {
            '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' => {
                o.push(c);
                o.push(c);
            }
            c => o.push(c),
        }
    }
    o.push('\'');
    o
}

/// Whether `s` can sit inside a `cmd.exe` double-quoted argument. A `"`
/// flips cmd's quote state (exposing `& | < >`) and line breaks end the
/// command, so neither can be escaped reliably.
pub(crate) fn cmd_safe(s: &str) -> bool {
    !s.contains(['"', '\r', '\n', '\0'])
}

/// `cmd.exe` double-quoted argument (batch-file conventions: `%` doubled).
/// Callers must check [`cmd_safe`] first; unsafe characters are dropped.
pub(crate) fn cmd(s: &str) -> String {
    let mut o = String::from("\"");
    let mut backslashes = 0usize;
    for c in s.chars() {
        match c {
            '\\' => {
                backslashes += 1;
                o.push('\\');
            }
            '"' | '\r' | '\n' | '\0' => backslashes = 0,
            '%' => {
                o.push_str("%%");
                backslashes = 0;
            }
            c => {
                o.push(c);
                backslashes = 0;
            }
        }
    }
    o.push_str(&"\\".repeat(backslashes));
    o.push('"');
    o
}

/// Single-quoted literal for PHP and Ruby (only `\` and `'` are special).
pub(crate) fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Make a multipart `Content-Disposition` parameter safe (browser rules).
pub(crate) fn disp(s: &str) -> String {
    s.replace('"', "%22")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}
