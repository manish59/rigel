//! Loader for code-first test files (`rigel test`): wraps a JavaScript test
//! file with the harness in `codefirst.js` so the ordinary script engine runs
//! it. Tests are recorded through `pm.test`, so results look like any other.

const HARNESS: &str = include_str!("codefirst.js");

/// Whether `name` is a code-first test file (`*.test.js`, `.mjs`, `.cjs`).
pub fn is_test_file(name: &str) -> bool {
    [".test.js", ".test.mjs", ".test.cjs"]
        .iter()
        .any(|ext| name.ends_with(ext))
}

/// Whether `name` is a Python code-first test file (`*_test.py`, `test_*.py`).
pub fn is_python_test_file(name: &str) -> bool {
    name.ends_with(".py") && (name.ends_with("_test.py") || name.starts_with("test_"))
}

/// Build the script that runs the Python test file `code`: the file's own code,
/// then pytest-like discovery of its `test_*` functions. `grep` filters tests by
/// name (case-insensitive substring); `file` names the file in load errors.
/// The file's text is left untouched so error line numbers match.
pub fn wrap_python(code: &str, file: &str, grep: Option<&str>) -> String {
    // JSON string literals are valid Python string literals; `null` is not `None`.
    let lit = |v: Option<&str>| match v {
        Some(s) => serde_json::to_string(s).unwrap_or_else(|_| "None".into()),
        None => "None".into(),
    };
    let (grep, file) = (lit(grep), lit(Some(file)));
    format!("{code}\n__rigel_codefirst__(globals(), {{\"grep\": {grep}, \"file\": {file}}})\n")
}

/// Drop single-line `import ... from "rigel"` statements: the API is global.
/// Lines are blanked, not removed, so error line numbers stay meaningful.
fn strip_imports(code: &str) -> String {
    code.lines()
        .map(|l| {
            let t = l.trim_start().trim_end_matches(';').trim_end();
            let rigel_import = t.starts_with("import")
                && ["\"rigel\"", "'rigel'", "\"rigel:test\"", "'rigel:test'"]
                    .iter()
                    .any(|m| t.ends_with(&format!("from {m}")) || t == format!("import {m}"));
            if rigel_import { "" } else { l }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Build the script that runs `code` as a test file. `grep` filters tests by
/// full name (regex, case-insensitive); `file` names the file in load errors.
pub fn wrap(code: &str, file: &str, grep: Option<&str>) -> String {
    let opts = serde_json::json!({ "grep": grep, "file": file });
    // The body sits in a `try` so a throw while loading is reported as a
    // failed test instead of hiding the file's other results.
    format!(
        "globalThis.__RIGEL_TEST_OPTS = {opts};\n{HARNESS}\ntry {{\n{}\n}} catch (e) {{ __rigelHarness.loadFailed(e); }}\n__rigelHarness.start();\n",
        strip_imports(code)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_rigel_imports_only() {
        let s = strip_imports(
            "import { test } from \"rigel\";\nimport x from 'other';\ntest('a', () => {});",
        );
        assert!(!s.contains("from \"rigel\""));
        assert!(s.contains("from 'other'"));
        assert_eq!(s.lines().count(), 3);
    }

    #[test]
    fn recognizes_python_test_files() {
        assert!(is_python_test_file("users_test.py"));
        assert!(is_python_test_file("test_users.py"));
        assert!(!is_python_test_file("users.py"));
        assert!(!is_python_test_file("users_test.js"));
    }

    #[test]
    fn python_wrapper_keeps_line_numbers() {
        let w = wrap_python("def test_a():\n    pass", "a_test.py", None);
        assert!(w.starts_with("def test_a():\n    pass\n__rigel_codefirst__("));
    }

    #[test]
    fn recognizes_test_files() {
        assert!(is_test_file("users.test.js"));
        assert!(!is_test_file("users.js"));
    }
}
