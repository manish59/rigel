//! Cleaning text that comes from a cluster or a kubeconfig before it reaches a terminal.

/// Characters that reorder or hide text on screen.
fn is_deceptive(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// One line of text with terminal escape sequences, control characters and
/// direction-override characters removed. Tabs are kept, newlines become spaces.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: parameters up to a final byte in 0x40..=0x7e.
                Some('[') => skip_csi(&mut chars),
                // OSC, DCS, SOS, PM, APC: a string up to BEL or ST.
                Some(']' | 'P' | 'X' | '^' | '_') => skip_string(&mut chars),
                _ => {}
            },
            '\u{9b}' => skip_csi(&mut chars),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => skip_string(&mut chars),
            '\t' => out.push('\t'),
            '\n' => out.push(' '),
            c if c.is_control() || is_deceptive(c) => {}
            c => out.push(c),
        }
    }
    out
}

fn skip_csi(chars: &mut impl Iterator<Item = char>) {
    for c in chars {
        if ('\x40'..='\x7e').contains(&c) {
            break;
        }
    }
}

fn skip_string(chars: &mut std::iter::Peekable<impl Iterator<Item = char>>) {
    while let Some(c) = chars.next() {
        if c == '\x07' || c == '\u{9c}' {
            break;
        }
        if c == '\x1b' && chars.peek() == Some(&'\\') {
            chars.next();
            break;
        }
    }
}

/// [`clean`], cut to at most `max` characters.
pub fn clean_message(s: &str, max: usize) -> String {
    let c = clean(s);
    match c.char_indices().nth(max) {
        Some((i, _)) => format!("{}...", &c[..i]),
        None => c,
    }
}

/// Printable characters that look like nothing at all.
fn is_blank(c: char) -> bool {
    matches!(
        c,
        '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}'
    )
}

/// Show `s` so that nothing in it is hidden: control, invisible and direction characters,
/// unusual spaces and backslashes are escaped, and text with spaces or quotes is quoted. For
/// approval prompts, where stripping would mislead.
pub fn visible(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut quote = s.is_empty();
    for c in s.chars() {
        if is_blank(c) {
            out.extend(c.escape_unicode());
            quote = true;
        } else if c == '\'' {
            out.push(c);
            quote = true;
        } else {
            // Escapes what is not printable, combining marks, `"` and `\`.
            let escaped = c.escape_debug();
            quote |= c == ' ' || escaped.len() > 1;
            out.extend(escaped);
        }
    }
    if quote { format!("\"{out}\"") } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_escape_sequences_and_controls() {
        assert_eq!(clean("\x1b[31mred\x1b[0m"), "red");
        assert_eq!(clean("a\x1b]52;c;ZXZpbA==\x07b"), "ab");
        assert_eq!(clean("a\x1b]0;title\x1b\\b"), "ab");
        assert_eq!(clean("a\u{9b}2Jb\rc\x08d\u{202e}e\nf\tg"), "abcde f\tg");
        assert_eq!(clean("trailing \x1b"), "trailing ");
    }

    #[test]
    fn approval_text_hides_nothing() {
        assert_eq!(visible("aws"), "aws");
        assert_eq!(visible("a b"), "\"a b\"");
        assert_eq!(visible("x\x1b[2K"), "\"x\\u{1b}[2K\"");
        assert!(visible("a\u{202e}b").contains("\\u{202e}"));
        for hidden in [
            '\u{ad}',
            '\u{a0}',
            '\u{2028}',
            '\u{2060}',
            '\u{fe0f}',
            '\u{e0041}',
            '\u{3164}',
            '\u{180e}',
        ] {
            let shown = visible(&format!("a{hidden}b"));
            assert!(!shown.contains(hidden) && shown.contains("\\u{"), "{shown}");
        }
        // A written backslash cannot pass for an escape.
        assert_eq!(visible("a\\u{202e}"), "\"a\\\\u{202e}\"");
        assert_eq!(visible("é-ü"), "é-ü");
    }

    #[test]
    fn long_messages_are_cut() {
        assert_eq!(clean_message("abcdef", 3), "abc...");
        assert_eq!(clean_message("ab", 3), "ab");
    }
}
