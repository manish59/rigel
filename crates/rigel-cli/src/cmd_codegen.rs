//! `rigel codegen`: print a code snippet for one request.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rigel_codegen::{CodegenOptions, Indent, Target, generate, targets};
use rigel_engine::http::{prepare, script_view};
use rigel_model::Collection;
use rigel_model::fs::{load_collection, load_environment};
use rigel_script::{VarMap, VariableScopes};

/// Arguments of `rigel codegen`.
#[derive(clap::Args)]
pub struct CodegenArgs {
    /// Request file (`*.req.toml`), or a request path/name with `--collection`.
    pub request: String,
    /// Target id, e.g. `curl`, `python-requests` (`--list` shows all).
    #[arg(short, long, default_value = "curl")]
    pub target: String,
    /// List the available targets and exit.
    #[arg(long)]
    pub list: bool,
    /// Collection directory (found automatically from a request file path).
    #[arg(short, long)]
    pub collection: Option<PathBuf>,
    /// Environment name (from `environments/`) or path to an environment file.
    #[arg(short, long)]
    pub env: Option<String>,
    /// Set a variable: KEY=VALUE (repeatable; overrides the environment).
    #[arg(long = "var", value_name = "KEY=VALUE")]
    pub vars: Vec<String>,
    /// Indent with N spaces (default 4); `0` means tabs.
    #[arg(long, default_value_t = 4)]
    pub indent: u8,
    /// Do not follow redirects.
    #[arg(long)]
    pub no_follow_redirects: bool,
    /// Request timeout in milliseconds.
    #[arg(long, value_name = "MS")]
    pub timeout: Option<u64>,
    /// Trim whitespace around text bodies.
    #[arg(long)]
    pub trim_body: bool,
    /// Omit headers clients add by themselves (Host, Content-Length, ...).
    #[arg(long)]
    pub no_auto_headers: bool,
}

fn find_root(start: &Path) -> Option<PathBuf> {
    let mut dir = start.parent();
    while let Some(d) = dir {
        if d.join("rigel.toml").is_file() {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}

fn secret_env_name(key: &str) -> String {
    let k: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("RIGEL_SECRET_{k}")
}

/// Run `rigel codegen`.
pub async fn run(args: CodegenArgs) -> Result<()> {
    if args.list {
        for t in targets() {
            println!("{:<24} {}", t.id, t.label);
        }
        return Ok(());
    }
    let target = Target::from_id(&args.target).with_context(|| {
        let ids: Vec<_> = targets().iter().map(|t| t.id).collect();
        format!(
            "unknown target {:?} (available: {})",
            args.target,
            ids.join(", ")
        )
    })?;

    let as_path = PathBuf::from(&args.request);
    let (root, selector) = match (&args.collection, as_path.is_file()) {
        (Some(c), true) => {
            let abs = std::fs::canonicalize(&as_path)?;
            let croot = std::fs::canonicalize(c)?;
            let rel = abs
                .strip_prefix(&croot)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| args.request.clone());
            (c.clone(), rel)
        }
        (Some(c), false) => (c.clone(), args.request.clone()),
        (None, true) => {
            let abs = std::fs::canonicalize(&as_path)?;
            let root = find_root(&abs)
                .with_context(|| format!("no rigel.toml above {}", as_path.display()))?;
            let rel = abs
                .strip_prefix(&root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| args.request.clone());
            (root, rel)
        }
        (None, false) => bail!(
            "{:?} is not a file; pass --collection to select a request by path or name",
            args.request
        ),
    };

    let collection: Collection = load_collection(&root)?;
    let flat = collection.flatten();
    let (ancestors, item) = flat
        .iter()
        .find(|(_, it)| it.path == selector)
        .or_else(|| flat.iter().find(|(_, it)| it.request.name == selector))
        .with_context(|| format!("no request {selector:?} in {}", root.display()))?;

    let environment = match &args.env {
        None => None,
        Some(sel) if Path::new(sel).is_file() => Some(load_environment(Path::new(sel))?),
        Some(sel) => Some(
            collection
                .environment(sel)
                .cloned()
                .with_context(|| format!("no environment named {sel:?}"))?,
        ),
    };

    let mut scopes = VariableScopes {
        collection: collection
            .meta
            .variables
            .iter()
            .filter(|v| v.enabled)
            .map(|v| (v.key.clone(), v.value.clone()))
            .collect(),
        environment: environment
            .iter()
            .flat_map(|e| &e.variables)
            .filter(|v| v.enabled)
            .map(|v| (v.key.clone(), v.value.clone()))
            .collect(),
        ..VariableScopes::default()
    };
    // Secrets are never stored in files: take them from RIGEL_SECRET_<KEY>.
    for v in collection
        .meta
        .variables
        .iter()
        .filter(|v| v.secret && v.value.is_empty())
    {
        if let Ok(val) = std::env::var(secret_env_name(&v.key)) {
            scopes.collection.insert(v.key.clone(), val);
        }
    }
    for v in environment
        .iter()
        .flat_map(|e| &e.variables)
        .filter(|v| v.secret && v.value.is_empty())
    {
        if let Ok(val) = std::env::var(secret_env_name(&v.key)) {
            scopes.environment.insert(v.key.clone(), val);
        }
    }
    let mut overrides = VarMap::new();
    for kv in &args.vars {
        let (k, v) = kv
            .split_once('=')
            .with_context(|| format!("expected KEY=VALUE, got {kv:?}"))?;
        overrides.insert(k.to_owned(), v.to_owned());
    }
    scopes.local = overrides;

    let req = &item.request;
    let view = script_view(req);
    let auth = Collection::effective_auth(ancestors, req);
    let (prepared, _) = prepare(req, &view, auth, &scopes, &root, false)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let opts = CodegenOptions {
        indent: if args.indent == 0 {
            Indent::Tab
        } else {
            Indent::Spaces(args.indent)
        },
        follow_redirects: !args.no_follow_redirects && req.settings.follow_redirects,
        timeout_ms: args.timeout.or(req.settings.timeout_ms),
        trim_body: args.trim_body,
        include_auto_headers: !args.no_auto_headers,
    };
    print!("{}", generate(&prepared, target, &opts));
    Ok(())
}
