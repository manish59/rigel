//! Projects in the window (ADR 0030): "Create project here" for a folder of collections
//! without `rigel-project.toml`.

use std::path::{Path, PathBuf};

use gpui::{Context, Window};
use rigel_model::project;

use crate::app::AppView;
use crate::exec::runtime;

/// Make `folder` a project (blocking): `rigel-project.toml`, `environments/local.toml`
/// when it has no environment, the `.gitignore` lines. Moves nothing.
pub(crate) fn create_here(folder: &Path) -> Result<(), String> {
    let name = crate::open_ui::folder_name(folder);
    project::create_project(folder, &name)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

impl AppView {
    /// "Create project here": write `rigel-project.toml` in `folder` (moving nothing),
    /// then open it in Project view.
    pub fn make_project(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let f2 = folder.clone();
        let job = runtime().spawn_blocking(move || create_here(&f2));
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update_in(cx, |this, window, cx| match res {
                Ok(()) => {
                    this.toast(
                        format!(
                            "{} is a project: its collections share its environments",
                            crate::open_ui::folder_name(&folder)
                        ),
                        cx,
                    );
                    this.opening = None;
                    this.open_workspace_folder(folder, window, cx);
                }
                Err(e) => this.toast(format!("Could not create the project: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_here_writes_the_project_and_moves_nothing() {
        let d = tempfile::tempdir().unwrap();
        let coll = d.path().join("orders");
        std::fs::create_dir_all(&coll).unwrap();
        std::fs::write(coll.join("rigel.toml"), "name = \"Orders\"\n").unwrap();
        create_here(d.path()).unwrap();
        let meta = project::load_project(d.path()).unwrap();
        assert_eq!(meta.environment.as_deref(), Some("local"));
        assert!(d.path().join("environments/local.toml").is_file());
        assert!(coll.join("rigel.toml").is_file());
        let ctx = project::context_for(&coll);
        assert!(!ctx.is_implicit());
        assert_eq!(ctx.load_environments().unwrap().len(), 1);
        assert!(create_here(d.path()).is_err(), "already a project");
    }
}
