//! Kafka window: named connections (`messaging/<name>.toml` with `kind = "kafka"`, and the
//! deprecated `kafka/*.kafka.toml`) or ad-hoc
//! bootstrap servers with SASL and TLS, topics with partition offsets, live
//! consume with filters and Schema Registry decoding, a produce form and
//! consumer-group lag.

mod bound;
pub mod model;
pub mod session;
mod tab;

use std::path::PathBuf;
use std::sync::Arc;

use super::conn_panel::{ConnEvent, ConnPanel};
use super::connections::{OpenError, Scope};
use gpui::Subscription;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::prelude::*;
use gpui::{Context, Entity, FontWeight, IntoElement, Window, div};
use gpui_component::input::InputState;
use rigel_app_core::editor::Language;
use rigel_script::VariableScopes;
use rigel_stream::config::KafkaProfile;
use rigel_stream::kafka::{ClusterInfo, GroupLag, GroupSummary, KafkaClient, TopicInfo};
use tokio::sync::mpsc::unbounded_channel;

use self::model::{ConsumeForm, Form, ProduceForm, ProduceFormat, Sasl, Start};
use super::form::{
    self, boxed, button, cell, field, heading, payload_box, seg, seg_sized, state_pill, toggle,
    toggle_disabled, with_suffix,
};
use super::logpane::LogPane;
use super::model::{ConnState, Ev, Line, leftover_vars, now_ms, unresolved_error};
use super::pump::pump;
use crate::theme::{font, pal, radius, s};
use crate::widgets::editor::CodeEditor;

/// The tabs of the window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    Topics,
    Consume,
    Produce,
    Groups,
}

const TABS: [(&str, Tab); 4] = [
    ("Topics", Tab::Topics),
    ("Consume", Tab::Consume),
    ("Produce", Tab::Produce),
    ("Groups", Tab::Groups),
];

/// The Kafka view entity.
pub struct KafkaView {
    tab: Tab,
    // connection
    /// Named connections (picker, sign-in, New connection form).
    pub(in crate::panels::protocols) conn: Entity<ConnPanel>,
    _conn_sub: Subscription,
    scope: Scope,
    /// Typed production confirmation for Produce.
    confirming: bool,
    confirmed: bool,
    confirm: Entity<InputState>,
    tls: bool,
    insecure: bool,
    sasl: usize,
    brokers: Entity<InputState>,
    /// Client id of a loaded saved item (not edited in the form).
    client_id: String,
    scopes: VariableScopes,
    username: Entity<InputState>,
    secret: Entity<InputState>,
    ca: Entity<InputState>,
    registry: Entity<InputState>,
    client: Option<Arc<KafkaClient>>,
    state: ConnState,
    status: Option<String>,
    trusted: bool,
    /// The environment's host aliases (shared file plus personal overlay), loaded off the UI
    /// thread, with the (collection root, environment) they belong to.
    aliases: Option<((PathBuf, String), rigel_model::hosts::HostAliases)>,
    /// Hosts of the bootstrap list the last connection used (before aliases).
    bootstrap: Vec<String>,
    /// The aliases were just re-read for the Connect in progress (every Connect re-reads).
    aliases_fresh: bool,
    // metadata
    cluster: Option<ClusterInfo>,
    topic_info: Option<TopicInfo>,
    groups: Vec<GroupSummary>,
    lag: Option<GroupLag>,
    // forms
    topic: Entity<InputState>,
    from: Start,
    from_value: Entity<InputState>,
    partitions: Entity<InputState>,
    group: Entity<InputState>,
    key_filter: Entity<InputState>,
    header_filter: Entity<InputState>,
    jsonpath: Entity<InputState>,
    jsonpath_eq: Entity<InputState>,
    contains: Entity<InputState>,
    duration: Entity<InputState>,
    decode: bool,
    consuming: bool,
    stop: Arc<AtomicBool>,
    p_key: Entity<InputState>,
    p_value: Entity<CodeEditor>,
    /// Height of the value editor (0: default) and the window height.
    payload_h: f32,
    vh: f32,
    p_headers: Entity<InputState>,
    p_partition: Entity<InputState>,
    p_count: Entity<InputState>,
    p_subject: Entity<InputState>,
    /// How the produced value is written (index into `ProduceFormat::ALL`).
    p_format: usize,
    /// "Watch from now": consume new messages while producing.
    watch: bool,
    log: Entity<LogPane>,
    produced: Entity<LogPane>,
    /// Shown in an editor tab: the topic lives in the request bar.
    hosted: bool,
    /// What to run as soon as the connection is up (the bar's primary button).
    then: Option<Then>,
    /// Active sub-tab id when hosted in a tab (the primary action follows it).
    pub(in crate::panels::protocols) sub: &'static str,
    /// Response view the hosting tab should switch to (taken once).
    pub(in crate::panels::protocols) resp_goto: Option<&'static str>,
}

/// How long a "Watch from now" listener gets to attach before the message goes out.
const WATCH_LEAD: std::time::Duration = std::time::Duration::from_millis(900);

/// An action waiting for the connection.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Then {
    Produce,
    Consume,
    Groups,
}

impl KafkaView {
    /// Create an idle Kafka view.
    pub fn new(tz_offset_min: i32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let log = cx.new(|cx| {
            LogPane::new(
                "kafka-log",
                tz_offset_min,
                (
                    "Nothing consumed yet",
                    "Connect, pick a topic and press Start. Records appear here live; use the filters to narrow them.",
                ),
                window,
                cx,
            )
        });
        let produced = cx.new(|cx| {
            LogPane::new(
                "kafka-prod",
                tz_offset_min,
                ("Nothing produced yet", "Delivery reports show up here."),
                window,
                cx,
            )
        });
        log.update(cx, |l, _| l.set_one_way());
        produced.update(cx, |l, _| l.set_one_way());
        let conn = cx.new(|cx| {
            ConnPanel::new(
                rigel_model::connection::Family::Messaging,
                vec!["kafka"],
                window,
                cx,
            )
        });
        let conn_sub = cx.subscribe(&conn, |this: &mut Self, _, ev: &ConnEvent, cx| {
            if *ev == ConnEvent::Changed {
                // Another connection: the open client is for the old one.
                this.client = None;
                this.state = ConnState::Idle;
                this.status = None;
                cx.notify();
            }
        });
        KafkaView {
            tab: Tab::Topics,
            conn,
            _conn_sub: conn_sub,
            scope: Scope {
                trusted: true,
                ..Default::default()
            },
            confirming: false,
            confirmed: false,
            confirm: form::input(window, cx, "", ""),
            tls: false,
            insecure: false,
            sasl: 0,
            brokers: form::input(window, cx, "localhost:9092 or {{kafka_brokers}}", ""),
            client_id: String::new(),
            scopes: VariableScopes::default(),
            username: form::input(window, cx, "SASL user", ""),
            secret: form::secret(window, cx, "SASL password / OAuth token"),
            ca: form::input(window, cx, "CA bundle (PEM), optional", ""),
            registry: form::input(window, cx, "Schema Registry URL, optional", ""),
            client: None,
            state: ConnState::Idle,
            status: None,
            trusted: false,
            aliases: None,
            bootstrap: Vec::new(),
            aliases_fresh: false,
            cluster: None,
            topic_info: None,
            groups: Vec::new(),
            lag: None,
            topic: form::input(window, cx, "topic", ""),
            from: Start::Latest,
            from_value: form::input(window, cx, "offset or 2024-05-01T12:00:00Z", ""),
            partitions: form::input(window, cx, "all", ""),
            group: form::input(window, cx, "throwaway", ""),
            key_filter: form::input(window, cx, "any key", ""),
            header_filter: form::input(window, cx, "name: value", ""),
            jsonpath: form::input(window, cx, "$.order.id", ""),
            jsonpath_eq: form::input(window, cx, "any value", ""),
            contains: form::input(window, cx, "any text", ""),
            duration: form::input(window, cx, "600", ""),
            decode: true,
            consuming: false,
            stop: Arc::new(AtomicBool::new(false)),
            p_key: form::input(window, cx, "key (optional)", ""),
            p_value: cx.new(|cx| CodeEditor::new("{}", Language::Json, cx)),
            payload_h: 0.0,
            vh: 800.0,
            p_headers: form::input(window, cx, "name: value", ""),
            p_partition: form::input(window, cx, "auto", ""),
            p_count: form::input(window, cx, "1", "1"),
            p_subject: form::input(window, cx, "my-topic-value", ""),
            p_format: 0,
            watch: false,
            log,
            produced,
            hosted: false,
            then: None,
            sub: "message",
            resp_goto: None,
        }
    }

    /// Trust of the open collection (the root goes through [`Self::set_scope`]).
    pub fn set_context(&mut self, root: Option<PathBuf>, trusted: bool) {
        let _ = root;
        self.trusted = trusted;
    }

    /// Collection, environment (production or not) and trust for the connection picker.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.trusted = scope.trusted;
        self.scope = scope.clone();
        self.conn.update(cx, |c, cx| c.set_scope(scope, cx));
    }

    /// Re-read the collection's connection files.
    pub fn refresh_connections(&mut self, cx: &mut Context<Self>) {
        self.conn.update(cx, |c, cx| c.reload(cx));
    }

    /// The chosen named connection as a profile: `messaging/<name>.toml` resolved (variables,
    /// keychain), or the deprecated `kafka/<name>.kafka.toml` with its warning.
    fn named_profile(&self, name: &str, cx: &gpui::App) -> Result<KafkaProfile, String> {
        let panel = self.conn.read(cx);
        let scope = panel.scope().clone();
        let root = scope.root.clone().ok_or("Open a project first")?;
        let legacy =
            rigel_stream::config::KafkaProfile::locate(name, &root).is_some_and(|l| l.legacy);
        if !legacy {
            return match panel.resolve("kafka") {
                Some(Ok(r)) => KafkaProfile::from_table(&r.table).map_err(|e| format!("{e:#}")),
                Some(Err(OpenError::SignIn(_))) => Err(format!(
                    "{}: enter your credentials in the Connection tab",
                    panel.sign_in_title().unwrap_or_else(|| "Sign in".into())
                )),
                Some(Err(OpenError::Other(e))) => Err(e),
                None => Err("No connection chosen".into()),
            };
        }
        if !scope.trusted {
            return Err(
                "This project is restricted: trust it to open its saved connections".into(),
            );
        }
        let (mut p, _) = KafkaProfile::resolve_noting(name, &crate::project_ui::conns(&root))
            .map_err(|e| format!("{e:#}"))?;
        let store = panel.store();
        p.fill_named_secrets(&|n| super::connections::lookup(&scope, store.as_ref(), n))
            .map_err(|e| format!("{e:#}"))?;
        Ok(p)
    }

    /// Connection state.
    pub fn state(&self) -> &ConnState {
        &self.state
    }

    /// The consume log.
    pub fn log_pane(&self) -> &Entity<LogPane> {
        &self.log
    }

    /// The produce log (sent records and delivery reports).
    #[cfg(test)]
    pub fn produced_pane(&self) -> &Entity<LogPane> {
        &self.produced
    }

    /// Fill the window with sample data (no broker needed), for screenshots.
    pub fn demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use rigel_stream::kafka::{BrokerInfo, PartitionInfo, PartitionLag, TopicSummary};
        form::set_text(&self.brokers, "localhost:9092", window, cx);
        form::set_text(&self.topic, "orders", window, cx);
        form::set_text(&self.jsonpath, "$.status", window, cx);
        form::set_text(&self.jsonpath_eq, "paid", window, cx);
        self.state = ConnState::Connected;
        self.status = Some("Sample data: no broker is connected".into());
        let topics = [
            ("orders", 3),
            ("payments", 6),
            ("shipments", 3),
            ("audit-log", 1),
        ];
        self.cluster = Some(ClusterInfo {
            cluster_id: Some("demo".into()),
            brokers: vec![BrokerInfo {
                id: 1,
                host: "localhost".into(),
                port: 9092,
            }],
            topics: topics
                .iter()
                .map(|(n, p)| TopicSummary {
                    name: (*n).into(),
                    partitions: *p,
                    replicas: 1,
                })
                .collect(),
        });
        self.topic_info = Some(TopicInfo {
            name: "orders".into(),
            partitions: (0..3)
                .map(|i| PartitionInfo {
                    id: i,
                    leader: 1,
                    replicas: vec![1],
                    isr: vec![1],
                    low: 0,
                    high: 1200 + i64::from(i) * 340,
                })
                .collect(),
            configs: Default::default(),
        });
        self.groups = vec![GroupSummary {
            name: "billing".into(),
            state: "Stable".into(),
            protocol_type: "consumer".into(),
            members: 2,
        }];
        self.lag = Some(GroupLag {
            group: "billing".into(),
            state: "Stable".into(),
            total_lag: 41,
            partitions: (0..3)
                .map(|i| PartitionLag {
                    topic: "orders".into(),
                    partition: i,
                    committed: Some(1180 + i64::from(i) * 340),
                    end: 1200 + i64::from(i) * 340,
                    lag: 20 + i64::from(i) - 1,
                })
                .collect(),
        });
        let now = now_ms();
        let lines = (0..8u64).map(|n| {
            let v = serde_json::json!({
                "topic": "orders", "partition": n % 3, "offset": 1200 + n, "timestamp": now - (8 - n) * 700,
                "key": format!("order-{}", 100 + n),
                "headers": [{"name": "trace", "value": format!("t{n}")}],
                "value": {"id": 100 + n, "status": "paid", "total": 19.5 + n as f64},
                "value_encoding": "json"
            });
            model::line_from_record(&v)
        });
        self.log.update(cx, |l, cx| l.push_all(lines, cx));
        self.tab = Tab::Consume;
        cx.notify();
    }

    /// Variables of the active environment, applied to the connection at connect time.
    pub fn set_scopes(&mut self, scopes: VariableScopes) {
        self.scopes = scopes;
    }

    pub(in crate::panels::protocols) fn adhoc(&self, cx: &gpui::App) -> Form {
        let mut f = Form {
            client_id: self.client_id.clone(),
            brokers: form::text(&self.brokers, cx),
            tls: self.tls,
            insecure: self.insecure,
            ca: form::text(&self.ca, cx),
            sasl: Sasl::ALL[self.sasl],
            username: form::text(&self.username, cx),
            secret: form::text(&self.secret, cx),
            registry: form::text(&self.registry, cx),
        };
        let scopes = self.scopes.clone();
        f.resolve(&|t| rigel_engine::interpolate(t, &scopes));
        f
    }

    fn profile(&self, cx: &Context<Self>) -> Result<(KafkaProfile, Vec<String>), String> {
        match self.conn.read(cx).selected().map(str::to_owned) {
            Some(name) => {
                let p = self.named_profile(&name, cx)?;
                let mut secrets: Vec<String> = p
                    .sasl
                    .iter()
                    .flat_map(|s| [s.password.clone(), s.oauth_token.clone()])
                    .flatten()
                    .collect();
                secrets.retain(|s| s.len() >= 4);
                Ok((p, secrets))
            }
            None => {
                let f = self.adhoc(cx);
                Ok((f.profile()?, f.secrets()))
            }
        }
    }

    fn fetch<T: Send + 'static>(
        &mut self,
        job: tokio::task::JoinHandle<Result<T, String>>,
        cx: &mut Context<Self>,
        apply: fn(&mut Self, Result<T, String>, &mut Context<Self>),
    ) {
        cx.spawn(async move |this, cx| {
            let r = job.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |t, cx| {
                apply(t, r, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The active environment's `[hosts]` aliases, as loaded (none in a workspace that is not
    /// trusted, or before the load finished).
    fn host_aliases(&self) -> rigel_model::hosts::HostAliases {
        if !self.trusted {
            return Default::default();
        }
        let (Some(root), Some(env)) = (&self.scope.root, &self.scope.env) else {
            return Default::default();
        };
        match &self.aliases {
            Some(((r, e), a)) if r == root && e == env => a.clone(),
            _ => Default::default(),
        }
    }

    /// True when no aliases apply, or they were re-read for this Connect.
    fn aliases_ready(&self) -> bool {
        !(self.trusted && self.scope.root.is_some() && self.scope.env.is_some())
            || self.aliases_fresh
    }

    /// Read the environment's aliases off the UI thread, then connect.
    fn load_aliases_then_connect(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(env)) = (self.scope.root.clone(), self.scope.env.clone()) else {
            return;
        };
        let key = (root.clone(), env.clone());
        cx.spawn(async move |this, cx| {
            let table = cx
                .background_spawn(async move {
                    let ctx = rigel_model::project::context_for(&root).ok()?;
                    let (e, _) = rigel_model::fs::environment_files(&ctx.env_dir)
                        .ok()?
                        .into_iter()
                        .find(|(e, _)| e.name == env)?;
                    Some(ctx.with_overlay(&e).unwrap_or(e).host_aliases())
                })
                .await
                .unwrap_or_default();
            this.update(cx, |t, cx| {
                t.aliases = Some((key, table));
                t.aliases_fresh = true;
                t.connect(cx);
            })
            .ok();
        })
        .detach();
    }

    /// A host the brokers announced that this computer cannot resolve, read from the
    /// error shown (status line or failed connection).
    fn unresolved_host(&self) -> Option<rigel_model::hosts::UnresolvableHost> {
        let failed = match &self.state {
            ConnState::Failed(w) | ConnState::Closed(w) => Some(w.as_str()),
            _ => None,
        };
        self.status
            .as_deref()
            .into_iter()
            .chain(failed)
            .find_map(rigel_model::hosts::UnresolvableHost::from_message)
    }

    /// Map `host` to 127.0.0.1 in your personal overlay of the active environment (never the
    /// shared file) and connect again.
    fn map_host_and_retry(&mut self, host: &str, cx: &mut Context<Self>) {
        let (Some(root), Some(env)) = (self.scope.root.clone(), self.scope.env.clone()) else {
            self.status = Some("Select an environment to save the mapping in".into());
            cx.notify();
            return;
        };
        let host = host.to_owned();
        cx.spawn(async move |this, cx| {
            let r = cx
                .background_spawn(async move {
                    let ip = std::net::IpAddr::from([127, 0, 0, 1]);
                    rigel_model::hosts::add_alias_to_environment(&root, &env, &host, ip)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                })
                .await;
            this.update(cx, |t, cx| match r {
                Ok(()) => {
                    t.status = None;
                    t.state = ConnState::Idle;
                    t.client = None;
                    t.aliases = None;
                    t.connect(cx);
                }
                Err(e) => {
                    t.status = Some(format!("Could not save the mapping: {e}"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The row offering to fix an unresolvable broker name (see [`Self::unresolved_host`]).
    fn unresolved_row(&mut self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let u = self.unresolved_host()?;
        let p = pal(cx);
        let host = u.host.clone();
        let line =
            rigel_model::hosts::hosts_file_line(&host, std::net::IpAddr::from([127, 0, 0, 1]));
        // Mapping fixes a name we dialled; a name the brokers announced is theirs to fix.
        let in_bootstrap = self.bootstrap.iter().any(|b| b.eq_ignore_ascii_case(&host));
        let can_map = in_bootstrap && self.scope.root.is_some() && self.scope.env.is_some();
        let h2 = host.clone();
        Some(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .px(s(12.))
                .py(s(6.))
                .flex_none()
                .border_b_1()
                .border_color(p.c(p.border))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(s(font::S))
                        .text_color(p.c(p.warn))
                        .child(u.to_string()),
                )
                .when(can_map, |d| {
                    d.child(
                        button(
                            "kafka-map-host",
                            &format!("Map {host} to 127.0.0.1 for this environment"),
                            true,
                            p,
                        )
                        .on_click(cx.listener(move |t, _, _, cx| t.map_host_and_retry(&h2, cx))),
                    )
                })
                .when(!in_bootstrap, |d| {
                    d.child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                        "Set advertised.listeners on the broker to an address \
                                 clients can reach",
                    ))
                })
                .child(
                    button("kafka-copy-hosts", "Copy hosts line", false, p).on_click(cx.listener(
                        move |_, _, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(line.clone()));
                        },
                    )),
                ),
        )
    }

    /// Build the client and list topics.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        if self.state == ConnState::Connecting {
            return;
        }
        if !self.aliases_ready() {
            self.load_aliases_then_connect(cx);
            return;
        }
        self.aliases_fresh = false;
        if self.conn.read(cx).selected().is_none() {
            let f = self.adhoc(cx);
            let topic = self.resolved_topic(cx);
            let left = leftover_vars(&[
                &f.brokers,
                &f.username,
                &f.secret,
                &f.ca,
                &f.registry,
                &topic,
            ]);
            if let Some(e) = unresolved_error(&left) {
                self.then = None;
                self.status = Some(e);
                cx.notify();
                return;
            }
        }
        let (mut profile, secrets) = match self.profile(cx) {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        self.log.update(cx, |l, _| l.set_secrets(secrets.clone()));
        self.produced.update(cx, |l, _| l.set_secrets(secrets));
        // The environment's `[hosts]` aliases apply to the bootstrap servers.
        self.bootstrap = profile
            .brokers
            .split(',')
            .map(|a| rigel_model::hosts::split_host_port(a).0.to_owned())
            .collect();
        profile.brokers = self.host_aliases().map_list(&profile.brokers).0;
        let client = match session::client(&profile, self.trusted) {
            Ok(c) => c,
            Err(e) => {
                self.state = ConnState::Failed(e);
                cx.notify();
                return;
            }
        };
        self.status = profile.warnings().into_iter().next();
        self.client = Some(client.clone());
        self.state = ConnState::Connecting;
        let job = session::cluster(client);
        self.fetch(job, cx, |t, r, cx| match r {
            Ok(c) => {
                t.state = ConnState::Connected;
                t.cluster = Some(c);
                if let Some(next) = t.then.take() {
                    t.run_then(next, cx);
                }
            }
            Err(e) => {
                t.then = None;
                t.state = ConnState::Failed(e);
                t.client = None;
            }
        });
        cx.notify();
    }

    /// Run `next` now when connected, otherwise connect first.
    fn with_client(&mut self, next: Then, cx: &mut Context<Self>) {
        if self.client.is_some() && self.state == ConnState::Connected {
            self.run_then(next, cx);
        } else if self.state != ConnState::Connecting {
            self.then = Some(next);
            self.connect(cx);
        }
    }

    fn run_then(&mut self, next: Then, cx: &mut Context<Self>) {
        match next {
            Then::Produce => self.produce(cx),
            Then::Consume => self.start_consume(cx),
            Then::Groups => self.load_groups(cx),
        }
    }

    /// The topic with variables resolved.
    fn resolved_topic(&self, cx: &gpui::App) -> String {
        rigel_engine::interpolate(&form::text(&self.topic, cx), &self.scopes)
    }

    /// A Schema Registry is configured (a profile may name one).
    fn has_registry(&self, cx: &gpui::App) -> bool {
        self.conn.read(cx).selected().is_some() || !form::text(&self.registry, cx).trim().is_empty()
    }

    /// Choose a topic and load its partitions.
    pub fn select_topic(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        form::set_text(&self.topic, name, window, cx);
        let Some(c) = self.client.clone() else { return };
        let job = session::describe(c, name.to_owned());
        self.fetch(job, cx, |t, r, cx| match r {
            Ok(i) => t.topic_info = Some(i),
            Err(e) => t.log.update(cx, |l, cx| l.push(Line::error(e), cx)),
        });
    }

    /// Load consumer groups.
    pub fn load_groups(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.client.clone() else {
            self.status = Some("Connect first".into());
            cx.notify();
            return;
        };
        let job = session::groups(c);
        self.fetch(job, cx, |t, r, _| match r {
            Ok(g) => t.groups = g,
            Err(e) => t.status = Some(e),
        });
    }

    fn load_lag(&mut self, group: &str, cx: &mut Context<Self>) {
        let Some(c) = self.client.clone() else { return };
        let job = session::lag(c, group.to_owned());
        self.fetch(job, cx, |t, r, _| match r {
            Ok(l) => t.lag = Some(l),
            Err(e) => t.status = Some(e),
        });
    }

    fn consume_form(&self, cx: &Context<Self>) -> ConsumeForm {
        ConsumeForm {
            topic: self.resolved_topic(cx),
            from: self.from,
            from_value: form::text(&self.from_value, cx),
            partitions: form::text(&self.partitions, cx),
            group: form::text(&self.group, cx),
            key: form::text(&self.key_filter, cx),
            headers: form::text(&self.header_filter, cx),
            jsonpath: form::text(&self.jsonpath, cx),
            jsonpath_eq: form::text(&self.jsonpath_eq, cx),
            contains: form::text(&self.contains, cx),
            duration: form::text(&self.duration, cx),
            decode: self.decode && self.has_registry(cx),
        }
    }

    /// Start a live consume.
    pub fn start_consume(&mut self, cx: &mut Context<Self>) {
        self.begin_consume(None, cx);
    }

    /// Start a consume; `from` overrides the Consume tab's start choice.
    fn begin_consume(&mut self, from: Option<Start>, cx: &mut Context<Self>) {
        if self.consuming {
            return;
        }
        let Some(client) = self.client.clone() else {
            self.status = Some("Connect first".into());
            cx.notify();
            return;
        };
        let mut form = self.consume_form(cx);
        if let Some(f) = from {
            form.from = f;
        }
        let plan = match form.plan() {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        self.status = None;
        self.stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = unbounded_channel();
        let note = format!(
            "consuming {} from {}",
            plan.spec.destination,
            form.from.name().to_lowercase()
        );
        session::start_consume(client, plan, tx, self.stop.clone());
        self.consuming = true;
        self.resp_goto = Some("Consumed");
        self.log.update(cx, |l, cx| l.push(Line::info(note), cx));
        pump(cx, rx, |t: &mut Self, evs, cx| t.apply(evs, cx));
        cx.notify();
    }

    /// Stop the consume: the view stops listening now, and the broker
    /// session closes within a fraction of a second (records or not).
    pub fn stop_consume(&mut self, cx: &mut Context<Self>) {
        self.stop.store(true, Ordering::Relaxed);
        if self.consuming {
            self.consuming = false;
            self.log
                .update(cx, |l, cx| l.push(Line::info("consume stopped"), cx));
        }
        cx.notify();
    }

    fn apply(&mut self, evs: Vec<Ev>, cx: &mut Context<Self>) -> bool {
        if !self.consuming {
            // Stopped: drop late records and end this session's pump.
            return false;
        }
        let mut lines = Vec::new();
        for ev in evs {
            match ev {
                Ev::Line(l) => lines.push(l),
                Ev::State(ConnState::Connected) => {}
                Ev::State(ConnState::Failed(w)) => {
                    self.consuming = false;
                    lines.push(Line::error(w));
                }
                Ev::State(ConnState::Closed(w)) => {
                    self.consuming = false;
                    lines.push(Line::info(format!("consume ended: {w}")));
                }
                Ev::State(_) => {}
            }
        }
        if !lines.is_empty() {
            self.log.update(cx, |l, cx| l.push_all(lines, cx));
        }
        cx.notify();
        true
    }

    /// Produce from the form.
    pub fn produce(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.status = Some("Connect first".into());
            cx.notify();
            return;
        };
        if self.scope.production && !self.confirmed {
            self.confirming = true;
            self.status = Some(format!(
                "Production environment: type {} below to produce",
                self.scope.env.clone().unwrap_or_default()
            ));
            cx.notify();
            return;
        }
        self.confirmed = false;
        let f = ProduceForm {
            format: ProduceFormat::ALL[self.p_format.min(ProduceFormat::ALL.len() - 1)],
            topic: self.resolved_topic(cx),
            key: form::text(&self.p_key, cx),
            value: self.p_value.read(cx).text(),
            headers: form::text(&self.p_headers, cx),
            partition: form::text(&self.p_partition, cx),
            count: form::text(&self.p_count, cx),
            subject: form::text(&self.p_subject, cx),
        };
        let plan = match f.plan() {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        if plan.expect.is_some() && !self.has_registry(cx) {
            self.status = Some(format!(
                "Set a Schema Registry URL on the Connection tab to produce {}",
                f.format.name()
            ));
            cx.notify();
            return;
        }
        self.status = None;
        // Watch from now: listen for new messages first, then send after a short lead.
        let mut lead = std::time::Duration::ZERO;
        if self.watch && !self.consuming {
            self.begin_consume(Some(Start::Latest), cx);
            if self.consuming {
                lead = WATCH_LEAD;
            }
        }
        let sent = Line::new(
            super::model::Dir::Sent,
            format!("{} x{}", plan.spec.destination, plan.spec.count),
            f.value.clone(),
        );
        self.produced.update(cx, |l, cx| l.push(sent, cx));
        self.resp_goto = Some(if lead.is_zero() {
            "Produced"
        } else {
            "Consumed"
        });
        let job = session::produce(client, plan, lead);
        self.fetch(job, cx, |t, r, cx| {
            let line = match r {
                Ok(s) => {
                    let last = s
                        .last
                        .map(|l| format!("partition {} offset {}", l.partition, l.offset))
                        .unwrap_or_default();
                    Line::info(format!("delivered {} message(s); last at {last}", s.count))
                }
                Err(e) => Line::error(e),
            };
            t.produced.update(cx, |l, cx| l.push(line, cx));
        });
        cx.notify();
    }

    /// The typed confirmation was accepted: produce once.
    fn confirm_produce(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let env = self.scope.env.clone().unwrap_or_default();
        if !super::connections::confirm_matches(&form::text(&self.confirm, cx), &env) {
            return;
        }
        form::set_text(&self.confirm, "", window, cx);
        self.confirming = false;
        self.confirmed = true;
        self.status = None;
        self.produce(cx);
    }

    fn confirm_box(&mut self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.confirming {
            return None;
        }
        let p = pal(cx);
        let env = self.scope.env.clone().unwrap_or_default();
        let ok = super::connections::confirm_matches(&form::text(&self.confirm, cx), &env);
        Some(
            div()
                .flex()
                .flex_col()
                .gap(s(8.))
                .p(s(12.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.err))
                .child(
                    div()
                        .text_size(s(font::M))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.err))
                        .child("Produce to a production environment"),
                )
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(format!(
                            "This writes real records in {env}. Type {env} to confirm."
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(div().w(s(240.)).child(boxed(&self.confirm, p)))
                        .child(
                            button("kafka-confirm-produce", "Produce", ok, p)
                                .when(!ok, |d| d.opacity(0.45))
                                .on_click(cx.listener(|t, _, w, cx| t.confirm_produce(w, cx))),
                        )
                        .child(button("kafka-confirm-cancel", "Cancel", false, p).on_click(
                            cx.listener(|t, _, _, cx| {
                                t.confirming = false;
                                t.status = None;
                                cx.notify();
                            }),
                        )),
                ),
        )
    }

    /// The Connection sub-tab of a request tab: a labelled vertical form (one field per
    /// row), the status beside the top bar's Connect.
    fn conn_form(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let named = self.conn.read(cx).selected().is_some();
        let help = |text: &'static str| {
            div()
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(text)
        };
        let mut col = div().flex().flex_col().gap(s(12.)).max_w(s(640.)).child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(div().flex_1().min_w_0().child(self.conn.clone()))
                .child(state_pill(&self.state, p)),
        );
        if named {
            return col.child(help(
                "To change these values, edit the saved connection. Connect with the \
                 Connect button in the top bar.",
            ));
        }
        col = col
            .child(div().debug_selector(|| "kafka-brokers".into()).child(
                field("Brokers", boxed(&self.brokers, p), p).child(help(
                    "Comma-separated host:port list. Variables like {{kafka_brokers}} work.",
                )),
            ))
            .child(field(
                "Security",
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(s(10.))
                    .child(toggle(
                        "kafka-tls",
                        "TLS",
                        self.tls,
                        p,
                        cx,
                        |t: &mut Self, cx| {
                            t.tls = !t.tls;
                            cx.notify();
                        },
                    ))
                    .child(seg(
                        "kafka-sasl",
                        &Sasl::ALL.map(Sasl::name),
                        self.sasl,
                        p,
                        cx,
                        |t: &mut Self, ix, cx| {
                            t.sasl = ix;
                            cx.notify();
                        },
                    )),
                p,
            ));
        if Sasl::ALL[self.sasl] != Sasl::None {
            if Sasl::ALL[self.sasl] != Sasl::OAuth {
                col = col.child(field("SASL username", boxed(&self.username, p), p));
            }
            col = col.child(field(
                if Sasl::ALL[self.sasl] == Sasl::OAuth {
                    "OAuth token"
                } else {
                    "SASL password"
                },
                boxed(&self.secret, p),
                p,
            ));
        }
        col.child(
            field(
                "Schema Registry URL (optional)",
                boxed(&self.registry, p),
                p,
            )
            .child(help(
                "Only needed to produce or consume Avro, Protobuf or JSON-schema messages.",
            )),
        )
    }

    fn conn_bar(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        if self.hosted {
            return self.conn_form(cx);
        }
        let p = pal(cx);
        let named = self.conn.read(cx).selected().is_some();
        let mut row = div()
            .flex()
            .items_center()
            .gap(s(6.))
            .flex_wrap()
            .px(s(12.))
            .py(s(8.))
            .border_b_1()
            .border_color(p.c(p.border));
        row = row.child(div().w_full().child(self.conn.clone()));
        if !named {
            row = row
                .child(
                    div()
                        .w(s(220.))
                        .debug_selector(|| "kafka-brokers".into())
                        .child(boxed(&self.brokers, p)),
                )
                .child(toggle(
                    "kafka-tls",
                    "TLS",
                    self.tls,
                    p,
                    cx,
                    |t: &mut Self, cx| {
                        t.tls = !t.tls;
                        cx.notify();
                    },
                ))
                .child(seg(
                    "kafka-sasl",
                    &Sasl::ALL.map(Sasl::name),
                    self.sasl,
                    p,
                    cx,
                    |t: &mut Self, ix, cx| {
                        t.sasl = ix;
                        cx.notify();
                    },
                ));
            if Sasl::ALL[self.sasl] != Sasl::None {
                if Sasl::ALL[self.sasl] != Sasl::OAuth {
                    row = row.child(div().w(s(120.)).child(boxed(&self.username, p)));
                }
                row = row.child(div().w(s(150.)).child(boxed(&self.secret, p)));
            }
            row = row.child(div().w(s(210.)).child(boxed(&self.registry, p)));
        }
        row.child(div().flex_1())
            .child(
                button("kafka-connect", "Connect", self.client.is_none(), p)
                    .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
            )
            .child(state_pill(&self.state, p))
    }

    fn topics_list(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let p = pal(cx);
        let mut col = div()
            .id("kafka-topics")
            .flex()
            .flex_col()
            .w(s(250.))
            .flex_none()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(p.c(p.border))
            .py(s(6.));
        let Some(c) = &self.cluster else {
            return col.child(
                div()
                    .p(s(12.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("Connect to list topics."),
            );
        };
        col = col.child(
            div()
                .px(s(12.))
                .pb(s(4.))
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(format!(
                    "{} brokers, {} topics",
                    c.brokers.len(),
                    c.topics.len()
                )),
        );
        let current = self.topic_info.as_ref().map(|t| t.name.clone());
        for (ix, t) in c.topics.iter().enumerate() {
            let name = t.name.clone();
            let on = current.as_deref() == Some(name.as_str());
            col = col.child(
                div()
                    .id(("kafka-topic", ix))
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .px(s(12.))
                    .h(s(24.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.c(p.selection)))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, w, cx| this.select_topic(&name, w, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_size(s(font::M))
                            .text_color(p.c(p.text))
                            .child(t.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(format!("{}p", t.partitions)),
                    ),
            );
        }
        col
    }

    fn table(
        &self,
        head: &[&str],
        rows: Vec<Vec<String>>,
        p: super::super::super::theme::Palette,
    ) -> gpui::Div {
        let cell = |t: String, head: bool| {
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(s(font::S))
                .font_weight(if head {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if head { p.c(p.faint) } else { p.c(p.text) })
                .child(t)
        };
        let mut t = div().flex().flex_col().gap(s(2.)).child(
            div()
                .flex()
                .gap(s(8.))
                .children(head.iter().map(|h| cell(h.to_uppercase(), true))),
        );
        for r in rows {
            t = t.child(
                div()
                    .flex()
                    .gap(s(8.))
                    .children(r.into_iter().map(|c| cell(c, false))),
            );
        }
        t
    }

    fn topics_tab(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let body = match &self.topic_info {
            None => div()
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child("Select a topic to see its partitions and offsets."),
            Some(t) => {
                let total: i64 = t.partitions.iter().map(|x| (x.high - x.low).max(0)).sum();
                let rows = t
                    .partitions
                    .iter()
                    .map(|x| {
                        vec![
                            x.id.to_string(),
                            x.leader.to_string(),
                            x.low.to_string(),
                            x.high.to_string(),
                            (x.high - x.low).max(0).to_string(),
                            format!("{:?}", x.isr),
                        ]
                    })
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .gap(s(8.))
                    .child(heading(
                        &format!("{}  ({total} messages retained)", t.name),
                        p,
                    ))
                    .child(self.table(
                        &["Partition", "Leader", "Low", "High", "Messages", "ISR"],
                        rows,
                        p,
                    ))
            }
        };
        div().p(s(14.)).child(body)
    }

    fn consume_tab(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let form = self.consume_panel(cx);
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(form)
            .child(div().flex_1().min_h_0().child(self.log.clone()))
    }

    fn consume_panel(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let hosted = self.hosted;
        let from_ix = Start::ALL.iter().position(|f| *f == self.from).unwrap_or(1);
        // Two rows on one grid: a fixed first column (the start position /
        // the key filter) and four equal columns.
        const FIRST: f32 = 236.;
        let from_value = match self.from {
            Start::Offset => Some(("Offset", "offset")),
            Start::Time => Some(("Since (UTC)", "time")),
            _ => None,
        };
        let start_row = div()
            .flex()
            .gap(s(12.))
            .when(!hosted, |d| {
                d.child(cell("Topic", Some(180.), boxed(&self.topic, p), p))
            })
            .child(cell(
                "From",
                Some(FIRST),
                seg_sized(
                    "kafka-from",
                    &Start::ALL.map(Start::name),
                    from_ix,
                    form::CTRL_H - 2.0,
                    p,
                    cx,
                    |t: &mut Self, ix, cx| {
                        t.from = Start::ALL[ix];
                        cx.notify();
                    },
                ),
                p,
            ))
            .child(cell("Partitions", None, boxed(&self.partitions, p), p))
            .child(cell("Consumer group", None, boxed(&self.group, p), p))
            .child(cell(
                "Stop after",
                None,
                with_suffix(&self.duration, "seconds", p),
                p,
            ))
            .child(match from_value {
                Some((caption, _)) => cell(caption, None, boxed(&self.from_value, p), p),
                None => div().flex_1().flex_basis(gpui::px(0.)),
            });
        let filter_row = div()
            .flex()
            .gap(s(12.))
            .when(!hosted, |d| d.child(div().w(s(180.)).flex_none()))
            .child(cell(
                "Key equals",
                Some(FIRST),
                boxed(&self.key_filter, p),
                p,
            ))
            .child(cell("Header", None, boxed(&self.header_filter, p), p))
            .child(cell("JSONPath", None, boxed(&self.jsonpath, p), p))
            .child(cell("Equals", None, boxed(&self.jsonpath_eq, p), p))
            .child(cell("Value contains", None, boxed(&self.contains, p), p));
        let decode = if self.has_registry(cx) {
            toggle(
                "kafka-decode",
                "Decode with Schema Registry",
                self.decode,
                p,
                cx,
                |t: &mut Self, cx| {
                    t.decode = !t.decode;
                    cx.notify();
                },
            )
        } else {
            toggle_disabled(
                "kafka-decode",
                "Decode with Schema Registry",
                "no registry set in Connection",
                p,
            )
        };
        let section = |title: &str, note: &str| {
            div()
                .flex()
                .items_baseline()
                .gap(s(8.))
                .child(heading(title, p))
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child(note.to_owned()),
                )
        };
        let hint = if self.consuming {
            format!(
                "Listening on {}. Records appear in Consumed below; press Stop ({}↵) to end.",
                form::text(&self.topic, cx),
                crate::ui::mod_key()
            )
        } else {
            format!(
                "Press Consume ({}↵) to start listening. Records appear in Consumed below.",
                crate::ui::mod_key()
            )
        };
        div()
            .flex()
            .flex_col()
            .gap(s(12.))
            .p(s(if hosted { 4. } else { 12. }))
            .when(!hosted, |d| d.border_b_1().border_color(p.c(p.border)))
            .child(section(
                "Start position",
                "Offsets are never committed; a throwaway group is used unless one is set.",
            ))
            .child(start_row)
            .child(section(
                "Filters",
                "Only matching records are shown. Empty fields match everything.",
            ))
            .child(filter_row)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(12.))
                    .when(!hosted, |d| {
                        d.child(if self.consuming {
                            button("kafka-stop", "Stop", false, p)
                                .on_click(cx.listener(|this, _, _, cx| this.stop_consume(cx)))
                        } else {
                            button("kafka-start", "Start", true, p)
                                .on_click(cx.listener(|this, _, _, cx| this.start_consume(cx)))
                        })
                    })
                    .child(decode),
            )
            .when(hosted, |d| {
                d.child(
                    div()
                        .mt(s(4.))
                        .pt(s(10.))
                        .border_t_1()
                        .border_color(p.c(p.hairline))
                        .text_size(s(font::S))
                        .text_color(if self.consuming {
                            p.c(p.ok)
                        } else {
                            p.c(p.muted)
                        })
                        .child(hint),
                )
            })
    }

    fn produce_tab(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let form = self.produce_form(cx);
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(form)
            .child(div().flex_1().min_h_0().child(self.produced.clone()))
    }

    fn produce_form(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let hosted = self.hosted;
        let confirm = self.confirm_box(cx);
        div().flex().flex_col().child(
            div()
                .flex()
                .flex_col()
                .gap(s(10.))
                .p(s(if hosted { 4. } else { 12. }))
                .when(!hosted, |d| d.border_b_1().border_color(p.c(p.border)))
                .children(confirm)
                .child(
                    div()
                        .flex()
                        .gap(s(12.))
                        .when(!hosted, |d| {
                            d.child(cell("Topic", Some(180.), boxed(&self.topic, p), p))
                        })
                        .child(cell("Key", None, boxed(&self.p_key, p), p))
                        .child(cell("Partition", Some(96.), boxed(&self.p_partition, p), p))
                        .child(cell("Count", Some(80.), boxed(&self.p_count, p), p)),
                )
                .child(payload_box(
                    "kafka-value",
                    &self.p_value,
                    self.payload_h,
                    self.vh,
                    p,
                    cx,
                    |v: &mut Self, h| v.payload_h = h,
                ))
                .child(self.format_row(p, cx))
                .child(cell("Headers", None, boxed(&self.p_headers, p), p))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(12.))
                        .child(toggle(
                            "kafka-watch",
                            "Watch from now",
                            self.watch,
                            p,
                            cx,
                            |t: &mut Self, cx| {
                                t.watch = !t.watch;
                                cx.notify();
                            },
                        ))
                        .child(
                            div()
                                .text_size(s(font::S))
                                .text_color(p.c(p.faint))
                                .child("Shows new messages on this topic while you produce."),
                        )
                        .when(!hosted, |d| {
                            d.child(div().flex_1()).child(
                                button("kafka-produce", "Produce", true, p)
                                    .on_click(cx.listener(|this, _, _, cx| this.produce(cx))),
                            )
                        }),
                ),
        )
    }

    /// Value format (Text, JSON, Avro, Protobuf) and, for the schema formats, the subject.
    fn format_row(&mut self, p: crate::theme::Palette, cx: &mut Context<Self>) -> gpui::Div {
        let names = ProduceFormat::ALL.map(|f| f.name());
        let schema = ProduceFormat::ALL[self.p_format.min(ProduceFormat::ALL.len() - 1)]
            .registry_format()
            .is_some();
        div()
            .flex()
            .items_end()
            .gap(s(12.))
            .child(cell(
                "Value format",
                Some(340.),
                seg_sized(
                    "kafka-format",
                    &names,
                    self.p_format,
                    form::CTRL_H - 2.0,
                    p,
                    cx,
                    |t: &mut Self, ix, cx| {
                        t.p_format = ix;
                        cx.notify();
                    },
                ),
                p,
            ))
            .when(schema, |d| {
                d.child(cell("Schema subject", None, boxed(&self.p_subject, p), p))
            })
    }

    fn groups_tab(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let p = pal(cx);
        let mut list = div().flex().flex_col().gap(s(2.));
        for (ix, g) in self.groups.iter().enumerate() {
            let name = g.name.clone();
            list = list.child(
                div()
                    .id(("kafka-group", ix))
                    .flex()
                    .gap(s(10.))
                    .px(s(8.))
                    .h(s(24.))
                    .items_center()
                    .cursor_pointer()
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| this.load_lag(&name, cx)))
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::M))
                            .text_color(p.c(p.text))
                            .child(g.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(format!("{}, {} members", g.state, g.members)),
                    ),
            );
        }
        let lag = self.lag.as_ref().map(|l| {
            let rows = l
                .partitions
                .iter()
                .map(|x| {
                    vec![
                        x.topic.clone(),
                        x.partition.to_string(),
                        x.committed.map_or("-".into(), |c| c.to_string()),
                        x.end.to_string(),
                        x.lag.to_string(),
                    ]
                })
                .collect();
            div()
                .flex()
                .flex_col()
                .gap(s(6.))
                .child(heading(
                    &format!("{}  ({}), total lag {}", l.group, l.state, l.total_lag),
                    p,
                ))
                .child(self.table(&["Topic", "Partition", "Committed", "End", "Lag"], rows, p))
        });
        div()
            .id("kafka-groups")
            .flex()
            .flex_col()
            .gap(s(12.))
            .p(s(14.))
            .overflow_y_scroll()
            .child(
                button("kafka-load-groups", "Load groups", false, p)
                    .on_click(cx.listener(|this, _, _, cx| this.load_groups(cx))),
            )
            .child(list)
            .children(lag)
    }
}

impl Render for KafkaView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.vh = window.viewport_size().height.into();
        let p = pal(cx);
        let tab_ix = TABS.iter().position(|(_, t)| *t == self.tab).unwrap_or(0);
        let tabs = div()
            .flex()
            .items_center()
            .gap(s(10.))
            .px(s(12.))
            .h(s(36.))
            .flex_none()
            .border_b_1()
            .border_color(p.c(p.border))
            .child(seg(
                "kafka-tab",
                &TABS.map(|(n, _)| n),
                tab_ix,
                p,
                cx,
                |t: &mut Self, ix, cx| {
                    t.tab = TABS[ix].1;
                    cx.notify();
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(s(font::S))
                    .text_color(p.c(p.warn))
                    .child(self.status.clone().unwrap_or_default()),
            );
        let body = match self.tab {
            Tab::Topics => self.topics_tab(cx),
            Tab::Consume => self.consume_tab(cx),
            Tab::Produce => self.produce_tab(cx),
            Tab::Groups => div().size_full().child(self.groups_tab(cx)),
        };
        let right = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(tabs)
            .children(self.unresolved_row(cx))
            .child(div().flex_1().min_h_0().child(body));
        let list = self.topics_list(cx);
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(self.conn_bar(cx))
            .child(div().flex().flex_1().min_h_0().child(list).child(right))
    }
}
