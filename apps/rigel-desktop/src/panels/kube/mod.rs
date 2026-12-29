//! The Kubernetes window (ADR 0050): profiles, context and namespace, pods and their logs,
//! commands and forwarded ports, deployments, services and events. A thin layer over
//! `rigel-k8s`, which enforces the permissions. Profile and kubeconfig access blocks, so it
//! runs on the runtime's blocking threads; everything from the cluster runs on the runtime.

mod actions;
pub mod model;
mod view;

use std::future::Future;
use std::sync::Arc;

use gpui::{AppContext as _, Context, Entity, Subscription, Task, UniformListScrollHandle, Window};
use gpui_component::input::{InputEvent, InputState};
use rigel_k8s::{
    ConnectOptions, ContextInfo, DeploymentRow, Error, EventRow, Listing, LocalProgram, PodDetail,
    PodRow, Prepared, ProfileInfo, ProfileStore, Scope, ServiceRow, Session,
};
use tokio::task::JoinHandle;

use crate::exec::runtime;
use model::{Lines, window_text};

/// Height of one line of log or command output, unscaled.
const LINE_H: f32 = 18.;
/// Most port forwards running at once.
const MAX_FORWARDS: usize = 16;

/// Which list is shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    /// Pods of the namespace.
    #[default]
    Pods,
    /// Deployments of the namespace.
    Deployments,
    /// Services of the namespace.
    Services,
    /// Events of the namespace.
    Events,
    /// Running port forwards.
    Forwards,
}

impl Tab {
    const ALL: [Tab; 5] = [
        Tab::Pods,
        Tab::Deployments,
        Tab::Services,
        Tab::Events,
        Tab::Forwards,
    ];
}

/// What is shown about one pod, or about the pods of a selector.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PodTab {
    /// State, containers and events.
    #[default]
    Details,
    /// Logs.
    Logs,
    /// Run a command.
    Exec,
}

/// One listed kind.
pub struct Table<T> {
    /// Rows.
    pub rows: Vec<T>,
    /// The cluster has more than the library returns.
    pub truncated: bool,
    /// A list request is running.
    pub loading: bool,
    /// Loaded at least once for this namespace.
    pub loaded: bool,
    /// Why the last load failed.
    pub error: Option<String>,
    seq: u64,
}

impl<T> Default for Table<T> {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            truncated: false,
            loading: false,
            loaded: false,
            error: None,
            seq: 0,
        }
    }
}

impl<T> Table<T> {
    fn start(&mut self) -> u64 {
        self.loading = true;
        self.seq += 1;
        self.seq
    }

    fn finish(&mut self, seq: u64, result: rigel_k8s::Result<Listing<T>>) {
        if seq != self.seq {
            return;
        }
        self.loading = false;
        self.loaded = true;
        match result {
            Ok(list) => {
                self.rows = list.items;
                self.truncated = list.truncated;
                self.error = None;
            }
            Err(e) => {
                self.rows.clear();
                self.truncated = false;
                self.error = Some(window_text(&e));
            }
        }
    }

    /// Forget the rows, so they are loaded again; an answer on the way is dropped.
    fn forget(&mut self) {
        let seq = self.seq + 1;
        *self = Self {
            seq,
            ..Self::default()
        };
    }
}

/// The open pod, or selector.
pub struct PodPane {
    /// Pod name; `None` for the logs of a selector.
    pub name: Option<String>,
    /// Label selector when several pods are followed.
    pub selector: Option<String>,
    /// Which part is shown.
    pub tab: PodTab,
    /// Description, once loaded.
    pub detail: Option<PodDetail>,
    /// Why the description failed.
    pub error: Option<String>,
    /// Chosen container; `None` for the pod's default.
    pub container: Option<String>,
}

/// The log viewer.
#[derive(Default)]
pub struct LogPane {
    /// Lines kept.
    pub lines: Lines,
    /// A stream is open.
    pub running: bool,
    /// Keep reading new lines.
    pub follow: bool,
    /// The previous run of a restarted container.
    pub previous: bool,
    /// Match the filter without regard to case.
    pub ignore_case: bool,
    /// Why the last start failed.
    pub error: Option<String>,
    /// Line shown in full under the list, by its number ([`Lines::number`]).
    pub selected: Option<usize>,
    task: Option<Task<()>>,
}

/// The command runner.
#[derive(Default)]
pub struct ExecPane {
    /// Output lines.
    pub lines: Lines,
    /// A command is running.
    pub running: bool,
    /// The exit code, or why it could not run.
    pub result: Option<Result<i32, String>>,
    task: Option<Task<()>>,
}

/// One running port forward. Dropping it closes the port.
pub struct Forward {
    id: u64,
    /// Profile it belongs to.
    pub profile: String,
    /// `context / namespace / pod`.
    pub target: String,
    /// Where it listens.
    pub local: std::net::SocketAddr,
    /// Port in the pod.
    pub remote: u16,
    /// Connections accepted so far.
    pub connections: usize,
    /// Last failed connection.
    pub error: Option<String>,
    _task: Task<()>,
}

/// A change waiting for confirmation. It keeps the session it was asked for, so switching
/// namespace meanwhile cannot move it to another target.
#[derive(Clone)]
pub enum Change {
    /// Delete a pod.
    DeletePod(String),
    /// Rolling restart.
    Restart(String),
    /// Set replicas.
    Scale(String),
}

/// What is being chosen from a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picker {
    /// A profile.
    Profile,
    /// A context of the profile.
    Context,
    /// A namespace of the cluster.
    Namespace,
}

/// The dialog over the window.
pub enum Dialog {
    /// A list to choose from.
    Pick(Picker),
    /// The add-profile form.
    Add,
    /// What adding the kubeconfig involves: warnings and the programs it runs.
    Review {
        /// The read kubeconfig.
        prepared: Arc<Prepared>,
        /// The file it was read from.
        path: std::path::PathBuf,
        /// Profile name.
        name: String,
    },
    /// A saved profile runs programs that are not approved.
    Approve {
        /// Profile name.
        name: String,
        /// Every program of the kubeconfig.
        programs: Vec<LocalProgram>,
        /// Fingerprints of those already approved.
        approved: Vec<String>,
        /// Warnings about the whole kubeconfig.
        warnings: Vec<String>,
    },
    /// Remove this profile.
    Remove(String),
    /// Confirm a change in the cluster.
    Confirm {
        /// The session it applies to.
        session: Session,
        /// The change.
        change: Change,
    },
}

/// The add-profile form.
#[derive(Debug, Clone, Copy, Default)]
pub struct AddForm {
    /// Keep the path instead of a copy.
    pub link: bool,
    /// Allow exec, shell and port-forward.
    pub allow_exec: bool,
    /// Allow restart, scale and delete.
    pub allow_write: bool,
}

/// The inputs of the window.
struct Inputs {
    filter: Entity<InputState>,
    selector: Entity<InputState>,
    pick: Entity<InputState>,
    name: Entity<InputState>,
    path: Entity<InputState>,
    since: Entity<InputState>,
    tail: Entity<InputState>,
    grep: Entity<InputState>,
    command: Entity<InputState>,
    local_port: Entity<InputState>,
    remote_port: Entity<InputState>,
    replicas: Entity<InputState>,
}

/// The Kubernetes window.
pub struct KubeView {
    store: Option<Arc<ProfileStore>>,
    /// Saved profiles.
    pub profiles: Vec<ProfileInfo>,
    /// The chosen profile.
    pub profile: Option<String>,
    /// Contexts of its kubeconfig.
    pub contexts: Vec<ContextInfo>,
    /// The context in use or being connected to.
    pub context: Option<String>,
    /// Namespaces of the cluster, when it lists them.
    pub namespaces: Vec<String>,
    namespaces_note: Option<String>,
    /// The connection.
    pub session: Option<Session>,
    /// A connection is being made.
    pub connecting: bool,
    /// Why it failed.
    pub error: Option<String>,
    /// Warnings about the connection.
    pub warnings: Vec<String>,
    /// Outcome of the last action.
    pub notice: Option<Result<String, String>>,
    /// The list shown.
    pub tab: Tab,
    /// Pods.
    pub pods: Table<PodRow>,
    /// Deployments.
    pub deployments: Table<DeploymentRow>,
    /// Services.
    pub services: Table<ServiceRow>,
    /// Events.
    pub events: Table<EventRow>,
    /// The open pod or selector.
    pub pod: Option<PodPane>,
    /// Its logs.
    pub logs: LogPane,
    /// Its commands.
    pub exec: ExecPane,
    /// Running port forwards.
    pub forwards: Vec<Forward>,
    /// The open dialog.
    pub dialog: Option<Dialog>,
    /// The add-profile form.
    pub add: AddForm,
    /// What is wrong with the open dialog.
    pub dialog_error: Option<String>,
    /// Counts connections: answers for an older one are dropped.
    epoch: u64,
    /// Context and namespace of the last connection, used again when reconnecting.
    target: Option<(String, String)>,
    /// Counts add-profile forms: what was read for a closed one is never saved.
    add_form: u64,
    /// The label selector the lists were loaded with.
    pub listed_selector: String,
    next_forward: u64,
    inputs: Inputs,
    pod_scroll: UniformListScrollHandle,
    list_scroll: UniformListScrollHandle,
    line_scroll: UniformListScrollHandle,
    pick_scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

/// What loading a profile gives.
struct Loaded {
    contexts: Vec<ContextInfo>,
    context: Option<String>,
    warnings: Vec<String>,
    programs: Vec<LocalProgram>,
    approved: Vec<String>,
    all_warnings: Vec<String>,
    session: rigel_k8s::Result<Session>,
}

/// Read profile `name` and connect, to `target` (context, namespace) when given.
async fn load_profile(
    store: Arc<ProfileStore>,
    name: String,
    target: Option<(String, String)>,
) -> rigel_k8s::Result<Loaded> {
    let source = tokio::task::spawn_blocking(move || store.source(&name))
        .await
        .map_err(|_| Error::Profile("reading the profile failed".into()))??;
    let (context, namespace) = match target {
        Some((c, n)) => (Some(c), Some(n)),
        None => (source.default_context(), None),
    };
    let raw = context.clone().unwrap_or_default();
    let contexts = source.contexts();
    // A program counts as approved only when the library says so for some context.
    let mut approved = Vec::new();
    for c in &contexts {
        let waiting = source.untrusted_programs(&c.raw_name);
        for p in source.programs_for(&c.raw_name) {
            if !waiting.iter().any(|w| w.fingerprint == p.fingerprint) {
                approved.push(p.fingerprint);
            }
        }
    }
    let options = ConnectOptions {
        context: namespace.as_ref().and(context.clone()),
        namespace,
        // A window has no terminal for a credential program to ask on.
        interactive_auth: false,
    };
    Ok(Loaded {
        contexts,
        warnings: source.context_warnings(&raw),
        programs: source.programs(),
        approved,
        all_warnings: source.warnings(),
        session: Session::connect(&source, options).await,
        context,
    })
}

impl KubeView {
    /// An empty window. Nothing is read until it is opened.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut input = |hint: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(hint))
        };
        let inputs = Inputs {
            filter: input("Filter by name, status or node", cx),
            selector: input("Label selector, such as app=web", cx),
            pick: input("Type to filter", cx),
            name: input("dev", cx),
            path: input("Path of the kubeconfig file", cx),
            since: input("such as 5m", cx),
            tail: input("lines", cx),
            grep: input("Regular expression", cx),
            command: input("ls -l /tmp", cx),
            local_port: input("any", cx),
            remote_port: input("8080", cx),
            replicas: input("replicas", cx),
        };
        inputs
            .tail
            .update(cx, |t, cx| t.set_value("500", window, cx));
        let mut subs = Vec::new();
        for (state, on_enter) in [
            (&inputs.filter, None),
            (
                &inputs.pick,
                Some(Self::pick_typed as fn(&mut Self, &mut Context<Self>)),
            ),
            (
                &inputs.selector,
                Some(Self::refresh as fn(&mut Self, &mut Context<Self>)),
            ),
            (
                &inputs.command,
                Some(Self::run_command as fn(&mut Self, &mut Context<Self>)),
            ),
            (
                &inputs.grep,
                Some(Self::start_logs as fn(&mut Self, &mut Context<Self>)),
            ),
        ] {
            subs.push(
                cx.subscribe(state, move |this, _, ev: &InputEvent, cx| match ev {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => {
                        if let Some(f) = on_enter {
                            f(this, cx)
                        }
                    }
                    _ => {}
                }),
            );
        }
        Self {
            store: None,
            profiles: Vec::new(),
            profile: None,
            contexts: Vec::new(),
            context: None,
            namespaces: Vec::new(),
            namespaces_note: None,
            session: None,
            connecting: false,
            error: None,
            warnings: Vec::new(),
            notice: None,
            tab: Tab::Pods,
            pods: Table::default(),
            deployments: Table::default(),
            services: Table::default(),
            events: Table::default(),
            pod: None,
            logs: LogPane {
                follow: true,
                ignore_case: true,
                ..LogPane::default()
            },
            exec: ExecPane::default(),
            forwards: Vec::new(),
            dialog: None,
            add: AddForm::default(),
            dialog_error: None,
            epoch: 0,
            target: None,
            add_form: 0,
            listed_selector: String::new(),
            next_forward: 0,
            inputs,
            pod_scroll: UniformListScrollHandle::new(),
            list_scroll: UniformListScrollHandle::new(),
            line_scroll: UniformListScrollHandle::new(),
            pick_scroll: UniformListScrollHandle::new(),
            _subs: subs,
        }
    }

    /// Use these profiles instead of the user's (tests).
    #[cfg(test)]
    pub fn set_store(&mut self, store: Arc<ProfileStore>) {
        self.store = Some(store);
    }

    /// Run `job` on the runtime and hand its result back to the view.
    fn spawn<T: Send + 'static>(
        cx: &mut Context<Self>,
        job: JoinHandle<T>,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |v, cx| {
                match result {
                    Ok(value) => then(v, value, cx),
                    Err(_) => v.notice = Some(Err("The task stopped unexpectedly.".into())),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Run a blocking profile operation off the UI thread.
    fn with_store<T: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        job: impl FnOnce(&ProfileStore) -> rigel_k8s::Result<T> + Send + 'static,
        then: impl FnOnce(&mut Self, rigel_k8s::Result<T>, &mut Context<Self>) + 'static,
    ) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let job = runtime().spawn_blocking(move || job(&store));
        Self::spawn(cx, job, then);
    }

    /// Run a cluster request; the answer is dropped when the connection changed meanwhile.
    fn request<T: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        job: impl Future<Output = T> + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let epoch = self.epoch;
        Self::spawn(cx, runtime().spawn(job), move |v, value, cx| {
            if v.epoch == epoch {
                then(v, value, cx);
            }
        });
    }

    // ---- profiles --------------------------------------------------------------

    /// The window was opened: read the profiles (again).
    pub fn opened(&mut self, cx: &mut Context<Self>) {
        if self.store.is_some() {
            self.reload_profiles(cx);
            return;
        }
        // Opening the vault can ask the OS keychain.
        let job = runtime().spawn_blocking(|| {
            rigel_k8s::default_config_dir()
                .map(|dir| Arc::new(ProfileStore::new(dir, rigel_secrets::default_store())))
        });
        Self::spawn(cx, job, |v, store, cx| match store {
            Ok(store) => {
                v.store = Some(store);
                v.reload_profiles(cx);
            }
            Err(e) => v.error = Some(window_text(&e)),
        });
    }

    fn reload_profiles(&mut self, cx: &mut Context<Self>) {
        self.with_store(cx, ProfileStore::list, |v, list, cx| match list {
            Ok(list) => {
                v.profiles = list;
                v.follow_profiles(cx);
            }
            Err(e) => v.error = Some(window_text(&e)),
        });
    }

    /// Keep the connection in line with the saved profiles (they can change in the CLI).
    fn follow_profiles(&mut self, cx: &mut Context<Self>) {
        let profiles = &self.profiles;
        self.forwards
            .retain(|f| profiles.iter().any(|p| p.name == f.profile && p.allow_exec));
        let current = self
            .profile
            .as_ref()
            .and_then(|n| self.profiles.iter().find(|p| &p.name == n));
        match current {
            Some(p) => {
                let allowed = (p.allow_exec, p.allow_write);
                let stale = self
                    .session
                    .as_ref()
                    .is_some_and(|s| (s.permissions().exec, s.permissions().write) != allowed);
                if stale {
                    self.permissions_changed(cx);
                }
            }
            None => {
                if self.profile.take().is_some() {
                    self.target = None;
                    self.notice = None;
                    self.disconnect();
                    self.contexts.clear();
                    self.context = None;
                }
                if let [only] = self.profiles.as_slice() {
                    let name = only.name.clone();
                    self.choose_profile(name, cx);
                }
            }
        }
    }

    /// Drop the connection and everything shown from it. Port forwards and the outcome of
    /// the last action stay.
    fn disconnect(&mut self) {
        self.epoch += 1;
        self.session = None;
        self.connecting = false;
        self.error = None;
        self.warnings.clear();
        self.exec = ExecPane::default();
        self.pod = None;
        self.logs.task = None;
        self.logs.running = false;
        self.logs.lines.clear();
        self.logs.error = None;
        self.logs.selected = None;
        if matches!(self.dialog, Some(Dialog::Confirm { .. })) {
            self.dialog = None;
        }
        self.pods.forget();
        self.deployments.forget();
        self.services.forget();
        self.events.forget();
        self.namespaces.clear();
        self.namespaces_note = None;
    }

    /// Say so when a followed log is about to be stopped by a permission change.
    fn note_stopped_log(&mut self) {
        if self.logs.running && self.logs.follow && !self.logs.previous {
            self.notice = Some(Ok(
                "Permissions changed: the followed log was stopped. Open the pod again to follow it."
                    .into(),
            ));
        }
    }

    /// Switch to profile `name` and connect.
    pub fn choose_profile(&mut self, name: String, cx: &mut Context<Self>) {
        self.dialog = None;
        self.notice = None;
        self.target = None;
        self.disconnect();
        self.contexts.clear();
        self.context = None;
        self.profile = Some(name);
        self.connect(cx);
    }

    /// Connect the chosen profile: to where the window was, else to the remembered context
    /// and namespace.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        let (Some(name), Some(store)) = (self.profile.clone(), self.store.clone()) else {
            return;
        };
        self.disconnect();
        self.connecting = true;
        self.request(
            cx,
            load_profile(store, name.clone(), self.target.clone()),
            move |v, loaded, cx| {
                v.connecting = false;
                let loaded = match loaded {
                    Ok(l) => l,
                    Err(e) => {
                        v.error = Some(window_text(&e));
                        return;
                    }
                };
                v.contexts = loaded.contexts;
                v.context = loaded.context;
                v.warnings = loaded.warnings;
                match loaded.session {
                    Ok(session) => {
                        let at = (session.context().to_owned(), session.namespace().to_owned());
                        v.context = Some(at.0.clone());
                        v.target = Some(at);
                        v.session = Some(session);
                        v.load_namespaces(cx);
                        v.refresh(cx);
                    }
                    Err(e @ Error::ProgramNotTrusted(_)) => {
                        v.error = Some(window_text(&e));
                        v.dialog_error = None;
                        v.dialog = Some(Dialog::Approve {
                            name,
                            programs: loaded.programs,
                            approved: loaded.approved,
                            warnings: loaded.all_warnings,
                        });
                    }
                    Err(Error::NotFound(_) | Error::Kubeconfig(_)) if v.context.is_none() => {
                        v.error =
                            Some("This kubeconfig has no current context: choose one.".into());
                    }
                    Err(e) => v.error = Some(window_text(&e)),
                }
            },
        );
        cx.notify();
    }

    /// Remember a context and/or namespace and connect again.
    fn select(
        &mut self,
        context: Option<String>,
        namespace: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self.profile.clone() else {
            return;
        };
        self.dialog = None;
        self.notice = None;
        self.target = None;
        let profile = name.clone();
        self.disconnect();
        self.connecting = true;
        self.with_store(
            cx,
            move |s| s.select(&name, context.as_deref(), namespace.as_deref()),
            move |v, r, cx| {
                if v.profile.as_ref() != Some(&profile) {
                    return;
                }
                // Reconnect either way, so the window shows what is selected now.
                v.connect(cx);
                if let Err(e) = r {
                    v.notice = Some(Err(window_text(&e)));
                }
            },
        );
        cx.notify();
    }

    /// Switch the context.
    pub fn choose_context(&mut self, context: String, cx: &mut Context<Self>) {
        self.select(Some(context), None, cx);
    }

    /// Switch the namespace.
    pub fn choose_namespace(&mut self, namespace: String, cx: &mut Context<Self>) {
        // Keep the context too: a remembered namespace belongs to it.
        self.select(self.context.clone(), Some(namespace), cx);
    }

    /// Turn exec or changes on or off for the chosen profile.
    pub fn set_permissions(
        &mut self,
        exec: Option<bool>,
        write: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self.profile.clone() else {
            return;
        };
        // Stop what is no longer allowed now, not when the settings are saved.
        if exec == Some(false) {
            self.forwards.retain(|f| f.profile != name);
        }
        self.note_stopped_log();
        self.disconnect();
        self.connecting = true;
        self.with_store(
            cx,
            move |s| {
                s.set_permissions(&name, exec, write)?;
                s.list()
            },
            |v, list, cx| match list {
                Ok(list) => {
                    v.profiles = list;
                    v.permissions_changed(cx);
                }
                Err(e) => {
                    v.notice = Some(Err(window_text(&e)));
                    v.permissions_changed(cx);
                }
            },
        );
        cx.notify();
    }

    fn permissions_changed(&mut self, cx: &mut Context<Self>) {
        let allows_exec = self
            .profiles
            .iter()
            .any(|p| Some(&p.name) == self.profile.as_ref() && p.allow_exec);
        if !allows_exec && let Some(name) = &self.profile {
            self.forwards.retain(|f| &f.profile != name);
        }
        self.note_stopped_log();
        self.connect(cx);
    }

    /// Approve the shown programs for profile `name`, then connect.
    pub fn approve(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Approve { name, programs, .. }) = self.dialog.take() else {
            return;
        };
        self.with_store(
            cx,
            move |s| s.approve(&name, &programs),
            |v, r, cx| match r {
                Ok(()) => v.connect(cx),
                Err(e) => v.error = Some(window_text(&e)),
            },
        );
    }

    /// Show the add-profile form.
    pub fn show_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_form += 1;
        self.add = AddForm::default();
        self.dialog_error = None;
        for i in [&self.inputs.name, &self.inputs.path] {
            i.update(cx, |t, cx| t.set_value("", window, cx));
        }
        self.dialog = Some(Dialog::Add);
        cx.notify();
    }

    /// Fill the add-profile form (tests).
    #[cfg(test)]
    pub fn fill_add(
        &mut self,
        name: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (i, value) in [(&self.inputs.name, name), (&self.inputs.path, path)] {
            let value = value.to_owned();
            i.update(cx, |t, cx| t.set_value(value, window, cx));
        }
    }

    /// Ask for the kubeconfig file with the system's file chooser.
    pub fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |v, window, cx| {
                let text = path.display().to_string();
                v.inputs
                    .path
                    .update(cx, |t, cx| t.set_value(text, window, cx));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Read the kubeconfig of the form; add it, or first show what it involves.
    pub fn continue_add(&mut self, cx: &mut Context<Self>) {
        let name = self.inputs.name.read(cx).value().trim().to_owned();
        let path = self.inputs.path.read(cx).value().trim().to_owned();
        let problem = if name.is_empty() || path.is_empty() {
            Some("Enter a profile name and choose a kubeconfig file.".to_owned())
        } else if self.profiles.iter().any(|p| p.name == name) {
            Some(format!(
                "A profile named {name:?} already exists. Remove it first, or use another name."
            ))
        } else {
            None
        };
        if let Some(p) = problem {
            self.dialog_error = Some(p);
            cx.notify();
            return;
        }
        self.dialog_error = None;
        let form = self.add_form;
        let job = runtime().spawn_blocking(move || {
            // The path shown for review is the one that is read and, for a link, kept.
            let path = std::path::PathBuf::from(path);
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            Prepared::read(&path).map(|prepared| (prepared, path))
        });
        Self::spawn(cx, job, move |v, read, cx| {
            // Cancelled meanwhile, or another form.
            if v.add_form != form || !matches!(v.dialog, Some(Dialog::Add)) {
                return;
            }
            match read {
                Ok((prepared, path)) => {
                    let quiet = prepared.programs.is_empty() && prepared.warnings.is_empty();
                    v.dialog = Some(Dialog::Review {
                        prepared: Arc::new(prepared),
                        path,
                        name,
                    });
                    if quiet {
                        v.confirm_add(cx);
                    }
                }
                Err(e) => v.dialog_error = Some(window_text(&e)),
            }
        });
    }

    /// Save the reviewed kubeconfig: the user has seen its programs and allowed them.
    pub fn confirm_add(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Review { prepared, name, .. }) = self.dialog.take() else {
            return;
        };
        let options = rigel_k8s::AddOptions {
            link: self.add.link,
            allow_exec: self.add.allow_exec,
            allow_write: self.add.allow_write,
            replace: false,
            approve_programs: true,
        };
        let added = name.clone();
        let form = self.add_form;
        self.with_store(
            cx,
            move |s| {
                s.add(&name, &prepared, options)?;
                s.list()
            },
            move |v, r, cx| match r {
                Ok(list) => {
                    v.profiles = list;
                    v.choose_profile(added, cx);
                }
                Err(e) if v.add_form == form => {
                    v.dialog_error = Some(window_text(&e));
                    v.dialog = Some(Dialog::Add);
                }
                Err(e) => v.notice = Some(Err(window_text(&e))),
            },
        );
    }

    /// Forget the profile of the Remove dialog.
    pub fn confirm_remove(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Remove(name)) = self.dialog.take() else {
            return;
        };
        self.forwards.retain(|f| f.profile != name);
        self.with_store(
            cx,
            move |s| {
                s.remove(&name)?;
                s.list()
            },
            |v, r, cx| match r {
                Ok(list) => {
                    v.profiles = list;
                    v.follow_profiles(cx);
                }
                Err(e) => v.notice = Some(Err(window_text(&e))),
            },
        );
    }

    // ---- lists -------------------------------------------------------------------

    fn load_namespaces(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.request(
            cx,
            async move { session.namespaces().await },
            |v, r, _| match r {
                Ok(list) => {
                    v.namespaces = list.items.into_iter().map(|n| n.name).collect();
                    v.namespaces_note = list
                        .truncated
                        .then(|| "Only the first namespaces are listed: type a name.".into());
                }
                Err(e) => {
                    v.namespaces.clear();
                    v.namespaces_note = Some(format!("Type a namespace name. {}", window_text(&e)));
                }
            },
        );
    }

    /// Show another list, loading it the first time.
    pub fn show_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.close_pod(cx);
        self.apply_selector(cx);
        let loaded = match tab {
            Tab::Pods => self.pods.loaded,
            Tab::Deployments => self.deployments.loaded,
            Tab::Services => self.services.loaded,
            Tab::Events => self.events.loaded,
            Tab::Forwards => true,
        };
        if !loaded {
            self.refresh(cx);
        }
        cx.notify();
    }

    /// Lists loaded with another label selector are loaded again.
    fn apply_selector(&mut self, cx: &mut Context<Self>) {
        let typed = self.inputs.selector.read(cx).value().trim().to_owned();
        if typed != self.listed_selector {
            self.listed_selector = typed;
            self.pods.forget();
            self.deployments.forget();
            self.services.forget();
        }
    }

    /// Load the shown list again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            // Nothing to refresh: try the connection again.
            if !self.connecting {
                self.connect(cx);
            }
            return;
        };
        self.apply_selector(cx);
        let selector = (!self.listed_selector.is_empty()).then(|| self.listed_selector.clone());
        match self.tab {
            Tab::Pods => {
                let seq = self.pods.start();
                self.request(
                    cx,
                    async move { s.pods(Scope::Namespace, selector.as_deref()).await },
                    move |v, r, _| v.pods.finish(seq, r),
                );
            }
            Tab::Deployments => {
                let seq = self.deployments.start();
                self.request(
                    cx,
                    async move { s.deployments(Scope::Namespace, selector.as_deref()).await },
                    move |v, r, _| v.deployments.finish(seq, r),
                );
            }
            Tab::Services => {
                let seq = self.services.start();
                self.request(
                    cx,
                    async move { s.services(Scope::Namespace, selector.as_deref()).await },
                    move |v, r, _| v.services.finish(seq, r),
                );
            }
            Tab::Events => {
                let seq = self.events.start();
                self.request(
                    cx,
                    async move { s.events(Scope::Namespace, None).await },
                    move |v, r, _| v.events.finish(seq, r),
                );
            }
            Tab::Forwards => {}
        }
        cx.notify();
    }

    // ---- dialogs -----------------------------------------------------------------

    /// Open a chooser.
    pub fn pick(&mut self, what: Picker, window: &mut Window, cx: &mut Context<Self>) {
        self.inputs.pick.update(cx, |t, cx| {
            t.set_value("", window, cx);
            t.focus(window, cx);
        });
        self.dialog_error = None;
        self.dialog = Some(Dialog::Pick(what));
        cx.notify();
    }

    /// The choices of `what` that match the typed text.
    pub fn choices(&self, what: Picker, cx: &gpui::App) -> Vec<String> {
        let typed = self.inputs.pick.read(cx).value().trim().to_lowercase();
        let all: Vec<&String> = match what {
            Picker::Profile => self.profiles.iter().map(|p| &p.name).collect(),
            Picker::Context => self.contexts.iter().map(|c| &c.raw_name).collect(),
            Picker::Namespace => self.namespaces.iter().collect(),
        };
        all.into_iter()
            .filter(|n| n.to_lowercase().contains(&typed))
            .cloned()
            .collect()
    }

    /// Take a choice.
    pub fn choose(&mut self, what: Picker, value: String, cx: &mut Context<Self>) {
        match what {
            Picker::Profile => self.choose_profile(value, cx),
            Picker::Context => self.choose_context(value, cx),
            Picker::Namespace => self.choose_namespace(value, cx),
        }
    }

    /// Enter in the chooser: the exact or only match, else a typed namespace.
    fn pick_typed(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Pick(what)) = self.dialog else {
            return;
        };
        let typed = self.inputs.pick.read(cx).value().trim().to_owned();
        let found = self.choices(what, cx);
        let value = match found.as_slice() {
            _ if found.contains(&typed) => typed,
            [only] => only.clone(),
            [] if what == Picker::Namespace && !typed.is_empty() => typed,
            _ => return,
        };
        self.choose(what, value, cx);
    }

    /// The window was closed: stop reading logs (port forwards keep running).
    pub fn closed(&mut self, cx: &mut Context<Self>) {
        self.stop_logs(cx);
        self.dismiss(cx);
    }

    /// Close the dialog. True if one was open.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        let was = self.dialog.take().is_some();
        if was {
            self.add_form += 1;
            self.dialog_error = None;
            cx.notify();
        }
        was
    }
}
