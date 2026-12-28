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

/// Show `s` so that nothing in it is hidden: control and direction characters are escaped, and
/// text with spaces or quotes is quoted. For approval prompts, where stripping would mislead.
pub fn visible(s: &str) -> String {
    let needs_quotes = s.is_empty()
        || s.chars().any(|c| {
            c.is_whitespace() || c.is_control() || is_deceptive(c) || c == '"' || c == '\''
        });
    if !needs_quotes {
        return s.to_owned();
    }
    let mut out = String::from("\"");
    for c in s.chars() {
        if c.is_control() || is_deceptive(c) || c == '"' {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out.push('"');
    out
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
    }

    #[test]
    fn long_messages_are_cut() {
        assert_eq!(clean_message("abcdef", 3), "abc...");
        assert_eq!(clean_message("ab", 3), "ab");
    }
}
