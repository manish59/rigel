//! `rigel secrets`: resolve and verify external secret references, plus the helpers
//! `rigel run` uses to resolve them and mask the values in its output.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use rigel_engine::RequestResult;
use rigel_engine::runner::RunSummary;
use rigel_engine::secret_refs::is_reference;
use rigel_mcp::redact::Redactor;
use rigel_model::fs::{load_collection, load_environment};
use rigel_model::{Collection, Environment};
use rigel_secrets::{Config, SecretsResolver};

/// Arguments of `rigel secrets`.
#[derive(Args)]
pub struct SecretsArgs {
    #[command(subcommand)]
    command: SecretsCommand,
}

#[derive(Subcommand)]
enum SecretsCommand {
    /// Resolve one reference (`vault://…`, `aws-sm://…`, `azure-kv://…`, `gcp-sm://…`,
    /// `keychain://…`, `env://…`). The value is masked unless `--reveal` on a terminal.
    Get {
        /// The reference, e.g. `vault://secret/data/app#db_password`.
        reference: String,
        /// Print the value (only when stdout is a terminal).
        #[arg(long)]
        reveal: bool,
    },
    /// Save a secret in the project's encrypted vault, the same place the desktop app uses.
    /// The value is read from stdin (a pipe) or a hidden prompt, never from the command line.
    Set {
        /// Secret variable name, e.g. `DB_IDENTITY_DB_PASSWORD`.
        name: String,
        /// Environment the secret belongs to; without it the secret is shared by every
        /// environment of the project.
        #[arg(long = "env")]
        environment: Option<String>,
        /// Project folder (or any folder inside it).
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Remove a secret from the project's vault (a missing one is not an error).
    Delete {
        /// Secret variable name.
        name: String,
        /// Environment the secret belongs to.
        #[arg(long = "env")]
        environment: Option<String>,
        /// Project folder (or any folder inside it).
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
    /// Set an unreadable project vault aside (renamed `<name>.vault.unreadable-<time>`) so
    /// secrets can be saved again. The old file is kept; the secrets in it are lost to Rigel.
    /// A vault that opens fine is never touched.
    Reset {
        /// Project folder (or any folder inside it).
        #[arg(long, default_value = ".")]
        project: PathBuf,
        /// Reset every vault in Rigel's secrets folder (all projects and the GitHub sign-in),
        /// for when the key itself is gone.
        #[arg(long)]
        all: bool,
        /// Also reset when the key is only unavailable right now (locked keychain). Use with
        /// care: unlocking the keychain and retrying usually fixes that.
        #[arg(long)]
        force: bool,
        /// Do not ask for confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Verify that every secret variable holding a reference resolves.
    Check {
        /// Collection directory.
        #[arg(default_value = ".")]
        collection: PathBuf,
        /// Environment name or path to an environment file.
        #[arg(long = "env")]
        environment: Option<String>,
    },
}

/// Secret variables whose value is a reference: `(scope, variable, reference)`.
pub fn references(env: Option<&Environment>) -> Vec<(&'static str, String, String)> {
    let mut out = Vec::new();
    let vars = env
        .iter()
        .flat_map(|e| &e.variables)
        .map(|v| ("environment", v));
    for (scope, v) in vars {
        if v.secret && v.enabled && is_reference(&v.value) {
            out.push((scope, v.key.clone(), v.value.trim().to_owned()));
        }
    }
    out
}

/// A resolver built from the environment, only when something needs one.
pub fn resolver_for(env: Option<&Environment>) -> Result<Option<Arc<SecretsResolver>>> {
    if references(env).is_empty() {
        return Ok(None);
    }
    let r = SecretsResolver::new(Config::from_env()).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(Some(Arc::new(r)))
}

/// Mask every resolved value (and the run's secret values) in the strings of `r`.
pub fn mask_result(r: &RequestResult, red: &Redactor) -> RequestResult {
    let mut r = r.clone();
    let m = |s: &mut String| {
        let masked = red.mask(s).into_owned();
        *s = masked;
    };
    m(&mut r.url);
    m(&mut r.status_text);
    if let Some(e) = r.error.as_mut() {
        m(e);
    }
    for c in &mut r.console {
        m(&mut c.message);
    }
    for t in &mut r.tests {
        m(&mut t.name);
        if let Some(e) = t.error.as_mut() {
            m(e);
        }
    }
    for st in &mut r.steps {
        m(&mut st.target);
        m(&mut st.outcome);
    }
    r
}

/// Mask the whole summary in place (console, errors, hooks, test text).
pub fn mask_summary(s: &mut RunSummary, red: &Redactor) {
    for r in &mut s.results {
        *r = mask_result(r, red);
    }
    for h in &mut s.hooks {
        if let Some(e) = h.error.as_mut() {
            *e = red.mask(e).into_owned();
        }
        for c in &mut h.console {
            c.message = red.mask(&c.message).into_owned();
        }
        for st in &mut h.steps {
            st.target = red.mask(&st.target).into_owned();
            st.outcome = red.mask(&st.outcome).into_owned();
        }
        for t in &mut h.tests {
            t.name = red.mask(&t.name).into_owned();
            if let Some(e) = t.error.as_mut() {
                *e = red.mask(e).into_owned();
            }
        }
    }
}

/// A redactor holding every value the resolver (if any) has fetched, plus `extra`.
pub fn redactor(resolver: Option<&SecretsResolver>, extra: &[String]) -> Redactor {
    let mut red = Redactor::new();
    if let Some(resolver) = resolver {
        red.extend(resolver.cached_values().iter().map(String::as_str));
    }
    red.extend(extra.iter().map(String::as_str));
    red
}

/// Entry point for `rigel secrets`.
pub async fn run(args: SecretsArgs, json: bool) -> Result<bool> {
    match args.command {
        SecretsCommand::Get { reference, reveal } => get(&reference, reveal, json).await,
        SecretsCommand::Set {
            name,
            environment,
            project,
        } => {
            let value = read_value(&name).await?;
            let store = rigel_secrets::default_store();
            set_secret(
                &*store,
                &project,
                environment.as_deref(),
                &name,
                &value,
                json,
            )
        }
        SecretsCommand::Delete {
            name,
            environment,
            project,
        } => {
            let store = rigel_secrets::default_store();
            delete_secret(&*store, &project, environment.as_deref(), &name, json)
        }
        SecretsCommand::Reset {
            project,
            all,
            force,
            yes,
        } => {
            let store = rigel_secrets::default_store();
            reset_secrets(&*store, &project, all, force, yes, json)
        }
        SecretsCommand::Check {
            collection,
            environment,
        } => check(&collection, environment.as_deref(), json).await,
    }
}

fn scope_of(project: &Path) -> Result<String> {
    let root = std::fs::canonicalize(project)
        .with_context(|| format!("cannot open {}", project.display()))?;
    Ok(rigel_model::project::context_for(&root)
        .with_context(|| format!("{} is not inside a Rigel project", project.display()))?
        .id)
}

/// Save `value` as secret `name` of the project at `project`.
pub fn set_secret(
    store: &dyn rigel_secrets::SecretStore,
    project: &Path,
    env: Option<&str>,
    name: &str,
    value: &str,
    json: bool,
) -> Result<bool> {
    if name.trim().is_empty() {
        bail!("the secret name is empty");
    }
    let scope = scope_of(project)?;
    store
        .set(&rigel_secrets::SecretKey::new(scope, env, name), value)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    report("set", name, env, json);
    Ok(true)
}

/// Remove secret `name` of the project at `project`.
pub fn delete_secret(
    store: &dyn rigel_secrets::SecretStore,
    project: &Path,
    env: Option<&str>,
    name: &str,
    json: bool,
) -> Result<bool> {
    let scope = scope_of(project)?;
    store
        .delete(&rigel_secrets::SecretKey::new(scope, env, name))
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    report("deleted", name, env, json);
    Ok(true)
}

/// Set the project's vault aside (kept as `*.vault.unreadable-<time>`).
pub fn reset_secrets(
    store: &dyn rigel_secrets::SecretStore,
    project: &Path,
    all: bool,
    force: bool,
    yes: bool,
    json: bool,
) -> Result<bool> {
    let scope = if all { None } else { Some(scope_of(project)?) };
    // Find out what would be set aside first, so nothing is asked when there is nothing to do.
    let plan = store
        .reset_preview(scope.as_deref(), force)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let report = if plan.set_aside.is_empty() {
        plan
    } else {
        let what = match &scope {
            None => format!(
                "every saved secret in {} (all projects and the GitHub sign-in)",
                rigel_secrets::vault::default_dir().display()
            ),
            Some(_) => format!("the saved secrets of {}", project.display()),
        };
        confirm(
            &format!(
                "Set aside {what}? The files are kept (renamed) but Rigel will no longer read them."
            ),
            yes,
        )?;
        match &scope {
            None => store.reset_all(force),
            Some(s) => store.reset(s, force).map(|n| rigel_secrets::ResetReport {
                set_aside: n.into_iter().collect(),
                newer: Vec::new(),
            }),
        }
        .map_err(|e| anyhow::anyhow!("{e}"))?
    };
    let (aside, newer) = (report.set_aside, report.newer);
    if json {
        crate::json_out::emit(
            "secrets",
            true,
            &serde_json::json!({"reset": !aside.is_empty(), "kept_as": aside, "newer_format": newer}),
            &[],
        );
    } else if aside.is_empty() && newer.is_empty() {
        println!("Nothing to reset: no saved secrets file, or every file opens fine.");
    } else {
        for n in &newer {
            println!("Left {n} alone: it was written by a newer Rigel. Update Rigel to read it.");
        }
        for n in &aside {
            println!("Saved secrets set aside as {n}.");
        }
        println!("Enter the secrets again (`rigel secrets set`, or in the app).");
    }
    Ok(true)
}

/// Ask `question` on the terminal; `yes` skips it. Without a terminal and without `--yes`
/// this refuses rather than guessing.
fn confirm(question: &str, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!("this needs confirmation; run it in a terminal or pass --yes");
    }
    eprint!("{question} [y/N] ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    if matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        bail!("cancelled")
    }
}

fn report(what: &str, name: &str, env: Option<&str>, json: bool) {
    if json {
        crate::json_out::emit(
            "secrets",
            true,
            &serde_json::json!({"secret": name, "environment": env, "result": what}),
            &[],
        );
    } else {
        println!(
            "Secret {name} {what} ({}).",
            env.map_or("all environments".to_owned(), |e| format!(
                "environment {e}"
            ))
        );
    }
}

/// Strip the one trailing newline a pipe adds (it is not part of the secret).
fn trim_pipe_newline(mut s: String) -> String {
    if let Some(t) = s.strip_suffix('\n') {
        s = t.strip_suffix('\r').unwrap_or(t).to_owned();
    }
    s
}

/// The value for `rigel secrets set`: a pipe on stdin, or a hidden prompt on a terminal
/// (Ctrl-C restores the terminal's echo).
async fn read_value(name: &str) -> Result<String> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return read_piped(stdin);
    }
    let echo = EchoOff::new()?;
    eprint!("Value for {name} (hidden): ");
    let line = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map(|_| line)
    });
    let line = tokio::select! {
        r = line => r??,
        _ = tokio::signal::ctrl_c() => {
            drop(echo);
            eprintln!();
            // The input thread is still blocked on the terminal; leave like Ctrl-C does.
            std::process::exit(130);
        }
    };
    drop(echo);
    eprintln!();
    let v = line.trim_end_matches(['\r', '\n']).to_owned();
    if v.is_empty() {
        bail!("no value given");
    }
    Ok(v)
}

/// Read a secret value from a pipe. On Windows `cmd.exe`, `echo pw | rigel ...` adds a
/// trailing space to the value: use PowerShell (`"pw" | rigel ...`) or `set /p`.
fn read_piped(mut r: impl std::io::Read) -> Result<String> {
    let mut s = String::new();
    r.read_to_string(&mut s)?;
    let value = trim_pipe_newline(s);
    if value.is_empty() {
        bail!("no value given (pipe it on stdin or type it at the prompt)");
    }
    Ok(value)
}

/// Terminal echo switched off while the guard lives (`stty` on Unix, the console mode on
/// Windows), restored on drop.
struct EchoOff(#[cfg(unix)] String, #[cfg(windows)] (isize, u32));

#[cfg(unix)]
impl EchoOff {
    fn new() -> Result<Self> {
        let stty = |args: &[&str]| {
            std::process::Command::new("stty")
                .args(args)
                .stdin(std::process::Stdio::inherit())
                .output()
        };
        let saved = stty(&["-g"])
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .context("cannot read the terminal settings (pipe the value on stdin instead)")?;
        stty(&["-echo"]).context("cannot hide the input")?;
        Ok(Self(saved))
    }
}

#[cfg(unix)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        let _ = std::process::Command::new("stty")
            .arg(&self.0)
            .stdin(std::process::Stdio::inherit())
            .status();
    }
}

#[cfg(windows)]
impl EchoOff {
    fn new() -> Result<Self> {
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
        };
        // SAFETY: plain console API calls on the process's own stdin handle; the mode is a
        // local out-parameter.
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            let mut mode = 0u32;
            if handle.is_null() || handle as isize == -1 || GetConsoleMode(handle, &mut mode) == 0 {
                bail!("cannot read the console settings (pipe the value on stdin instead)");
            }
            if SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) == 0 {
                bail!("cannot hide the input (pipe the value on stdin instead)");
            }
            Ok(Self((handle as isize, mode)))
        }
    }
}

#[cfg(windows)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        // SAFETY: restores the mode read in `new` on the same stdin handle.
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleMode(self.0.0 as _, self.0.1);
        }
    }
}

#[cfg(not(any(unix, windows)))]
impl EchoOff {
    fn new() -> Result<Self> {
        bail!("no hidden prompt on this platform: pipe the value on stdin")
    }
}

async fn get(reference: &str, reveal: bool, json: bool) -> Result<bool> {
    if !is_reference(reference) {
        bail!(
            "not a secret reference: expected vault://, aws-sm://, azure-kv://, gcp-sm://, keychain:// or env://"
        );
    }
    let show = reveal && std::io::stdout().is_terminal() && !json;
    if reveal && !show {
        bail!("--reveal only prints to a terminal (not with --json or a pipe)");
    }
    let resolver = SecretsResolver::new(Config::from_env()).map_err(|e| anyhow::anyhow!("{e}"))?;
    let value = resolver
        .get(reference)
        .await
        .map_err(|e| anyhow::anyhow!("cannot resolve `{reference}`: {e}"))?;
    if json {
        crate::json_out::emit(
            "secrets",
            true,
            &serde_json::json!({"reference": reference, "resolved": true, "length": value.len()}),
            &[],
        );
    } else if show {
        println!("{value}");
    } else {
        println!(
            "[REDACTED] ({} bytes); use --reveal on a terminal to print",
            value.len()
        );
    }
    Ok(true)
}

fn load_env(collection: &Collection, sel: &str) -> Result<Environment> {
    let p = Path::new(sel);
    if p.is_file() {
        return load_environment(p).map_err(Into::into);
    }
    collection
        .environment(sel)
        .cloned()
        .with_context(|| format!("no environment named {sel:?}"))
}

async fn check(dir: &Path, env: Option<&str>, json: bool) -> Result<bool> {
    let collection = load_collection(dir)?;
    // Without `--env`, the project's selected environment (ADR 0030).
    let environment = crate::cmd_env::selected(dir, env)
        .map(|s| load_env(&collection, &s))
        .transpose()?;
    let refs = references(environment.as_ref());
    let resolver = SecretsResolver::new(Config::from_env()).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut rows = Vec::new();
    let mut ok = true;
    for (scope, name, reference) in &refs {
        let res = resolver.get(reference).await;
        ok &= res.is_ok();
        let err = res.err().map(|e| e.message);
        if !json {
            match &err {
                None => println!("ok    {scope}.{name}  {reference}"),
                Some(e) => println!("FAIL  {scope}.{name}  {reference}: {e}"),
            }
        }
        rows.push(serde_json::json!({
            "scope": scope, "variable": name, "reference": reference,
            "ok": err.is_none(), "error": err,
        }));
    }
    if json {
        crate::json_out::emit("secrets", ok, &serde_json::json!({"references": rows}), &[]);
    } else if refs.is_empty() {
        println!("no secret variables hold references");
    } else if ok {
        println!("all {} reference(s) resolve", refs.len());
    }
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::Variable;
    use rigel_secrets::{MemoryStore, SecretKey, SecretStore};

    #[test]
    fn set_and_delete_write_the_project_scope_like_the_app() {
        let t = tempfile::tempdir().unwrap();
        let meta = rigel_model::project::create_project(t.path(), "Shop").unwrap();
        let s = MemoryStore::new();
        set_secret(&s, t.path(), Some("local"), "DB_PW", "pw1", false).unwrap();
        set_secret(&s, t.path(), None, "DB_PW", "pw0", true).unwrap();
        let key = |e| SecretKey::new(meta.id.clone(), e, "DB_PW");
        assert_eq!(s.get(&key(Some("local"))).unwrap().as_deref(), Some("pw1"));
        assert_eq!(s.get(&key(None)).unwrap().as_deref(), Some("pw0"));
        delete_secret(&s, t.path(), Some("local"), "DB_PW", false).unwrap();
        delete_secret(&s, t.path(), Some("local"), "DB_PW", false).unwrap();
        assert_eq!(s.get(&key(Some("local"))).unwrap(), None);
        assert!(set_secret(&s, t.path(), None, " ", "x", false).is_err());
    }

    struct FixedKey(u8);
    impl rigel_secrets::KeyBackend for FixedKey {
        fn load_or_create(&self) -> rigel_secrets::Result<rigel_secrets::MasterKey> {
            Ok([self.0; 32])
        }
    }

    #[test]
    fn reset_sets_an_unreadable_vault_aside_and_never_a_readable_one() {
        let t = tempfile::tempdir().unwrap();
        rigel_model::project::create_project(t.path(), "Shop").unwrap();
        let vaults = tempfile::tempdir().unwrap();
        let good = rigel_secrets::VaultStore::new(vaults.path(), Arc::new(FixedKey(1)));
        set_secret(&good, t.path(), None, "A", "x", false).unwrap();
        let e = reset_secrets(&good, t.path(), false, false, true, false).unwrap_err();
        assert!(e.to_string().contains("nothing to reset"), "{e}");
        assert!(reset_secrets(&good, t.path(), true, false, true, false).unwrap());
        let count = |s: &str| {
            std::fs::read_dir(vaults.path())
                .unwrap()
                .filter(|e| {
                    e.as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .contains(s)
                })
                .count()
        };
        assert_eq!(count(".vault.unreadable-"), 0, "readable vault untouched");
        // The same file under another key cannot be opened: now it is set aside, not deleted.
        let wrong = rigel_secrets::VaultStore::new(vaults.path(), Arc::new(FixedKey(2)));
        assert!(reset_secrets(&wrong, t.path(), false, false, true, false).unwrap());
        assert_eq!(count(".vault.unreadable-"), 1);
    }

    #[test]
    fn a_folder_outside_a_project_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let s = MemoryStore::new();
        let e = set_secret(&s, t.path(), None, "A", "x", false).unwrap_err();
        assert!(e.to_string().contains("not inside a Rigel project"));
    }

    #[test]
    fn set_reads_the_value_from_stdin_not_argv() {
        assert_eq!(read_piped(&b"s3cret\n"[..]).unwrap(), "s3cret");
        assert!(read_piped(&b"\n"[..]).is_err());
    }

    #[test]
    fn piped_values_lose_only_the_final_newline() {
        assert_eq!(trim_pipe_newline("pw\n".into()), "pw");
        assert_eq!(trim_pipe_newline("pw\r\n".into()), "pw");
        assert_eq!(trim_pipe_newline("p\nw\n\n".into()), "p\nw\n");
        assert_eq!(trim_pipe_newline("pw".into()), "pw");
    }

    fn var(key: &str, value: &str, secret: bool) -> Variable {
        Variable {
            description: Default::default(),
            key: key.into(),
            value: value.into(),
            secret,
            enabled: true,
        }
    }

    #[test]
    fn only_secret_variables_with_references_count() {
        let env = Environment {
            color: Default::default(),
            name: "e".into(),
            variables: vec![
                var("a", "vault://kv/x#k", true),
                var("b", "vault://kv/x#k", false),
                var("c", "literal", true),
            ],
            hosts: Default::default(),
        };
        let refs = references(Some(&env));
        let names: Vec<_> = refs.iter().map(|(_, n, _)| n.as_str()).collect();
        assert_eq!(names, ["a"]);
    }

    #[test]
    fn masking_covers_error_console_and_tests() {
        let mut red = Redactor::new();
        red.add("hunter2-secret");
        let r = RequestResult {
            iteration: 0,
            path: "p".into(),
            name: "n".into(),
            folders: vec![],
            method: "GET".into(),
            url: "http://x/?k=hunter2-secret".into(),
            status: None,
            status_text: String::new(),
            time_ms: 0,
            time_us: 0,
            size: 0,
            tests: vec![rigel_script::TestResult {
                name: "t hunter2-secret".into(),
                status: rigel_script::TestStatus::Failed,
                error: Some("got hunter2-secret".into()),
            }],
            console: vec![rigel_script::ConsoleLine {
                level: "log".into(),
                message: "pw=hunter2-secret".into(),
                source: None,
            }],
            error: Some("bad hunter2-secret".into()),
            skipped: false,
            visualizer: None,
            published: Default::default(),
            attempts: 1,
            flaky: false,
            quarantined: false,
            failure: None,
            steps: vec![rigel_engine::Step {
                kind: "db".into(),
                name: "query".into(),
                target: "app: SELECT 'hunter2-secret'".into(),
                at_ms: 0,
                duration_ms: 1,
                ok: false,
                outcome: "bad hunter2-secret".into(),
                artifact: None,
            }],
        };
        let m = serde_json::to_string(&mask_result(&r, &red)).unwrap();
        assert!(!m.contains("hunter2-secret"), "{m}");
    }
}
