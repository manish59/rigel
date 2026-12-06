//! Shared helpers for the `e2e_*.rs` suites: build a collection on disk, run the
//! real `rigel` binary against fixture servers, and read the JSON report.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

/// A collection in a temp directory.
pub struct Coll {
    pub dir: tempfile::TempDir,
    seq: std::cell::Cell<u32>,
}

impl Coll {
    /// New collection with the default `rigel.toml`.
    pub fn new() -> Self {
        Self::with_meta("")
    }

    /// New collection, its own project (ADR 0030) with no environment selected; `extra` is
    /// appended to `rigel.toml`.
    pub fn with_meta(extra: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("rigel.toml"),
            format!("name = \"e2e\"\nformat = 1\n{extra}\n"),
        )
        .expect("rigel.toml");
        std::fs::write(dir.path().join("rigel-project.toml"), "name = \"e2e\"\n")
            .expect("rigel-project.toml");
        Self {
            dir,
            seq: std::cell::Cell::new(0),
        }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Write a file (creating folders). Returns its absolute path. A connection file
    /// (`databases/...`, `messaging/...`, ...) goes to the project's `connections/`.
    pub fn file(&self, rel: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let rel = match rel.split_once('/') {
            Some((family, _)) if rigel_model::project::CONNECTION_FOLDERS.contains(&family) => {
                format!("{}/{rel}", rigel_model::project::CONNECTIONS_DIR)
            }
            _ => rel.to_owned(),
        };
        let p = self.dir.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, content).unwrap();
        p
    }

    /// Add a request file. `name` is used for ordering and the file name.
    pub fn req(&self, name: &str, body: &str) -> &Self {
        self.req_in("", name, body)
    }

    /// Add a request file in `folder` (`""` for the root); `body` is the TOML after
    /// the generated `name`/`seq` lines.
    pub fn req_in(&self, folder: &str, name: &str, body: &str) -> &Self {
        let n = self.seq.get() + 1;
        self.seq.set(n);
        let slug: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let rel = if folder.is_empty() {
            format!("{n:03}-{slug}.req.toml")
        } else {
            format!("{folder}/{n:03}-{slug}.req.toml")
        };
        self.file(&rel, format!("name = \"{name}\"\nseq = {n}\n{body}\n"));
        self
    }

    /// Write `folder/folder.toml`.
    pub fn folder(&self, folder: &str, body: &str) -> &Self {
        self.file(&format!("{folder}/folder.toml"), body);
        self
    }

    /// Write `environments/<name>.toml` with the given variables.
    pub fn env(&self, name: &str, vars: &[(&str, &str)]) -> &Self {
        let mut s = format!("name = \"{name}\"\n");
        for (k, v) in vars {
            s.push_str(&format!(
                "\n[[variables]]\nkey = \"{k}\"\nvalue = '''{v}'''\n"
            ));
        }
        self.file(&format!("environments/{name}.toml"), s);
        self
    }

    /// `rigel run <dir> --trust --no-interactive -r json ...extra`.
    pub fn run(&self, extra: &[&str]) -> Run {
        self.run_with(extra, &[])
    }

    /// Run with `{{base}}` set to `base` (an `--env-var`).
    pub fn run_at(&self, base: &str, extra: &[&str]) -> Run {
        let kv = format!("base={base}");
        let mut args = vec!["--env-var", kv.as_str()];
        args.extend_from_slice(extra);
        self.run(&args)
    }

    /// Like [`run`](Self::run) with extra environment variables for the process.
    pub fn run_with(&self, extra: &[&str], envs: &[(&str, &str)]) -> Run {
        let id = self.seq.get();
        let report = self.dir.path().join(format!("report-{id}-{}.json", uniq()));
        let mut args: Vec<String> = vec![
            "run".into(),
            self.dir.path().to_string_lossy().into_owned(),
            "--trust".into(),
            "--no-interactive".into(),
            "-r".into(),
            "json".into(),
            "--report-json".into(),
            report.to_string_lossy().into_owned(),
        ];
        args.extend(extra.iter().map(|s| (*s).to_owned()));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rigel"));
        cmd.args(&args)
            .current_dir(self.dir.path())
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env(
                "RIGEL_TRUST_FILE",
                self.dir.path().join(".trusted-store.toml"),
            );
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("run rigel");
        let json = std::fs::read_to_string(&report)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        Run {
            out,
            report: json,
            report_path: report,
        }
    }
}

fn uniq() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

/// The outcome of one `rigel run`.
pub struct Run {
    pub out: Output,
    pub report: Value,
    pub report_path: PathBuf,
}

impl Run {
    pub fn code(&self) -> i32 {
        self.out.status.code().unwrap_or(-1)
    }
    pub fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.out.stdout).into_owned()
    }
    pub fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.out.stderr).into_owned()
    }
    /// stdout + stderr, for assertion messages.
    pub fn text(&self) -> String {
        format!("{}\n{}", self.stdout(), self.stderr())
    }
    /// Per-request results in run order.
    pub fn results(&self) -> Vec<&Value> {
        self.report["results"]
            .as_array()
            .map(|a| a.iter().collect())
            .unwrap_or_default()
    }
    /// The result whose request name is `name`.
    pub fn result(&self, name: &str) -> &Value {
        self.results()
            .into_iter()
            .find(|r| r["name"] == name || r["request"] == name || r["request_name"] == name)
            .unwrap_or_else(|| panic!("no result named {name:?} in {}", self.text_report()))
    }
    fn text_report(&self) -> String {
        serde_json::to_string_pretty(&self.report).unwrap_or_default()
    }
    /// Every test (assertion) as `(name, passed)` across the run.
    pub fn tests(&self) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        for r in self.results() {
            for t in r["tests"].as_array().into_iter().flatten() {
                out.push((
                    t["name"].as_str().unwrap_or("").to_owned(),
                    t["status"] == "passed",
                ));
            }
        }
        out
    }
    /// Names of failed tests.
    pub fn failed(&self) -> Vec<String> {
        self.tests()
            .into_iter()
            .filter(|(_, ok)| !ok)
            .map(|(n, _)| n)
            .collect()
    }
    /// Assert exit code 0, at least one test, and no failed test.
    pub fn assert_green(&self) {
        assert_eq!(
            self.code(),
            0,
            "run failed: failed={:?}\n{}\n{}",
            self.failed(),
            self.text(),
            self.text_report()
        );
        assert!(!self.tests().is_empty(), "no tests ran:\n{}", self.text());
        assert!(
            self.failed().is_empty(),
            "failed tests: {:?}",
            self.failed()
        );
    }
    /// Assert the run failed (exit 1) and that `test` is among the failed tests.
    pub fn assert_failed(&self, test: &str) {
        assert_eq!(self.code(), 1, "{}", self.text());
        assert!(
            self.failed().iter().any(|n| n.contains(test)),
            "expected failed test {test:?}, got {:?}\n{}",
            self.failed(),
            self.text()
        );
    }
}

impl Coll {
    /// Run with the JSON, JUnit and HTML reporters and return the three report texts.
    pub fn run_reports(&self, base: &str, extra: &[&str]) -> (Run, String, String) {
        let x = self.path().join("neg.xml").to_string_lossy().into_owned();
        let h = self.path().join("neg.html").to_string_lossy().into_owned();
        let mut args = vec![
            "-r",
            "junit",
            "-r",
            "html",
            "--report-junit",
            &x,
            "--report-html",
            &h,
        ];
        args.extend_from_slice(extra);
        let run = self.run_at(base, &args);
        let xml = std::fs::read_to_string(&x).unwrap_or_default();
        let html = std::fs::read_to_string(&h).unwrap_or_default();
        (run, xml, html)
    }

    /// Run and assert a *failing* variant is reported correctly everywhere: exit code 1,
    /// the failed test named in the run result with `msg` in its error, and the failure
    /// present in the JSON stats, the JUnit XML and the HTML report.
    pub fn assert_fails_correctly(&self, base: &str, extra: &[&str], test: &str, msg: &str) -> Run {
        let (run, xml, html) = self.run_reports(base, extra);
        assert_eq!(
            run.code(),
            1,
            "a failing check must exit 1:\n{}",
            run.text()
        );
        let t = run
            .results()
            .iter()
            .flat_map(|r| r["tests"].as_array().cloned().unwrap_or_default())
            .find(|t| {
                t["name"].as_str().is_some_and(|n| n.contains(test)) && t["status"] == "failed"
            })
            .unwrap_or_else(|| panic!("no failed test {test:?}: {:?}", run.tests()));
        let err = t["error"].as_str().unwrap_or_default();
        assert!(err.contains(msg), "error {err:?} should contain {msg:?}");
        assert!(run.report["stats"]["tests_failed"].as_u64().unwrap_or(0) >= 1);
        assert!(xml.contains("<failure"), "JUnit lacks a <failure>: {xml}");
        assert!(
            xml.contains(&test.replace('\'', "&apos;")) || xml.contains(test),
            "JUnit lacks the test name"
        );
        assert!(
            html.contains(test)
                || html.contains(&test.replace('\'', "&#39;"))
                || html.contains(&test.replace('\'', "&#x27;")),
            "HTML lacks the failed test name"
        );
        run
    }
}

/// Run `rigel <args>` (no collection).
pub fn rigel(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rigel"))
        .args(args)
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .output()
        .expect("run rigel")
}

/// A request file body: `method`, `url` (`{{base}}` + `path`), then `extra`
/// (TOML tables: `[body]`, `[auth]`, `[[headers]]`, ...), then a tests script.
pub fn request(method: &str, path: &str, extra: &str, tests: &str) -> String {
    format!(
        "method = \"{method}\"\nurl = \"{{{{base}}}}{path}\"\n{extra}\n[scripts.tests]\ncode = '''\n{tests}\n'''\n"
    )
}

/// Parse an echo response body captured by the fixture server's log.
pub fn json_of(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {}",
            String::from_utf8_lossy(&o.stdout)
        )
    })
}
