//! `rigel new`: create a collection, empty, from the quick example (the default) or from a
//! starter template (`--template api-checks`); `--list-templates` lists them. Outside a
//! project the folder becomes one, with the collection under `collections/` (ADR 0030).
//! `rigel new project [DIR]` makes `DIR` (default `.`) a project without a collection.

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::Args;
use rigel_workspace::scaffold::{self, Template};
use serde::Serialize;

use crate::{cmd_trust, json_out};

/// Arguments of `rigel new`.
#[derive(Args)]
pub struct NewArgs {
    /// Directory to create; `project` makes the folder given next (default `.`) a project.
    #[arg(required_unless_present = "list_templates")]
    path: Option<PathBuf>,
    /// With `project`: the folder to make a project.
    #[arg(value_name = "DIR")]
    dir: Option<PathBuf>,
    /// Collection name (default: the directory name).
    #[arg(long)]
    name: Option<String>,
    /// Start a collection from a template: `example` (default), `empty` or a starter such as
    /// `api-checks`, `crud-flow`, `contract` (see --list-templates). Not for `rigel new
    /// project` (a project has no template; add a collection afterwards).
    #[arg(short, long, value_name = "ID", value_parser = parse_template)]
    template: Option<Template>,
    /// List the templates with one-line descriptions, then exit.
    #[arg(long, conflicts_with_all = ["path", "name", "template"])]
    list_templates: bool,
    /// `base_url` of a new project's `local` environment (default `http://localhost:3000`).
    /// Ignored when the project already exists or the template brings its own.
    #[arg(long, value_name = "URL")]
    base_url: Option<String>,
}

/// One entry of `--list-templates`.
#[derive(Serialize)]
struct TemplateInfo {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    /// `true` when it runs out of the box (offline, against `rigel mock`).
    offline: bool,
    /// What it needs beyond Rigel, when it is not offline.
    #[serde(skip_serializing_if = "Option::is_none")]
    needs: Option<&'static str>,
}

fn parse_template(id: &str) -> Result<Template, String> {
    Template::from_id(id).ok_or_else(|| {
        let ids: Vec<&str> = Template::all().iter().map(Template::id).collect();
        format!("unknown template `{id}`; one of: {}", ids.join(", "))
    })
}

/// Run `rigel new`.
pub fn run(args: NewArgs, json: bool) -> Result<bool> {
    if args.list_templates {
        list(json);
        return Ok(true);
    }
    let Some(path) = args.path else {
        anyhow::bail!("give the directory to create (or --list-templates)");
    };
    if path.as_os_str() == "project" {
        if args.template.is_some() {
            anyhow::bail!("`rigel new project` takes no --template");
        }
        new_project(
            &args.dir.unwrap_or_else(|| PathBuf::from(".")),
            args.name,
            args.base_url.as_deref(),
            json,
        )?;
        return Ok(true);
    }
    if let Some(extra) = &args.dir {
        anyhow::bail!("unexpected argument `{}`", extra.display());
    }
    create(
        &path,
        args.name,
        args.template.unwrap_or(Template::Example),
        args.base_url.as_deref(),
        json,
    )?;
    Ok(true)
}

fn list(json: bool) {
    let all: Vec<TemplateInfo> = Template::all()
        .iter()
        .map(|t| TemplateInfo {
            id: t.id(),
            name: t.name(),
            description: t.description(),
            offline: t.needs().is_none(),
            needs: t.needs(),
        })
        .collect();
    if json {
        json_out::emit("new", true, &serde_json::json!({ "templates": all }), &[]);
        return;
    }
    let width = all.iter().map(|t| t.id.len()).max().unwrap_or(0);
    for t in &all {
        let needs = t.needs.map(|n| format!(" [needs {n}]")).unwrap_or_default();
        println!("{:width$}  {}{needs}", t.id, t.description);
    }
    println!("\nCreate one: rigel new <dir> --template <id>");
}

/// `rigel new project [DIR]`: write `rigel-project.toml` (and the green
/// `environments/local.toml` with `base_url` unless the folder has environments, `.gitignore`)
/// in `dir`.
fn new_project(dir: &Path, name: Option<String>, base_url: Option<&str>, json: bool) -> Result<()> {
    let name = name.unwrap_or_else(|| {
        std::path::absolute(dir)
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "My project".into())
    });
    let meta = rigel_model::project::create_project_with(dir, &name, base_url)?;
    if json {
        json_out::emit(
            "new",
            true,
            &serde_json::json!({
                "project": dir.display().to_string(),
                "environment": meta.environment,
            }),
            &[],
        );
    } else {
        println!(
            "Created project {name} in {}\nAdd a collection: rigel new {}",
            dir.display(),
            dir.join(rigel_model::project::COLLECTIONS_DIR)
                .join("my-api")
                .display()
        );
    }
    Ok(())
}

fn create(
    path: &Path,
    name: Option<String>,
    template: Template,
    base_url: Option<&str>,
    json: bool,
) -> Result<()> {
    let name = name.unwrap_or_else(|| {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "My API".into())
    });
    let new_project = rigel_model::project::find_project(path).is_none();
    // Trust only what this command creates (RIGEL-AUDIT-020): a folder that held nothing
    // before. An existing project, or a folder with someone else's files, keeps its own
    // trust; adding a collection to a cloned project must not trust the whole project.
    let fresh = std::fs::read_dir(path).map_or(true, |mut d| d.next().is_none());
    let root = scaffold::create_collection(path, &name, template)?;
    // Only the `local` environment the new project started with takes the address; a
    // template's own environment keeps its value.
    if new_project
        && template == Template::Empty
        && let Some(url) = base_url
    {
        rigel_model::project::set_local_base_url(path, url)?;
    }
    if new_project && fresh {
        cmd_trust::trust_new(path);
    } else if new_project {
        // The folder held files before: they become the project's environments and
        // connections, which the new collection would use under its trust. Trust nothing.
        if !json {
            eprintln!(
                "note: {} already held files, so the new project is not trusted; review them, \
                 then run `rigel trust {}`",
                path.display(),
                path.display()
            );
        }
    } else if cmd_trust::decide(&root, false) == rigel_engine::Trust::Restricted && !json {
        eprintln!(
            "note: the project is not trusted, so neither is the new collection; review it, \
             then run `rigel trust {}`",
            rigel_model::project::find_project(&root)
                .unwrap_or_else(|| root.clone())
                .display()
        );
    }
    let offline = template.needs().is_none() && root.join("api.yaml").is_file();
    if json {
        json_out::emit(
            "new",
            true,
            &serde_json::json!({
                "path": root.display().to_string(),
                "template": template.id(),
            }),
            &[],
        );
        return Ok(());
    }
    let p = root.display();
    match template {
        Template::Starter(_) => {
            println!(
                "Created collection in {p} from the `{}` template ({}).",
                template.id(),
                template.name()
            );
            if offline {
                println!(
                    "Try it offline:\n  rigel mock --from {p}/api.yaml --port 4010\n  rigel run {p}"
                );
            } else if let Some(needs) = template.needs() {
                println!("It needs {needs}. {p}/README.md says how to connect it, then run it.");
            } else {
                println!("Run it with: rigel run {p}");
            }
            println!("What each request shows, and how to point it at your app: {p}/README.md");
        }
        _ => println!("Created collection in {p}\nRun it with: rigel run {p}"),
    }
    Ok(())
}
