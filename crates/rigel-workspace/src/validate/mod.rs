//! `rigel validate`: check a project, a collection or one file and report every problem with
//! `file:line` and a fix hint. Shared by the CLI and the MCP authoring tools, so an agent's
//! file is checked the same way before it is written and after.
//!
//! Checked: TOML syntax and types, unknown keys, script languages, items naming connections
//! that do not exist, `{{variables}}` pasted into SQL text, SQL placeholders against
//! `params`, variables a request uses that no environment defines (and no earlier step sets),
//! the selected environment, literal secrets (credential fields, credential headers and
//! key names, known provider formats via `rigel-secretscan`), and Python scripts (in
//! `[scripts.*]` and `scripts/lib/*.py`) that import a module the sandbox does not provide or
//! call `open(` (ADR 0046).
//!
//! Problems never quote a value: they name the file, line, key or variable only, so a report
//! is safe to print, log and hand to an AI agent.

mod checks;
mod keys;
mod overrides;
mod python;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rigel_model::connection::{self as conn, Family};
use rigel_model::project::{self, CONNECTIONS_DIR, PROJECT_FILE, ProjectMeta};
use rigel_model::{CollectionMeta, Environment, FolderMeta, Request, RequestKind};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub use overrides::{NOT_SECRET_FILE, SecretOverride};

use keys::{Seg, line_at, line_of, line_of_key, path_text, unknown_key_hint, unknown_keys};

/// Problem codes (stable; JSON output and MCP results carry them).
pub mod code {
    /// The file is not valid TOML.
    pub const TOML: &str = "toml";
    /// Valid TOML, but a value has the wrong type or an unknown variant.
    pub const SCHEMA: &str = "schema";
    /// A key Rigel does not read (usually a typo).
    pub const UNKNOWN_KEY: &str = "unknown-key";
    /// A script `lang` other than `python` or `js`.
    pub const SCRIPT_LANG: &str = "script-lang";
    /// A Python script imports a module the sandbox does not provide (ADR 0046).
    pub const SCRIPT_IMPORT: &str = "script-import";
    /// A Python script calls `open(`: scripts have no file access.
    pub const SCRIPT_OPEN: &str = "script-open";
    /// An item's kind lacks its section or a required field.
    pub const KIND: &str = "kind";
    /// An item names a connection with no file in `connections/`.
    pub const MISSING_CONNECTION: &str = "missing-connection";
    /// `{{variable}}` inside SQL text.
    pub const SQL_VARIABLE: &str = "sql-variable";
    /// SQL placeholders and `params` disagree.
    pub const PARAMS_COUNT: &str = "params-count";
    /// A used variable that environments do not define.
    pub const MISSING_VARIABLE: &str = "missing-variable";
    /// A literal secret written in a file.
    pub const SECRET: &str = "secret";
    /// Project, environment or layout problem.
    pub const PROJECT: &str = "project";
}

/// How serious a problem is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Worth fixing; the project still runs.
    Warning,
    /// Wrong: the file does not load, leaks a secret, or a run will fail.
    Error,
}

/// One problem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// Error or warning.
    pub level: Level,
    /// Stable code ([`code`]).
    pub code: &'static str,
    /// File, `/`-separated and relative to the validated root (the project root when there is one).
    pub file: String,
    /// 1-based line, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// What is wrong.
    pub message: String,
    /// How to fix it.
    pub hint: String,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let level = match self.level {
            Level::Error => "error",
            Level::Warning => "warning",
        };
        match self.line {
            Some(l) => write!(
                f,
                "{}:{l}: {level}[{}]: {}",
                self.file, self.code, self.message
            )?,
            None => write!(f, "{}: {level}[{}]: {}", self.file, self.code, self.message)?,
        }
        if !self.hint.is_empty() {
            write!(f, "\n  hint: {}", self.hint)?;
        }
        Ok(())
    }
}

/// The result of a validation.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    /// What paths are relative to.
    pub root: String,
    /// Files checked.
    pub files: usize,
    /// Problems with level error.
    pub errors: usize,
    /// Problems with level warning.
    pub warnings: usize,
    /// Every problem, by file and line.
    pub problems: Vec<Problem>,
    /// Reviewed "not a secret" overrides in force (`not-secret.toml`, ADR 0048), each listed
    /// so none hides silently.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<SecretOverride>,
}

impl Report {
    /// True when there is no error (warnings allowed).
    pub fn ok(&self) -> bool {
        self.errors == 0
    }
}

/// Validate a project root, a collection folder or one file.
pub fn validate(path: &Path) -> Report {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if !abs.exists() {
        let mut v = Validator::new(abs.parent().unwrap_or(&abs).to_path_buf());
        v.push(
            Level::Error,
            code::PROJECT,
            &abs,
            None,
            "no such file or folder".into(),
            "pass a project root, a collection folder or a file".into(),
        );
        return v.finish();
    }
    if abs.is_file() {
        return validate_file(&abs);
    }
    if abs.join(PROJECT_FILE).is_file() {
        let mut v = Validator::new(abs.clone());
        v.project_level(&abs, true);
        for c in project::find_collections(&abs) {
            v.collection(&c, true);
        }
        return v.finish();
    }
    if abs.join(rigel_model::fs::COLLECTION_FILE).is_file() {
        return match project::find_project(&abs) {
            Some(p) => {
                let mut v = Validator::new(p.clone());
                v.project_level(&p, true);
                v.collection(&abs, true);
                v.finish()
            }
            None => {
                let mut v = Validator::new(abs.clone());
                v.push(
                    Level::Error,
                    code::PROJECT,
                    &abs,
                    None,
                    "this collection is in no project (no rigel-project.toml above it)".into(),
                    format!(
                        "run `rigel new project {}` (or open it in Rigel and choose \"Create \
                         project here\")",
                        abs.display()
                    ),
                );
                v.collection(&abs, true);
                v.finish()
            }
        };
    }
    // A folder inside a project (a test folder, `environments/`, ...): the project is checked
    // and only the problems of files under the folder are reported.
    if let Some(p) = project::find_project(&abs) {
        let mut v = Validator::new(p.clone());
        v.project_level(&p, true);
        for c in project::find_collections(&p) {
            v.collection(&c, true);
        }
        v.report_under = Some(format!("{}/", v.rel(&abs)));
        return v.finish();
    }
    let mut v = Validator::new(abs.clone());
    v.push(
        Level::Error,
        code::PROJECT,
        &abs,
        None,
        "not a Rigel project or collection (no rigel-project.toml or rigel.toml)".into(),
        "run `rigel new project <dir>` to start one".into(),
    );
    v.finish()
}

/// Validate one file in the context of its project; only its own problems are reported.
fn validate_file(file: &Path) -> Report {
    let dir = file.parent().unwrap_or(file);
    let project = project::find_project(dir);
    let collection = collection_root_of(dir);
    let base = project
        .clone()
        .or_else(|| collection.clone())
        .unwrap_or_else(|| dir.to_path_buf());
    let mut v = Validator::new(base);
    if let Some(p) = &project {
        v.project_level(p, false);
    }
    if let Some(c) = &collection {
        v.collection(c, false);
    }
    let rel = v.rel(file);
    v.report_on = vec![rel.clone()];
    v.files = 0;
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = dir.file_name().map(|n| n.to_string_lossy().into_owned());
    match read(file) {
        Err(e) => v.push(Level::Error, code::TOML, file, None, e, String::new()),
        Ok(text) => {
            v.files = 1;
            if name == PROJECT_FILE {
                v.check_project_file(file, &text);
            } else if name == rigel_model::fs::COLLECTION_FILE {
                v.check_collection_file(file, &text);
            } else if name == rigel_model::fs::FOLDER_FILE {
                v.check_folder_file(file, &text);
            } else if rigel_model::fs::is_item_file(&name) {
                v.check_item(file, &text);
            } else if parent.as_deref() == Some(rigel_model::fs::ENV_DIR) {
                v.check_env_file(file, &text);
            } else if is_connection_file(file) {
                v.check_connection_file(file, &text);
            } else if name.ends_with(".py") {
                v.check_python_lib(file, &text);
            } else {
                v.toml_only(file, &text);
            }
        }
    }
    v.finish()
}

/// Check the text of an item an agent is about to write at `file` (inside the collection at
/// `collection`, which need not exist yet as a file). The project's environments,
/// connections and the run values other items set are taken into account; only this item's
/// problems are returned.
pub fn check_item_text(collection: &Path, file: &Path, text: &str) -> Vec<Problem> {
    check_items_text(collection, &[(file.to_path_buf(), text.to_owned())])
}

/// [`check_item_text`] for several new items written together (the steps of one test): the
/// values each step's scripts set count for the others.
pub fn check_items_text(collection: &Path, items: &[(PathBuf, String)]) -> Vec<Problem> {
    let project = project::find_project(collection);
    let base = project.clone().unwrap_or_else(|| collection.to_path_buf());
    let mut v = Validator::new(base);
    if let Some(p) = &project {
        v.project_level(p, false);
    }
    v.collection(collection, false);
    v.report_on = items.iter().map(|(f, _)| v.rel(f)).collect();
    for (_, text) in items {
        checks::script_sets(text, &mut v.run_set);
        if let Ok(r) = toml::from_str::<Request>(text) {
            v.run_set.extend(r.extract.into_iter().map(|x| x.name));
        }
    }
    for (file, text) in items {
        v.check_item(file, text);
    }
    v.finish().problems
}

/// Problems that make a new item unusable (refused before writing): syntax, schema, unknown
/// keys, script language, missing sections, SQL injection risk, parameter counts and literal
/// secrets. A missing connection or variable is reported but does not block: the user may
/// add it next.
pub fn blocks_write(p: &Problem) -> bool {
    p.level == Level::Error
        && !matches!(
            p.code,
            code::MISSING_CONNECTION | code::MISSING_VARIABLE | code::PROJECT
        )
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("cannot read the file: {e}"))
}

fn collection_root_of(dir: &Path) -> Option<PathBuf> {
    let mut d = Some(dir);
    for _ in 0..project::MAX_LEVELS {
        let cur = d?;
        if cur.join(rigel_model::fs::COLLECTION_FILE).is_file() {
            return Some(cur.to_path_buf());
        }
        if cur.join(PROJECT_FILE).is_file() {
            return None;
        }
        d = cur.parent();
    }
    None
}

/// Line of the `i`-th `[[fixtures]]` header.
fn fixture_line(text: &str, i: usize) -> Option<usize> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| l.trim_start().starts_with("[[fixtures]]"))
        .nth(i)
        .map(|(n, _)| n + 1)
}

/// Service names a `kind = "service"` fixture may start.
pub const FIXTURE_SERVICES: [&str; 4] = ["mail", "sms", "webhooks", "oidc"];

/// Problems of one fixture (message, hint); `project` resolves a mock `source`. Shared with
/// the runner, which refuses a fixture with any problem before starting anything.
pub fn fixture_problems(project: &Path, f: &rigel_model::FixtureSpec) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut not_for = |key: &str, set: bool, kind: &str| {
        if set {
            out.push((
                format!("`{key}` does not apply to a `{kind}` fixture"),
                "remove it".to_owned(),
            ));
        }
    };
    match f.kind.as_str() {
        "mock" => {
            not_for("name", f.name.is_some(), "mock");
        }
        "service" => {
            not_for("source", f.source.is_some(), "service");
            not_for("port", f.port.is_some(), "service");
            not_for("faults", !f.faults.is_empty(), "service");
        }
        _ => {}
    }
    match f.kind.as_str() {
        "mock" => {
            match f.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                None => out.push((
                    "a mock fixture needs `source`".into(),
                    "a collection folder or OpenAPI file, relative to the project root, e.g. \
                     `source = \"mocks/orders\"`"
                        .into(),
                )),
                Some(src) => {
                    let rel = Path::new(src);
                    let outside = rel.is_absolute()
                        || rel
                            .components()
                            .any(|c| !matches!(c, std::path::Component::Normal(_)));
                    if outside {
                        out.push((
                            "the mock `source` must be a path inside the project (no `..`, \
                             not absolute)"
                                .into(),
                            String::new(),
                        ));
                    } else {
                        let full = project.join(rel);
                        let inside = std::fs::canonicalize(&full)
                            .ok()
                            .zip(std::fs::canonicalize(project).ok());
                        match inside {
                            None => out.push((
                                format!("the mock `source` {src} does not exist"),
                                "save the mock's examples there (a collection folder) or put \
                                 the OpenAPI file there"
                                    .into(),
                            )),
                            Some((real, root)) if !real.starts_with(&root) => out.push((
                                "the mock `source` leads outside the project (symlink)".into(),
                                String::new(),
                            )),
                            Some(_) => {}
                        }
                    }
                }
            }
            match f.port {
                None => out.push((
                    "a mock fixture needs `port`".into(),
                    "a fixed loopback port the environment's base URL points at, e.g. \
                     `port = 4010`"
                        .into(),
                )),
                Some(p) if p < 1024 => out.push((
                    format!("port {p} is below 1024"),
                    "use a port from 1024 to 65535".into(),
                )),
                Some(_) => {}
            }
            for rule in &f.faults {
                let shaped = rule
                    .rsplit_once('=')
                    .is_some_and(|(l, r)| !l.trim().is_empty() && !r.trim().is_empty());
                if !shaped {
                    out.push((
                        format!("fault rule {rule:?} is not `[METHOD ]PATH=KIND[:ARG][@N]`"),
                        "e.g. `GET /items=status:429@1` answers 429 to the first GET".into(),
                    ));
                }
            }
        }
        "service" => match f.name.as_deref() {
            Some(n) if FIXTURE_SERVICES.contains(&n) => {}
            other => out.push((
                format!("unknown service {:?}", other.unwrap_or_default()),
                format!(
                    "`name` is one of: {} (ports from services/services.toml)",
                    FIXTURE_SERVICES.join(", ")
                ),
            )),
        },
        other => out.push((
            format!("unknown fixture kind {other:?}"),
            "`kind` is `mock` (rigel mock) or `service` (rigel services); fixtures never \
             start other programs"
                .into(),
        )),
    }
    out
}

fn is_connection_file(file: &Path) -> bool {
    let fam = file.parent().and_then(Path::file_name);
    let top = file
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name);
    top.is_some_and(|t| t == CONNECTIONS_DIR)
        && fam.is_some_and(|f| project::CONNECTION_FOLDERS.iter().any(|c| f == *c))
}

/// One place a variable is used.
struct Use {
    var: String,
    file: String,
    line: Option<usize>,
    /// Environments the use is limited to (a connection tagged `environments = [...]`).
    only: Vec<String>,
}

/// One environment file.
struct EnvInfo {
    name: String,
    keys: BTreeSet<String>,
    /// Keys marked `secret = true`.
    secret_keys: BTreeSet<String>,
}

/// A secret named by an OAuth 2.0 `client_key_var` / `client_key_password_var` (ADR 0044).
struct KeyVar {
    var: String,
    field: &'static str,
    file: String,
    line: Option<usize>,
}

/// Validation state: context (environments, connections, run values) and problems.
struct Validator {
    base: PathBuf,
    report_on: Vec<String>,
    envs: Vec<EnvInfo>,
    envs_loaded: bool,
    db_conns: BTreeMap<String, String>,
    msg_conns: BTreeMap<String, String>,
    run_set: BTreeSet<String>,
    uses: Vec<Use>,
    key_vars: Vec<KeyVar>,
    problems: Vec<Problem>,
    files: usize,
    /// Files checked, relative to `base`.
    checked: Vec<String>,
    /// Report only problems of files under this folder (`rel/`).
    report_under: Option<String>,
    /// Reviewed "not a secret" overrides of the project (`not-secret.toml`).
    overrides: Vec<SecretOverride>,
}

impl Validator {
    fn new(base: PathBuf) -> Self {
        let (overrides, file_problems) = overrides::load(&base);
        let mut v = Self {
            base,
            report_on: Vec::new(),
            envs: Vec::new(),
            envs_loaded: false,
            db_conns: BTreeMap::new(),
            msg_conns: BTreeMap::new(),
            run_set: BTreeSet::new(),
            uses: Vec::new(),
            key_vars: Vec::new(),
            problems: Vec::new(),
            files: 0,
            checked: Vec::new(),
            report_under: None,
            overrides,
        };
        let file = v.base.join(NOT_SECRET_FILE);
        for (line, message, hint) in file_problems {
            v.push(Level::Error, code::PROJECT, &file, line, message, hint);
        }
        v
    }

    /// True when a reviewed override marks `key` in `file` as not a secret (marks it used).
    fn overridden(&mut self, file: &Path, key: &str) -> bool {
        let rel = self.rel(file);
        let key = key.trim_end_matches('=');
        let mut hit = false;
        for o in &mut self.overrides {
            if o.path == rel && o.key.eq_ignore_ascii_case(key) {
                o.used = true;
                hit = true;
            }
        }
        hit
    }

    fn rel(&self, p: &Path) -> String {
        let r = p.strip_prefix(&self.base).unwrap_or(p);
        let s = r
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if s.is_empty() { ".".into() } else { s }
    }

    fn count(&mut self, file: &Path) {
        self.files += 1;
        let rel = self.rel(file);
        self.checked.push(rel);
    }

    fn push(
        &mut self,
        level: Level,
        code: &'static str,
        file: &Path,
        line: Option<usize>,
        message: String,
        hint: String,
    ) {
        let file = self.rel(file);
        self.problems.push(Problem {
            level,
            code,
            file,
            line,
            message,
            hint,
        });
    }

    fn finish(mut self) -> Report {
        self.check_variables();
        self.check_key_vars();
        if !self.report_on.is_empty() {
            let only = &self.report_on;
            self.problems.retain(|p| only.contains(&p.file));
            self.overrides.retain(|o| only.contains(&o.path));
        }
        if let Some(prefix) = &self.report_under {
            self.problems
                .retain(|p| p.file.starts_with(prefix.as_str()));
            self.overrides
                .retain(|o| o.path.starts_with(prefix.as_str()));
            self.files = self
                .checked
                .iter()
                .filter(|f| f.starts_with(prefix.as_str()))
                .count();
        }
        self.problems
            .sort_by(|a, b| (&a.file, a.line, b.level).cmp(&(&b.file, b.line, a.level)));
        self.problems.dedup();
        let errors = self
            .problems
            .iter()
            .filter(|p| p.level == Level::Error)
            .count();
        Report {
            root: self.base.display().to_string(),
            files: self.files,
            errors,
            warnings: self.problems.len() - errors,
            problems: self.problems,
            overrides: self.overrides,
        }
    }

    // ------------------------------------------------------------ generic parsing

    /// Parse `text` as a table; a syntax error is reported.
    fn table(&mut self, file: &Path, text: &str) -> Option<toml::Table> {
        match text.parse::<toml::Table>() {
            Ok(t) => Some(t),
            Err(e) => {
                let line = e.span().map(|s| line_at(text, s.start));
                self.push(
                    Level::Error,
                    code::TOML,
                    file,
                    line,
                    format!("invalid TOML: {}", e.message().trim()),
                    "fix the syntax (strings in quotes, one key per line, '''...''' for \
                     multi-line text)"
                        .into(),
                );
                None
            }
        }
    }

    /// Parse `text` into `T`, reporting type errors and unknown keys.
    fn typed<T>(&mut self, file: &Path, text: &str, table: &toml::Table) -> Option<T>
    where
        T: Serialize + DeserializeOwned + PartialEq,
    {
        self.typed_as(file, text, None, table)
    }

    /// [`Self::typed`], parsing `parse` instead of `text` when given (lines still refer to
    /// `text`; an error in the substitute has no line).
    fn typed_as<T>(
        &mut self,
        file: &Path,
        text: &str,
        parse: Option<&str>,
        table: &toml::Table,
    ) -> Option<T>
    where
        T: Serialize + DeserializeOwned + PartialEq,
    {
        let typed: T = match toml::from_str(parse.unwrap_or(text)) {
            Ok(t) => t,
            Err(e) => {
                let line = e
                    .span()
                    .filter(|_| parse.is_none())
                    .map(|s| line_at(text, s.start));
                self.push(
                    Level::Error,
                    code::SCHEMA,
                    file,
                    line,
                    e.message().trim().to_owned(),
                    "fix the value's name or type; see docs/file-format.md".into(),
                );
                return None;
            }
        };
        let patched: Option<toml::Table> = parse.and_then(|p| toml::from_str(p).ok());
        for path in unknown_keys(patched.as_ref().unwrap_or(table), &typed) {
            let line = line_of_key(text, &path);
            self.push(
                Level::Error,
                code::UNKNOWN_KEY,
                file,
                line,
                format!("unknown key `{}`", path_text(&path)),
                unknown_key_hint(&path),
            );
        }
        Some(typed)
    }

    fn toml_only(&mut self, file: &Path, text: &str) {
        self.table(file, text);
    }

    /// Known-provider secrets (AWS, GitHub, Stripe, JWT, private keys, ...) in any file.
    fn scan_secrets(&mut self, file: &Path, text: &str) {
        let rel = self.rel(file);
        for f in rigel_secretscan::scan_text(&rel, text) {
            let dup = self
                .problems
                .iter()
                .any(|p| p.code == code::SECRET && p.file == rel && p.line == Some(f.line));
            if !dup {
                self.push(
                    Level::Error,
                    code::SECRET,
                    file,
                    Some(f.line),
                    format!("a credential ({}) is written in the file", f.rule),
                    "move it to a secret variable: `{{name}}` here, the value in the OS \
                     keychain or RIGEL_SECRET_<NAME> (rotate it if it was committed)"
                        .into(),
                );
            }
        }
    }

    /// Report bad script `lang` values in the `[scripts]` table of `t`. When there is one,
    /// returns the file text with every bad `lang` replaced by a valid one, to parse the rest.
    fn check_langs(&mut self, file: &Path, text: &str, t: &toml::Table) -> Option<String> {
        let Some(toml::Value::Table(scripts)) = t.get("scripts") else {
            return None;
        };
        let mut ok = true;
        let mut fixed = scripts.clone();
        for hook in checks::HOOKS {
            let Some(toml::Value::Table(h)) = scripts.get(hook) else {
                continue;
            };
            if let Some(lang) = h.get("lang") {
                let good = lang.as_str().is_some_and(|l| checks::LANGS.contains(&l));
                if !good {
                    ok = false;
                    if let Some(toml::Value::Table(fh)) = fixed.get_mut(hook) {
                        fh.insert("lang".into(), toml::Value::String("js".into()));
                    }
                    let path = [
                        Seg::Key("scripts".into()),
                        Seg::Key(hook.into()),
                        Seg::Key("lang".into()),
                    ];
                    let shown = lang.as_str().unwrap_or("(not a string)");
                    self.push(
                        Level::Error,
                        code::SCRIPT_LANG,
                        file,
                        line_of_key(text, &path),
                        format!("unknown script language `{shown}` in [scripts.{hook}]"),
                        "use `lang = \"python\"` or `lang = \"js\"`".into(),
                    );
                }
            }
        }
        if ok {
            return None;
        }
        let mut whole = t.clone();
        whole.insert("scripts".into(), toml::Value::Table(fixed));
        toml::to_string(&whole).ok()
    }

    // --------------------------------------------------------------- project level

    /// Load (and with `report`, check) the project file, environments and connections.
    fn project_level(&mut self, root: &Path, report: bool) {
        if report {
            self.load_project(root);
        } else {
            let mut v = Validator::new(self.base.clone());
            v.load_project(root);
            self.envs = v.envs;
            self.envs_loaded = v.envs_loaded;
            self.db_conns = v.db_conns;
            self.msg_conns = v.msg_conns;
            self.uses.extend(v.uses);
            self.run_set.extend(v.run_set);
        }
    }

    fn load_project(&mut self, root: &Path) {
        let pf = root.join(PROJECT_FILE);
        let selected = match read(&pf) {
            Ok(text) => {
                self.count(&pf);
                self.check_project_file(&pf, &text)
            }
            Err(_) => None,
        };
        let env_dir = root.join(rigel_model::fs::ENV_DIR);
        self.envs_loaded = true;
        for path in sorted_files(&env_dir, "toml") {
            if let Ok(text) = read(&path) {
                self.count(&path);
                self.check_env_file(&path, &text);
            }
        }
        if self.envs.is_empty() {
            self.push(
                Level::Error,
                code::PROJECT,
                &env_dir,
                None,
                "the project has no environment".into(),
                "add environments/local.toml with `name = \"local\"` (every project needs one)"
                    .into(),
            );
        }
        if let Some((name, line)) = selected
            && !self.envs.iter().any(|e| e.name.eq_ignore_ascii_case(&name))
        {
            self.push(
                Level::Error,
                code::PROJECT,
                &pf,
                line,
                format!("the selected environment `{name}` does not exist"),
                format!(
                    "set `environment` to one of: {}",
                    self.env_names().join(", ")
                ),
            );
        }
        let croot = root.join(CONNECTIONS_DIR);
        for family in project::CONNECTION_FOLDERS {
            for path in sorted_files(&croot.join(family), "toml") {
                if let Ok(text) = read(&path) {
                    self.count(&path);
                    self.check_connection_file(&path, &text);
                }
            }
        }
    }

    fn env_names(&self) -> Vec<String> {
        self.envs.iter().map(|e| e.name.clone()).collect()
    }

    /// Returns the selected environment and its line.
    fn check_project_file(&mut self, file: &Path, text: &str) -> Option<(String, Option<usize>)> {
        let t = self.table(file, text)?;
        let meta: ProjectMeta = self.typed(file, text, &t)?;
        if meta.name.trim().is_empty() {
            self.push(
                Level::Warning,
                code::PROJECT,
                file,
                line_of(text, "name"),
                "the project has no name".into(),
                "set `name = \"Shop\"`".into(),
            );
        }
        meta.environment
            .map(|e| (e, line_of_key(text, &[Seg::Key("environment".into())])))
    }

    fn check_env_file(&mut self, file: &Path, text: &str) {
        self.scan_secrets(file, text);
        let Some(t) = self.table(file, text) else {
            return;
        };
        let Some(env) = self.typed::<Environment>(file, text, &t) else {
            return;
        };
        let raw_vars = t.get("variables").and_then(toml::Value::as_array);
        for (i, var) in env.variables.iter().enumerate() {
            let line = line_of(text, &format!("\"{}\"", var.key));
            let raw = raw_vars
                .and_then(|a| a.get(i))
                .and_then(toml::Value::as_table);
            let unmarked = raw.and_then(|r| r.get("secret")) == Some(&toml::Value::Boolean(false));
            let literal = !checks::is_reference(&var.value);
            if var.secret && literal {
                self.push(
                    Level::Error,
                    code::SECRET,
                    file,
                    line,
                    format!("secret variable `{}` has its value in the file", var.key),
                    format!(
                        "keep `secret = true` and leave `value` empty; the value lives in the \
                         OS keychain (Rigel's environment editor) or RIGEL_SECRET_{} in CI",
                        secret_env(&var.key)
                    ),
                );
            } else if !var.secret
                && !unmarked
                && literal
                && checks::is_secret_name(&var.key)
                && !rigel_secretscan::is_paging_cursor(&var.key, &var.value)
                && !self.overridden(file, &var.key)
            {
                self.push(
                    Level::Error,
                    code::SECRET,
                    file,
                    line,
                    format!(
                        "variable `{}` is named like a credential and holds a literal value",
                        var.key
                    ),
                    format!(
                        "mark it `secret = true` with an empty value (value from the keychain or \
                         RIGEL_SECRET_{}), or write `secret = false` if it is not a secret",
                        secret_env(&var.key)
                    ),
                );
            }
        }
        if env.name.trim().is_empty() {
            self.push(
                Level::Error,
                code::PROJECT,
                file,
                Some(1),
                "the environment has no name".into(),
                "add `name = \"staging\"` at the top".into(),
            );
            return;
        }
        self.envs.push(EnvInfo {
            name: env.name,
            secret_keys: env
                .variables
                .iter()
                .filter(|v| v.secret)
                .map(|v| v.key.clone())
                .collect(),
            keys: env.variables.into_iter().map(|v| v.key).collect(),
        });
    }

    fn check_connection_file(&mut self, file: &Path, text: &str) {
        let Some(t) = self.table(file, text) else {
            return;
        };
        let name = file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let fam_dir = file
            .parent()
            .and_then(Path::file_name)
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        let kind = t
            .get("kind")
            .and_then(toml::Value::as_str)
            .map(|k| k.trim().to_ascii_lowercase());
        let known: &[&str] = match fam_dir.as_str() {
            "databases" => checks::DB_KINDS,
            "messaging" => Family::Messaging.kinds(),
            "storage" => Family::Storage.kinds(),
            _ => Family::Observability.kinds(),
        };
        let kind = match kind {
            Some(k) => k,
            // The older messaging layout: `messaging/<kind>.toml`.
            None if fam_dir == "messaging" && conn::MESSAGING_KINDS.contains(&name.as_str()) => {
                name.clone()
            }
            None => {
                self.push(
                    Level::Error,
                    code::KIND,
                    file,
                    Some(1),
                    "the connection has no `kind`".into(),
                    format!("add `kind = \"...\"` (one of {})", known.join(", ")),
                );
                String::new()
            }
        };
        if !kind.is_empty() && !known.contains(&kind.as_str()) {
            self.push(
                Level::Warning,
                code::KIND,
                file,
                line_of(text, "kind"),
                format!("unknown {fam_dir} kind `{kind}`"),
                format!("one of {}", known.join(", ")),
            );
        }
        for f in conn::scan(&t) {
            let leaf = f.field.rsplit('.').next().unwrap_or(&f.field).to_owned();
            let line = line_of_key(
                text,
                &f.field
                    .split('.')
                    .map(|s| Seg::Key(s.to_owned()))
                    .collect::<Vec<_>>(),
            )
            .or_else(|| line_of(text, &leaf));
            self.push(
                Level::Error,
                code::SECRET,
                file,
                line,
                format!("`{}` holds a credential", f.field),
                f.message(),
            );
        }
        self.scan_secrets(file, text);
        // `{{placeholders}}` in the connection must come from the environments it exists in.
        let only = conn::environments_of(&t).unwrap_or_default();
        let mut used = BTreeSet::new();
        if let Ok(v) = serde_json::to_value(&t) {
            checks::placeholders_in(&v, &mut used);
        }
        let rel = self.rel(file);
        for var in used {
            let line = line_of(text, &format!("{{{{{var}"));
            self.uses.push(Use {
                var,
                file: rel.clone(),
                line,
                only: only.clone(),
            });
        }
        match fam_dir.as_str() {
            "databases" => {
                self.db_conns.insert(name, kind);
            }
            "messaging" => {
                self.msg_conns.insert(name, kind);
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ collection level

    /// Walk a collection: `rigel.toml`, `folder.toml` files and items. With `report` false
    /// only the run values (script `.set(...)`, extract rules, data columns) are gathered.
    fn collection(&mut self, root: &Path, report: bool) {
        let mut files = Vec::new();
        walk_collection(root, root, &mut files);
        for f in &files {
            if let Ok(text) = read(f) {
                checks::script_sets(&text, &mut self.run_set);
            }
        }
        data_columns(root, &mut self.run_set);
        if !report {
            for f in files.iter().filter(|f| is_item(f)) {
                if let Ok(r) =
                    read(f).and_then(|t| toml::from_str::<Request>(&t).map_err(|e| e.to_string()))
                {
                    self.run_set.extend(r.extract.into_iter().map(|x| x.name));
                }
            }
            return;
        }
        for f in &files {
            let Ok(text) = read(f) else { continue };
            self.count(f);
            let name = f
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name == rigel_model::fs::COLLECTION_FILE {
                self.check_collection_file(f, &text);
            } else if name == rigel_model::fs::FOLDER_FILE {
                self.check_folder_file(f, &text);
            } else {
                self.check_item(f, &text);
            }
        }
        let mut libs = Vec::new();
        python_libs(&root.join("scripts").join("lib"), 0, &mut libs);
        for f in &libs {
            let Ok(text) = read(f) else { continue };
            self.count(f);
            self.check_python_lib(f, &text);
        }
    }

    /// Python scripts in the `[scripts]` table of `t`: refused imports and `open(` calls.
    fn check_python_scripts(&mut self, file: &Path, text: &str, t: &toml::Table) {
        let Some(toml::Value::Table(scripts)) = t.get("scripts") else {
            return;
        };
        for hook in checks::HOOKS {
            let Some(toml::Value::Table(h)) = scripts.get(hook) else {
                continue;
            };
            if h.get("lang").and_then(toml::Value::as_str) != Some("python") {
                continue;
            }
            let Some(code) = h.get("code").and_then(toml::Value::as_str) else {
                continue;
            };
            let path = [
                Seg::Key("scripts".into()),
                Seg::Key(hook.into()),
                Seg::Key("code".into()),
            ];
            let at = line_of_key(text, &path);
            for hit in python::scan(code) {
                let line = at.map(|l| script_line(text, l, &hit));
                self.push_python(file, line, &hit, &format!(" in [scripts.{hook}]"));
            }
        }
    }

    /// A library module (`scripts/lib/*.py`).
    fn check_python_lib(&mut self, file: &Path, text: &str) {
        for hit in python::scan(text) {
            self.push_python(file, Some(hit.line), &hit, "");
        }
    }

    fn push_python(&mut self, file: &Path, line: Option<usize>, hit: &python::Hit, at: &str) {
        let (code, message, hint) = match &hit.finding {
            python::Finding::Import(name) => (
                code::SCRIPT_IMPORT,
                format!(
                    "the Python script{at} imports `{name}`, which the sandbox does not provide"
                ),
                python::import_hint(name),
            ),
            python::Finding::Open => (
                code::SCRIPT_OPEN,
                format!("the Python script{at} calls `open(`; scripts have no file access"),
                "use the response, variables or the collection's data files (data/*.csv) instead"
                    .into(),
            ),
        };
        self.push(Level::Error, code, file, line, message, hint);
    }

    fn check_collection_file(&mut self, file: &Path, text: &str) {
        self.scan_secrets(file, text);
        let Some(t) = self.table(file, text) else {
            return;
        };
        // A bad `lang` is reported; the rest of the file is still checked.
        let patched = self.check_langs(file, text, &t);
        self.check_python_scripts(file, text, &t);
        let Some(meta) = self.typed_as::<CollectionMeta>(file, text, patched.as_deref(), &t) else {
            return;
        };
        self.auth_problems(file, text, &meta.auth, "auth");
        self.note_uses(file, text, &serde_json::to_value(&meta.auth).ok());
    }

    fn check_folder_file(&mut self, file: &Path, text: &str) {
        self.scan_secrets(file, text);
        let Some(t) = self.table(file, text) else {
            return;
        };
        // A bad `lang` is reported; the rest of the file is still checked.
        let patched = self.check_langs(file, text, &t);
        self.check_python_scripts(file, text, &t);
        let Some(meta) = self.typed_as::<FolderMeta>(file, text, patched.as_deref(), &t) else {
            return;
        };
        self.auth_problems(file, text, &meta.auth, "auth");
        self.note_uses(file, text, &serde_json::to_value(&meta.auth).ok());
        self.check_fixtures(file, text, &meta.fixtures);
    }

    /// `[[fixtures]]` of a folder (ADR 0048): a known kind with its own keys, a mock source
    /// inside the project, a loopback port in 1024..=65535 used once, fault rules shaped as
    /// `rigel mock --fault` takes them, a known service name.
    fn check_fixtures(&mut self, file: &Path, text: &str, fixtures: &[rigel_model::FixtureSpec]) {
        let mut ports = BTreeSet::new();
        for (i, f) in fixtures.iter().enumerate() {
            let line = fixture_line(text, i);
            for (message, hint) in fixture_problems(&self.base, f) {
                self.push(Level::Error, code::KIND, file, line, message, hint);
            }
            if let Some(p) = f.port
                && !ports.insert(p)
            {
                self.push(
                    Level::Error,
                    code::KIND,
                    file,
                    line,
                    format!("port {p} is used by two fixtures of this folder"),
                    "give each mock its own port".into(),
                );
            }
        }
    }

    /// OAuth 2.0 signed assertions (ADR 0044): the key is named, never written. A missing
    /// or malformed name is reported here; whether the name is a secret variable is checked
    /// once every environment is known ([`Self::check_key_vars`]).
    fn key_var_problems(&mut self, file: &Path, text: &str, auth: &rigel_model::Auth) {
        let rigel_model::Auth::OAuth2(o) = auth else {
            return;
        };
        let signs = o.client_auth == rigel_model::OAuth2ClientAuth::PrivateKeyJwt
            || o.grant == rigel_model::OAuth2Grant::JwtBearer;
        if !signs {
            return;
        }
        let at = |k: &str| line_of_key(text, &[Seg::Key("auth".into()), Seg::Key(k.into())]);
        let name = o.client_key_var.as_deref().map(str::trim).unwrap_or("");
        if name.is_empty() {
            self.push(
                Level::Error,
                code::SECRET,
                file,
                at("client_auth").or_else(|| at("grant")),
                "OAuth 2.0 private_key_jwt / jwt_bearer needs `client_key_var`".into(),
                "add `client_key_var = \"APP_CERT\"`: the name of a secret variable holding \
                 the PEM private key or base64 PKCS#12 bundle (value in the OS keychain, a vault \
                 reference or RIGEL_SECRET_APP_CERT)"
                    .into(),
            );
        }
        for (field, value) in [
            ("client_key_var", o.client_key_var.as_deref()),
            (
                "client_key_password_var",
                o.client_key_password_var.as_deref(),
            ),
        ] {
            let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
                continue;
            };
            let is_name = v.len() <= 128
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
            if !is_name {
                self.push(
                    Level::Error,
                    code::SECRET,
                    file,
                    at(field),
                    format!("`auth.{field}` must be the name of a secret, not a value"),
                    "write the bare variable name (`APP_CERT`, no {{braces}}); the key or \
                     password itself lives in the OS keychain, a vault reference or \
                     RIGEL_SECRET_<NAME> (rotate it if it was committed)"
                        .into(),
                );
                continue;
            }
            let rel = self.rel(file);
            self.key_vars.push(KeyVar {
                var: v.to_owned(),
                field,
                file: rel,
                line: at(field),
            });
        }
    }

    /// Every `client_key_var` must name a secret variable: defined but not secret is an
    /// error (its value would be stored in the file and shown); defined nowhere is a
    /// warning (it can still come from RIGEL_SECRET_<NAME> in CI).
    fn check_key_vars(&mut self) {
        if !self.envs_loaded || self.envs.is_empty() {
            return;
        }
        let vars = std::mem::take(&mut self.key_vars);
        for k in &vars {
            let plain: Vec<&str> = self
                .envs
                .iter()
                .filter(|e| e.keys.contains(&k.var) && !e.secret_keys.contains(&k.var))
                .map(|e| e.name.as_str())
                .collect();
            let anywhere = self.envs.iter().any(|e| e.keys.contains(&k.var));
            let (level, message) = if !plain.is_empty() {
                (
                    Level::Error,
                    format!(
                        "`{}` (auth.{}) is not marked secret in environment(s): {}",
                        k.var,
                        k.field,
                        plain.join(", ")
                    ),
                )
            } else if !anywhere {
                (
                    Level::Warning,
                    format!(
                        "`{}` (auth.{}) is not a secret variable of any environment",
                        k.var, k.field
                    ),
                )
            } else {
                continue;
            };
            self.problems.push(Problem {
                level,
                code: code::SECRET,
                file: k.file.clone(),
                line: k.line,
                message,
                hint: format!(
                    "add `{}` with `secret = true` and an empty value to every environment \
                     (value in the OS keychain or a vault reference), or set RIGEL_SECRET_{} in CI",
                    k.var, k.var
                ),
            });
        }
        self.key_vars = vars;
    }

    fn auth_problems(&mut self, file: &Path, text: &str, auth: &rigel_model::Auth, at: &str) {
        self.key_var_problems(file, text, auth);
        for field in checks::auth_literals(auth, at) {
            let leaf = field.rsplit('.').next().unwrap_or(&field).to_owned();
            if self.overridden(file, &leaf) {
                continue;
            }
            self.push(
                Level::Error,
                code::SECRET,
                file,
                line_of_key(text, &[Seg::Key("auth".into()), Seg::Key(leaf)]),
                format!("`{field}` holds a literal credential"),
                "write `{{name}}` and mark `name` secret in the environments (value in the OS \
                 keychain or RIGEL_SECRET_<NAME>)"
                    .into(),
            );
        }
    }

    fn note_uses(&mut self, file: &Path, text: &str, v: &Option<serde_json::Value>) {
        let Some(v) = v else { return };
        let mut used = BTreeSet::new();
        checks::placeholders_in(v, &mut used);
        let rel = self.rel(file);
        for var in used {
            let line = line_of(text, &format!("{{{{{var}"))
                .or_else(|| line_of(text, &format!("{{{{ {var}")));
            self.uses.push(Use {
                var,
                file: rel.clone(),
                line,
                only: Vec::new(),
            });
        }
    }

    /// Check one item (`*.req.toml`).
    fn check_item(&mut self, file: &Path, text: &str) {
        self.scan_secrets(file, text);
        let Some(t) = self.table(file, text) else {
            return;
        };
        // A bad `lang` is reported; the rest of the file is still checked.
        let patched = self.check_langs(file, text, &t);
        self.check_python_scripts(file, text, &t);
        let Some(mut r) = self.typed_as::<Request>(file, text, patched.as_deref(), &t) else {
            return;
        };
        // The loader treats a `*.manual.toml` as a manual step even without `kind`.
        if file
            .file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with(rigel_model::fs::MANUAL_EXT))
        {
            r.kind = RequestKind::Manual;
        }
        checks::script_sets(text, &mut self.run_set);
        self.run_set
            .extend(r.extract.iter().map(|x| x.name.clone()));
        if r.name.trim().is_empty() {
            self.push(
                Level::Warning,
                code::KIND,
                file,
                Some(1),
                "the item has no `name`".into(),
                "add `name = \"Create order\"` (shown in the sidebar and reports)".into(),
            );
        }
        self.key_var_problems(file, text, &r.auth);
        for (field, key) in checks::request_literals(&r) {
            if self.overridden(file, &key) {
                continue;
            }
            self.push(
                Level::Error,
                code::SECRET,
                file,
                line_of(text, &key),
                format!("{field} holds a literal credential"),
                "write `{{name}}` instead and mark `name` secret in the environments (value in \
                 the OS keychain or RIGEL_SECRET_<NAME>)"
                    .into(),
            );
        }
        match r.kind {
            RequestKind::Http | RequestKind::Graphql => {
                if r.url.trim().is_empty() {
                    self.push(
                        Level::Error,
                        code::KIND,
                        file,
                        None,
                        "the request has no `url`".into(),
                        "add `url = \"{{base_url}}/orders\"`".into(),
                    );
                }
                if r.method.trim().is_empty() {
                    self.push(
                        Level::Warning,
                        code::KIND,
                        file,
                        None,
                        "the request has no `method`".into(),
                        "add `method = \"GET\"` (or POST, PUT, PATCH, DELETE)".into(),
                    );
                }
            }
            RequestKind::Db => self.check_db(file, text, &r),
            RequestKind::Message => self.check_message(file, text, &r),
            RequestKind::Kafka => self.check_kafka(file, text, &r),
            RequestKind::Mail => self.check_mail(file, text, &r),
            RequestKind::Manual
                if r.instructions
                    .as_deref()
                    .is_none_or(|i| i.trim().is_empty()) =>
            {
                self.push(
                    Level::Error,
                    code::KIND,
                    file,
                    line_of(text, "kind"),
                    "a `kind = \"manual\"` item needs `instructions`".into(),
                    "add `instructions = \"\"\"1. Open the dashboard ...\"\"\"` (the steps a person follows)"
                        .into(),
                );
            }
            _ => {}
        }
        // Variables the item uses (scripts and docs excluded: scripts read them by name).
        let mut v = r.clone();
        v.scripts = Default::default();
        v.docs = None;
        v.examples.clear();
        self.note_uses(file, text, &serde_json::to_value(&v).ok());
    }

    fn check_db(&mut self, file: &Path, text: &str, r: &Request) {
        let Some(db) = &r.db else {
            self.push(
                Level::Error,
                code::KIND,
                file,
                line_of(text, "kind"),
                "a `kind = \"db\"` item needs a [db] section".into(),
                "add [db] with `connection`, `sql` and `params`".into(),
            );
            return;
        };
        let at = |k: &str| [Seg::Key("db".into()), Seg::Key(k.into())];
        let conn_kind = self.db_conns.get(&db.connection).cloned();
        if db.connection.trim().is_empty() {
            self.push(
                Level::Error,
                code::KIND,
                file,
                line_of_key(text, &[Seg::Key("db".into())]),
                "[db] has no `connection`".into(),
                self.conn_hint("databases", &self.db_conns),
            );
        } else if conn_kind.is_none() {
            self.push(
                Level::Error,
                code::MISSING_CONNECTION,
                file,
                line_of_key(text, &at("connection")),
                format!("no database connection named `{}`", db.connection),
                self.conn_hint("databases", &self.db_conns),
            );
        }
        let sql_line = line_of_key(text, &at("sql"));
        if db.sql.trim().is_empty() {
            self.push(
                Level::Error,
                code::KIND,
                file,
                sql_line,
                "[db] has no `sql` statement".into(),
                "add `sql = \"SELECT ... WHERE id = $1\"`".into(),
            );
            return;
        }
        let kind = conn_kind.unwrap_or_default();
        if checks::is_document_statement(&db.sql) {
            return;
        }
        if db.sql.contains("{{") || db.sql.contains("{%") {
            self.push(
                Level::Error,
                code::SQL_VARIABLE,
                file,
                sql_line,
                "`{{variable}}` inside SQL text (pasting values into SQL is SQL injection; the \
                 run refuses it)"
                    .into(),
                format!(
                    "use a placeholder ({}) in `sql` and list the value in `params`, for example \
                     params = [\"{{{{order_id}}}}\"]",
                    checks::placeholder_for(&kind)
                ),
            );
            return;
        }
        let (want, style) = checks::sql_placeholders(&db.sql);
        if want != db.params.len() {
            self.push(
                Level::Error,
                code::PARAMS_COUNT,
                file,
                line_of_key(text, &at("params")).or(sql_line),
                format!(
                    "the statement has {want} placeholder(s) but `params` has {} value(s)",
                    db.params.len()
                ),
                "give one value per placeholder, in order".into(),
            );
        }
        if let Some(style) = style
            && !kind.is_empty()
            && !checks::style_fits(&kind, style)
        {
            self.push(
                Level::Warning,
                code::PARAMS_COUNT,
                file,
                sql_line,
                format!(
                    "`{kind}` connections expect `{}` placeholders",
                    checks::placeholder_for(&kind)
                ),
                format!("write {} instead", checks::placeholder_for(&kind)),
            );
        }
    }

    fn conn_hint(&self, family: &str, have: &BTreeMap<String, String>) -> String {
        let names: Vec<&str> = have.keys().map(String::as_str).collect();
        if names.is_empty() {
            format!("create connections/{family}/<name>.toml (no connections exist yet)")
        } else {
            format!(
                "one of: {} (or create connections/{family}/<name>.toml)",
                names.join(", ")
            )
        }
    }

    fn check_message(&mut self, file: &Path, text: &str, r: &Request) {
        let Some(m) = &r.message else {
            self.push(
                Level::Error,
                code::KIND,
                file,
                line_of(text, "kind"),
                "a `kind = \"message\"` item needs a [message] section".into(),
                "add [message] with `source = \"kafka:<topic>\"` and [message.wait] or \
                 [message.publish]"
                    .into(),
            );
            return;
        };
        let at = |k: &str| [Seg::Key("message".into()), Seg::Key(k.into())];
        match m.source.split_once(':') {
            Some((kind, target)) if !target.is_empty() => {
                if !checks::SOURCE_KINDS.contains(&kind) {
                    self.push(
                        Level::Warning,
                        code::KIND,
                        file,
                        line_of_key(text, &at("source")),
                        format!("unknown message source kind `{kind}`"),
                        format!("one of {}", checks::SOURCE_KINDS.join(", ")),
                    );
                }
            }
            _ => self.push(
                Level::Error,
                code::KIND,
                file,
                line_of_key(text, &at("source")),
                "[message] needs `source = \"<kind>:<target>\"`".into(),
                "for example kafka:orders, sqs:<queue url>, redis:channel:<name>, amqp:<queue>"
                    .into(),
            ),
        }
        self.check_msg_conn(file, text, m.connection_name(), "message");
    }

    fn check_kafka(&mut self, file: &Path, text: &str, r: &Request) {
        let Some(k) = &r.kafka else {
            self.push(
                Level::Error,
                code::KIND,
                file,
                line_of(text, "kind"),
                "a `kind = \"kafka\"` item needs a [kafka] section".into(),
                "add [kafka] with `topic` (and [kafka.consume] to read)".into(),
            );
            return;
        };
        if k.topic.trim().is_empty() {
            self.push(
                Level::Error,
                code::KIND,
                file,
                line_of_key(text, &[Seg::Key("kafka".into())]),
                "[kafka] has no `topic`".into(),
                "add `topic = \"orders\"`".into(),
            );
        }
        self.check_msg_conn(file, text, k.connection_name(), "kafka");
    }

    fn check_mail(&mut self, file: &Path, text: &str, r: &Request) {
        let Some(m) = &r.mail else {
            self.push(
                Level::Error,
                code::KIND,
                file,
                line_of(text, "kind"),
                "a `kind = \"mail\"` item needs a [mail] section".into(),
                "add [mail] with `to`, `subject` and `body`".into(),
            );
            return;
        };
        let at = |k: &str| [Seg::Key("mail".into()), Seg::Key(k.into())];
        if m.to
            .iter()
            .chain(&m.cc)
            .chain(&m.bcc)
            .all(|a| a.trim().is_empty())
        {
            self.push(
                Level::Error,
                code::KIND,
                file,
                line_of_key(text, &at("to")),
                "[mail] has no recipient".into(),
                "add `to = [\"qa@example.test\"]`".into(),
            );
        }
        self.check_msg_conn(file, text, m.connection_name(), "mail");
    }

    fn check_msg_conn(&mut self, file: &Path, text: &str, name: &str, section: &str) {
        if name.is_empty() || self.msg_conns.contains_key(name) {
            return;
        }
        let key = if text.contains("profile") && !text.contains("connection") {
            "profile"
        } else {
            "connection"
        };
        self.push(
            Level::Error,
            code::MISSING_CONNECTION,
            file,
            line_of_key(text, &[Seg::Key(section.into()), Seg::Key(key.into())]),
            format!("no messaging connection named `{name}`"),
            self.conn_hint("messaging", &self.msg_conns),
        );
    }

    // ------------------------------------------------------------------ variables

    fn check_variables(&mut self) {
        if !self.envs_loaded || self.envs.is_empty() {
            return;
        }
        let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
        let uses = std::mem::take(&mut self.uses);
        for u in &uses {
            if self.run_set.contains(&u.var) || !seen.insert((u.var.clone(), u.file.clone())) {
                continue;
            }
            let relevant: Vec<&EnvInfo> = self
                .envs
                .iter()
                .filter(|e| {
                    u.only.is_empty() || u.only.iter().any(|o| o.eq_ignore_ascii_case(&e.name))
                })
                .collect();
            let missing: Vec<&str> = relevant
                .iter()
                .filter(|e| !e.keys.contains(&u.var))
                .map(|e| e.name.as_str())
                .collect();
            if missing.is_empty() {
                continue;
            }
            let (level, message) = if missing.len() == relevant.len() {
                (
                    Level::Error,
                    format!("`{{{{{}}}}}` is used but no environment defines it", u.var),
                )
            } else {
                (
                    Level::Warning,
                    format!(
                        "`{{{{{}}}}}` is missing from environment(s): {}",
                        u.var,
                        missing.join(", ")
                    ),
                )
            };
            self.problems.push(Problem {
                level,
                code: code::MISSING_VARIABLE,
                file: u.file.clone(),
                line: u.line,
                message,
                hint: format!(
                    "add `{}` to every file in environments/ (values may differ per \
                     environment), or set it in an earlier step with \
                     pm.environment.set(\"{}\", ...)",
                    u.var, u.var
                ),
            });
        }
        self.uses = uses;
    }
}

fn secret_env(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn sorted_files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == ext))
        .collect();
    v.sort();
    v
}

fn is_item(p: &Path) -> bool {
    p.file_name()
        .is_some_and(|n| rigel_model::fs::is_item_file(&n.to_string_lossy()))
}

/// `rigel.toml`, every `folder.toml` and every item, in walk order. Same folders as the
/// loader: hidden ones, `environments/`, `connections/` (at a project root), build folders
/// and nested collections are skipped; symlinked folders are not followed.
fn walk_collection(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let is_root = dir == root;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(PathBuf, bool)> = rd
        .filter_map(Result::ok)
        .map(|e| (e.path(), e.file_type().is_ok_and(|t| t.is_dir())))
        .collect();
    entries.sort();
    for (path, is_dir) in entries {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.starts_with('.') {
            continue;
        }
        if is_dir {
            let skip = [
                "target",
                "node_modules",
                rigel_model::fs::ENV_DIR,
                CONNECTIONS_DIR,
            ];
            if is_root && skip.contains(&name.as_str()) {
                continue;
            }
            if path.join(rigel_model::fs::COLLECTION_FILE).is_file() {
                continue;
            }
            walk_collection(root, &path, out);
        } else if (is_root && name == rigel_model::fs::COLLECTION_FILE)
            || (!is_root && name == rigel_model::fs::FOLDER_FILE)
            || rigel_model::fs::is_item_file(&name)
        {
            out.push(path);
        }
    }
}

/// The line in the TOML `text` of a script finding, given the line `code_line` of its `code =`
/// key: the finding's own line when its text is found there (a `'''` string starts on the next
/// line or on the same one), else the first later line with that text, else `code_line`.
fn script_line(text: &str, code_line: usize, hit: &python::Hit) -> usize {
    let lines: Vec<&str> = text.lines().collect();
    let same = |n: usize| {
        n >= 1 && lines.get(n - 1).is_some_and(|l| l.trim() == hit.text) && !hit.text.is_empty()
    };
    for n in [code_line + hit.line, code_line + hit.line - 1] {
        if same(n) {
            return n;
        }
    }
    (code_line..=lines.len())
        .find(|&n| same(n))
        .unwrap_or(code_line)
}

/// `*.py` files under the script library, sorted, a few levels deep.
fn python_libs(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 8 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(PathBuf, bool)> = rd
        .filter_map(Result::ok)
        .map(|e| (e.path(), e.file_type().is_ok_and(|t| t.is_dir())))
        .collect();
    entries.sort();
    for (path, is_dir) in entries {
        let hidden = path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if hidden {
            continue;
        }
        if is_dir {
            python_libs(&path, depth + 1, out);
        } else if path.extension().is_some_and(|e| e == "py") {
            out.push(path);
        }
    }
}

/// Column names of the collection's CSV test data (`data/*.csv`): values a data-driven run
/// provides.
fn data_columns(root: &Path, out: &mut BTreeSet<String>) {
    for f in sorted_files(&root.join("data"), "csv") {
        if let Ok(text) = std::fs::read_to_string(&f)
            && let Some(head) = text.lines().next()
        {
            out.extend(
                head.split(',')
                    .map(|c| c.trim().trim_matches('"').to_owned())
                    .filter(|c| !c.is_empty()),
            );
        }
    }
}
