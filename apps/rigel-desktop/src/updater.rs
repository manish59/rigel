//! The app's update controller (ADR 0018): schedules checks, downloads and stages
//! updates, and installs them on "Restart to update". Settings > Updates and the
//! status-bar indicator render its state.
//!
//! Checks never block startup: the first runs 30 s after launch, then daily. All network
//! and file work runs on the shared tokio runtime.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{Context, EventEmitter, Task};
use rigel_update::apply::{self, Staged};
use rigel_update::check::{self, CheckConfig, Proxy, Verdict};
use rigel_update::download::{self, Progress, Stage};
use rigel_update::install::{self, InstallKind};
use rigel_update::policy::{self, Effective, Managed, UserSettings};
use rigel_update::{Channel, Product, Release, UpdateError, Version};

/// Delay before the first automatic check.
const FIRST_CHECK: Duration = Duration::from_secs(30);
/// Interval between automatic checks.
const DAILY: u64 = 24 * 60 * 60;

/// What failed, so "Retry" repeats the right step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// The check.
    Check,
    /// The download (resumes).
    Download,
    /// The install.
    Install,
}

/// Where the update flow is.
#[derive(Clone)]
pub enum Phase {
    /// No check yet this session.
    Idle,
    /// Fetching and verifying the manifest.
    Checking,
    /// Nothing newer.
    UpToDate {
        /// Newest version offered.
        latest: Option<String>,
        /// Why an offered version was not taken.
        note: Option<String>,
    },
    /// A verified update can be downloaded.
    Available(Box<Release>),
    /// Downloading and verifying.
    Downloading {
        /// The release.
        release: Box<Release>,
        /// Shared progress (also the cancel flag).
        progress: Arc<Progress>,
    },
    /// Downloaded, verified and staged.
    Ready {
        /// The release.
        release: Box<Release>,
        /// Files ready to swap in.
        staged: Staged,
    },
    /// Something failed.
    Error {
        /// Headline for the user.
        title: String,
        /// One-line message.
        message: String,
        /// Technical details (shown on request).
        details: String,
        /// What "Retry" does.
        retry: Retry,
        /// The release, when the failure came after a check.
        release: Option<Box<Release>>,
    },
}

/// What the app must do for the updater.
#[derive(Debug, Clone)]
pub enum UpdaterEvent {
    /// Persist the user's update settings.
    Persist(UserSettings),
}

/// The update controller entity.
pub struct Updater {
    /// Current step.
    pub phase: Phase,
    /// The user's own settings.
    pub user: UserSettings,
    /// The managed policy.
    pub managed: Managed,
    /// Settings with the policy applied.
    pub eff: Effective,
    /// How this copy was installed.
    pub install: InstallKind,
    /// The running version.
    pub current: Version,
    /// Screenshot runs drive a fake state and never touch the network.
    pub demo: bool,
    job: Option<Task<()>>,
    _schedule: Option<Task<()>>,
}

impl EventEmitter<UpdaterEvent> for Updater {}

/// Unix time now.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The app's proxy choice for update traffic.
fn proxy() -> Proxy {
    let p = crate::panels::app_settings::prefs::current();
    match p.proxy_mode {
        rigel_model::ProxyMode::System => Proxy::System,
        rigel_model::ProxyMode::None => Proxy::None,
        rigel_model::ProxyMode::Custom => Proxy::Custom {
            url: p.proxy_url.trim().to_owned(),
            no_proxy: p.no_proxy.trim().to_owned(),
        },
    }
}

fn details(cfg: Option<&CheckConfig>, install: &InstallKind, e: &UpdateError) -> String {
    let mut d = String::new();
    if let Some(c) = cfg {
        if let Ok(u) = c.manifest_url() {
            d.push_str(&format!("Manifest: {u}\n"));
        }
        d.push_str(&format!(
            "Channel: {}\nThis build: {} ({})\n",
            c.channel, c.current, c.target
        ));
    }
    d.push_str(&format!("Install: {}\nError: {e}", install.label()));
    if e.is_security() {
        d.push_str(
            "\n\nNothing was installed. Rigel installs only files listed in a manifest signed by the Rigel release key, and only when their size and SHA-256 match.",
        );
    }
    d
}

impl Updater {
    /// Create the controller. `ephemeral` (demo, tests) never persists and never checks
    /// on its own; `RIGEL_DEMO_UPDATE` picks a fake state for screenshots.
    pub fn new(user: UserSettings, ephemeral: bool, cx: &mut Context<Self>) -> Self {
        let mut me = Self {
            phase: Phase::Idle,
            eff: policy::effective(&user, &Managed::default()),
            user,
            managed: Managed::default(),
            install: InstallKind::Development,
            current: Version::current(),
            demo: false,
            job: None,
            _schedule: None,
        };
        if ephemeral {
            if let Ok(state) = std::env::var("RIGEL_DEMO_UPDATE") {
                crate::panels::app_settings::update_demo::apply(&mut me, &state);
            }
            return me;
        }
        // Policy files and the install type are read off the UI thread.
        me._schedule = Some(cx.spawn(async move |this, cx| {
            let (managed, kind) = cx
                .background_executor()
                .spawn(async {
                    let kind = install::detect_current(Product::Desktop);
                    apply::cleanup(&kind);
                    (policy::load_system(), kind)
                })
                .await;
            if this
                .update(cx, |this, cx| {
                    this.managed = managed;
                    this.install = kind;
                    this.recompute(cx);
                })
                .is_err()
            {
                return;
            }
            cx.background_executor().timer(FIRST_CHECK).await;
            loop {
                let go = this
                    .update(cx, |this, _| {
                        this.eff.enabled
                            && this.eff.check_automatically
                            && matches!(
                                this.phase,
                                Phase::Idle
                                    | Phase::UpToDate { .. }
                                    | Phase::Error {
                                        retry: Retry::Check,
                                        ..
                                    }
                            )
                            && this
                                .user
                                .last_checked
                                .is_none_or(|t| now().saturating_sub(t) >= DAILY)
                    })
                    .unwrap_or(false);
                if go {
                    let _ = this.update(cx, |this, cx| this.check_now(cx));
                }
                cx.background_executor()
                    .timer(Duration::from_secs(60 * 60))
                    .await;
            }
        }));
        me
    }

    /// A task-less copy of the state, for rendering while the context is borrowed.
    pub fn clone_view(&self) -> Updater {
        Updater {
            phase: self.phase.clone(),
            user: self.user.clone(),
            managed: self.managed.clone(),
            eff: self.eff.clone(),
            install: self.install.clone(),
            current: self.current.clone(),
            demo: self.demo,
            job: None,
            _schedule: None,
        }
    }

    /// Re-apply the policy after a settings change.
    fn recompute(&mut self, cx: &mut Context<Self>) {
        self.eff = policy::effective(&self.user, &self.managed);
        cx.notify();
    }

    fn persist(&mut self, cx: &mut Context<Self>) {
        if !self.demo {
            cx.emit(UpdaterEvent::Persist(self.user.clone()));
        }
        self.recompute(cx);
    }

    /// Follow `channel` (ignored when the policy sets it). Re-checks right away.
    pub fn set_channel(&mut self, channel: Channel, cx: &mut Context<Self>) {
        if self.eff.locked.channel || self.user.channel == channel {
            return;
        }
        self.user.channel = channel;
        self.persist(cx);
        if !self.demo && !matches!(self.phase, Phase::Downloading { .. }) {
            self.phase = Phase::Idle;
            self.check_now(cx);
        }
    }

    /// Turn automatic checks on or off (ignored when managed).
    pub fn set_check_automatically(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.eff.locked.enabled {
            return;
        }
        self.user.check_automatically = on;
        self.persist(cx);
    }

    /// Turn automatic downloads on or off (ignored when managed).
    pub fn set_auto_download(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.eff.locked.auto_download {
            return;
        }
        self.user.auto_download = on;
        self.persist(cx);
    }

    /// A ready update the status bar should point at.
    pub fn indicator(&self) -> Option<(&'static str, String)> {
        match &self.phase {
            Phase::Ready { release, .. } => {
                Some(("ready", format!("Restart to update to {}", release.version)))
            }
            Phase::Available(r) => Some(("available", format!("Update available: {}", r.version))),
            Phase::Downloading { progress, .. } => Some((
                "downloading",
                match progress.stage() {
                    Stage::Downloading => {
                        format!("Downloading update {:.0}%", progress.fraction() * 100.0)
                    }
                    Stage::Verifying => "Verifying update…".into(),
                    Stage::Preparing => "Preparing update…".into(),
                },
            )),
            _ => None,
        }
    }

    fn config(&self) -> CheckConfig {
        CheckConfig::new(Product::Desktop, &self.eff, &self.install, proxy())
    }

    /// Check now (the button, the schedule, a channel switch).
    pub fn check_now(&mut self, cx: &mut Context<Self>) {
        if !self.eff.enabled || self.demo {
            if self.demo {
                self.phase = Phase::Checking;
                cx.notify();
            }
            return;
        }
        if matches!(self.phase, Phase::Checking | Phase::Downloading { .. }) {
            return;
        }
        self.phase = Phase::Checking;
        cx.notify();
        let cfg = self.config();
        let handle = crate::exec::runtime().spawn({
            let cfg = cfg.clone();
            async move { check::check(&cfg).await }
        });
        self.job = Some(cx.spawn(async move |this, cx| {
            let res = handle
                .await
                .unwrap_or_else(|e| Err(UpdateError::Io(e.to_string())));
            let _ = this.update(cx, |this, cx| this.checked(res, &cfg, cx));
        }));
    }

    fn checked(
        &mut self,
        res: Result<Verdict, UpdateError>,
        cfg: &CheckConfig,
        cx: &mut Context<Self>,
    ) {
        match res {
            Ok(v) => {
                self.user.last_checked = Some(now());
                self.persist(cx);
                match v {
                    Verdict::UpToDate { latest, note } => {
                        self.phase = Phase::UpToDate {
                            latest: Some(latest.to_string()),
                            note,
                        };
                    }
                    Verdict::Available(r) => {
                        self.phase = Phase::Available(Box::new(r));
                        if self.eff.auto_download && self.install.can_self_update() {
                            self.download(cx);
                        }
                    }
                }
            }
            Err(e) => {
                self.phase = Phase::Error {
                    title: "Couldn't check for updates".into(),
                    message: e.to_string(),
                    details: details(Some(cfg), &self.install, &e),
                    retry: Retry::Check,
                    release: None,
                };
                self.record_error(cx);
            }
        }
        cx.notify();
    }

    /// Download, verify and stage the available update.
    pub fn download(&mut self, cx: &mut Context<Self>) {
        let release = match &self.phase {
            Phase::Available(r) => r.clone(),
            Phase::Error {
                release: Some(r),
                retry: Retry::Download | Retry::Install,
                ..
            } => r.clone(),
            _ => return,
        };
        let progress = Arc::new(Progress::default());
        progress.total.store(release.asset.size, Ordering::Relaxed);
        self.phase = Phase::Downloading {
            release: release.clone(),
            progress: progress.clone(),
        };
        cx.notify();
        if self.demo {
            return;
        }
        let dir: PathBuf = crate::paths::cache_dir().join("updates");
        let dest = dir.join(download::file_name(&release));
        let kind = self.install.clone();
        let ua = rigel_update::platform::user_agent(Product::Desktop, &self.current.to_string());
        let px = proxy();
        let rel = release.clone();
        let p2 = progress.clone();
        let handle = crate::exec::runtime().spawn(async move {
            let http = check::client(&px, &ua, None)?;
            let file = download::download(&http, &rel.asset, &dest, &p2).await?;
            let asset = rel.asset.kind;
            p2.set_stage(Stage::Preparing);
            tokio::task::spawn_blocking(move || {
                apply::stage(&kind, Product::Desktop, &file, asset, &dir)
            })
            .await
            .map_err(|e| UpdateError::Io(e.to_string()))?
        });
        // Repaint the progress bar while the download runs.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let more = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        matches!(this.phase, Phase::Downloading { .. })
                    })
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
        })
        .detach();
        self.job = Some(cx.spawn(async move |this, cx| {
            let res = handle
                .await
                .unwrap_or_else(|e| Err(UpdateError::Io(e.to_string())));
            let _ = this.update(cx, |this, cx| this.downloaded(res, release, cx));
        }));
    }

    fn downloaded(
        &mut self,
        res: Result<Staged, UpdateError>,
        release: Box<Release>,
        cx: &mut Context<Self>,
    ) {
        self.phase = match res {
            Ok(staged) => Phase::Ready { release, staged },
            Err(UpdateError::Cancelled) => Phase::Available(release),
            Err(e) => Phase::Error {
                title: if e.is_security() {
                    "The download failed verification".into()
                } else {
                    "Couldn't download the update".into()
                },
                message: e.to_string(),
                details: details(None, &self.install, &e),
                retry: Retry::Download,
                release: Some(release),
            },
        };
        self.record_error(cx);
        cx.notify();
    }

    /// Stop the download (the partial file is kept and resumed later).
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Phase::Downloading { release, progress } = &self.phase {
            progress.cancel.store(true, Ordering::Relaxed);
            if self.demo {
                self.phase = Phase::Available(release.clone());
            }
            cx.notify();
        }
    }

    /// Swap the staged files in, start the new version and quit.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        let Phase::Ready { release, staged } = &self.phase else {
            return;
        };
        if self.demo {
            return;
        }
        let (release, staged) = (release.clone(), staged.clone());
        let opening = matches!(staged, Staged::OpenInstaller { .. });
        match apply::install(&staged).and_then(|r| apply::relaunch(&r)) {
            Ok(()) if opening => {}
            Ok(()) => cx.quit(),
            Err(e) => {
                self.phase = Phase::Error {
                    title: "Couldn't install the update".into(),
                    message: e.to_string(),
                    details: details(None, &self.install, &e),
                    retry: Retry::Install,
                    release: Some(release),
                };
                self.record_error(cx);
                cx.notify();
            }
        }
    }

    /// A failed step lands in the app-wide error log (Console → Errors), details included.
    fn record_error(&self, cx: &mut gpui::App) {
        if let Phase::Error {
            title,
            message,
            details,
            ..
        } = &self.phase
        {
            crate::widgets::errors::record(
                cx,
                crate::widgets::errors::Source::Update,
                &format!("{title}: {message}\n{details}"),
                "update",
            );
        }
    }

    /// Repeat the step that failed.
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        match &self.phase {
            Phase::Error {
                retry: Retry::Check,
                ..
            } => {
                self.phase = Phase::Idle;
                self.check_now(cx);
            }
            Phase::Error { .. } => self.download(cx),
            _ => {}
        }
    }

    /// The package-manager command for this install, if it is one.
    pub fn pm_command(&self) -> Option<String> {
        let InstallKind::Managed(m) = &self.install else {
            return None;
        };
        let latest = match &self.phase {
            Phase::Available(r) => Some(&r.version),
            _ => None,
        };
        Some(install::upgrade_command(
            *m,
            Product::Desktop,
            latest,
            rigel_update::platform::arch(),
        ))
    }
}

/// "just now", "5 minutes ago", "3 hours ago", "2 days ago".
pub fn ago(then: u64) -> String {
    let d = now().saturating_sub(then);
    match d {
        0..60 => "just now".into(),
        60..3600 => plural(d / 60, "minute"),
        3600..86_400 => plural(d / 3600, "hour"),
        _ => plural(d / 86_400, "day"),
    }
}

fn plural(n: u64, unit: &str) -> String {
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// `2026-12-01T09:30:00Z` as `Dec 1, 2026`; anything else unchanged.
pub fn date(rfc3339: &str) -> String {
    const M: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let parts: Vec<&str> = rfc3339.get(..10).unwrap_or("").split('-').collect();
    match parts.as_slice() {
        [y, m, d] => match (m.parse::<usize>(), d.parse::<u32>()) {
            (Ok(m @ 1..=12), Ok(d)) => format!("{} {d}, {y}", M[m - 1]),
            _ => rfc3339.to_owned(),
        },
        _ => rfc3339.to_owned(),
    }
}

/// Bytes as `38.4 MB`.
pub fn size(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{:.0} KB", bytes as f64 / 1e3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(date("2026-12-01T09:30:00Z"), "Dec 1, 2026");
        assert_eq!(date("soon"), "soon");
        assert_eq!(size(38_400_000), "38.4 MB");
        assert_eq!(size(2_000), "2 KB");
        assert_eq!(ago(now()), "just now");
        assert_eq!(ago(now() - 120), "2 minutes ago");
        assert_eq!(ago(now() - 3600), "1 hour ago");
    }
}
