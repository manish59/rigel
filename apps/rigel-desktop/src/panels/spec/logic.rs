//! Pure helpers of the API design window: finding specs, analysing a buffer,
//! diffing, lint configuration files and the app-wide contract checker.

use std::path::{Path, PathBuf};

use rigel_spec::Spec;
use rigel_spec::diag::{Diagnostic, Severity};
use rigel_spec::diff::{DiffReport, diff};
use rigel_spec::editor::{OutlineItem, outline};
use rigel_spec::lint::{self, LintConfig};

/// Most spec files listed (scanning stops there).
const MAX_SPECS: usize = 60;
/// Deepest directory scanned below the collection root.
const MAX_DEPTH: usize = 5;

/// Result of analysing one buffer.
#[derive(Debug, Clone, Default)]
pub struct Analysis {
    /// Parse errors and lint findings, in source order.
    pub diags: Vec<Diagnostic>,
    /// Paths, operations and components.
    pub outline: Vec<OutlineItem>,
    /// `info.title`, if any.
    pub title: String,
    /// `info.version`, if any.
    pub version: String,
    /// Number of operations.
    pub operations: usize,
}

impl Analysis {
    /// Counts of errors, warnings and the rest.
    pub fn counts(&self) -> (usize, usize, usize) {
        let e = self
            .diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count();
        let w = self
            .diags
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count();
        (e, w, self.diags.len() - e - w)
    }
}

/// Lint and outline `text`. `dir` is where relative `$ref` files live.
pub fn analyze(text: &str, dir: Option<&Path>, cfg: &LintConfig) -> Analysis {
    let mut diags = lint::lint_text(text, dir, cfg);
    diags.sort_by_key(|d| (d.line, d.column));
    let mut a = Analysis {
        diags,
        outline: outline(text),
        ..Analysis::default()
    };
    if let Ok(spec) = Spec::from_text(text, None) {
        a.title = spec.title().unwrap_or_default().to_owned();
        a.version = spec
            .info()
            .and_then(|i| i.get("version"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        a.operations = spec.operations().len();
    }
    a
}

/// Depth-first `(depth, item)` list of an outline.
pub fn flatten(items: &[OutlineItem]) -> Vec<(usize, &OutlineItem)> {
    fn go<'a>(items: &'a [OutlineItem], d: usize, out: &mut Vec<(usize, &'a OutlineItem)>) {
        for i in items {
            out.push((d, i));
            go(&i.children, d + 1, out);
        }
    }
    let mut out = Vec::new();
    go(items, 0, &mut out);
    out
}

/// OpenAPI/Swagger files under `root` (yaml, yml, json), shallow-first.
pub fn discover_specs(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut queue = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = queue.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                let skip = name.starts_with('.')
                    || matches!(name.as_str(), "node_modules" | "target" | "environments");
                if !skip && depth < MAX_DEPTH {
                    queue.push((path, depth + 1));
                }
            } else if is_spec_name(&name) && looks_like_spec(&path) {
                found.push(path);
                if found.len() >= MAX_SPECS {
                    return found;
                }
            }
        }
    }
    found.sort_by_key(|p| (p.components().count(), p.as_os_str().len(), p.clone()));
    found
}

fn is_spec_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    !n.ends_with(".req.toml")
        && (n.ends_with(".yaml") || n.ends_with(".yml") || n.ends_with(".json"))
}

/// True when the head of the file declares `openapi:` or `swagger:`.
fn looks_like_spec(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = vec![0u8; 8192];
    let n = f.read(&mut buf).unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]);
    head.lines().any(|l| {
        let t = l
            .trim_start_matches(['{', ' ', '\t'])
            .trim_start_matches('"');
        t.starts_with("openapi") || t.starts_with("swagger")
    })
}

/// The lint configuration for `spec` (nearest `.rigel-lint.toml`) and where
/// edits are saved (that file, or one next to the spec).
pub fn load_config(spec: &Path) -> (LintConfig, PathBuf) {
    let dir = spec
        .parent()
        .and_then(|d| rigel_model::portable::canonicalize(d).ok())
        .unwrap_or_else(|| PathBuf::from("."));
    match lint::discover_config(&dir) {
        Some(p) => (LintConfig::load(&p).unwrap_or_default(), p),
        None => (LintConfig::default(), dir.join(lint::CONFIG_FILE)),
    }
}

/// Write the configuration (`.rigel-lint.toml`).
pub fn save_config(path: &Path, cfg: &LintConfig) -> Result<(), String> {
    std::fs::write(path, cfg.to_toml()).map_err(|e| format!("{}: {e}", path.display()))
}

/// Diff the spec file `old` against the text of the current buffer.
pub fn diff_against(
    old: &Path,
    new_text: &str,
    new_dir: Option<&Path>,
) -> Result<DiffReport, String> {
    let old = Spec::load(old).map_err(|e| e.to_string())?;
    let new =
        Spec::from_text(new_text, new_dir).map_err(|e| format!("current spec: {}", e.message))?;
    Ok(diff(&old, &new))
}

/// App-wide contract checking: one spec, on or off, with a log of verdicts
/// that the Contract tab shows. The engine consults [`current`] on every send.
pub mod contract {
    use std::collections::VecDeque;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use rigel_engine::contract::{ContractChecker, ContractReport, Exchange, Violation};
    #[cfg(test)]
    use rigel_spec::Spec;
    use rigel_spec::contract::SpecContract;

    /// Verdicts kept for the Contract tab.
    const KEEP: usize = 300;

    /// One checked exchange.
    #[derive(Debug, Clone)]
    pub struct Entry {
        /// `METHOD /template` of the matched operation.
        pub operation: String,
        /// The URL that was called.
        pub url: String,
        /// Response status.
        pub status: u16,
        /// What broke the contract (empty: it held).
        pub violations: Vec<Violation>,
    }

    #[derive(Debug)]
    struct Recorder {
        inner: SpecContract,
        log: Mutex<VecDeque<Entry>>,
    }

    impl ContractChecker for Recorder {
        fn check(&self, ex: &Exchange<'_>) -> Option<ContractReport> {
            let report = self.inner.check_exchange(ex)?;
            let mut log = self.log.lock().unwrap_or_else(|e| e.into_inner());
            if log.len() >= KEEP {
                log.pop_front();
            }
            log.push_back(Entry {
                operation: report.operation.clone(),
                url: ex.url.to_owned(),
                status: ex.status,
                violations: report.violations.clone(),
            });
            Some(report)
        }
    }

    struct State {
        path: PathBuf,
        enabled: bool,
        recorder: Arc<Recorder>,
    }

    /// One contract per collection root, so windows and tests do not leak into each other.
    static STATE: Mutex<Vec<(PathBuf, State)>> = Mutex::new(Vec::new());

    fn key(root: &Path) -> PathBuf {
        rigel_model::portable::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
    }

    fn with<R>(root: &Path, f: impl FnOnce(Option<&mut State>) -> R) -> R {
        let k = key(root);
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        f(g.iter_mut().find(|(r, _)| *r == k).map(|(_, s)| s))
    }

    fn put(root: &Path, state: State) {
        let k = key(root);
        let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|(r, _)| *r != k);
        g.push((k, state));
    }

    fn fresh(path: &Path, contract: SpecContract) -> State {
        State {
            path: path.to_path_buf(),
            enabled: true,
            recorder: Arc::new(Recorder {
                inner: contract,
                log: Mutex::new(VecDeque::new()),
            }),
        }
    }

    /// Use the spec at `path` as the contract of the collection at `root` (enabled, empty log).
    pub fn set(root: &Path, path: &Path) -> Result<(), String> {
        let contract = SpecContract::load(path).map_err(|e| e.to_string())?;
        put(root, fresh(path, contract));
        Ok(())
    }

    /// Use already parsed `spec` as the contract (tests).
    #[cfg(test)]
    pub fn set_spec(root: &Path, path: &Path, spec: Spec) {
        put(root, fresh(path, SpecContract::new(spec)));
    }

    /// Switch checking on or off (the spec stays loaded).
    pub fn set_enabled(root: &Path, on: bool) {
        with(root, |s| {
            if let Some(s) = s {
                s.enabled = on;
            }
        });
    }

    /// The spec file in use and whether checking is on.
    pub fn status(root: &Path) -> Option<(PathBuf, bool)> {
        with(root, |s| s.map(|s| (s.path.clone(), s.enabled)))
    }

    /// The checker to hand to the engine for `root`, when checking is on.
    pub fn current(root: &Path) -> Option<Arc<dyn ContractChecker>> {
        with(root, |s| {
            let s = s.filter(|s| s.enabled)?;
            let r: Arc<dyn ContractChecker> = s.recorder.clone();
            Some(r)
        })
    }

    /// Recent verdicts of `root`, newest first.
    pub fn recent(root: &Path) -> Vec<Entry> {
        with(root, |s| {
            s.map(|s| {
                s.recorder
                    .log
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .rev()
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
        })
    }

    /// Empty the verdict log.
    pub fn clear_log(root: &Path) {
        with(root, |s| {
            if let Some(s) = s {
                s.recorder
                    .log
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = "openapi: 3.0.3\ninfo: {title: T, version: '2'}\npaths:\n  /a:\n    get:\n      responses:\n        '200': {description: ok}\n";

    #[test]
    fn analysis_reports_title_operations_and_outline() {
        let a = analyze(SPEC, None, &LintConfig::default());
        assert_eq!(a.title, "T");
        assert_eq!(a.version, "2");
        assert_eq!(a.operations, 1);
        assert!(
            flatten(&a.outline)
                .iter()
                .any(|(_, i)| i.kind == "operation")
        );
        let (e, w, o) = a.counts();
        assert_eq!(e + w + o, a.diags.len());
    }

    #[test]
    fn broken_text_has_an_error_diagnostic() {
        let a = analyze("openapi: [", None, &LintConfig::default());
        assert!(a.diags.iter().any(|d| d.severity == Severity::Error));
        assert!(a.outline.is_empty());
    }

    #[test]
    fn discovery_finds_specs_and_skips_other_files() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("api.yaml"), SPEC).unwrap();
        std::fs::create_dir(d.path().join("sub")).unwrap();
        std::fs::write(d.path().join("sub/api.json"), r#"{"swagger":"2.0"}"#).unwrap();
        std::fs::write(d.path().join("other.yaml"), "name: x\n").unwrap();
        std::fs::write(d.path().join("rigel.toml"), "name = 'x'").unwrap();
        let found = discover_specs(d.path());
        let names: Vec<String> = found
            .iter()
            .map(|p| {
                p.strip_prefix(d.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(names, ["api.yaml", "sub/api.json"]);
    }

    #[test]
    fn config_round_trips_through_the_file() {
        let d = tempfile::tempdir().unwrap();
        let spec = d.path().join("api.yaml");
        std::fs::write(&spec, SPEC).unwrap();
        let (mut cfg, path) = load_config(&spec);
        assert!(path.ends_with(".rigel-lint.toml"));
        cfg.set(
            "operation-summary",
            lint::RuleSetting {
                enabled: Some(false),
                ..Default::default()
            },
        );
        save_config(&path, &cfg).unwrap();
        let (again, _) = load_config(&spec);
        assert_eq!(again.effective("operation-summary"), None);
    }

    #[test]
    fn diff_against_a_file() {
        let d = tempfile::tempdir().unwrap();
        let old = d.path().join("old.yaml");
        std::fs::write(&old, SPEC).unwrap();
        let none = SPEC.replace("/a:", "/b:");
        let r = diff_against(&old, &none, None).unwrap();
        assert!(r.has_breaking());
        assert!(diff_against(&old, "openapi: [", None).is_err());
    }
}
