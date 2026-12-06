//! Test fixtures: folders that are Rigel projects (ADR 0030). A collection loads only inside
//! a project, and its environments and connections live at the project root.

use std::path::Path;

/// A temporary folder made a project: `rigel-project.toml` (random id, `local` selected),
/// `environments/local.toml` and the `.gitignore` lines.
pub fn project() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    make(d.path());
    d
}

/// Make the existing folder `dir` a project (see [`project`]).
pub fn make(dir: &Path) {
    rigel_model::project::create_project(dir, "test").unwrap();
}

/// A temporary folder holding only a minimal `rigel-project.toml`: no environment, no
/// selection (for tests that count or name the environments themselves).
pub fn bare() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    make_bare(d.path());
    d
}

/// Write a minimal `rigel-project.toml` in `dir` (see [`bare`]).
pub fn make_bare(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join(rigel_model::project::PROJECT_FILE),
        "name = \"test\"\n",
    )
    .unwrap();
}
