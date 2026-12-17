//! Folder fixtures (ADR 0048): Rigel's own test services that a folder's `[[fixtures]]` start
//! for a run and stop after it, so a stateful scenario (a throttle that answers 429 once)
//! starts fresh on every run.
//!
//! Only two kinds exist, both in-process and bound to loopback:
//! - `mock`: `rigel mock` serving a collection's saved examples or an OpenAPI/Postman/HAR file
//!   (`source`, relative to the project root and inside it) on a fixed `port`, with optional
//!   `faults` in the `rigel mock --fault` syntax;
//! - `service`: one service of the `rigel services` stack (`mail`, `sms`, `webhooks`, `oidc`),
//!   ports from `services/services.toml`.
//!
//! Nothing here starts a program or runs a script. Fixtures run only for trusted projects
//! (the callers check); every entry is validated again before anything starts.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rigel_model::{FIXTURE_KEYS, FixtureSpec, FolderMeta};
use serde::Serialize;

/// Folders walked at most when looking for `folder.toml` files.
const MAX_FOLDERS: usize = 10_000;

/// One fixture to start: the folder that declares it and its entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    /// Folder holding the `folder.toml`, relative to the collection, `/`-separated.
    pub folder: String,
    /// The `[[fixtures]]` entry.
    pub spec: FixtureSpec,
}

/// What a running fixture is, for results and evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FixtureInfo {
    /// `mock` or `service`.
    pub kind: String,
    /// The mock source, or the service name.
    pub what: String,
    /// Where it listens (`http://127.0.0.1:4010`, `smtp://127.0.0.1:2525`).
    pub address: String,
    /// The folder that declared it.
    pub folder: String,
    /// Fault rules a mock applies (fresh on every start and reset).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub faults: Vec<String>,
}

impl FixtureInfo {
    /// One line for a run's setup log or evidence.
    pub fn line(&self) -> String {
        let faults = if self.faults.is_empty() {
            String::new()
        } else {
            format!(", faults: {}", self.faults.join("; "))
        };
        format!(
            "fixture {} {} at {} (folder {}{faults})",
            self.kind,
            self.what,
            self.address,
            if self.folder.is_empty() {
                "/"
            } else {
                &self.folder
            },
        )
    }
}

/// The fixtures of the folders a run of `selection` touches in the collection at
/// `collection`: those of the selected folder, of the folders above it and of every folder
/// below it (`None`: the whole collection). `selection` is a folder or item path, or a folder
/// name, as `rigel run --folder` takes it. Identical entries are started once; two different
/// entries on one port, an unknown key or an invalid value refuse the plan.
pub fn plan(collection: &Path, selection: Option<&str>) -> Result<Vec<Planned>, String> {
    let project = project_of(collection);
    let mut folders: Vec<PathBuf> = Vec::new();
    let sel = selection
        .map(|s| s.trim().trim_matches('/'))
        .filter(|s| !s.is_empty());
    match sel {
        None => walk(collection, &mut folders),
        Some(s) => {
            let as_path = Path::new(s);
            let safe = as_path
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)));
            let target = collection.join(as_path);
            let start = if safe && target.is_dir() {
                Some(target)
            } else if safe && target.is_file() {
                target.parent().map(Path::to_path_buf)
            } else {
                None
            };
            match start {
                Some(dir) => {
                    ancestors(collection, &dir, &mut folders);
                    walk(&dir, &mut folders);
                }
                None => {
                    // A folder name: every folder of that name, with its ancestors.
                    let mut all = Vec::new();
                    walk(collection, &mut all);
                    for dir in all.into_iter().filter(|d| folder_named(d, s)) {
                        ancestors(collection, &dir, &mut folders);
                        walk(&dir, &mut folders);
                    }
                }
            }
        }
    }
    let mut seen = BTreeSet::new();
    folders.retain(|f| seen.insert(f.clone()));
    let mut out: Vec<Planned> = Vec::new();
    for dir in folders {
        let file = dir.join(rigel_model::fs::FOLDER_FILE);
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let rel = rel(collection, &dir);
        for spec in parse(&text).map_err(|e| format!("{}: {e}", shown(&rel)))? {
            if let Some((msg, _)) =
                rigel_workspace::validate::fixture_problems(&project, &spec).first()
            {
                return Err(format!(
                    "{}: fixture `{}`: {msg} (run `rigel validate`)",
                    shown(&rel),
                    spec.kind
                ));
            }
            if out.iter().any(|p| p.spec == spec) {
                continue;
            }
            if let Some(p) = spec.port
                && let Some(other) = out.iter().find(|o| o.spec.port == Some(p))
            {
                return Err(format!(
                    "{} and {} both start a fixture on port {p}",
                    shown(&other.folder),
                    shown(&rel)
                ));
            }
            out.push(Planned {
                folder: rel.clone(),
                spec,
            });
        }
    }
    Ok(out)
}

/// Plan and start the fixtures a run of `selection` needs (see [`plan`]). In a collection that
/// is not trusted nothing starts and the warning says so: fixtures bind ports and read project
/// files, like scripts they wait for the user's trust.
pub async fn start_for_run(
    collection: &Path,
    selection: Option<&str>,
    trust: rigel_engine::Trust,
) -> Result<(FixtureSet, Option<String>), String> {
    let dir = collection.to_path_buf();
    let sel = selection.map(str::to_owned);
    let planned = tokio::task::spawn_blocking(move || plan(&dir, sel.as_deref()))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("fixtures: {e}"))?;
    if planned.is_empty() {
        return Ok((FixtureSet::default(), None));
    }
    if trust != rigel_engine::Trust::Full {
        return Ok((
            FixtureSet::default(),
            Some(format!(
                "{} folder fixture(s) not started: the collection is not trusted",
                planned.len()
            )),
        ));
    }
    let set = FixtureSet::start(collection, planned)
        .await
        .map_err(|e| format!("fixtures: {e}"))?;
    Ok((set, None))
}

/// The `[[fixtures]]` entries of a `folder.toml`; an unknown key is an error.
pub fn parse(text: &str) -> Result<Vec<FixtureSpec>, String> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| {
        format!("folder.toml is not valid TOML: {}", e.message().trim())
    })?;
    let Some(raw) = table.get("fixtures") else {
        return Ok(Vec::new());
    };
    let entries = raw
        .as_array()
        .ok_or("`fixtures` must be an array of tables (`[[fixtures]]`)")?;
    for e in entries {
        let t = e.as_table().ok_or("a fixture must be a table")?;
        if let Some(k) = t.keys().find(|k| !FIXTURE_KEYS.contains(&k.as_str())) {
            return Err(format!(
                "unknown key `{k}` in a fixture (allowed: {})",
                FIXTURE_KEYS.join(", ")
            ));
        }
    }
    let meta: FolderMeta = toml::from_str(text).map_err(|e| e.message().trim().to_owned())?;
    Ok(meta.fixtures)
}

fn shown(rel: &str) -> String {
    if rel.is_empty() {
        "the collection's folder.toml".into()
    } else {
        format!("{rel}/folder.toml")
    }
}

fn project_of(collection: &Path) -> PathBuf {
    rigel_model::project::find_project(collection).unwrap_or_else(|| collection.to_path_buf())
}

fn rel(base: &Path, p: &Path) -> String {
    p.strip_prefix(base)
        .unwrap_or(p)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// `dir` and every folder below it (no hidden folders, no symlinks), parents first.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if out.len() >= MAX_FOLDERS {
            return;
        }
        out.push(d.clone());
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        let mut subs: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .map(|e| e.path())
            .collect();
        subs.sort();
        stack.extend(subs.into_iter().rev());
    }
}

/// The folders from the collection root down to `dir`, excluding `dir`.
fn ancestors(collection: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let mut chain = Vec::new();
    let mut cur = dir.parent();
    while let Some(c) = cur {
        if !c.starts_with(collection) {
            break;
        }
        chain.push(c.to_path_buf());
        if c == collection {
            break;
        }
        cur = c.parent();
    }
    out.extend(chain.into_iter().rev());
}

fn folder_named(dir: &Path, name: &str) -> bool {
    if dir.file_name().is_some_and(|n| n == name) {
        return true;
    }
    std::fs::read_to_string(dir.join(rigel_model::fs::FOLDER_FILE))
        .ok()
        .and_then(|t| toml::from_str::<FolderMeta>(&t).ok())
        .and_then(|m| m.name)
        .is_some_and(|n| n == name)
}

/// A running mock fixture.
struct RunningMock {
    info: FixtureInfo,
    addr: SocketAddr,
    traffic: Arc<rigel_mock::Traffic>,
    rules: Vec<rigel_mock::FaultRule>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

/// Fixtures started for a run (or by the MCP tools). Dropping the set stops them; call
/// [`FixtureSet::stop`] to wait until the ports are free again.
#[derive(Default)]
pub struct FixtureSet {
    planned: Vec<Planned>,
    mocks: Vec<RunningMock>,
    capture: Option<rigel_capture::Capture>,
    services: Vec<FixtureInfo>,
}

impl std::fmt::Debug for FixtureSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FixtureSet")
            .field("fixtures", &self.describe())
            .finish()
    }
}

impl FixtureSet {
    /// Start every planned fixture (inside a tokio runtime); on any failure the ones already
    /// started are stopped and the error names the fixture.
    pub async fn start(collection: &Path, planned: Vec<Planned>) -> Result<Self, String> {
        let project = project_of(collection);
        let mut set = FixtureSet {
            planned: planned.clone(),
            ..Default::default()
        };
        let mut services: Vec<(String, String)> = Vec::new();
        for p in &planned {
            match p.spec.kind.as_str() {
                "mock" => match start_mock(&project, p).await {
                    Ok(m) => set.mocks.push(m),
                    Err(e) => {
                        set.stop().await;
                        return Err(e);
                    }
                },
                "service" => {
                    if let Some(n) = &p.spec.name {
                        services.push((n.clone(), p.folder.clone()));
                    }
                }
                other => {
                    set.stop().await;
                    return Err(format!("unknown fixture kind {other:?}"));
                }
            }
        }
        if !services.is_empty()
            && let Err(e) = set.start_services(&project, &services).await
        {
            set.stop().await;
            return Err(e);
        }
        Ok(set)
    }

    async fn start_services(
        &mut self,
        project: &Path,
        names: &[(String, String)],
    ) -> Result<(), String> {
        use rigel_capture::services::{Service, ServicesConfig};
        let mut cfg = ServicesConfig::load(project)?;
        let wanted: Vec<Service> = names
            .iter()
            .filter_map(|(n, _)| Service::parse(n))
            .collect();
        for s in &wanted {
            cfg.set_enabled(*s, true);
        }
        cfg.restrict(&wanted);
        let opts = cfg.capture_options(project, oidc_key_file(project))?;
        let cap = rigel_capture::Capture::start(opts)
            .await
            .map_err(|e| format!("fixture services ({}): {e}", list(names)))?;
        for (name, folder) in names {
            let address = match name.as_str() {
                "mail" => cap.smtp_addr.map(|a| format!("smtp://{a}")),
                "sms" | "webhooks" => cap.http_addr.map(|a| format!("http://{a}")),
                "oidc" => cap.oidc_addr.map(|a| format!("http://{a}")),
                _ => None,
            }
            .unwrap_or_default();
            self.services.push(FixtureInfo {
                kind: "service".into(),
                what: name.clone(),
                address,
                folder: folder.clone(),
                faults: Vec::new(),
            });
        }
        self.capture = Some(cap);
        Ok(())
    }

    /// True when nothing runs.
    pub fn is_empty(&self) -> bool {
        self.mocks.is_empty() && self.capture.is_none()
    }

    /// The entries this set was started from.
    pub fn planned(&self) -> &[Planned] {
        &self.planned
    }

    /// What runs, in start order (mocks, then services).
    pub fn describe(&self) -> Vec<FixtureInfo> {
        self.mocks
            .iter()
            .map(|m| m.info.clone())
            .chain(self.services.iter().cloned())
            .collect()
    }

    /// Back to a fresh state without restarting: a mock forgets its calls and its fault
    /// counters (`@N` rules apply again from the first request); services drop what they
    /// captured.
    pub fn reset(&self) {
        for m in &self.mocks {
            m.traffic.clear_calls();
            m.traffic.clear_faults();
            for r in &m.rules {
                m.traffic.add_fault(r.clone());
            }
        }
        if let Some(c) = &self.capture {
            c.store.clear(&rigel_capture::Filter::default());
        }
    }

    /// Run values a run starts with (the names `rigel run --mock` / `--capture` set): the
    /// first mock's `rigel_mock_base`, and the capture services' addresses.
    pub fn run_values(&self) -> Vec<(String, String)> {
        let mut v = Vec::new();
        if let Some(m) = self.mocks.first() {
            v.push(("rigel_mock_base".to_owned(), format!("http://{}", m.addr)));
        }
        if let Some(c) = &self.capture {
            if let Some(a) = c.smtp_addr {
                v.push(("rigel_smtp_host".into(), a.ip().to_string()));
                v.push(("rigel_smtp_port".into(), a.port().to_string()));
            }
            if let Some(a) = c.http_addr {
                v.push(("rigel_http_base".into(), format!("http://{a}")));
            }
            if let Some(a) = c.oidc_addr {
                v.push(("rigel_oidc_base".into(), format!("http://{a}")));
            }
        }
        v
    }

    /// Script backend for `pm.mail` / `pm.webhook` / `pm.sms` when a service fixture runs.
    pub fn capture_service(
        &self,
        run_id: Option<String>,
    ) -> Option<Arc<dyn rigel_script::CaptureService>> {
        self.capture
            .as_ref()
            .map(|c| c.handler(run_id) as Arc<dyn rigel_script::CaptureService>)
    }

    /// Stop everything and wait until the mocks' ports are free.
    pub async fn stop(&mut self) {
        for m in &mut self.mocks {
            if let Some(tx) = m.stop.take() {
                let _ = tx.send(());
            }
            if let Some(task) = m.task.take() {
                // Graceful first (idle keep-alive connections close at once); then abort.
                let abort = task.abort_handle();
                if tokio::time::timeout(std::time::Duration::from_secs(5), task)
                    .await
                    .is_err()
                {
                    abort.abort();
                }
            }
        }
        self.mocks.clear();
        self.capture = None;
        self.services.clear();
    }
}

/// A mock dropped without [`FixtureSet::stop`] (a panic, an early return) still stops.
impl Drop for RunningMock {
    fn drop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

fn list(names: &[(String, String)]) -> String {
    names
        .iter()
        .map(|(n, _)| n.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The project's signing-key file for the fake identity provider (as `rigel services`).
fn oidc_key_file(project: &Path) -> Option<PathBuf> {
    let config = rigel_workspace::default_trust_file()?
        .parent()?
        .to_path_buf();
    let scope = rigel_model::project::load_project(project)
        .ok()
        .map(|m| m.id)
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| rigel_model::project::path_scope(project));
    Some(rigel_capture::services::oidc_key_file(&config, &scope))
}

async fn start_mock(project: &Path, p: &Planned) -> Result<RunningMock, String> {
    let src = p.spec.source.as_deref().unwrap_or_default();
    let port = p.spec.port.unwrap_or_default();
    let what = format!("mock {src} (folder {})", p.folder);
    let path = project.join(src);
    // Validated already; checked again on the resolved path (a symlink placed since).
    let (real, root) = std::fs::canonicalize(&path)
        .ok()
        .zip(std::fs::canonicalize(project).ok())
        .ok_or_else(|| format!("{what}: the source does not exist"))?;
    if !real.starts_with(&root) {
        return Err(format!("{what}: the source leads outside the project"));
    }
    let loaded = tokio::task::spawn_blocking(move || rigel_mock::source::load(&real))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{what}: {e}"))?;
    let mock = rigel_mock::Mock::new(&loaded.collection, &loaded.root);
    let rules = p
        .spec
        .faults
        .iter()
        .map(|r| rigel_mock::FaultRule::parse(r))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("{what}: {e}"))?;
    let traffic = mock.traffic();
    for r in &rules {
        traffic.add_fault(r.clone());
    }
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let (err_tx, err_rx) = tokio::sync::oneshot::channel::<String>();
    let task = tokio::spawn(async move {
        let r = rigel_mock::serve_until(
            mock,
            addr,
            |a| {
                let _ = ready_tx.send(a);
            },
            async move {
                let _ = stop_rx.await;
            },
        )
        .await;
        if let Err(e) = r {
            let _ = err_tx.send(e.to_string());
        }
    });
    // `ready` fires once bound; otherwise the serve error says why.
    let Ok(addr) = ready_rx.await else {
        let why = err_rx.await.unwrap_or_default();
        return Err(format!(
            "{what}: cannot listen on 127.0.0.1:{port} ({why}); is another server using it?"
        ));
    };
    Ok(RunningMock {
        info: FixtureInfo {
            kind: "mock".into(),
            what: src.to_owned(),
            address: format!("http://{addr}"),
            folder: p.folder.clone(),
            faults: p.spec.faults.clone(),
        },
        addr,
        traffic,
        rules,
        stop: Some(stop_tx),
        task: Some(task),
    })
}
