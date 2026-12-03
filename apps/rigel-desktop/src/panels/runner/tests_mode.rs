//! Code-first tests in the runner: find `*.test.js` and `*_test.py` files in
//! the collection, run one or all, and show the results like any run.

use std::path::{Path, PathBuf};

/// One test file in the collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestEntry {
    /// Path relative to the collection root, `/`-separated.
    pub rel: String,
    /// Absolute path.
    pub abs: PathBuf,
    /// Python (`*_test.py`) rather than JavaScript.
    pub python: bool,
}

/// Directories never searched.
fn skipped(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "node_modules" | "target" | "runs" | "venv" | "__pycache__"
        )
}

/// Every test file below `root`, sorted by path. Symlinks are not followed.
pub fn discover(root: &Path) -> Vec<TestEntry> {
    fn walk(dir: &Path, root: &Path, depth: usize, out: &mut Vec<TestEntry>) {
        if depth > 8 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if !skipped(&name) {
                    walk(&e.path(), root, depth + 1, out);
                }
            } else if ft.is_file() {
                let js = rigel_script::codefirst::is_test_file(&name);
                let py = rigel_script::codefirst::is_python_test_file(&name);
                if js || py {
                    let abs = e.path();
                    let rel = abs
                        .strip_prefix(root)
                        .unwrap_or(&abs)
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.push(TestEntry {
                        rel,
                        abs,
                        python: py && !js,
                    });
                }
            }
        }
    }
    let mut out = vec![];
    walk(root, root, 0, &mut out);
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    out
}

/// Read the files into engine inputs; unreadable ones are reported.
pub fn load(entries: &[&TestEntry]) -> (Vec<rigel_engine::codefirst::TestFile>, Vec<String>) {
    let (mut files, mut errors) = (vec![], vec![]);
    for e in entries {
        match std::fs::read_to_string(&e.abs) {
            Ok(code) => files.push(rigel_engine::codefirst::TestFile {
                path: e.rel.clone(),
                code,
            }),
            Err(err) => errors.push(format!("{}: {err}", e.rel)),
        }
    }
    (files, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_js_and_python_tests_and_skips_noise() {
        let d = tempfile::tempdir().unwrap();
        let w = |p: &str| {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "x").unwrap();
        };
        w("tests/login.test.js");
        w("tests/db_test.py");
        w("tests/helper.js");
        w("node_modules/x/a.test.js");
        w(".hidden/b.test.js");
        w("a.test.mjs");
        let found = discover(d.path());
        let rels: Vec<_> = found.iter().map(|e| e.rel.as_str()).collect();
        assert_eq!(
            rels,
            ["a.test.mjs", "tests/db_test.py", "tests/login.test.js"]
        );
        assert!(found[1].python);
        assert!(!found[2].python);
        let refs: Vec<&TestEntry> = found.iter().collect();
        let (files, errs) = load(&refs);
        assert_eq!(files.len(), 3);
        assert!(errs.is_empty());
    }

    #[test]
    fn a_test_file_runs_through_the_engine() {
        crate::exec::runtime().block_on(run_two_files());
    }

    async fn run_two_files() {
        use rigel_engine::{RunOptions, Runner};
        let files = vec![
            rigel_engine::codefirst::TestFile {
                path: "ok.test.js".into(),
                code: "test('adds', () => { pm.expect(1 + 1).to.equal(2); });".into(),
            },
            rigel_engine::codefirst::TestFile {
                path: "bad.test.js".into(),
                code: "test('fails', () => { pm.expect(1).to.equal(2); });".into(),
            },
        ];
        let c = rigel_engine::codefirst::empty_collection();
        let s = Runner::default()
            .run_test_files(&c, &files, &RunOptions::default(), None, |_| {})
            .await;
        assert_eq!(s.results.len(), 2);
        assert!(!s.results[0].failed(), "{:?}", s.results[0]);
        assert!(s.results[1].failed());
    }
}
