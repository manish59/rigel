//! `rigel export`: write a collection as Postman v2.1, Insomnia v4, a Bruno folder, cURL commands,
//! HAR, OpenAPI 3.1 (JSON or YAML) or a Postman environment.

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
    /// OpenAPI 3.1 (JSON).
    Openapi,
    /// OpenAPI 3.1 (YAML).
    OpenapiYaml,
    /// Insomnia v4 export (JSON).
    Insomnia,
    /// A Bruno collection folder (needs `--output <dir>`).
    Bruno,
    /// One `curl` command per request (`--env` resolves `{{vars}}`).
    Curl,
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
    /// Environment to export (required for `postman-env`; resolves variables for `curl`).
    #[arg(short = 'e', long, visible_alias = "environment")]
    pub env: Option<String>,
}

pub fn run(mut args: ExportArgs, json: bool) -> Result<()> {
    let mut collection = rigel_model::fs::load_collection(&args.collection)
        .with_context(|| format!("loading {}", args.collection.display()))?;
    // Without `-e`, the project's selected environment (ADR 0030).
    if args.env.is_none() {
        args.env = rigel_model::project::context_for(&args.collection)
            .selected_environment()
            .map(str::to_owned);
    }
    // Other tools keep variables on the collection: a collection with legacy variables
    // exports them; otherwise the selected environment's are exported there.
    if collection.meta.variables.is_empty()
        && let Some(env) = args.env.as_deref().and_then(|n| collection.environment(n))
    {
        collection.meta.variables = env.variables.clone();
    }
    // Never a credential in an export (ADR 0029): blanked, `{{variables}}` kept.
    let (collection, blanked) = export::sanitize::collection_without_secrets(&collection);
    let (text, mut warnings) = match args.format {
        Format::Postman => {
            let e = export::postman_with_warnings(&collection);
            (e.text, e.warnings)
        }
        Format::Har => (export::har_collection(&collection), Vec::new()),
        Format::Openapi => {
            let e = export::openapi_with_warnings(&collection);
            (e.text, e.warnings)
        }
        Format::OpenapiYaml => {
            let e = export::openapi_yaml_with_warnings(&collection);
            (e.text, e.warnings)
        }
        Format::Insomnia => {
            let e = export::insomnia_with_warnings(&collection);
            (e.text, e.warnings)
        }
        Format::Curl => {
            let env = match &args.env {
                Some(name) => Some(
                    collection
                        .environment(name)
                        .with_context(|| format!("no environment named \"{name}\""))?,
                ),
                None => None,
            };
            let e = export::curl_with_warnings(&collection, env);
            (e.text, e.warnings)
        }
        Format::Bruno => {
            let Some(dir) = &args.output else {
                bail!("--output <directory> is required with --format bruno");
            };
            let mut e = export::write_bruno(&collection, dir)
                .with_context(|| format!("writing {}", dir.display()))?;
            e.warnings.extend(blanked);
            if json {
                crate::json_out::emit(
                    "export",
                    true,
                    &serde_json::json!({"output": dir.display().to_string(), "summary": e.text}),
                    &e.warnings,
                );
            } else {
                eprintln!("Exported {} to {}", e.text, dir.display());
                for w in e.warnings {
                    eprintln!("warning: {w}");
                }
            }
            return Ok(());
        }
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
    warnings.extend(blanked);
    if json {
        let content = args.output.is_none().then_some(text.as_str());
        if let Some(path) = &args.output {
            std::fs::write(path, &text).with_context(|| format!("writing {}", path.display()))?;
        }
        crate::json_out::emit(
            "export",
            true,
            &serde_json::json!({
                "output": args.output.as_ref().map(|p| p.display().to_string()),
                "bytes": text.len(),
                "content": content,
            }),
            &warnings,
        );
        return Ok(());
    }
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

#[cfg(test)]
mod tests {
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: super::ExportArgs,
    }

    #[test]
    fn env_takes_the_short_flag_like_run() {
        let c = Cli::try_parse_from(["export", "col", "--format", "curl", "-e", "local"]).unwrap();
        assert_eq!(c.args.env.as_deref(), Some("local"));
        let c = Cli::try_parse_from(["export", "col", "--env", "local"]).unwrap();
        assert_eq!(c.args.env.as_deref(), Some("local"));
    }
}
