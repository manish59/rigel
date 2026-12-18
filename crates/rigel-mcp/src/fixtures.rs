//! Folder fixtures over MCP (ADR 0048): `start_fixtures`, `reset_fixtures` and `stop_fixtures`
//! hold one set of a project's fixtures for the session, and every run (`run`,
//! `run_collection`, `prove`) starts the fixtures of the folders it touches, or resets the
//! session's when they already cover them. Only Rigel's own mock and test services, only in
//! trusted projects; nothing else is started.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rigel_assure::fixtures::{FixtureInfo, FixtureSet, Planned, plan};
use rigel_engine::Trust;
use serde_json::{Value, json};

/// The fixtures started with `start_fixtures`, kept until `stop_fixtures` or the session ends.
struct Held {
    root: PathBuf,
    set: FixtureSet,
}

/// Session state for fixtures.
#[derive(Default)]
pub(crate) struct SessionFixtures(tokio::sync::Mutex<Option<Held>>);

/// Fixtures one run uses.
#[derive(Default)]
pub(crate) struct ForRun {
    /// What runs (for the result).
    pub(crate) info: Vec<FixtureInfo>,
    /// Run values (`rigel_mock_base`, capture addresses).
    pub(crate) run_values: Vec<(String, String)>,
    /// Backend for `pm.mail` / `pm.webhook` / `pm.sms` when a service fixture runs.
    pub(crate) capture: Option<Arc<dyn rigel_script::CaptureService>>,
    /// Started for this run only: stopped by [`ForRun::finish`].
    owned: Option<FixtureSet>,
    /// Why fixtures were not started (untrusted project).
    pub(crate) note: Option<String>,
}

impl ForRun {
    /// Stop what this run started (the session's set keeps running).
    pub(crate) async fn finish(&mut self) {
        if let Some(mut s) = self.owned.take() {
            s.stop().await;
        }
    }

    /// One line per fixture, for results.
    pub(crate) fn lines(&self) -> Vec<String> {
        self.info.iter().map(FixtureInfo::line).collect()
    }
}

async fn planned(root: &Path, folder: Option<&str>) -> Result<Vec<Planned>, String> {
    let (r, f) = (root.to_path_buf(), folder.map(str::to_owned));
    tokio::task::spawn_blocking(move || plan(&r, f.as_deref()))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("fixtures: {e}"))
}

impl SessionFixtures {
    /// Fixtures for a run of `folder` in the collection at `root`: none when the folders
    /// declare none; the session's set, reset, when it already covers them; otherwise a fresh
    /// set for this run only.
    pub(crate) async fn for_run(
        &self,
        root: &Path,
        folder: Option<&str>,
        trust: Trust,
    ) -> Result<ForRun, String> {
        let want = planned(root, folder).await?;
        if want.is_empty() {
            return Ok(ForRun::default());
        }
        if trust != Trust::Full {
            return Ok(ForRun {
                note: Some(format!(
                    "{} folder fixture(s) not started: the project is not trusted (the user \
                     starts the server with --trust-project)",
                    want.len()
                )),
                ..Default::default()
            });
        }
        let held = self.0.lock().await;
        if let Some(h) = held.as_ref()
            && h.root == root
            && want
                .iter()
                .all(|w| h.set.planned().iter().any(|p| p.spec == w.spec))
        {
            h.set.reset();
            return Ok(ForRun {
                info: h.set.describe(),
                run_values: h.set.run_values(),
                capture: h.set.capture_service(None),
                owned: None,
                note: None,
            });
        }
        let busy = held.is_some();
        drop(held);
        let set = FixtureSet::start(root, want).await.map_err(|e| {
            if busy {
                format!(
                    "fixtures: {e} (fixtures started with start_fixtures are running: call \
                     stop_fixtures first)"
                )
            } else {
                format!("fixtures: {e}")
            }
        })?;
        Ok(ForRun {
            info: set.describe(),
            run_values: set.run_values(),
            capture: set.capture_service(None),
            owned: Some(set),
            note: None,
        })
    }

    /// `start_fixtures`: start the fixtures of `folder` (the whole collection when `None`) and
    /// keep them for the session.
    pub(crate) async fn start(
        &self,
        root: &Path,
        folder: Option<&str>,
        trust: Trust,
    ) -> Result<Value, String> {
        if trust != Trust::Full {
            return Err(
                "fixtures run only in trusted projects: they start servers and read project \
                 files. Ask the user to start the server with --trust-project"
                    .into(),
            );
        }
        let mut held = self.0.lock().await;
        if held.is_some() {
            return Err(
                "fixtures are already running in this session: call reset_fixtures for a \
                 fresh state, or stop_fixtures first"
                    .into(),
            );
        }
        let want = planned(root, folder).await?;
        if want.is_empty() {
            return Err(format!(
                "no folder fixtures in {}: add a `[[fixtures]]` table to a folder.toml (see the \
                 validation guide, \"Fixtures\")",
                folder.unwrap_or("the collection")
            ));
        }
        let set = FixtureSet::start(root, want)
            .await
            .map_err(|e| format!("fixtures: {e}"))?;
        let out = json!({
            "started": set.describe(),
            "run_values": set
                .run_values()
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>(),
            "note": "Runs of these folders now reset them instead of starting their own. Stop \
                     them with stop_fixtures; they also stop when the session ends.",
        });
        *held = Some(Held {
            root: root.to_path_buf(),
            set,
        });
        Ok(out)
    }

    /// `reset_fixtures`: back to a fresh state without restarting.
    pub(crate) async fn reset(&self) -> Result<Value, String> {
        let held = self.0.lock().await;
        let h = held
            .as_ref()
            .ok_or("no fixtures are running in this session (start_fixtures starts them)")?;
        h.set.reset();
        Ok(json!({"reset": h.set.describe()}))
    }

    /// `stop_fixtures`: stop the session's fixtures.
    pub(crate) async fn stop(&self) -> Result<Value, String> {
        let mut held = self.0.lock().await;
        let Some(mut h) = held.take() else {
            return Ok(json!({"stopped": [], "note": "no fixtures were running"}));
        };
        let info = h.set.describe();
        h.set.stop().await;
        Ok(json!({"stopped": info}))
    }
}
