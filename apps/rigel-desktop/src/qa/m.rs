//! QA cases, suite M: import, export, code snippets (see `docs/qa/cases/M.md`).
//!
//! Every user step is a click, a key press or typing on the drawn window. The OS file and
//! folder pickers, the "Change…" target picker, the save dialog and a drag from Finder have
//! no in-app UI to click: the case feeds the path the picker would answer through the same
//! call the answer makes (`qa_pick`, `qa_save_to`, `import_dropped`).
//! Those dialogs are in the manual checklist.

use std::path::{Path, PathBuf};

use gpui::{AsyncWindowContext, Entity};

use super::{Case, Qa, sleep};
use crate::panels::export::ExportView;
use crate::panels::import::ImportView;
use crate::panels::import::qa_hooks::QaPlan;

/// The cases of this suite.
pub fn cases() -> Vec<Case> {
    crate::qa_cases![
        (
            "M1.1",
            "Paste cURL with a folder open: added as requests",
            m1_1
        ),
        ("M1.2", "Paste cURL with no folder: a new folder", m1_2),
        ("M1.3", "Import a Postman v2.1 request file", m1_3),
        ("M1.4", "Import a Postman v2.0 request file", m1_4),
        ("M1.5", "Import an OpenAPI 3 YAML file", m1_5),
        ("M1.6", "Import an OpenAPI file with a relative $ref", m1_6),
        ("M1.7", "Import a Swagger 2 JSON file", m1_7),
        ("M1.8", "Import a HAR file", m1_8),
        ("M1.9", "Import an Insomnia v4 export", m1_9),
        ("M1.10", "Import a Bruno folder", m1_10),
        ("M1.11", "Import a Postman environment file", m1_11),
        ("M1.12", "Import a WSDL file (SOAP)", m1_12),
        ("M1.13", "Import a GraphQL schema (SDL)", m1_13),
        (
            "M1.14",
            "Undetected format: error, then Import as Postman",
            m1_14
        ),
        (
            "M1.15",
            "A folder that is already a Rigel project opens",
            m1_15
        ),
        (
            "M1.16",
            "Unreadable paste: error, Import disabled, Cancel",
            m1_16
        ),
        (
            "M1.17",
            "Same file twice: a second folder, nothing overwritten",
            m1_17
        ),
        (
            "M1.18",
            "Drop a file and a Bruno folder on the welcome window",
            m1_18
        ),
        ("M1.19", "Import from the sidebar context menu", m1_19),
        (
            "M1.20",
            "Postman environment with a folder open: added to it, never overwritten",
            m1_20
        ),
        (
            "M1.21",
            "No folder open: every import goes to the folders folder",
            m1_21
        ),
        (
            "M1.22",
            "Bulk Postman import: an Export data folder becomes a workspace",
            super::ws::m1_22
        ),
        ("M2.1", "Export Postman v2.1 and import it back", m2_1),
        ("M2.2", "Export Insomnia v4: round trip", m2_2),
        (
            "M2.3",
            "Export a Bruno folder and import it back in the app",
            m2_3
        ),
        (
            "M2.4",
            "Export cURL: keep variables or resolve with an environment",
            m2_4
        ),
        ("M2.5", "Export OpenAPI JSON and YAML: round trip", m2_5),
        ("M2.6", "Export HAR: round trip", m2_6),
        (
            "M2.7",
            "Export Postman environments: secrets blank, round trip",
            m2_7
        ),
        (
            "M2.8",
            "Export workspace and Export request…: no credentials, bundle imports back",
            super::ws::m2_8
        ),
        ("M3.1", "Code snippet: every language", m3_1),
        (
            "M3.2",
            "Code snippet follows edits, with the environment's host",
            m3_2
        ),
    ]
}

// ---- import helpers ------------------------------------------------------------------

/// The open import dialog.
fn imp(q: &mut Qa, cx: &mut AsyncWindowContext) -> Option<Entity<ImportView>> {
    q.read(cx, |v, _| v.tools.qa_import()).flatten()
}

/// Read the import dialog.
fn read_imp<R>(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    f: impl FnOnce(&ImportView) -> R,
) -> Option<R> {
    q.read(cx, |v, cx| v.tools.qa_import().map(|i| f(i.read(cx))))
        .flatten()
}

/// Where this case's imports are written (instead of `~/Documents`).
fn import_dir(q: &Qa) -> PathBuf {
    let d = q.scratch().join("imports");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Open the import dialog: ⇧⌘I with a project open, "Import…" on the welcome screen.
/// With a project open an import goes into its `collections/` folder; without one the
/// dialog asks which project (see [`commit_import`]).
async fn open_import(q: &mut Qa, cx: &mut AsyncWindowContext) -> Option<Entity<ImportView>> {
    let has_ws = q.read(cx, |v, _| v.ws.is_some()).unwrap_or(false);
    if has_ws {
        q.key(cx, "cmd-shift-i");
    } else if !q.click(cx, "w-import").await {
        return None;
    }
    if !q
        .wait(cx, "the import dialog", 5, |v, _| {
            v.tools.qa_import().is_some()
        })
        .await
    {
        return None;
    }
    let i = imp(q, cx)?;
    sleep(cx, 200).await;
    Some(i)
}

/// Wait for the preview (or an error); returns the plan and the status line.
async fn preview(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
) -> (Option<QaPlan>, Option<(String, bool)>) {
    q.wait(cx, "the import preview", 20, |v, cx| {
        v.tools.qa_import().is_some_and(|i| {
            let i = i.read(cx);
            !i.qa_busy() && (i.qa_plan().is_some() || i.qa_status().is_some())
        })
    })
    .await;
    sleep(cx, 150).await;
    let plan = read_imp(q, cx, |i| i.qa_plan()).flatten();
    let status = read_imp(q, cx, |i| i.qa_status()).flatten();
    (plan, status)
}

/// "Choose file…" / "Choose folder…": click the button, then give the dialog's answer.
async fn pick(q: &mut Qa, cx: &mut AsyncWindowContext, path: PathBuf) -> Option<QaPlan> {
    let i = imp(q, cx)?;
    let button = if path.is_dir() { "imp-dir" } else { "imp-file" };
    // The button opens the OS picker; it is shown and reachable (the picker is manual).
    q.point_at(cx, button).await;
    let _ = cx.update(|_, app| i.update(app, |v, cx| v.qa_pick(path, cx)));
    let (plan, status) = preview(q, cx).await;
    if plan.is_none() {
        q.fail(format!("no preview: {status:?}"));
    }
    plan
}

/// Check the preview against what the fixture holds.
fn expect_plan(
    q: &mut Qa,
    plan: &QaPlan,
    format: &str,
    requests: usize,
    folders: usize,
    environments: usize,
) {
    q.eq("detected format", plan.format.as_str(), format);
    q.eq("requests in the preview", plan.requests, requests);
    q.eq("folders in the preview", plan.folders, folders);
    q.eq(
        "environments in the preview",
        plan.environments,
        environments,
    );
    if !plan.warnings.is_empty() {
        q.note(format!("warnings: {:?}", plan.warnings));
    }
}

/// No project open (or only scratch): the import asks where it goes.
fn asks_project(q: &mut Qa, cx: &mut AsyncWindowContext) -> bool {
    q.read(cx, |v, _| {
        v.ws.as_ref()
            .is_none_or(|w| crate::scratch::is_scratch_root(&w.root))
    })
    .unwrap_or(false)
}

/// The "Import into a project" dialog that follows Import (or a drop) when no project is
/// open: it suggests a new project named after the import, in the collections folder.
/// Clicks **Create project and import**.
async fn create_project_for_import(q: &mut Qa, cx: &mut AsyncWindowContext) -> bool {
    if !q
        .wait(cx, "the Import into a project dialog", 10, |v, _| {
            v.welcome.new_collection.is_some()
        })
        .await
    {
        return false;
    }
    q.shot(cx, "project-dialog").await;
    q.click(cx, "nc-create").await
}

/// Click Import; with no project open answer the "Import into a project" dialog with a new
/// project; wait for the new folder to open. Returns its root.
async fn commit_import(q: &mut Qa, cx: &mut AsyncWindowContext) -> Option<PathBuf> {
    let before = q
        .read(cx, |v, _| v.ws.as_ref().map(|w| w.root.clone()))
        .flatten();
    let asks = asks_project(q, cx);
    q.click(cx, "imp-go").await;
    if asks && !create_project_for_import(q, cx).await {
        return None;
    }
    let ok = q
        .wait(cx, "the imported folder to open", 30, move |v, _| {
            v.tools.qa_import().is_none()
                && v.welcome.new_collection.is_none()
                && v.opening.is_none()
                && v.ws.as_ref().is_some_and(|w| {
                    Some(&w.root) != before.as_ref() && w.root.join("rigel.toml").is_file()
                })
        })
        .await;
    if !ok {
        let st = read_imp(q, cx, |i| i.qa_status()).flatten();
        q.note(format!("import status: {st:?}"));
        return None;
    }
    q.read(cx, |v, _| v.ws.as_ref().map(|w| w.root.clone()))
        .flatten()
}

fn under(p: &Path, dir: &Path) -> bool {
    let p = p.canonicalize().unwrap_or_else(|_| p.to_owned());
    let d = dir.canonicalize().unwrap_or_else(|_| dir.to_owned());
    p.starts_with(d)
}

/// The environments of the project the folder `root` is in (ADR 0030: one shared set).
fn project_envs(root: &Path) -> Vec<rigel_model::Environment> {
    rigel_model::project::context_for(root)
        .and_then(|c| c.load_environments())
        .unwrap_or_default()
}

/// The collection on disk.
fn on_disk(root: &Path) -> Option<rigel_model::Collection> {
    rigel_model::fs::load_collection(root).ok()
}

/// Check the opened folder holds `requests` requests and its project `envs` environments
/// (every new project has at least `local`), and the named requests.
fn expect_disk(q: &mut Qa, root: &Path, requests: usize, envs: usize, names: &[&str]) {
    let Some(c) = on_disk(root) else {
        q.fail(format!("{} is not a readable folder", root.display()));
        return;
    };
    let flat = c.flatten();
    q.eq("requests written", flat.len(), requests);
    q.eq("environments written", project_envs(root).len(), envs);
    for n in names {
        let found = flat.iter().any(|(_, r)| r.request.name == *n);
        q.check(format!("request {n:?} was written"), found);
    }
}

/// Imported collections are untrusted: scripts wait for "Trust".
fn expect_untrusted(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let banner = q
        .read(cx, |v, _| v.ws.as_ref().map(|w| w.trust.show_banner()))
        .flatten();
    q.check(
        "the imported folder is not trusted (scripts do not run until Trust)",
        banner == Some(true),
    );
}

/// The whole file import: open the dialog, pick, check the preview, import, check disk.
async fn import_file_case(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    rel: &str,
    format: &str,
    counts: (usize, usize, usize),
    names: &[&str],
) -> Option<PathBuf> {
    open_import(q, cx).await?;
    q.shot(cx, "dialog").await;
    let path = q.data(rel);
    let plan = pick(q, cx, path).await?;
    expect_plan(q, &plan, format, counts.0, counts.1, counts.2);
    q.shot(cx, "preview").await;
    let root = commit_import(q, cx).await?;
    // The new project has its imported environments, or `local` when there were none.
    expect_disk(q, &root, counts.0, counts.2.max(1), names);
    expect_untrusted(q, cx);
    q.shot(cx, "imported").await;
    Some(root)
}

// ---- M1 import -------------------------------------------------------------------------

async fn m1_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let root = q.collection();
    let files_before = count_req_files(&root);
    for (n, (curl, method)) in [
        ("curl https://api.example.test/users?page=2 -H 'Accept: application/json'", "GET"),
        (
            "curl -X POST https://api.example.test/orders -H 'Content-Type: application/json' -d '{\"sku\":\"A-1\"}'",
            "POST",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let Some(i) = open_import(q, cx).await else {
            return;
        };
        let input = cx.update(|_, app| i.read(app).qa_input()).ok();
        q.fill(cx, input, curl).await;
        let (plan, status) = preview(q, cx).await;
        let Some(plan) = plan else {
            q.fail(format!("no cURL preview: {status:?}"));
            return;
        };
        q.eq("format", plan.format.as_str(), "curl");
        let adds = read_imp(q, cx, |i| i.qa_adds_to_open()).unwrap_or(false);
        q.check("the button says Add request (to the open project)", adds);
        q.shot(cx, &format!("paste-{}", n + 1)).await;
        q.click(cx, "imp-go").await;
        let m = method.to_owned();
        q.wait(cx, "the pasted request to open as a tab", 15, move |v, _| {
            v.tools.qa_import().is_none()
                && v.tabs.get(v.active).is_some_and(|t| t.method == m && t.src.is_some())
        })
        .await;
    }
    let same = q
        .read(cx, |v, _| {
            v.ws.as_ref().map(|w| super::same(&w.root, &root))
        })
        .flatten();
    q.check("the open project stays open", same == Some(true));
    let methods: Vec<String> = q
        .read(cx, |v, _| v.tabs.iter().map(|t| t.method.clone()).collect())
        .unwrap_or_default();
    q.check(
        format!("both pasted requests stay open as tabs ({methods:?})"),
        methods.iter().rev().take(2).collect::<Vec<_>>() == ["POST", "GET"],
    );
    q.eq(
        "request files added to the project",
        count_req_files(&root),
        files_before + 2,
    );
    q.shot(cx, "added").await;
}

fn count_req_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().ends_with(".req.toml"))
                .count()
        })
        .unwrap_or(0)
}

async fn m1_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some(i) = open_import(q, cx).await else {
        return;
    };
    q.shot(cx, "dialog").await;
    let input = cx.update(|_, app| i.read(app).qa_input()).ok();
    let curl = format!("curl {}/echo?from=curl -H 'X-QA: 1'", q.base_url());
    q.fill(cx, input, &curl).await;
    let (plan, status) = preview(q, cx).await;
    let Some(plan) = plan else {
        q.fail(format!("no cURL preview: {status:?}"));
        return;
    };
    expect_plan(q, &plan, "curl", 1, 0, 0);
    let adds = read_imp(q, cx, |i| i.qa_adds_to_open()).unwrap_or(true);
    q.check("with no folder open the button is Import", !adds);
    q.shot(cx, "preview").await;
    let Some(root) = commit_import(q, cx).await else {
        return;
    };
    // A new project starts with `local` when the import had no environment.
    expect_disk(q, &root, 1, 1, &[]);
    q.shot(cx, "imported").await;
}

async fn m1_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let root = import_file_case(
        q,
        cx,
        "import/postman-v21.postman_collection.json",
        "postman",
        (4, 1, 1),
        &["List users", "Create user", "Health", "Upload note"],
    )
    .await;
    if let Some(c) = root.as_deref().and_then(on_disk) {
        q.check(
            "the project variable base_url came across into the environments",
            root.as_deref().is_some_and(|r| {
                rigel_model::project::context_for(r)
                    .and_then(|c| c.load_environments())
                    .unwrap_or_default()
                    .iter()
                    .any(|e| e.variables.iter().any(|v| v.key == "base_url"))
            }),
        );
        q.check(
            "the project's bearer auth came across",
            matches!(c.meta.auth, rigel_model::Auth::Bearer { .. }),
        );
        let list = c
            .flatten()
            .into_iter()
            .find(|(_, r)| r.request.name == "List users");
        let has_test = list.is_some_and(|(_, r)| {
            r.request
                .scripts
                .tests
                .as_ref()
                .is_some_and(|s| s.code.contains("pm.test"))
        });
        q.check("the test script came across", has_test);
    }
}

async fn m1_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let root = import_file_case(
        q,
        cx,
        "import/postman-v20.postman_collection.json",
        "postman",
        (3, 1, 0),
        &["List orders", "Create order", "Ping"],
    )
    .await;
    if let Some(c) = root.as_deref().and_then(on_disk) {
        let order = c
            .flatten()
            .into_iter()
            .find(|(_, r)| r.request.name == "Create order");
        q.check(
            "Basic auth of Create order came across",
            order.is_some_and(|(_, r)| matches!(r.request.auth, rigel_model::Auth::Basic { .. })),
        );
    }
}

async fn m1_5(q: &mut Qa, cx: &mut AsyncWindowContext) {
    import_file_case(
        q,
        cx,
        "import/openapi3.yaml",
        "openapi",
        (4, 2, 1),
        &["List users", "Create a user", "Get a user", "List orders"],
    )
    .await;
}

async fn m1_6(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let root = import_file_case(
        q,
        cx,
        "import/openapi-split/openapi.yaml",
        "openapi",
        (1, 1, 1),
        &["Create a user"],
    )
    .await;
    if let Some(c) = root.as_deref().and_then(on_disk) {
        let body = c
            .flatten()
            .first()
            .map(|(_, r)| format!("{:?}", r.request.body))
            .unwrap_or_default();
        q.contains(
            "the body example comes from the referenced schema file",
            &body,
            "Ada",
        );
    }
}

async fn m1_7(q: &mut Qa, cx: &mut AsyncWindowContext) {
    import_file_case(
        q,
        cx,
        "import/swagger2.json",
        "openapi",
        (3, 1, 1),
        &["List items", "Create an item", "Delete an item"],
    )
    .await;
}

async fn m1_8(q: &mut Qa, cx: &mut AsyncWindowContext) {
    import_file_case(q, cx, "import/session.har", "har", (3, 1, 0), &[]).await;
}

async fn m1_9(q: &mut Qa, cx: &mut AsyncWindowContext) {
    import_file_case(
        q,
        cx,
        "import/insomnia-v4.json",
        "insomnia",
        (3, 1, 1),
        &["List users", "Create user", "Health"],
    )
    .await;
}

async fn m1_10(q: &mut Qa, cx: &mut AsyncWindowContext) {
    import_file_case(
        q,
        cx,
        "import/bruno-shop",
        "bruno",
        (3, 1, 1),
        &["Health", "List users", "Create user"],
    )
    .await;
}

async fn m1_11(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let root = import_file_case(
        q,
        cx,
        "import/qa.postman_environment.json",
        "postman-env",
        (0, 0, 1),
        &[],
    )
    .await;
    if let Some(root) = root.as_deref() {
        let envs = project_envs(root);
        let env = envs.first();
        q.check(
            "the environment is named QA staging",
            env.is_some_and(|e| e.name == "QA staging"),
        );
        let token = env.and_then(|e| e.variables.iter().find(|v| v.key == "token"));
        q.check(
            "the secret token is marked secret with no value on disk",
            token.is_some_and(|v| v.secret && v.value.is_empty()),
        );
    }
}

async fn m1_12(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let root = import_file_case(
        q,
        cx,
        "import/calculator.wsdl",
        "wsdl",
        (2, 2, 0),
        &["Add", "Ping"],
    )
    .await;
    if let Some(c) = root.as_deref().and_then(on_disk) {
        let add = c
            .flatten()
            .into_iter()
            .find(|(_, r)| r.request.name == "Add")
            .map(|(_, r)| format!("{:?} {:?}", r.request.headers, r.request.body))
            .unwrap_or_default();
        q.contains("Add has its SOAPAction", &add, "calc/Add");
        q.contains("Add has a SOAP envelope", &add, "Envelope");
    }
}

async fn m1_13(q: &mut Qa, cx: &mut AsyncWindowContext) {
    import_file_case(q, cx, "import/shop.graphql", "graphql", (3, 2, 1), &[]).await;
}

async fn m1_14(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if open_import(q, cx).await.is_none() {
        return;
    }
    let path = q.data("import/postman-no-schema.json");
    let Some(i) = imp(q, cx) else { return };
    let _ = cx.update(|_, app| i.update(app, |v, cx| v.qa_pick(path, cx)));
    let (plan, status) = preview(q, cx).await;
    q.check("an undetected file has no preview", plan.is_none());
    q.check(
        format!("the error is shown in red ({status:?})"),
        status
            .as_ref()
            .is_some_and(|(m, err)| *err && m.contains("unrecognized input format")),
    );
    for n in 0..5 {
        let shown = q.shown(cx, &format!("imp-as-{n}")).await;
        q.check(format!("Import as button {n} is shown"), shown);
    }
    q.shot(cx, "undetected").await;
    q.click(cx, "imp-as-0").await;
    let (plan, status) = preview(q, cx).await;
    let Some(plan) = plan else {
        q.fail(format!("Import as Postman gave no preview: {status:?}"));
        return;
    };
    expect_plan(q, &plan, "postman", 2, 0, 0);
    q.shot(cx, "as-postman").await;
    if let Some(root) = commit_import(q, cx).await {
        expect_disk(q, &root, 2, 1, &["Ping", "Echo"]);
    }
    q.shot(cx, "imported").await;
}

async fn m1_15(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if open_import(q, cx).await.is_none() {
        return;
    }
    let coll = q.collection();
    let Some(i) = imp(q, cx) else { return };
    let c2 = coll.clone();
    let _ = cx.update(|_, app| i.update(app, |v, cx| v.qa_pick(c2, cx)));
    let (_, status) = preview(q, cx).await;
    q.contains(
        "the status says it will be opened",
        &status.map(|s| s.0).unwrap_or_default(),
        "Already a Rigel project",
    );
    let existing = read_imp(q, cx, |i| i.qa_existing()).flatten();
    q.check("it points at the folder", existing.is_some());
    q.shot(cx, "existing").await;
    q.click(cx, "imp-go").await;
    q.wait(cx, "the project to open", 20, move |v, _| {
        v.opening.is_none() && v.ws.as_ref().is_some_and(|w| super::same(&w.root, &coll))
    })
    .await;
    q.shot(cx, "opened").await;
}

async fn m1_16(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some(i) = open_import(q, cx).await else {
        return;
    };
    let input = cx.update(|_, app| i.read(app).qa_input()).ok();
    q.fill(cx, input, "hello world").await;
    let (plan, status) = preview(q, cx).await;
    q.check("no preview for plain words", plan.is_none());
    q.check(
        format!("an error is shown ({status:?})"),
        status.is_some_and(|(_, err)| err),
    );
    q.shot(cx, "error").await;
    // Import does nothing while there is nothing to import.
    q.click(cx, "imp-go").await;
    sleep(cx, 400).await;
    let still = q.read(cx, |v, _| v.tools.qa_import().is_some()) == Some(true);
    q.check("Import with nothing to import keeps the dialog open", still);
    let none = std::fs::read_dir(import_dir(q))
        .map(|d| d.count())
        .unwrap_or(0);
    q.eq("nothing was written", none, 0);
    q.click(cx, "imp-cancel").await;
    q.wait(cx, "Cancel to close the dialog", 5, |v, _| {
        v.tools.qa_import().is_none()
    })
    .await;
    // The × closes it too.
    if open_import(q, cx).await.is_some() {
        q.click(cx, "imp-x").await;
        q.wait(cx, "× to close the dialog", 5, |v, _| {
            v.tools.qa_import().is_none()
        })
        .await;
    }
    q.shot(cx, "closed").await;
}

async fn m1_17(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let first = import_file_case(
        q,
        cx,
        "import/postman-v21.postman_collection.json",
        "postman",
        (4, 1, 1),
        &[],
    )
    .await;
    let second = import_file_case(
        q,
        cx,
        "import/postman-v21.postman_collection.json",
        "postman",
        (4, 1, 1),
        &[],
    )
    .await;
    if let (Some(a), Some(b)) = (first, second) {
        q.check(
            format!("the second import has its own folder ({})", b.display()),
            a != b && b.to_string_lossy().ends_with("-2"),
        );
        q.check("the first is still there", a.join("rigel.toml").is_file());
    }
}

async fn m1_18(q: &mut Qa, cx: &mut AsyncWindowContext) {
    // A file dropped on the welcome window: the drop handler's own call. With no project
    // open it asks which project the import goes into (a new one, named after it).
    let spec = q.data("import/openapi-split/openapi.yaml");
    q.act(cx, move |v, w, cx| v.import_dropped(&[spec], w, cx));
    if !create_project_for_import(q, cx).await {
        return;
    }
    q.wait(cx, "the dropped spec to open", 20, |v, _| {
        v.opening.is_none()
            && v.welcome.new_collection.is_none()
            && v.ws
                .as_ref()
                .is_some_and(|w| w.index.collection_name == "QA Split Spec")
    })
    .await;
    if let Some(root) = q
        .read(cx, |v, _| v.ws.as_ref().map(|w| w.root.clone()))
        .flatten()
        && let Some(c) = on_disk(&root)
    {
        let body = c
            .flatten()
            .first()
            .map(|(_, r)| format!("{:?}", r.request.body))
            .unwrap_or_default();
        q.contains("the dropped spec resolved its relative $ref", &body, "Ada");
    }
    q.shot(cx, "dropped-spec").await;
    // Close the project; a Bruno folder dropped on the window is imported, not opened as an
    // empty folder.
    q.act(cx, |v, _, cx| v.close_workspace(cx));
    q.wait(cx, "the welcome screen", 10, |v, _| v.ws.is_none())
        .await;
    let bru = q.data("import/bruno-shop");
    q.act(cx, move |v, w, cx| v.import_dropped(&[bru], w, cx));
    if !create_project_for_import(q, cx).await {
        return;
    }
    q.wait(cx, "the dropped Bruno folder to open", 20, |v, _| {
        v.opening.is_none()
            && v.welcome.new_collection.is_none()
            && v.ws
                .as_ref()
                .is_some_and(|w| w.index.collection_name == "QA Bruno Shop")
    })
    .await;
    if let Some(root) = q
        .read(cx, |v, _| v.ws.as_ref().map(|w| w.root.clone()))
        .flatten()
    {
        expect_disk(q, &root, 3, 1, &["Health", "List users", "Create user"]);
        q.check(
            "the Bruno source folder was not changed",
            !q.data("import/bruno-shop/rigel.toml").exists(),
        );
    }
    q.shot(cx, "dropped-bruno").await;
}

async fn m1_19(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    // The Import button in the sidebar header.
    q.click(cx, "sb-import").await;
    let ok = q
        .wait(cx, "the import dialog", 5, |v, _| {
            v.tools.qa_import().is_some()
        })
        .await;
    q.check("the sidebar Import button opens the dialog", ok);
    q.shot(cx, "sidebar-button").await;
    q.key(cx, "escape");
    let closed = q
        .wait(cx, "Escape to close the dialog", 5, |v, _| {
            v.tools.qa_import().is_none()
        })
        .await;
    q.check("Escape closes the import dialog", closed);
    // Collapse the project: the empty sidebar space has the project menu, which has
    // Import….
    q.click(cx, "ws-coll-0").await;
    sleep(cx, 300).await;
    if !q.context(cx, "sidebar-body", "Import", Some("menu")).await {
        return;
    }
    let ok = q
        .wait(cx, "the import dialog", 5, |v, _| {
            v.tools.qa_import().is_some()
        })
        .await;
    q.check("Import… in the sidebar menu opens the dialog", ok);
    q.shot(cx, "from-menu").await;
}

// ---- M2 export -------------------------------------------------------------------------

/// The open export dialog.
fn exp(q: &mut Qa, cx: &mut AsyncWindowContext) -> Option<Entity<ExportView>> {
    q.read(cx, |v, _| v.tools.qa_export()).flatten()
}

/// Open the collection and the export dialog (⇧⌘E).
async fn open_export(q: &mut Qa, cx: &mut AsyncWindowContext) -> Option<Entity<ExportView>> {
    q.open_collection(cx).await;
    q.key(cx, "cmd-shift-e");
    if !q
        .wait(cx, "the export dialog", 10, |v, _| {
            v.tools.qa_export().is_some()
        })
        .await
    {
        return None;
    }
    sleep(cx, 300).await;
    exp(q, cx)
}

/// Click a format card, click Save / Choose folder, then give the dialog's answer.
async fn export_as(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    e: &Entity<ExportView>,
    format: crate::panels::export::logic::Format,
    picked: PathBuf,
    shot: &str,
) -> bool {
    q.click(cx, format.label()).await;
    let got = cx.update(|_, app| e.read(app).qa_format()).ok();
    q.check(
        format!("the {} card is selected", format.label()),
        got == Some(format),
    );
    // Save opens the OS save dialog (manual); its answer goes through the same call.
    q.point_at(cx, "exp-save").await;
    let e2 = e.clone();
    let _ = cx.update(|_, app| e2.update(app, |v, cx| v.qa_save_to(picked, cx)));
    let ok = q
        .wait(cx, "the export to finish", 20, |v, cx| {
            v.tools
                .qa_export()
                .and_then(|e| e.read(cx).qa_note())
                .is_some()
        })
        .await;
    let note = cx
        .update(|_, app| e.read(app).qa_note())
        .ok()
        .flatten()
        .unwrap_or_default();
    q.check(
        format!("the dialog says it saved ({note})"),
        ok && note.starts_with("Saved to"),
    );
    q.shot(cx, shot).await;
    note.starts_with("Saved to")
}

/// Requests of the prepared collection.
fn source_requests(q: &Qa) -> Vec<String> {
    on_disk(&q.collection())
        .map(|c| {
            let mut v: Vec<String> = c
                .flatten()
                .into_iter()
                .map(|(_, r)| r.request.name.clone())
                .collect();
            v.sort();
            v
        })
        .unwrap_or_default()
}

/// Import `path` the way the app does (format detected); returns the request names.
fn reimport(q: &mut Qa, path: &Path) -> Option<rigel_import::Imported> {
    let text = if path.is_dir() {
        String::new()
    } else {
        std::fs::read_to_string(path).unwrap_or_default()
    };
    match rigel_import::import_path(path, &text, None) {
        Ok(i) => Some(i),
        Err(e) => {
            q.fail(format!("re-import of {} failed: {e}", path.display()));
            None
        }
    }
}

fn names(i: &rigel_import::Imported) -> Vec<String> {
    let mut v: Vec<String> = i
        .collection
        .flatten()
        .into_iter()
        .map(|(_, r)| r.request.name.clone())
        .collect();
    v.sort();
    v
}

async fn m2_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some(e) = open_export(q, cx).await else {
        return;
    };
    q.shot(cx, "dialog").await;
    let out = q.scratch().join("qa.postman_collection.json");
    use crate::panels::export::logic::Format;
    if !export_as(q, cx, &e, Format::Postman, out.clone(), "saved").await {
        return;
    }
    let want = source_requests(q);
    if let Some(i) = reimport(q, &out) {
        q.eq(
            "request names after the round trip",
            names(&i),
            want.clone(),
        );
    }
    q.click(cx, "exp-close").await;
    // Back in through the app's own Import dialog.
    if open_import(q, cx).await.is_some()
        && let Some(plan) = pick(q, cx, out).await
    {
        q.eq(
            "the app re-imports every request",
            plan.requests,
            want.len(),
        );
        q.shot(cx, "reimport-preview").await;
        if let Some(root) = commit_import(q, cx).await {
            q.check(
                "the re-imported folder opens",
                root.join("rigel.toml").is_file(),
            );
        }
        q.shot(cx, "reimported").await;
    }
}

async fn m2_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    roundtrip(
        q,
        cx,
        crate::panels::export::logic::Format::Insomnia,
        "qa.insomnia.json",
    )
    .await;
}

async fn m2_6(q: &mut Qa, cx: &mut AsyncWindowContext) {
    // HAR has no request names: compare methods and URLs.
    let Some(e) = open_export(q, cx).await else {
        return;
    };
    let out = q.scratch().join("qa.har");
    use crate::panels::export::logic::Format;
    if !export_as(q, cx, &e, Format::Har, out.clone(), "saved").await {
        return;
    }
    let want = on_disk(&q.collection())
        .map(|c| c.flatten().len())
        .unwrap_or(0);
    if let Some(i) = reimport(q, &out) {
        let flat = i.collection.flatten();
        q.eq("requests back from the HAR", flat.len(), want);
        let methods: std::collections::BTreeSet<String> =
            flat.iter().map(|(_, r)| r.request.method.clone()).collect();
        q.note(format!("methods back: {methods:?}"));
        q.check("custom methods survive (PURGE)", methods.contains("PURGE"));
    }
}

/// Export as `format` to `file` and import it back: same request names.
async fn roundtrip(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    format: crate::panels::export::logic::Format,
    file: &str,
) {
    let Some(e) = open_export(q, cx).await else {
        return;
    };
    let out = q.scratch().join(file);
    if !export_as(q, cx, &e, format, out.clone(), "saved").await {
        return;
    }
    let want = source_requests(q);
    if let Some(i) = reimport(q, &out) {
        let got = names(&i);
        if got != want {
            let lost: Vec<&String> = want.iter().filter(|n| !got.contains(n)).collect();
            q.fail(format!(
                "round trip: {} of {} requests back; missing {lost:?}",
                got.len(),
                want.len()
            ));
        } else {
            q.note(format!("round trip: all {} requests back", got.len()));
        }
        if !i.warnings.is_empty() {
            q.note(format!("re-import warnings: {:?}", i.warnings));
        }
    }
}

async fn m2_3(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some(e) = open_export(q, cx).await else {
        return;
    };
    let parent = q.scratch().join("bruno-out");
    let _ = std::fs::create_dir_all(&parent);
    use crate::panels::export::logic::Format;
    let save_label = {
        q.click(cx, Format::Bruno.label()).await;
        q.shown(cx, "exp-save").await
    };
    q.check("the save button is shown for a folder format", save_label);
    if !export_as(q, cx, &e, Format::Bruno, parent.clone(), "saved").await {
        return;
    }
    let folder = std::fs::read_dir(&parent)
        .ok()
        .and_then(|mut d| d.next())
        .and_then(Result::ok)
        .map(|d| d.path());
    let Some(folder) = folder else {
        q.fail("no Bruno folder was written");
        return;
    };
    q.check(
        "the Bruno folder has bruno.json",
        folder.join("bruno.json").is_file(),
    );
    q.click(cx, "exp-close").await;
    let want = source_requests(q);
    // Import it back through the dialog's "Choose folder…".
    if open_import(q, cx).await.is_some()
        && let Some(plan) = pick(q, cx, folder).await
    {
        q.eq("format", plan.format.as_str(), "bruno");
        q.eq("every request comes back", plan.requests, want.len());
        q.shot(cx, "reimport-preview").await;
    }
}

async fn m2_4(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some(e) = open_export(q, cx).await else {
        return;
    };
    use crate::panels::export::logic::Format;
    q.click(cx, Format::Curl.label()).await;
    let shown = q.shown(cx, "exp-env-none").await;
    q.check("cURL offers Keep {{variables}}", shown);
    q.shot(cx, "curl-options").await;
    let keep = q.scratch().join("keep.curl.sh");
    q.click(cx, "exp-env-none").await;
    export_as(q, cx, &e, Format::Curl, keep.clone(), "saved-keep").await;
    let text = std::fs::read_to_string(&keep).unwrap_or_default();
    q.contains("kept variables", &text, "{{base_url}}");
    // Resolve with the first environment (local).
    let local = q
        .read(cx, |_, app| {
            e.read(app).qa_env_names().iter().position(|n| n == "local")
        })
        .flatten();
    let Some(ix) = local else {
        q.fail("no local environment chip");
        return;
    };
    q.click(cx, &format!("exp-env-{ix}")).await;
    let env = cx.update(|_, app| e.read(app).qa_env()).ok().flatten();
    q.eq("the local chip is selected", env, Some(ix));
    let resolved = q.scratch().join("local.curl.sh");
    export_as(q, cx, &e, Format::Curl, resolved.clone(), "saved-resolved").await;
    let text = std::fs::read_to_string(&resolved).unwrap_or_default();
    q.contains("resolved base_url", &text, &q.base_url());
    q.check("no {{base_url}} left", !text.contains("{{base_url}}"));
    // Every command parses as shell (bash -n).
    let ok = std::process::Command::new("bash")
        .arg("-n")
        .arg(&resolved)
        .status()
        .is_ok_and(|s| s.success());
    q.check("the cURL file is valid shell (bash -n)", ok);
    if let Some(i) = reimport(q, &resolved) {
        q.eq(
            "every request comes back from the cURL file",
            names(&i).len(),
            source_requests(q).len(),
        );
    }
}

async fn m2_5(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some(e) = open_export(q, cx).await else {
        return;
    };
    use crate::panels::export::logic::Format;
    for (format, file, shot) in [
        (Format::OpenApi, "qa.openapi.json", "saved-json"),
        (Format::OpenApiYaml, "qa.openapi.yaml", "saved-yaml"),
    ] {
        let out = q.scratch().join(file);
        if !export_as(q, cx, &e, format, out.clone(), shot).await {
            continue;
        }
        let text = std::fs::read_to_string(&out).unwrap_or_default();
        q.check(
            format!("{file} has no secret values (no 'Bearer ey' / password)"),
            !text.contains("hunter2"),
        );
        if let Some(i) = reimport(q, &out) {
            let n = names(&i).len();
            q.check(
                format!("{file} re-imports as OpenAPI with operations ({n})"),
                n > 0,
            );
            q.note(format!(
                "{file}: {n} operations back from {} requests (one per method + path)",
                source_requests(q).len()
            ));
        }
    }
}

async fn m2_7(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some(e) = open_export(q, cx).await else {
        return;
    };
    let parent = q.scratch().join("envs-out");
    let _ = std::fs::create_dir_all(&parent);
    use crate::panels::export::logic::Format;
    if !export_as(q, cx, &e, Format::PostmanEnv, parent.clone(), "saved").await {
        return;
    }
    let files: Vec<PathBuf> = walk_files(&parent);
    q.check(
        format!("one file per environment ({files:?})"),
        !files.is_empty(),
    );
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        let secrets_blank = v["values"].as_array().is_none_or(|vals| {
            vals.iter()
                .filter(|x| x["type"] == "secret")
                .all(|x| x["value"].as_str().unwrap_or("").is_empty())
        });
        q.check(
            format!("{} leaves secret values blank", f.display()),
            secrets_blank,
        );
        if let Some(i) = reimport(q, f) {
            q.check(
                format!("{} re-imports as an environment", f.display()),
                i.collection.environments.len() == 1,
            );
        }
    }
}

fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

// ---- M3 code snippets ------------------------------------------------------------------

/// Open a saved request and the code snippet sheet (⇧⌘C).
async fn open_codegen(q: &mut Qa, cx: &mut AsyncWindowContext, rel: &str) -> bool {
    q.open_collection(cx).await;
    if !q.open(cx, rel).await {
        return false;
    }
    q.key(cx, "cmd-shift-c");
    q.wait(cx, "the code snippet sheet", 10, |v, _| {
        v.tools.qa_codegen().is_some()
    })
    .await
}

/// The snippet once it shows `target`.
async fn snippet_for(
    q: &mut Qa,
    cx: &mut AsyncWindowContext,
    target: rigel_codegen::Target,
) -> Option<String> {
    q.wait(cx, "the snippet", 10, move |v, cx| {
        v.tools.qa_codegen().is_some_and(|c| {
            let c = c.read(cx);
            c.qa_target() == target && c.qa_snippet().is_ok_and(|s| !s.is_empty())
        })
    })
    .await;
    q.read(cx, |v, cx| {
        v.tools
            .qa_codegen()
            .and_then(|c| c.read(cx).qa_snippet().ok())
    })
    .flatten()
}

async fn m3_1(q: &mut Qa, cx: &mut AsyncWindowContext) {
    // 02 Echo: POST with a JSON body and headers.
    if !open_codegen(q, cx, "01-public/02-echo-post-json.req.toml").await {
        return;
    }
    let base = q.base_url();
    let host = base.trim_start_matches("http://").to_owned();
    for t in crate::panels::codegen::logic::all_targets() {
        q.click(cx, t.id).await;
        let Some(text) = snippet_for(q, cx, t.target).await else {
            q.fail(format!("{}: no snippet", t.id));
            continue;
        };
        // Some languages split host and port (http.client, Node https).
        let (h, port) = host.split_once(':').unwrap_or((host.as_str(), ""));
        q.check(
            format!("{}: the snippet has the resolved host and port", t.id),
            text.contains(h) && text.contains(port),
        );
        // cURL-style tools imply POST from the body (--data).
        let implied = t.id.starts_with("curl") || t.id == "wget";
        q.check(
            format!("{}: the snippet has the method or a body", t.id),
            text.to_ascii_uppercase().contains("POST") || (implied && text.contains("data")),
        );
        q.check(
            format!("{}: no unresolved {{{{base_url}}}}", t.id),
            !text.contains("{{base_url}}"),
        );
        q.shot(cx, t.id).await;
    }
    // The Copy button writes the system clipboard: shown here, clicked in the manual list.
    q.point_at(cx, "cg-copy").await;
    q.click(cx, "cg-close").await;
    q.wait(cx, "Close to close the sheet", 5, |v, _| {
        v.tools.qa_codegen().is_none()
    })
    .await;
}

async fn m3_2(q: &mut Qa, cx: &mut AsyncWindowContext) {
    if !open_codegen(q, cx, "01-public/01-health.req.toml").await {
        return;
    }
    let t = rigel_codegen::Target::CurlBash;
    let first = snippet_for(q, cx, t).await.unwrap_or_default();
    q.contains("cURL is the default language", &first, "curl");
    q.contains("the snippet has the resolved URL", &first, &q.base_url());
    q.shot(cx, "default").await;
    q.click(cx, "cg-close").await;
    // Edit the URL; the snippet opened again shows the edit.
    let url = format!("{}/health?probe=qa", "{{base_url}}");
    q.set_url(cx, &url).await;
    q.key(cx, "escape");
    q.key(cx, "cmd-shift-c");
    q.wait(cx, "the code snippet sheet", 10, |v, _| {
        v.tools.qa_codegen().is_some()
    })
    .await;
    sleep(cx, 300).await;
    let after = snippet_for(q, cx, t).await.unwrap_or_default();
    q.contains("the snippet follows the unsaved edit", &after, "probe=qa");
    q.shot(cx, "edited").await;
    // A project always has an environment picked (ADR 0030): the snippet keeps the host
    // `local` gives it.
    q.contains(
        "the edited snippet still has the host of the environment",
        &after,
        &q.base_url(),
    );
    q.click(cx, "cg-close").await;
}

async fn m1_20(q: &mut Qa, cx: &mut AsyncWindowContext) {
    q.open_collection(cx).await;
    let root = q.collection();
    let file = root.join("environments/qa-staging.toml");
    let mut first: Option<Vec<u8>> = None;
    for (round, want) in [(1, "QA staging"), (2, "QA staging-2")] {
        if open_import(q, cx).await.is_none() {
            return;
        }
        let Some(plan) = pick(q, cx, q.data("import/qa.postman_environment.json")).await else {
            return;
        };
        expect_plan(q, &plan, "postman-env", 0, 0, 1);
        let adds = read_imp(q, cx, |i| i.qa_adds_to_open()).unwrap_or(false);
        q.check(
            "the button says Add environment (to the open project)",
            adds,
        );
        q.shot(cx, &format!("preview-{round}")).await;
        q.click(cx, "imp-go").await;
        let w = want.to_owned();
        let ok = q
            .wait(cx, &format!("{want} to be added"), 15, move |v, _| {
                v.tools.qa_import().is_none()
                    && v.ws
                        .as_ref()
                        .is_some_and(|ws| ws.envs.iter().any(|e| e.name == w))
            })
            .await;
        q.check(format!("{want} is an environment of the open project"), ok);
        let toast = q
            .read(cx, |v, _| v.toast.clone())
            .flatten()
            .unwrap_or_default();
        if round == 1 {
            q.contains(
                "the toast says what was added",
                &toast,
                "Added environment “QA staging”",
            );
            first = std::fs::read(&file).ok();
            q.check("environments/qa-staging.toml was written", first.is_some());
        } else {
            q.contains(
                "the toast says the name was taken",
                &toast,
                "“QA staging” already exists, saved as “QA staging-2”",
            );
            q.check(
                "the first import is not overwritten",
                std::fs::read(&file).ok() == first,
            );
            q.check(
                "environments/qa-staging-2.toml was written",
                root.join("environments/qa-staging-2.toml").is_file(),
            );
        }
        q.shot(cx, &format!("added-{round}")).await;
    }
    let same = q
        .read(cx, |v, _| v.ws.as_ref().map(|w| under(&w.root, &root)))
        .flatten();
    q.check(
        "the open project stays open (no new folder)",
        same == Some(true),
    );
    let local = q
        .read(cx, |v, _| {
            v.ws.as_ref()
                .and_then(|w| w.active_env.and_then(|i| w.envs.get(i)))
                .map(|e| e.name.clone())
        })
        .flatten();
    q.eq(
        "the active environment stays local",
        local.as_deref(),
        Some("local"),
    );
    let secret = std::fs::read_to_string(root.join("environments/qa-staging-2.toml"))
        .ok()
        .and_then(|t| toml::from_str::<rigel_model::Environment>(&t).ok())
        .and_then(|e| e.variables.into_iter().find(|v| v.key == "token"))
        .is_some_and(|v| v.secret && v.value.is_empty());
    q.check(
        "the secret token is marked secret with no value on disk",
        secret,
    );
    // Both show in the title-bar environment picker.
    if q.click(cx, "env-switch").await {
        q.shot(cx, "env-picker").await;
        q.key(cx, "escape");
    }
}

/// The collections folder of this run (`RIGEL_COLLECTIONS_DIR`, set by run.sh to the case
/// folder) or None, after failing the case, when it is not set: the default is the
/// user's real `~/Documents/Rigel`, which a QA run never writes to.
fn qa_collections_dir(q: &mut Qa) -> Option<PathBuf> {
    let set = std::env::var_os("RIGEL_COLLECTIONS_DIR").map(PathBuf::from);
    if set.is_none() {
        q.fail("RIGEL_COLLECTIONS_DIR is not set (run with scripts/qa/run.sh)");
    }
    set
}

async fn m1_21(q: &mut Qa, cx: &mut AsyncWindowContext) {
    let Some(base) = qa_collections_dir(q) else {
        return;
    };
    q.eq(
        "the folders folder is the one New project uses",
        crate::paths::collections_dir(),
        base.clone(),
    );
    // The welcome screen's Import…: no project is open, so the import asks which one.
    if !q.click(cx, "w-import").await {
        return;
    }
    q.wait(cx, "the import dialog", 5, |v, _| {
        v.tools.qa_import().is_some()
    })
    .await;
    q.shot(cx, "dialog").await;
    if pick(q, cx, q.data("import/postman-v21.postman_collection.json"))
        .await
        .is_none()
    {
        return;
    }
    let change = q.shown(cx, "imp-target").await;
    q.check("there is no Change… (the project is asked next)", !change);
    q.click(cx, "imp-go").await;
    if !q
        .wait(cx, "the Import into a project dialog", 10, |v, _| {
            v.welcome.new_collection.is_some()
        })
        .await
    {
        return;
    }
    let parent = q
        .read(cx, |v, _| {
            v.welcome.new_collection.as_ref().map(|d| d.parent.clone())
        })
        .flatten();
    q.eq(
        "the new project goes in the folders folder",
        parent,
        Some(base.clone()),
    );
    q.shot(cx, "project-dialog").await;
    q.click(cx, "nc-create").await;
    let b2 = base.clone();
    let ok = q
        .wait(cx, "the imported folder to open", 30, move |v, _| {
            v.tools.qa_import().is_none()
                && v.welcome.new_collection.is_none()
                && v.opening.is_none()
                && v.ws.as_ref().is_some_and(|w| under(&w.root, &b2))
        })
        .await;
    q.check("the dialog's import is in the folders folder", ok);
    let first = q
        .read(cx, |v, _| v.ws.as_ref().map(|w| w.root.clone()))
        .flatten();
    q.shot(cx, "imported").await;
    // Close it; a file dropped on the welcome window goes to the same place, in a project
    // of its own.
    q.act(cx, |v, _, cx| v.close_workspace(cx));
    q.wait(cx, "the welcome screen", 10, |v, _| v.ws.is_none())
        .await;
    let spec = q.data("import/openapi3.yaml");
    q.act(cx, move |v, w, cx| v.import_dropped(&[spec], w, cx));
    if !create_project_for_import(q, cx).await {
        return;
    }
    let b3 = base.clone();
    let ok = q
        .wait(cx, "the dropped file to open", 30, move |v, _| {
            v.opening.is_none()
                && v.welcome.new_collection.is_none()
                && v.ws.as_ref().is_some_and(|w| under(&w.root, &b3))
        })
        .await;
    q.check("the dropped file is imported into the folders folder", ok);
    let second = q
        .read(cx, |v, _| v.ws.as_ref().map(|w| w.root.clone()))
        .flatten();
    q.check(
        "each import gets its own folder",
        second.is_some() && second != first,
    );
    q.check(
        "nothing was written to the app's data folder",
        !q.scratch()
            .parent()
            .and_then(|t| t.parent())
            .is_some_and(|case| case.join("data/imports").exists()),
    );
    q.shot(cx, "dropped").await;
}
