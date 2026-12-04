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
use rigel_model::{Collection, Environment, Variable};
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
pub fn references(
    collection_vars: &[Variable],
    env: Option<&Environment>,
) -> Vec<(&'static str, String, String)> {
    let mut out = Vec::new();
    let vars = collection_vars.iter().map(|v| ("collection", v)).chain(
        env.iter()
            .flat_map(|e| &e.variables)
            .map(|v| ("environment", v)),
    );
    for (scope, v) in vars {
        if v.secret && v.enabled && is_reference(&v.value) {
            out.push((scope, v.key.clone(), v.value.trim().to_owned()));
        }
    }
    out
}

/// A resolver built from the environment, only when something needs one.
pub fn resolver_for(
    collection: &Collection,
    env: Option<&Environment>,
) -> Result<Option<Arc<SecretsResolver>>> {
    if references(&collection.meta.variables, env).is_empty() {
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
        SecretsCommand::Check {
            collection,
            environment,
        } => check(&collection, environment.as_deref(), json).await,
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
    let environment = env.map(|s| load_env(&collection, s)).transpose()?;
    let refs = references(&collection.meta.variables, environment.as_ref());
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

    fn var(key: &str, value: &str, secret: bool) -> Variable {
        Variable {
            description: Default::default(),
            key: key.into(),
            value: value.into(),
            secret,
            enabled: true,
            ..Default::default()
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
        };
        let refs = references(&[var("d", "env://HOME", true)], Some(&env));
        let names: Vec<_> = refs.iter().map(|(_, n, _)| n.as_str()).collect();
        assert_eq!(names, ["d", "a"]);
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
            }],
            error: Some("bad hunter2-secret".into()),
            skipped: false,
            visualizer: None,
            attempts: 1,
            flaky: false,
            quarantined: false,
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
