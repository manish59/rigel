//! A static look at Python scripts (ADR 0046): imports the sandbox refuses and calls to
//! `open(`, found before anything runs. Deliberately simple and conservative: strings and
//! comments are blanked first, so text inside them never matches, and only plain `import x`,
//! `from x import ...` and `open(` statements are reported. Dynamic imports are left to the
//! run-time error, which lists the allowed modules too.

use rigel_model::{PYTHON_RIGEL_MODULES, PYTHON_STD_MODULES};

/// What a script does that the sandbox refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Finding {
    /// `import name` or `from name import ...` of a module the sandbox does not provide.
    Import(String),
    /// A call to `open(`: there is no file access.
    Open,
}

/// One finding with its 1-based line in the script and that line's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hit {
    pub line: usize,
    pub text: String,
    pub finding: Finding,
}

/// Imports and `open(` calls in `code` that the sandbox refuses.
pub(crate) fn scan(code: &str) -> Vec<Hit> {
    let masked = mask(code);
    let originals: Vec<&str> = code.lines().collect();
    let mut hits = Vec::new();
    for (i, line) in masked.lines().enumerate() {
        let text = originals.get(i).map_or("", |l| l.trim()).to_owned();
        for stmt in line.split(';') {
            if let Some(name) = imported(stmt)
                && !allowed(name)
            {
                hits.push(Hit {
                    line: i + 1,
                    text: text.clone(),
                    finding: Finding::Import(name.to_owned()),
                });
            }
        }
        if calls_open(line) {
            hits.push(Hit {
                line: i + 1,
                text,
                finding: Finding::Open,
            });
        }
    }
    hits
}

/// True when the sandbox provides module `name`.
pub(crate) fn allowed(name: &str) -> bool {
    name == "lib"
        || name.starts_with("lib.")
        || PYTHON_RIGEL_MODULES.contains(&name)
        || PYTHON_STD_MODULES.contains(&name)
}

/// The fix hint for a refused module.
pub(crate) fn import_hint(name: &str) -> String {
    let top = name.split('.').next().unwrap_or(name);
    let specific = match top {
        "random" | "secrets" | "uuid" => Some("use rigel.faker (seeded per run) for random data"),
        "os" | "io" | "pathlib" | "shutil" | "glob" | "tempfile" | "fileinput" => {
            Some("file and OS access is not available to scripts")
        }
        "requests" | "http" | "httpx" | "urllib3" | "socket" => {
            Some("send HTTP with rigel.send(...) or pm.sendRequest(...)")
        }
        "urllib" => Some("only urllib.parse is available; send HTTP with rigel.send(...)"),
        _ => None,
    };
    let list = PYTHON_RIGEL_MODULES
        .iter()
        .chain(PYTHON_STD_MODULES)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    let allowed = format!("allowed: {list}, and lib.<name> for scripts/lib/<name>.py");
    match specific {
        Some(s) => format!("{s}; {allowed}"),
        None => allowed,
    }
}

/// The module a statement imports that matters here: the first refused name of
/// `import a.b as c, d`, or the module of `from a.b import x`. Relative imports are skipped.
fn imported(stmt: &str) -> Option<&str> {
    let s = stmt.trim_start();
    if let Some(rest) = s.strip_prefix("import").filter(|r| starts_with_space(r)) {
        return rest
            .split(',')
            .filter_map(|part| part.split_whitespace().next())
            .find(|n| is_dotted_name(n) && !allowed(n));
    }
    if let Some(rest) = s.strip_prefix("from").filter(|r| starts_with_space(r)) {
        let mut words = rest.split_whitespace();
        let module = words.next()?;
        if words.next() != Some("import") || !is_dotted_name(module) {
            return None;
        }
        return Some(module);
    }
    None
}

fn starts_with_space(s: &str) -> bool {
    s.starts_with([' ', '\t'])
}

fn is_dotted_name(s: &str) -> bool {
    !s.is_empty()
        && s.split('.').all(|p| {
            p.chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() || c == '_')
                && p.chars().all(|c| c.is_alphanumeric() || c == '_')
        })
}

/// `open(` as a call of the builtin: not `x.open(`, `reopen(` or `def open(`.
fn calls_open(line: &str) -> bool {
    let mut from = 0;
    while let Some(i) = line[from..].find("open") {
        let at = from + i;
        from = at + 4;
        let before = line[..at].trim_end();
        let glued = line[..at]
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let defines = matches!(before.rsplit([' ', '\t']).next(), Some("def" | "class"));
        if glued || before.ends_with('.') || defines {
            continue;
        }
        let after = &line[from..];
        let name_ends = !after.starts_with(|c: char| c.is_alphanumeric() || c == '_');
        if name_ends && after.trim_start().starts_with('(') {
            return true;
        }
    }
    false
}

/// `code` with the inside of every string literal and comment replaced by spaces (newlines
/// kept), so line numbers stay and nothing written inside a string or comment is matched.
fn mask(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    let mut out = String::with_capacity(code.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if c == '"' || c == '\'' {
            let triple = i + 2 < chars.len() && chars[i + 1] == c && chars[i + 2] == c;
            let quote_len = if triple { 3 } else { 1 };
            out.push(c);
            i += quote_len;
            for _ in 1..quote_len {
                out.push(c);
            }
            while i < chars.len() {
                let d = chars[i];
                if d == '\\' {
                    out.push(' ');
                    if let Some(&n) = chars.get(i + 1) {
                        out.push(if n == '\n' { '\n' } else { ' ' });
                    }
                    i += 2;
                    continue;
                }
                if d == c
                    && (!triple || (chars.get(i + 1) == Some(&c) && chars.get(i + 2) == Some(&c)))
                {
                    for _ in 0..quote_len {
                        out.push(c);
                    }
                    i += quote_len;
                    break;
                }
                if d == '\n' && !triple {
                    // An unterminated single-quoted string ends at the line.
                    break;
                }
                out.push(if d == '\n' { '\n' } else { ' ' });
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(code: &str) -> Vec<(usize, Finding)> {
        scan(code)
            .into_iter()
            .map(|h| (h.line, h.finding))
            .collect()
    }

    #[test]
    fn refused_imports_are_found_with_their_line() {
        let code = "import json\nimport os\nfrom subprocess import run\nimport re, socket as s\n";
        assert_eq!(
            found(code),
            vec![
                (2, Finding::Import("os".into())),
                (3, Finding::Import("subprocess".into())),
                (4, Finding::Import("socket".into())),
            ]
        );
    }

    #[test]
    fn allowed_imports_pass() {
        let code = "import json, rigel, sys\nimport re\nfrom datetime import datetime, timedelta\n\
                    import urllib.parse\nfrom collections.abc import Mapping\nimport lib.helpers\n\
                    from lib import auth\nimport hmac, hashlib, base64\nfrom io import StringIO\n\
                    from . import sibling\n    import decimal  # indented\n";
        assert_eq!(found(code), vec![]);
    }

    #[test]
    fn strings_and_comments_do_not_match() {
        let code = "# import os\nx = 'import os'\ny = \"\"\"\nimport socket\nopen('f')\n\"\"\"\n\
                    print(\"open(\")\nrigel.test('from os import path', lambda: None)\n";
        assert_eq!(found(code), vec![]);
    }

    #[test]
    fn open_calls_are_found_but_not_methods_or_definitions() {
        let code = "f = open('x')\nwith  open ('y') as f: pass\nz.open('a')\nreopen(1)\n\
                    def open(p):\n    pass\nopened = 1\n";
        assert_eq!(found(code), vec![(1, Finding::Open), (2, Finding::Open)]);
    }

    #[test]
    fn statements_after_a_semicolon_count() {
        assert_eq!(
            found("x = 1; import random"),
            vec![(1, Finding::Import("random".into()))]
        );
    }

    #[test]
    fn a_submodule_outside_the_list_is_refused() {
        assert_eq!(
            found("import urllib.request\nimport os.path"),
            vec![
                (1, Finding::Import("urllib.request".into())),
                (2, Finding::Import("os.path".into())),
            ]
        );
    }

    #[test]
    fn hints_point_to_the_alternative() {
        assert!(import_hint("random").contains("rigel.faker"));
        assert!(import_hint("os.path").contains("file and OS access"));
        assert!(import_hint("requests").contains("rigel.send"));
        assert!(import_hint("yaml").contains("allowed: json, rigel"));
        assert!(import_hint("yaml").contains("urllib.parse"));
    }
}
