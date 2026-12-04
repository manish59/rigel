//! Screenshot scenes: `RIGEL_RUNS_SCENE=list|detail|trends|compare|baseline|response|baseline-compare`
//! (demo runs only) seeds saved configurations in the demo collection, runs
//! them (pinning the first passing Smoke run as the baseline), then one Smoke
//! run against a different user, and leaves the window on that view.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use gpui::Context;
use rigel_model::run_config::{RunConfig, save_run_config};
use rigel_model::{Request, Script, ScriptLang};

use super::{RunsView, Sel};

fn js(code: &str) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Js,
        code: code.into(),
    })
}

/// Write the demo requests with assertions and the saved configurations.
pub fn seed(root: &Path) -> Result<(), String> {
    let e = |e: rigel_model::fs::FsError| e.to_string();
    let want = "Number(pm.variables.get('expected') || 200)";
    let mut health = Request::new("Health", "GET", "{{base_url}}/health");
    health.seq = 1;
    health.scripts.tests = js(&format!(
        "pm.test('status is the expected one', () => pm.response.to.have.status({want}));\npm.test('reports ok', () => pm.expect(pm.response.json().status).to.equal('ok'));"
    ));
    rigel_model::fs::save_request(&root.join("checks/health.req.toml"), &health).map_err(e)?;
    let mut user = Request::new("Get user", "GET", "{{base_url}}/users/{{user_id}}");
    user.seq = 2;
    user.scripts.tests = js(&format!(
        "pm.test('status is the expected one', () => pm.response.to.have.status({want}));\npm.test('is user 7', () => pm.expect(pm.response.json().id).to.equal(7));"
    ));
    rigel_model::fs::save_request(&root.join("checks/get-user.req.toml"), &user).map_err(e)?;
    let mut list = Request::new("List users", "GET", "{{base_url}}/users");
    list.seq = 3;
    list.scripts.tests = js(&format!(
        "pm.test('status is the expected one', () => pm.response.to.have.status({want}));\npm.test('has 25 users', () => pm.expect(pm.response.json().data.length).to.equal(25));"
    ));
    rigel_model::fs::save_request(&root.join("checks/list-users.req.toml"), &list).map_err(e)?;

    let mut smoke = RunConfig::named("Smoke");
    smoke.description = "Health and user checks before every deploy".into();
    smoke.selection = vec!["checks".into()];
    smoke.environment = Some("local".into());
    smoke.reporters = vec!["junit".into(), "html".into()];
    smoke.variables = [
        ("expected".to_owned(), "200".to_owned()),
        ("user_id".to_owned(), "7".to_owned()),
    ]
    .into();
    save_run_config(root, &smoke).map_err(e)?;

    let mut sweep = RunConfig::named("Full sweep");
    sweep.description = "Every folder except the large payloads, twice".into();
    sweep.selection = vec!["Users".into(), "Auth".into(), "checks".into()];
    sweep.environment = Some("staging".into());
    sweep.iterations = 2;
    sweep.delay_ms = 20;
    sweep.retries = Some(1);
    sweep.variables = [("user_id".to_owned(), "7".to_owned())].into();
    save_run_config(root, &sweep).map_err(e)?;

    let mut nightly = RunConfig::named("Nightly regions");
    nightly.description = "Smoke checks per region".into();
    nightly.selection = vec!["checks".into()];
    nightly.environment = Some("staging".into());
    nightly.variables = [("user_id".to_owned(), "7".to_owned())].into();
    nightly.matrix = [("region".to_owned(), vec!["eu".to_owned(), "us".to_owned()])].into();
    save_run_config(root, &nightly).map_err(e)?;
    Ok(())
}

impl RunsView {
    /// Drive the window into the scene named by `RIGEL_RUNS_SCENE`.
    pub(super) fn play_scene(&mut self, cx: &mut Context<Self>) {
        let Ok(scene) = std::env::var("RIGEL_RUNS_SCENE") else {
            return;
        };
        let Some(root) = self.ctx.as_ref().map(|c| c.root.clone()) else {
            return;
        };
        if let Err(e) = seed(&root) {
            eprintln!("runs scene: {e}");
            return;
        }
        cx.spawn(async move |this, cx| {
            async fn wait(cx: &gpui::AsyncApp, ms: u64) {
                cx.background_executor()
                    .timer(Duration::from_millis(ms))
                    .await;
            }
            wait(cx, 600).await;
            this.update(cx, |t, cx| t.reload(cx)).ok();
            wait(cx, 600).await;
            // The last Smoke run asks for another user: an assertion fails and
            // the response differs from the pinned baseline.
            let runs: [(&str, &str, &str); 4] = [
                ("Full sweep", "200", "7"),
                ("Smoke", "200", "7"),
                ("Nightly regions", "200", "7"),
                ("Smoke", "200", "8"),
            ];
            for (i, (name, expected, user_id)) in runs.into_iter().enumerate() {
                this.update(cx, |t, cx| {
                    let Some((path, cfg)) = t
                        .configs
                        .iter()
                        .find(|(_, c)| c.name == name)
                        .map(|(p, c)| (p.clone(), c.clone()))
                    else {
                        return;
                    };
                    let file = t.rel_of(&path);
                    let mut o = BTreeMap::new();
                    if name != "Full sweep" {
                        o.insert("expected".to_owned(), expected.to_owned());
                        o.insert("user_id".to_owned(), user_id.to_owned());
                    }
                    t.run_config(cfg, Some(file), o, None, None, cx);
                })
                .ok();
                wait(cx, 500).await;
                while this.update(cx, |t, _| t.live.is_some()).unwrap_or(false) {
                    wait(cx, 200).await;
                }
                wait(cx, 1100).await;
                if i == 1 {
                    this.update(cx, |t, cx| t.pin_baseline(cx)).ok();
                }
            }
            this.update(cx, |t, cx| {
                if let Some(i) = t.configs.iter().position(|(_, c)| c.name == "Smoke") {
                    t.select(Sel::Config(i), cx);
                }
                match scene.as_str() {
                    "list" => {
                        t.detail = None;
                        t.pane = super::Pane::Empty;
                    }
                    "detail" => {
                        if let Some(id) = t.all_runs.first().map(|m| m.id.clone()) {
                            t.open_run(&id, cx);
                        }
                    }
                    "trends" => {
                        if let Some(id) = t.all_runs.first().map(|m| m.id.clone()) {
                            t.detail_tab = super::DetailTab::Trends;
                            t.open_run(&id, cx);
                        }
                    }
                    "baseline" | "response" => {
                        if let Some(id) = t.all_runs.first().map(|m| m.id.clone()) {
                            if scene == "response" {
                                t.inspect_tab = super::InspectTab::Body;
                            }
                            t.open_run(&id, cx);
                        }
                    }
                    "baseline-compare" => {
                        let base =
                            rigel_engine::run_store::baseline::baseline_for(&root, Some("Smoke"));
                        if let (Some(base), Some(id)) =
                            (base, t.all_runs.first().map(|m| m.id.clone()))
                        {
                            t.compare_runs(&base, &id, cx);
                        }
                    }
                    "compare" => {
                        let ids: Vec<String> = t
                            .all_runs
                            .iter()
                            .filter(|m| m.config.as_deref() == Some("Smoke"))
                            .map(|m| m.id.clone())
                            .collect();
                        if let [newer, older, ..] = ids.as_slice() {
                            t.compare_runs(older, newer, cx);
                        }
                    }
                    _ => {}
                }
            })
            .ok();
        })
        .detach();
    }
}
