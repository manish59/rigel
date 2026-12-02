//! `rigel export`: write a collection as Postman v2.1, HAR or a Postman environment.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use rigel_import::export;

#[derive(Clone, Copy, ValueEnum)]
pub enum Format {
    /// Postman Collection v2.1.
    Postman,
    /// HAR 1.2 (requests only; no responses are recorded).
    Har,
    /// A Postman environment file (use with `--env`).
    PostmanEnv,
}

#[derive(Args)]
pub struct ExportArgs {
    /// Collection directory.
    pub collection: PathBuf,
    /// Output format.
    #[arg(long, value_enum, default_value = "postman")]
    pub format: Format,
    /// Output file (stdout when omitted).
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Environment to export (required for `--format postman-env`).
    #[arg(long)]
    pub env: Option<String>,
}

pub fn run(args: ExportArgs) -> Result<()> {
    let collection = rigel_model::fs::load_collection(&args.collection)
        .with_context(|| format!("loading {}", args.collection.display()))?;
    let (text, warnings) = match args.format {
        Format::Postman => {
            let e = export::postman_with_warnings(&collection);
            (e.text, e.warnings)
        }
        Format::Har => (export::har_collection(&collection), Vec::new()),
        Format::PostmanEnv => {
            let Some(name) = &args.env else {
                bail!("--env <name> is required with --format postman-env");
            };
            let env = collection
                .environment(name)
                .with_context(|| format!("no environment named \"{name}\""))?;
            let e = export::postman_environment_with_warnings(env);
            (e.text, e.warnings)
        }
    };
    match &args.output {
        Some(path) => {
            std::fs::write(path, &text).with_context(|| format!("writing {}", path.display()))?;
            eprintln!("Exported to {}", path.display());
        }
        None => println!("{text}"),
    }
    for w in warnings {
        eprintln!("warning: {w}");
    }
    Ok(())
}
