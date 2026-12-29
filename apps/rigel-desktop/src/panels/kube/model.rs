//! Pure parts of the Kubernetes window: bounded line buffers, command splitting, the shell
//! command to copy, and filtering. No UI, no I/O.

use std::collections::VecDeque;

use rigel_k8s::sanitize::clean;
use rigel_k8s::{Error, PodRow};

/// Most lines kept of one log or command output.
pub const MAX_LINES: usize = 10_000;
/// Most bytes of text kept of one log or command output.
pub const MAX_BYTES: usize = 4 * 1024 * 1024;
/// Most bytes of one line of command output (log lines are already cut by the library).
const MAX_LINE: usize = 64 * 1024;

/// What a line is, for its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineKind {
    /// A plain line.
    #[default]
    Plain,
    /// Matched the grep expression.
    Matched,
    /// Standard error.
    Stderr,
    /// Something Rigel says about the stream.
    Note,
}

/// One kept line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Pod name, when several pods are shown.
    pub prefix: Option<String>,
    /// The text, already free of control characters.
    pub text: String,
    /// What it is.
    pub kind: LineKind,
}

impl Line {
    /// A line without a prefix.
    pub fn new(text: impl Into<String>, kind: LineKind) -> Self {
        Self {
            prefix: None,
            text: text.into(),
            kind,
        }
    }

    /// As copied to the clipboard.
    pub fn plain(&self) -> String {
        match &self.prefix {
            Some(p) => format!("[{p}] {}", self.text),
            None => self.text.clone(),
        }
    }

    fn size(&self) -> usize {
        self.text.len() + self.prefix.as_ref().map_or(0, String::len)
    }
}

/// The newest lines, bounded in number and bytes.
#[derive(Debug, Default)]
pub struct Lines {
    rows: VecDeque<Line>,
    bytes: usize,
    dropped: usize,
}

impl Lines {
    /// Append, dropping the oldest lines past the limits.
    pub fn push(&mut self, line: Line) {
        self.bytes += line.size();
        self.rows.push_back(line);
        while self.rows.len() > MAX_LINES || (self.bytes > MAX_BYTES && self.rows.len() > 1) {
            let Some(old) = self.rows.pop_front() else {
                break;
            };
            self.bytes -= old.size();
            self.dropped += 1;
        }
    }

    /// Forget everything.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Lines kept.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Line `ix`, oldest first.
    pub fn get(&self, ix: usize) -> Option<&Line> {
        self.rows.get(ix)
    }

    /// Lines dropped to stay within the limits.
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// The number of line `ix` that stays the same when older lines are dropped.
    pub fn number(&self, ix: usize) -> usize {
        self.dropped + ix
    }

    /// Where the line numbered `number` is now, if it is still kept.
    pub fn position(&self, number: usize) -> Option<usize> {
        number
            .checked_sub(self.dropped)
            .filter(|ix| *ix < self.rows.len())
    }

    /// Everything kept, for the clipboard.
    pub fn text(&self) -> String {
        let mut out = String::with_capacity(self.bytes + self.rows.len());
        for l in &self.rows {
            out.push_str(&l.plain());
            out.push('\n');
        }
        out
    }
}

/// Turns the byte chunks of one output stream into cleaned lines.
#[derive(Debug, Default)]
pub struct Splitter {
    partial: Vec<u8>,
}

impl Splitter {
    /// Add bytes; complete (or over-long) lines go to `out`.
    pub fn push(&mut self, bytes: &[u8], kind: LineKind, out: &mut Lines) {
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            let (body, end) = match part.strip_suffix(b"\n") {
                Some(body) => (body, true),
                None => (part, false),
            };
            let room = MAX_LINE.saturating_sub(self.partial.len());
            self.partial
                .extend_from_slice(&body[..body.len().min(room)]);
            if end {
                self.flush(kind, out);
            }
        }
    }

    /// Emit a last line that had no newline.
    pub fn finish(&mut self, kind: LineKind, out: &mut Lines) {
        if !self.partial.is_empty() {
            self.flush(kind, out);
        }
    }

    fn flush(&mut self, kind: LineKind, out: &mut Lines) {
        let text = String::from_utf8_lossy(&self.partial);
        out.push(Line::new(clean(text.trim_end_matches('\r')), kind));
        self.partial.clear();
    }
}

/// Split a command into arguments: spaces separate, single and double quotes group, a
/// backslash escapes the next character (outside single quotes). No variables, pipes or
/// globbing: the command is run directly, not through a shell.
pub fn split_command(text: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => word.push(c),
            (_, '\\') => {
                let Some(next) = chars.next() else {
                    return Err("The command ends with a backslash.".into());
                };
                // Inside double quotes only \" and \\ are escapes.
                if quote == Some('"') && !matches!(next, '"' | '\\') {
                    word.push('\\');
                }
                word.push(next);
                started = true;
            }
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return Err("A quote is not closed.".into());
    }
    if started {
        args.push(word);
    }
    if args.is_empty() {
        return Err("Enter a command to run.".into());
    }
    Ok(args)
}

/// Quote one word for a shell. Names come from a kubeconfig or a cluster, so anything
/// unusual is quoted.
fn shell_word(word: &str, windows: bool) -> String {
    let plain = !word.is_empty()
        && !word.starts_with('-')
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/@-".contains(c));
    // PowerShell would read a leading `@` as splatting.
    if plain && !word.starts_with('@') {
        return word.to_owned();
    }
    let escaped = if windows {
        // PowerShell also ends a single-quoted string at typographic quotes.
        word.chars()
            .flat_map(|c| {
                let twice = matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}');
                std::iter::repeat_n(c, if twice { 2 } else { 1 })
            })
            .collect()
    } else {
        word.replace('\'', "'\\''")
    };
    format!("'{escaped}'")
}

/// A name that could show as something other than what it is, or end a line in a terminal.
fn hides_something(word: &str) -> bool {
    word.contains('\t') || clean(word) != word
}

/// The command that opens an interactive shell in a terminal, or why none is offered.
pub fn shell_command(
    profile: &str,
    context: &str,
    namespace: &str,
    pod: &str,
    container: Option<&str>,
    windows: bool,
) -> Result<String, String> {
    if [profile, context, namespace, pod]
        .into_iter()
        .chain(container)
        .any(hides_something)
    {
        return Err(
            "A name here contains control or direction characters, so no shell command is offered."
                .into(),
        );
    }
    let q = |w: &str| shell_word(w, windows);
    let mut out = format!(
        "rigel k8s shell {} --profile {} --kube-context={} -n {}",
        q(pod),
        q(profile),
        q(context),
        q(namespace)
    );
    if let Some(c) = container {
        out.push_str(&format!(" -c {}", q(c)));
    }
    Ok(out)
}

/// Remove advice about command-line commands from a library message: a window has its own
/// controls for the same things.
pub fn without_cli_advice(message: &str) -> String {
    let mut out = message.to_owned();
    while let Some(at) = ["(see `rigel ", "(use --", "(`rigel "]
        .iter()
        .find_map(|start| out.find(start))
    {
        let end = out[at..].find(')').map_or(out.len(), |e| at + e + 1);
        let from = out[..at].trim_end().len();
        out.replace_range(from..end, "");
    }
    // "... choose one (`rigel k8s use <context>`)" is handled above; anything left that
    // still names a command is cut where its sentence starts.
    if let Some(at) = out.find("`rigel ") {
        let from = out[..at].rfind([':', '.', ';']).unwrap_or(at);
        out.truncate(from);
    }
    out
}

/// A library error as the window says it.
pub fn window_text(error: &Error) -> String {
    match error {
        Error::NotAllowed(m) if m.contains("read-only") => {
            "This profile is read-only. Turn on \"Allow changes\" above.".into()
        }
        Error::NotAllowed(_) => {
            "Exec and port-forward are off for this profile. Turn on \"Allow exec\" above.".into()
        }
        other => without_cli_advice(&other.to_string()),
    }
}

/// What an empty list says.
pub fn empty_text(what: &str, selector: &str) -> String {
    if selector.is_empty() {
        format!("No {what} in this namespace.")
    } else {
        format!("No {what} match the label selector {selector} in this namespace.")
    }
}

/// Indices of the pods whose name, status or node contains `filter` (any case).
pub fn filter_pods(rows: &[PodRow], filter: &str) -> Vec<usize> {
    let needle = filter.trim().to_lowercase();
    rows.iter()
        .enumerate()
        .filter(|(_, r)| {
            needle.is_empty()
                || [&r.name, &r.status]
                    .into_iter()
                    .chain(r.node.iter())
                    .any(|f| f.to_lowercase().contains(&needle))
        })
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_bounded_by_count_and_bytes() {
        let mut l = Lines::default();
        for i in 0..MAX_LINES + 5 {
            l.push(Line::new(i.to_string(), LineKind::Plain));
        }
        assert_eq!((l.len(), l.dropped()), (MAX_LINES, 5));
        assert_eq!(l.get(0).unwrap().text, "5");
        l.clear();
        for _ in 0..100 {
            l.push(Line::new("x".repeat(MAX_LINE), LineKind::Plain));
        }
        assert_eq!(l.len(), MAX_BYTES / MAX_LINE);
    }

    #[test]
    fn output_is_split_cleaned_and_cut() {
        let mut lines = Lines::default();
        let mut s = Splitter::default();
        s.push(b"a\x1b[31mb\r\nc", LineKind::Plain, &mut lines);
        s.push(b"d\n", LineKind::Plain, &mut lines);
        s.push(&vec![b'x'; MAX_LINE * 3], LineKind::Plain, &mut lines);
        s.finish(LineKind::Plain, &mut lines);
        assert_eq!(lines.get(0).unwrap().text, "ab");
        assert_eq!(lines.get(1).unwrap().text, "cd");
        assert_eq!(lines.get(2).unwrap().text.len(), MAX_LINE);
    }

    #[test]
    fn commands_split_like_a_shell() {
        let ok = |t: &str| split_command(t).unwrap();
        assert_eq!(ok("ls  -l /tmp"), ["ls", "-l", "/tmp"]);
        assert_eq!(ok("sh -c 'a | b' \"\""), ["sh", "-c", "a | b", ""]);
        assert_eq!(ok(r#"echo "a \" \n" b\ c"#), ["echo", r#"a " \n"#, "b c"]);
        assert!(split_command("  ").is_err());
        assert!(split_command("echo 'x").is_err());
    }

    #[test]
    fn the_shell_command_quotes_hostile_names() {
        assert_eq!(
            shell_command("dev", "kind-a", "shop", "web-1", Some("app"), false).unwrap(),
            "rigel k8s shell web-1 --profile dev --kube-context=kind-a -n shop -c app"
        );
        let c = shell_command("dev", "a'; rm -rf ~ #", "shop", "web-1", None, false).unwrap();
        assert!(c.contains(r"--kube-context='a'\''; rm -rf ~ #'"), "{c}");
        let c = shell_command("dev", "a'b", "shop", "web-1", None, true).unwrap();
        assert!(c.contains("--kube-context='a''b'"), "{c}");
    }

    #[test]
    fn no_shell_command_for_names_that_hide_something() {
        for bad in [
            "a\nrm -rf ~",
            "a\u{1b}[2J",
            "a\tb",
            "a\u{202e}b",
            "a\u{2066}b",
        ] {
            for windows in [false, true] {
                assert!(shell_command("dev", bad, "shop", "web-1", None, windows).is_err());
                assert!(shell_command("dev", "c", "shop", "web-1", Some(bad), windows).is_err());
            }
        }
    }

    #[test]
    fn a_kept_line_keeps_its_number_when_older_ones_go() {
        let mut l = Lines::default();
        for i in 0..MAX_LINES {
            l.push(Line::new(i.to_string(), LineKind::Plain));
        }
        let number = l.number(10);
        for _ in 0..4 {
            l.push(Line::new("new", LineKind::Plain));
        }
        assert_eq!(l.position(number), Some(6));
        assert_eq!(l.get(6).unwrap().text, "10");
        assert_eq!(l.position(l.dropped() - 1), None);
    }

    #[test]
    fn an_empty_list_names_the_selector() {
        assert_eq!(empty_text("pods", ""), "No pods in this namespace.");
        assert!(empty_text("pods", "app=web").contains("label selector app=web"));
    }

    #[test]
    fn library_advice_about_commands_is_removed() {
        for (given, said) in [
            (
                "no context named \"x\" (see `rigel k8s contexts`)",
                "no context named \"x\"",
            ),
            (
                "a profile named \"x\" already exists (use --replace)",
                "a profile named \"x\" already exists",
            ),
            (
                "no current context: choose one (`rigel k8s use <context>`)",
                "no current context: choose one",
            ),
            ("plain (text)", "plain (text)"),
        ] {
            assert_eq!(without_cli_advice(given), said);
        }
        let off = window_text(&Error::NotAllowed("... `rigel k8s profile set`".into()));
        assert!(!off.contains("rigel"), "{off}");
    }
}
