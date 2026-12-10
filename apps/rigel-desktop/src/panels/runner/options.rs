//! Runner options beyond the basics: seed, parallelism, retries, variable
//! overrides, run hooks, capture, reporters and environment export. Pure
//! logic (parse, apply, write) so it is unit tested without a window.

use std::path::{Path, PathBuf};

use rigel_engine::runner::{RunOptions, RunSummary};
use rigel_model::{Environment, RunConfig, Script, ScriptLang, Variable};
use rigel_script::VarMap;

/// Report formats the runner can write next to the run record.
pub const REPORTERS: [(&str, &str); 3] = [("json", "JSON"), ("junit", "JUnit"), ("html", "HTML")];

/// What the user set in the Options section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// Seed text (empty: random).
    pub seed: String,
    /// Concurrent requests in parallel folders (0: off).
    pub parallel: usize,
    /// Retries for failed requests (`None`: the collection's policy).
    pub retries: Option<u32>,
    /// `key=value` pairs separated by commas or new lines.
    pub overrides: String,
    /// Script run before everything.
    pub before_all: Option<PathBuf>,
    /// Script run after everything.
    pub after_all: Option<PathBuf>,
    /// Start the capture servers for the run.
    pub capture: bool,
    /// Reporter names to write (`json`, `junit`, `html`).
    pub reporters: Vec<String>,
    /// Write the final variables as an environment file.
    pub export_env: bool,
}

/// Parse `a=1, b=two` (commas or new lines) into variable overrides.
pub fn parse_overrides(text: &str) -> Result<VarMap, String> {
    let mut out = VarMap::new();
    for part in text
        .split([',', '\n'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        let (k, v) = part
            .split_once('=')
            .ok_or_else(|| format!("{part:?} is not key=value"))?;
        let k = k.trim();
        if k.is_empty() {
            return Err(format!("{part:?} has no variable name"));
        }
        out.insert(k.to_owned(), v.trim().to_owned());
    }
    Ok(out)
}

/// Parse a seed: empty is none, otherwise a non-negative integer.
pub fn parse_seed(text: &str) -> Result<Option<u64>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<u64>()
        .map(Some)
        .map_err(|_| format!("Seed must be a whole number, got {t:?}"))
}

fn load_hook(path: &Path) -> Result<Script, String> {
    let code = std::fs::read_to_string(path)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let lang = if path.extension().is_some_and(|e| e == "py") {
        ScriptLang::Python
    } else {
        ScriptLang::Js
    };
    Ok(Script { lang, code })
}

impl Options {
    /// Apply to engine options. Capture is wired by the caller (it needs the
    /// running servers).
    pub fn apply(&self, opts: &mut RunOptions) -> Result<(), String> {
        opts.seed = parse_seed(&self.seed)?;
        if self.parallel > 1 {
            opts.parallel = self.parallel;
        }
        if self.retries.is_some() {
            opts.retries = self.retries;
        }
        opts.environment_overrides
            .extend(parse_overrides(&self.overrides)?);
        if let Some(p) = &self.before_all {
            opts.before_all = Some(load_hook(p)?);
        }
        if let Some(p) = &self.after_all {
            opts.after_all = Some(load_hook(p)?);
        }
        Ok(())
    }

    /// Copy into a saved run configuration (paths relative to `root`).
    pub fn to_config(&self, cfg: &mut RunConfig, root: &Path) {
        cfg.seed = parse_seed(&self.seed).ok().flatten();
        cfg.parallel = (self.parallel > 1).then_some(self.parallel);
        cfg.retries = self.retries;
        cfg.variables = parse_overrides(&self.overrides)
            .unwrap_or_default()
            .into_iter()
            .collect();
        let rel = |p: &PathBuf| {
            p.strip_prefix(root)
                .unwrap_or(p)
                .to_string_lossy()
                .into_owned()
        };
        cfg.before_all = self.before_all.as_ref().map(rel);
        cfg.after_all = self.after_all.as_ref().map(rel);
        cfg.capture = self.capture;
        cfg.reporters = self.reporters.clone();
        cfg.export_environment = self.export_env;
    }

    /// Read back from a saved run configuration.
    #[cfg(test)]
    pub fn from_config(cfg: &RunConfig, root: &Path) -> Self {
        Self {
            seed: cfg.seed.map(|s| s.to_string()).unwrap_or_default(),
            parallel: cfg.parallel.unwrap_or(0),
            retries: cfg.retries,
            overrides: cfg
                .variables
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", "),
            before_all: cfg.before_all.as_ref().map(|p| root.join(p)),
            after_all: cfg.after_all.as_ref().map(|p| root.join(p)),
            capture: cfg.capture,
            reporters: cfg.reporters.clone(),
            export_env: cfg.export_environment,
        }
    }

    /// Whether anything differs from the defaults (shown as a dot).
    pub fn is_set(&self) -> bool {
        *self != Self::default()
    }
}

/// Start the capture servers for a run and hand scripts their service. The
/// returned handle keeps the servers up; drop it to stop them.
pub async fn start_capture(opts: &mut RunOptions) -> Result<rigel_capture::Capture, String> {
    let cap = rigel_capture::Capture::start(rigel_capture::CaptureOptions {
        smtp: Some(rigel_capture::DEFAULT_SMTP),
        http: Some(rigel_capture::DEFAULT_HTTP),
        allow_remote: false,
        ..Default::default()
    })
    .await
    .map_err(|e| format!("Cannot start the capture servers: {e:#}"))?;
    let id = rigel_capture::new_run_id();
    opts.capture =
        Some(cap.handler(Some(id.clone())) as std::sync::Arc<dyn rigel_script::CaptureService>);
    opts.run_id = Some(id);
    Ok(cap)
}

/// Reports next to the run record and the environment export, as asked.
/// Returns one status line per thing written or failed.
pub fn finish_outputs(
    summary: &RunSummary,
    reporters: &[String],
    export_env: bool,
    root: &Path,
    run_id: &str,
    template: Option<&Environment>,
) -> Vec<String> {
    let mut notes = vec![];
    if !reporters.is_empty() {
        let dir = rigel_engine::run_store::record_file(root, run_id, "report")
            .parent()
            .map(Path::to_path_buf);
        if let Some(dir) = dir {
            match write_reports(summary, reporters, &dir) {
                Ok(n) if !n.is_empty() => {
                    notes.push(format!("Wrote {} to {}", n.join(", "), dir.display()));
                }
                Ok(_) => {}
                Err(e) => notes.push(format!("Reports failed: {e}")),
            }
        }
    }
    if export_env {
        let dir = root.join(".rigel").join("exported");
        notes.push(match export_environment(summary, template, &dir) {
            Ok(p) => format!("Exported environment to {}", p.display()),
            Err(e) => format!("Environment export failed: {e}"),
        });
    }
    notes
}

/// Write the chosen reporters into `dir`; returns the file names written.
pub fn write_reports(
    summary: &RunSummary,
    reporters: &[String],
    dir: &Path,
) -> Result<Vec<String>, String> {
    if reporters.is_empty() {
        return Ok(vec![]);
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut written = vec![];
    for r in reporters {
        let (name, text) = match r.as_str() {
            "json" => (
                "report.json",
                serde_json::to_string_pretty(summary).map_err(|e| e.to_string())?,
            ),
            "junit" => (
                "report.xml",
                rigel_engine::report_junit::junit(summary).map_err(|e| e.to_string())?,
            ),
            "html" => ("report.html", rigel_engine::report_html::html(summary)),
            _ => continue,
        };
        std::fs::write(dir.join(name), text).map_err(|e| format!("{name}: {e}"))?;
        written.push(name.to_owned());
    }
    Ok(written)
}

/// Write the variables a run ended with as `<dir>/environments/<name>.toml`.
/// Variables that were secret in `template` stay marked secret.
pub fn export_environment(
    summary: &RunSummary,
    template: Option<&Environment>,
    dir: &Path,
) -> Result<PathBuf, String> {
    let name = template.map_or("exported", |e| e.name.as_str()).to_owned();
    let env = Environment {
        color: Default::default(),
        name,
        variables: summary
            .variables
            .environment
            .iter()
            .map(|(k, v)| Variable {
                key: k.clone(),
                value: v.clone(),
                secret: template
                    .is_some_and(|t| t.variables.iter().any(|x| x.key == *k && x.secret)),
                enabled: true,
                ..Default::default()
            })
            .collect(),
        hosts: Default::default(),
    };
    // Into `dir` itself, never the project's environments: the export must not replace
    // the environment the run used.
    rigel_model::fs::save_environment_in(&dir.join(rigel_model::fs::ENV_DIR), &env)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_parse_commas_and_lines() {
        let m = parse_overrides("a=1, b = two\nc=x=y").unwrap();
        assert_eq!(m["a"], "1");
        assert_eq!(m["b"], "two");
        assert_eq!(m["c"], "x=y");
        assert!(parse_overrides("").unwrap().is_empty());
        assert!(parse_overrides("novalue").is_err());
        assert!(parse_overrides("=v").is_err());
    }

    #[test]
    fn seed_parses() {
        assert_eq!(parse_seed(" ").unwrap(), None);
        assert_eq!(parse_seed("42").unwrap(), Some(42));
        assert!(parse_seed("-1").is_err());
        assert!(parse_seed("abc").is_err());
    }

    #[test]
    fn options_apply_to_the_engine() {
        let dir = tempfile::tempdir().unwrap();
        let hook = dir.path().join("before.py");
        std::fs::write(&hook, "print('hi')").unwrap();
        let o = Options {
            seed: "7".into(),
            parallel: 4,
            retries: Some(2),
            overrides: "token=abc".into(),
            before_all: Some(hook),
            ..Default::default()
        };
        let mut opts = RunOptions::default();
        o.apply(&mut opts).unwrap();
        assert_eq!(opts.seed, Some(7));
        assert_eq!(opts.parallel, 4);
        assert_eq!(opts.retries, Some(2));
        assert_eq!(opts.environment_overrides["token"], "abc");
        assert_eq!(opts.before_all.unwrap().lang, ScriptLang::Python);
        let bad = Options {
            seed: "x".into(),
            ..Default::default()
        };
        assert!(bad.apply(&mut RunOptions::default()).is_err());
        let missing = Options {
            after_all: Some(dir.path().join("nope.js")),
            ..Default::default()
        };
        assert!(missing.apply(&mut RunOptions::default()).is_err());
    }

    #[test]
    fn round_trip_through_a_saved_configuration() {
        let root = Path::new("/c");
        let o = Options {
            seed: "9".into(),
            parallel: 3,
            retries: Some(1),
            overrides: "a=1".into(),
            before_all: Some(root.join("hooks/b.js")),
            after_all: None,
            capture: true,
            reporters: vec!["json".into(), "html".into()],
            export_env: true,
        };
        let mut cfg = RunConfig::named("x");
        o.to_config(&mut cfg, root);
        assert_eq!(cfg.before_all.as_deref(), Some("hooks/b.js"));
        assert_eq!(cfg.seed, Some(9));
        assert!(cfg.capture && cfg.export_environment);
        assert_eq!(Options::from_config(&cfg, root), o);
        assert!(!Options::default().is_set());
        assert!(o.is_set());
    }

    #[test]
    fn reports_and_environment_are_written() {
        use rigel_engine::runner::RunStats;
        let mut vars = rigel_script::VariableScopes::default();
        vars.environment.insert("token".into(), "T".into());
        let summary = RunSummary {
            project: None,
            plain_summary: Vec::new(),
            collection: "c".into(),
            environment: None,
            results: vec![],
            stats: RunStats::default(),
            duration_ms: 1,
            seed: 1,
            run_id: "r".into(),
            hooks: vec![],
            cancelled: false,
            variables: vars,
        };
        let dir = tempfile::tempdir().unwrap();
        let names = write_reports(
            &summary,
            &["json".into(), "junit".into(), "html".into(), "bogus".into()],
            dir.path(),
        )
        .unwrap();
        assert_eq!(names, ["report.json", "report.xml", "report.html"]);
        assert!(dir.path().join("report.html").exists());
        let p = export_environment(&summary, None, dir.path()).unwrap();
        let text = std::fs::read_to_string(p).unwrap();
        assert!(text.contains("token"), "{text}");

        // Inside a project the export stays in the folder given (as the run writes it to
        // `.rigel/exported/`): the project's environment of that name is untouched.
        let proj = crate::test_project::project();
        let local = proj.path().join("environments/local.toml");
        let before = std::fs::read(&local).unwrap();
        let out = proj.path().join(".rigel/exported");
        let template = Environment {
            name: "local".into(),
            ..Default::default()
        };
        let p = export_environment(&summary, Some(&template), &out).unwrap();
        assert_eq!(p, out.join("environments/local.toml"));
        assert_eq!(std::fs::read(&local).unwrap(), before);
    }
}
