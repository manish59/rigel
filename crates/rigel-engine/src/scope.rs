//! What a run is about: `<project> / <environment>`, shown in report headers, the CLI
//! summaries, MCP results and the desktop panels (ADR 0030: the project and its selected
//! environment decide every value a run uses).

use std::path::Path;

/// Text for a run without an environment.
pub const NO_ENVIRONMENT: &str = "no environment";

/// Name of the project holding the collection at `collection_root` (`rigel-project.toml`
/// `name`), else the folder name of the collection.
pub fn project_name(collection_root: &Path) -> String {
    rigel_model::project::context_for(collection_root)
        .map(|c| c.name())
        .unwrap_or_else(|_| {
            let abs = std::path::absolute(collection_root)
                .unwrap_or_else(|_| collection_root.to_path_buf());
            abs.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| abs.display().to_string())
        })
}

/// `<project> / <environment>` (`no environment` when none).
pub fn label(project: &str, environment: Option<&str>) -> String {
    format!(
        "{project} / {}",
        environment
            .filter(|e| !e.is_empty())
            .unwrap_or(NO_ENVIRONMENT)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_names_the_project_and_the_environment() {
        assert_eq!(label("Shop", Some("staging")), "Shop / staging");
        assert_eq!(label("Shop", None), "Shop / no environment");
        assert_eq!(label("Shop", Some("")), "Shop / no environment");
    }

    #[test]
    fn project_name_comes_from_the_project_file_else_the_folder() {
        let d = tempfile::tempdir().unwrap();
        let coll = d.path().join("orders");
        std::fs::create_dir_all(&coll).unwrap();
        std::fs::write(coll.join("rigel.toml"), "name = \"Orders\"\n").unwrap();
        assert_eq!(project_name(&coll), "orders");
        std::fs::write(
            d.path().join(rigel_model::project::PROJECT_FILE),
            "name = \"Shop\"\nid = \"x\"\n",
        )
        .unwrap();
        assert_eq!(project_name(&coll), "Shop");
    }
}
