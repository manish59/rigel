//! Cross-platform file names, paths and line endings.
//!
//! Collections are shared through git between macOS, Linux and Windows, so
//! every name Rigel writes must be valid on all three, whichever OS writes it:
//!
//! - no Windows device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`,
//!   `LPT1`–`LPT9`), with or without an extension, in any case;
//! - none of `<>:"/\|?*` or control characters, no trailing dot or space;
//! - no two names in one folder that differ only in case (`Users` and
//!   `users` are the same file on Windows and on macOS by default);
//! - short: a generated name is at most [`MAX_NAME_LEN`] bytes so deep
//!   collections stay under the classic 260-character Windows path limit for
//!   as long as possible (see `docs/install-windows.md`, "Long paths").
//!
//! Text files are read with CRLF line endings turned into LF (see
//! [`normalize_newlines`]) and always written with LF.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// Longest generated file or folder name stem, in bytes (before `.req.toml`).
pub const MAX_NAME_LEN: usize = 60;

/// Characters Windows refuses in a file name (besides control characters).
const FORBIDDEN: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// Recommended `.gitattributes` for a collection repository: collection files
/// keep LF line endings on every checkout, whatever `core.autocrlf` says.
pub const GITATTRIBUTES: &str = "\
# Rigel collection files: keep LF line endings on every OS (Windows `core.autocrlf`
# would otherwise check them out as CRLF). Rigel reads either, and always writes LF.
*.toml text eol=lf
*.js text eol=lf
*.py text eol=lf
*.graphql text eol=lf
*.proto text eol=lf
";

/// True when `name` is a Windows reserved device name, with or without an
/// extension (`con`, `NUL.txt`, `com1.req.toml`), compared case-insensitively.
pub fn is_reserved_windows_name(name: &str) -> bool {
    // Windows ignores everything after the first dot and trailing spaces.
    let base = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = base.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        _ => {
            let b = upper.as_bytes();
            b.len() == 4
                && (upper.starts_with("COM") || upper.starts_with("LPT"))
                && (b'1'..=b'9').contains(&b[3])
        }
    }
}

/// Why `name` cannot be used as a file name on some OS, if it cannot.
pub fn name_problem(name: &str) -> Option<String> {
    if name.is_empty() || name == "." || name == ".." {
        return Some(format!("{name:?} is not a file name"));
    }
    if let Some(c) = name
        .chars()
        .find(|c| FORBIDDEN.contains(c) || c.is_control())
    {
        return Some(format!(
            "{name:?} contains {c:?}, which Windows does not allow in file names"
        ));
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Some(format!(
            "{name:?} ends with a dot or space, which Windows drops"
        ));
    }
    if is_reserved_windows_name(name) {
        return Some(format!("{name:?} is a reserved device name on Windows"));
    }
    None
}

/// Cut `s` to at most `max` bytes on a character boundary.
fn truncate_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Make a generated stem (already free of forbidden characters) safe on every
/// OS: at most [`MAX_NAME_LEN`] bytes, no trailing `-`, `.` or space, not a
/// device name (`con` becomes `con_`). Empty input gives `fallback`.
pub fn safe_stem(stem: &str, fallback: &str) -> String {
    let cut = truncate_bytes(stem, MAX_NAME_LEN).trim_end_matches(['-', '.', ' ']);
    let mut out = if cut.is_empty() {
        fallback.to_owned()
    } else {
        cut.to_owned()
    };
    if is_reserved_windows_name(&out) {
        out.push('_');
    }
    out
}

/// Turn any text (a picked file's name, an id from a server) into a file
/// name valid on every OS, keeping its case and non-ASCII letters: forbidden
/// and control characters become `_`, trailing dots and spaces go, device
/// names get a `_`, and the result is at most `max` bytes (the extension,
/// after the last dot, is kept when it fits).
pub fn portable_file_name(name: &str, max: usize, fallback: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if FORBIDDEN.contains(&c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim_end_matches(['.', ' ']).trim_start_matches(' ');
    let fitted = if cleaned.len() <= max {
        cleaned.to_owned()
    } else {
        match cleaned.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() && ext.len() + 2 < max => {
                let stem = truncate_bytes(stem, max - ext.len() - 1).trim_end_matches(['.', ' ']);
                format!("{stem}.{ext}")
            }
            _ => truncate_bytes(cleaned, max)
                .trim_end_matches(['.', ' '])
                .to_owned(),
        }
    };
    let mut out = if fitted.is_empty() || fitted == "." || fitted == ".." {
        fallback.to_owned()
    } else {
        fitted
    };
    if is_reserved_windows_name(&out) {
        // `con.txt` -> `con_.txt`: the part before the first dot must change.
        let dot = out.find('.').unwrap_or(out.len());
        out.insert(dot, '_');
    }
    out
}

/// Pick `<stem><ext>`, `<stem>-2<ext>`, … so the name differs, ignoring case,
/// from every name in `taken`. Windows and macOS treat `Users.req.toml` and
/// `users.req.toml` as one file, so a case-only difference is a collision.
pub fn free_name<'a>(taken: impl IntoIterator<Item = &'a str>, stem: &str, ext: &str) -> String {
    let taken: std::collections::HashSet<String> =
        taken.into_iter().map(str::to_lowercase).collect();
    let mut n = 1;
    loop {
        let name = if n == 1 {
            format!("{stem}{ext}")
        } else {
            format!("{stem}-{n}{ext}")
        };
        if !taken.contains(&name.to_lowercase()) {
            return name;
        }
        n += 1;
    }
}

/// [`free_name`] against the entries of `dir` (a missing directory is empty).
pub fn free_name_in_dir(dir: &Path, stem: &str, ext: &str) -> String {
    let names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    free_name(names.iter().map(String::as_str), stem, ext)
}

/// Names in one folder that would clash or be invalid on Windows: each
/// problem as a readable sentence. `names` are the entries of one directory.
pub fn folder_problems<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: std::collections::HashMap<String, &str> = std::collections::HashMap::new();
    for name in names {
        if let Some(p) = name_problem(name) {
            out.push(p);
        }
        if let Some(other) = seen.insert(name.to_lowercase(), name) {
            out.push(format!(
                "{other:?} and {name:?} differ only in case; Windows and macOS see one file"
            ));
        }
    }
    out
}

/// Turn CRLF line endings into LF. Collection files checked out by git with
/// `core.autocrlf=true` have CRLF; Rigel treats the line ending as a property
/// of the checkout, not of the content, so a multi-line body or script reads
/// the same on every OS. A deliberate CR is still possible as the `\r` escape
/// in a TOML basic string (that is how Rigel writes one). Borrows when there
/// is nothing to change.
pub fn normalize_newlines(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// Spell a Windows path one way: no `\\?\` (or `\\?\UNC\`) prefix, `\`
/// separators, upper-case drive letter. Other text is returned unchanged.
/// Pure string logic so it is tested on every OS.
pub fn normalize_windows_path(path: &str) -> String {
    let p = path.replace('/', "\\");
    let p = if let Some(rest) = p.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = p.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else if let Some(rest) = p.strip_prefix(r"\\.\") {
        rest.to_owned()
    } else {
        p
    };
    let b = p.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        let mut s = p;
        s[..1].make_ascii_uppercase();
        s
    } else {
        p
    }
}

/// True when the Windows path `path` is `root` or inside it. Both are
/// normalized with [`normalize_windows_path`] and compared component by
/// component, ignoring case (NTFS is case-insensitive), so `\\?\C:\Repo\a`
/// is inside `c:\repo` but `C:\repo2` is not inside `C:\repo`.
pub fn windows_path_within(path: &str, root: &str) -> bool {
    let split = |s: &str| -> Vec<String> {
        normalize_windows_path(s)
            .split('\\')
            .filter(|c| !c.is_empty() && *c != ".")
            .map(str::to_lowercase)
            .collect()
    };
    let (p, r) = (split(path), split(root));
    // `..` is never resolved here: callers canonicalize first; refuse it.
    if p.iter().chain(&r).any(|c| c == "..") {
        return false;
    }
    !r.is_empty() && p.len() >= r.len() && p[..r.len()] == r[..]
}

/// True when `path` is `root` or inside it, after canonicalizing both (so
/// symlinks and `..` cannot escape). On Windows the comparison ignores case
/// and the `\\?\` prefix; elsewhere it is [`Path::starts_with`]. A path that
/// cannot be canonicalized (missing) is never inside.
pub fn is_within(path: &Path, root: &Path) -> bool {
    let (Ok(p), Ok(r)) = (std::fs::canonicalize(path), std::fs::canonicalize(root)) else {
        return false;
    };
    if cfg!(windows) {
        windows_path_within(&p.to_string_lossy(), &r.to_string_lossy())
    } else {
        p.starts_with(&r)
    }
}

/// The plain spelling of a canonical Windows path, when it is safe to drop
/// the `\\?\` prefix: a drive path (`\\?\C:\x` -> `C:\x`) or a UNC share
/// (`\\?\UNC\srv\share\x` -> `\\srv\share\x`) whose result is under 260
/// characters and has no component Windows would read differently without
/// the prefix (device names, trailing dots or spaces). `None` otherwise.
pub fn simplify_verbatim(path: &str) -> Option<String> {
    let (plain, body) = if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        (format!(r"\\{rest}"), rest)
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if !(b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\') {
            return None;
        }
        (rest.to_owned(), &rest[3..])
    } else {
        return None;
    };
    if plain.len() >= 260 || body.contains('/') {
        return None;
    }
    let ok = body
        .split('\\')
        .filter(|c| !c.is_empty())
        .all(|c| c != "." && c != ".." && name_problem(c).is_none());
    ok.then_some(plain)
}

/// [`std::fs::canonicalize`], but on Windows without the `\\?\` prefix when
/// it is safe to drop (see [`simplify_verbatim`]), so paths shown to people
/// and written to files read `C:\Users\…`. Identical to std elsewhere.
pub fn canonicalize(path: &Path) -> std::io::Result<PathBuf> {
    let p = std::fs::canonicalize(path)?;
    if cfg!(windows)
        && let Some(s) = p.to_str().and_then(simplify_verbatim)
    {
        return Ok(PathBuf::from(s));
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_names_any_case_any_extension() {
        for n in [
            "CON",
            "con",
            "Con.txt",
            "nul.req.toml",
            "COM1",
            "lpt9.json",
            "aux",
            "PRN.x.y",
            "CONIN$",
            "con .txt",
        ] {
            assert!(is_reserved_windows_name(n), "{n}");
        }
        for n in [
            "console", "com0", "com10", "lpt", "nul-2", "icon", "acon", "COM",
        ] {
            assert!(!is_reserved_windows_name(n), "{n}");
        }
    }

    #[test]
    fn safe_stem_fixes_device_names_and_length() {
        assert_eq!(safe_stem("con", "x"), "con_");
        assert_eq!(safe_stem("lpt1", "x"), "lpt1_");
        assert_eq!(safe_stem("", "untitled"), "untitled");
        assert_eq!(safe_stem("a-", "x"), "a");
        let long = "a".repeat(200);
        assert_eq!(safe_stem(&long, "x").len(), MAX_NAME_LEN);
        // The cut never leaves a trailing dash.
        let dashy = format!("{}-b", "a".repeat(MAX_NAME_LEN - 1));
        assert_eq!(safe_stem(&dashy, "x"), "a".repeat(MAX_NAME_LEN - 1));
    }

    #[test]
    fn portable_file_names() {
        assert_eq!(
            portable_file_name("a<b>c:d\"e|f?g*h.txt", 100, "f"),
            "a_b_c_d_e_f_g_h.txt"
        );
        assert_eq!(portable_file_name("dir/x\\y", 100, "f"), "dir_x_y");
        assert_eq!(portable_file_name("tab\there\u{1}", 100, "f"), "tab_here_");
        assert_eq!(portable_file_name("Report. ", 100, "f"), "Report");
        assert_eq!(portable_file_name("...", 100, "f"), "f");
        assert_eq!(portable_file_name("CON.txt", 100, "f"), "CON_.txt");
        assert_eq!(portable_file_name("nul", 100, "f"), "nul_");
        assert_eq!(
            portable_file_name("Café Menü.JSON", 100, "f"),
            "Café Menü.JSON"
        );
        let long = format!("{}.png", "é".repeat(100));
        let got = portable_file_name(&long, 64, "f");
        assert!(got.len() <= 64, "{got}");
        assert!(got.ends_with(".png"));
    }

    #[test]
    fn name_problems_are_reported() {
        assert!(name_problem("ok-name.req.toml").is_none());
        assert!(name_problem("Users.req.toml").is_none());
        assert!(name_problem("a:b.toml").is_some());
        assert!(name_problem("trailing.").is_some());
        assert!(name_problem("trailing ").is_some());
        assert!(name_problem("aux.req.toml").is_some());
        assert!(name_problem("").is_some());
    }

    #[test]
    fn free_name_ignores_case() {
        let taken = ["Users.req.toml", "users-2.req.toml"];
        assert_eq!(free_name(taken, "users", ".req.toml"), "users-3.req.toml");
        assert_eq!(free_name(taken, "orders", ".req.toml"), "orders.req.toml");
        assert_eq!(free_name(["USERS"], "users", ""), "users-2");
    }

    #[test]
    fn free_name_in_dir_sees_existing_files() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Users.req.toml"), "").unwrap();
        assert_eq!(
            free_name_in_dir(d.path(), "users", ".req.toml"),
            "users-2.req.toml"
        );
        assert_eq!(
            free_name_in_dir(&d.path().join("missing"), "users", ".req.toml"),
            "users.req.toml"
        );
    }

    #[test]
    fn folder_problems_find_case_clashes_and_bad_names() {
        let p = folder_problems(["Users.req.toml", "users.req.toml", "ok.req.toml"]);
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].contains("differ only in case"));
        assert_eq!(folder_problems(["con.req.toml", "a?.toml"]).len(), 2);
        assert!(folder_problems(["a.toml", "b.toml"]).is_empty());
    }

    #[test]
    fn crlf_becomes_lf_and_lf_borrows() {
        assert_eq!(normalize_newlines("a\r\nb\r\n"), "a\nb\n");
        assert!(matches!(normalize_newlines("a\nb\n"), Cow::Borrowed(_)));
        // A lone CR (not a line ending) is left alone.
        assert_eq!(normalize_newlines("a\rb"), "a\rb");
    }

    #[test]
    fn windows_paths_normalize() {
        assert_eq!(normalize_windows_path(r"\\?\C:\Users\me"), r"C:\Users\me");
        assert_eq!(normalize_windows_path(r"c:/Users/me"), r"C:\Users\me");
        assert_eq!(
            normalize_windows_path(r"\\?\UNC\server\share\x"),
            r"\\server\share\x"
        );
        assert_eq!(normalize_windows_path(r"\\server\share"), r"\\server\share");
    }

    #[test]
    fn windows_containment_ignores_prefix_and_case() {
        assert!(windows_path_within(r"\\?\C:\Repo\files\a.txt", r"c:\repo"));
        assert!(windows_path_within(r"C:\repo", r"\\?\C:\Repo\"));
        assert!(windows_path_within(
            r"\\?\UNC\srv\share\col\a",
            r"\\srv\share\col"
        ));
        assert!(!windows_path_within(r"C:\repo2\a", r"C:\repo"));
        assert!(!windows_path_within(r"D:\repo\a", r"C:\repo"));
        assert!(!windows_path_within(r"C:\repo\..\secret", r"C:\repo"));
        assert!(!windows_path_within(r"\\srv\other\col", r"\\srv\share\col"));
        assert!(!windows_path_within(r"C:\anything", ""));
    }

    #[test]
    fn verbatim_prefix_is_dropped_only_when_safe() {
        assert_eq!(
            simplify_verbatim(r"\\?\C:\Users\me").as_deref(),
            Some(r"C:\Users\me")
        );
        assert_eq!(
            simplify_verbatim(r"\\?\UNC\srv\share\x").as_deref(),
            Some(r"\\srv\share\x")
        );
        assert_eq!(simplify_verbatim(r"C:\plain"), None);
        assert_eq!(simplify_verbatim(r"\\?\C:\dir\con"), None);
        assert_eq!(simplify_verbatim(r"\\?\C:\dir\trailing."), None);
        assert_eq!(simplify_verbatim(r"\\?\Volume{abc}\x"), None);
        let long = format!(r"\\?\C:\{}", "a\\".repeat(200));
        assert_eq!(simplify_verbatim(&long), None);
    }

    #[test]
    fn is_within_uses_real_paths() {
        let d = tempfile::tempdir().unwrap();
        let inner = d.path().join("a");
        std::fs::create_dir(&inner).unwrap();
        assert!(is_within(&inner, d.path()));
        assert!(is_within(&inner.join(".."), d.path()));
        assert!(!is_within(d.path(), &inner));
        assert!(!is_within(&d.path().join("missing"), d.path()));
    }
}
