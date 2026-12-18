//! "New cross test": a small wizard that builds the same spec as MCP `create_cross_test`
//! (HTTP request, database query, message wait, Redis check; what each step saves and
//! expects), shows the plain-English summary of what it will write, and writes the folder
//! through the one shared implementation (`rigel_assure::author::create_cross_test`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, FontWeight, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::layer::deferred;
use rigel_assure::author::{CrossTestSpec, Expect, MatchSpec, Save, Step, StepParams};
use serde_json::Value;

use crate::app::AppView;
use crate::panels::env::flow::{FlowStep, Unset};
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, kbd};

// ------------------------------------------------------------------ model (pure)

/// What a step does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StepKind {
    /// An HTTP request.
    #[default]
    Http,
    /// A SQL query on a database connection.
    Db,
    /// Wait for a message on a topic or queue.
    Message,
    /// Read a Redis key.
    Redis,
}

impl StepKind {
    /// All, in the order the wizard offers them.
    pub const ALL: [StepKind; 4] = [
        StepKind::Http,
        StepKind::Db,
        StepKind::Message,
        StepKind::Redis,
    ];

    /// Label on the kind switch.
    pub fn label(self) -> &'static str {
        match self {
            StepKind::Http => "HTTP request",
            StepKind::Db => "Database query",
            StepKind::Message => "Message wait",
            StepKind::Redis => "Redis check",
        }
    }

    /// The `type` of the spec.
    pub fn spec_type(self) -> &'static str {
        match self {
            StepKind::Http => "http",
            StepKind::Db => "db",
            StepKind::Message => "message",
            StepKind::Redis => "redis",
        }
    }

    /// The fields this kind uses, in display order.
    pub fn fields(self) -> &'static [Field] {
        use Field::*;
        match self {
            StepKind::Http => &[Name, Method, Url, Json, Status, Save, Expect],
            StepKind::Db => &[Name, Connection, Sql, Params, Rows, Save, Expect],
            StepKind::Message => &[
                Name,
                Connection,
                Source,
                MatchPath,
                MatchValue,
                BodyContains,
                Timeout,
                Save,
                Expect,
            ],
            StepKind::Redis => &[Name, Connection, Key, Save, Expect],
        }
    }
}

/// One text field of a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Name,
    Method,
    Url,
    Json,
    Status,
    Connection,
    Sql,
    Params,
    Rows,
    Source,
    MatchPath,
    MatchValue,
    BodyContains,
    Timeout,
    Key,
    Save,
    Expect,
}

impl Field {
    /// Every field (index = position in [`StepFields::values`]).
    pub const ALL: [Field; 17] = [
        Field::Name,
        Field::Method,
        Field::Url,
        Field::Json,
        Field::Status,
        Field::Connection,
        Field::Sql,
        Field::Params,
        Field::Rows,
        Field::Source,
        Field::MatchPath,
        Field::MatchValue,
        Field::BodyContains,
        Field::Timeout,
        Field::Key,
        Field::Save,
        Field::Expect,
    ];

    fn ix(self) -> usize {
        Field::ALL.iter().position(|f| *f == self).unwrap_or(0)
    }

    /// Label and placeholder.
    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            Field::Name => ("Step name", "Create order"),
            Field::Method => ("Method", "POST"),
            Field::Url => ("URL", "{{base_url}}/orders"),
            Field::Json => ("JSON body", "{\"sku\": \"A-1\", \"qty\": 2}"),
            Field::Status => ("Expected status", "201 (empty: any 2xx)"),
            Field::Connection => ("Connection", "orders-db"),
            Field::Sql => ("SQL", "SELECT status FROM orders WHERE id = $1"),
            Field::Params => ("Params", "{{order_id}} (comma-separated)"),
            Field::Rows => ("Expected rows", "1 (empty: any)"),
            Field::Source => ("Source", "kafka:order-events"),
            Field::MatchPath => ("Match JSON path", "$.order_id"),
            Field::MatchValue => ("Match value", "{{order_id}}"),
            Field::BodyContains => ("Body contains", "OrderCreated"),
            Field::Timeout => ("Timeout (ms)", "10000"),
            Field::Key => ("Key", "order:{{order_id}}"),
            Field::Save => ("Pass to next steps", "order_id = id, total = amount.total"),
            Field::Expect => (
                "Expects",
                "status = \"paid\"; total = 42; note contains gift; id exists",
            ),
        }
    }

    /// Multi-line field.
    pub fn multi(self) -> bool {
        matches!(self, Field::Json | Field::Sql)
    }
}

/// The text of one step, as typed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StepFields {
    /// What the step does.
    pub kind: StepKind,
    /// One text per [`Field::ALL`].
    pub values: [String; 17],
}

impl StepFields {
    /// A field's text.
    pub fn get(&self, f: Field) -> &str {
        self.values[f.ix()].trim()
    }

    /// Set a field's text.
    pub fn set(&mut self, f: Field, v: impl Into<String>) {
        self.values[f.ix()] = v.into();
    }

    fn opt(&self, f: Field) -> Option<String> {
        let v = self.get(f);
        (!v.is_empty()).then(|| v.to_owned())
    }
}

/// `var = path` pairs separated by commas or new lines.
pub fn parse_saves(text: &str) -> Result<Vec<Save>, String> {
    text.split([',', '\n'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (var, path) = p.split_once('=').ok_or_else(|| {
                format!("save `{p}`: write it as name = path (e.g. order_id = id)")
            })?;
            let (var, path) = (var.trim(), path.trim());
            if var.is_empty() || path.is_empty() {
                return Err(format!("save `{p}`: both a name and a path are needed"));
            }
            Ok(Save {
                var: var.to_owned(),
                path: path.to_owned(),
            })
        })
        .collect()
}

/// Checks separated by `;` or new lines: `path = value` (a JSON value, else text;
/// `{{var}}` compares with a saved value), `path contains text`, `path exists`.
pub fn parse_expects(text: &str) -> Result<Vec<Expect>, String> {
    text.split([';', '\n'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            if let Some(path) = p.strip_suffix(" exists") {
                return Ok(Expect {
                    path: Some(path.trim().to_owned()),
                    exists: Some(true),
                    ..Default::default()
                });
            }
            if let Some((path, what)) = p.split_once(" contains ") {
                let path = path.trim();
                return Ok(Expect {
                    path: (!path.is_empty() && path != "*").then(|| path.to_owned()),
                    contains: Some(what.trim().trim_matches('"').to_owned()),
                    ..Default::default()
                });
            }
            let (path, value) = p.split_once('=').ok_or_else(|| {
                format!("expect `{p}`: write path = value, path contains text or path exists")
            })?;
            let (path, value) = (path.trim(), value.trim());
            if path.is_empty() || value.is_empty() {
                return Err(format!("expect `{p}`: both a path and a value are needed"));
            }
            if let Some(var) = value
                .strip_prefix("{{")
                .and_then(|v| v.strip_suffix("}}"))
                .filter(|v| !v.contains('{'))
            {
                return Ok(Expect {
                    path: Some(path.to_owned()),
                    equals_var: Some(var.trim().to_owned()),
                    ..Default::default()
                });
            }
            let equals = serde_json::from_str::<Value>(value)
                .unwrap_or_else(|_| Value::String(value.to_owned()));
            Ok(Expect {
                path: Some(path.to_owned()),
                equals: Some(equals),
                ..Default::default()
            })
        })
        .collect()
}

fn number<T: std::str::FromStr>(f: &StepFields, field: Field) -> Result<Option<T>, String> {
    match f.opt(field) {
        None => Ok(None),
        Some(v) => v
            .parse()
            .map(Some)
            .map_err(|_| format!("{}: `{v}` is not a number", field.label().0)),
    }
}

/// The spec step for what was typed.
pub fn to_step(f: &StepFields) -> Result<Step, String> {
    let saves = parse_saves(f.get(Field::Save))?;
    let expects = parse_expects(f.get(Field::Expect))?;
    let mut s = Step {
        kind: f.kind.spec_type().to_owned(),
        name: f.get(Field::Name).to_owned(),
        save: (!saves.is_empty()).then_some(saves),
        expect: (!expects.is_empty()).then_some(expects),
        ..Default::default()
    };
    match f.kind {
        StepKind::Http => {
            s.method = f.opt(Field::Method).map(|m| m.to_uppercase());
            s.url = f.opt(Field::Url);
            if let Some(body) = f.opt(Field::Json) {
                match serde_json::from_str::<Value>(&body) {
                    Ok(v) => s.json = Some(v),
                    Err(_) => s.body = Some(body),
                }
            }
            s.expect_status = number(f, Field::Status)?;
        }
        StepKind::Db => {
            s.connection = f.opt(Field::Connection);
            s.sql = f.opt(Field::Sql);
            let params: Vec<String> = f
                .get(Field::Params)
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect();
            s.params = (!params.is_empty()).then_some(StepParams::Sql(params));
            s.expect_rows = number(f, Field::Rows)?;
        }
        StepKind::Message => {
            s.connection = f.opt(Field::Connection);
            s.source = f.opt(Field::Source);
            let path = f.opt(Field::MatchPath);
            let value = f.opt(Field::MatchValue);
            let body = f.opt(Field::BodyContains);
            if path.is_some() || value.is_some() || body.is_some() {
                s.matcher = Some(MatchSpec {
                    json_path: path,
                    // A `{{var}}` (or a number) is compared as raw JSON; other text as a string.
                    json_value: value.clone().filter(|v| {
                        v.starts_with("{{") || serde_json::from_str::<Value>(v).is_ok()
                    }),
                    equals: value
                        .filter(|v| {
                            !v.starts_with("{{") && serde_json::from_str::<Value>(v).is_err()
                        })
                        .map(Value::String),
                    body_contains: body,
                    key: None,
                });
            }
            s.timeout_ms = number(f, Field::Timeout)?;
        }
        StepKind::Redis => {
            s.connection = f.opt(Field::Connection);
            s.key = f.opt(Field::Key);
        }
    }
    Ok(s)
}

/// The whole spec: `parent` folder (collection-relative) + the new folder's `name`.
pub fn to_spec(parent: &str, name: &str, steps: &[StepFields]) -> Result<CrossTestSpec, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Give the test a name".into());
    }
    let slug = rigel_model::fs::slugify(name);
    let folder = if parent.trim_matches('/').is_empty() {
        slug
    } else {
        format!("{}/{slug}", parent.trim_matches('/'))
    };
    Ok(CrossTestSpec {
        folder,
        name: Some(name.to_owned()),
        steps: steps.iter().map(to_step).collect::<Result<_, _>>()?,
    })
}

/// The steps as the missing-value check sees them: the `{{names}}` each uses (every field
/// but its name and "Pass to next steps") and the names it passes to the next steps.
pub fn flow_steps(steps: &[StepFields]) -> Vec<FlowStep> {
    steps
        .iter()
        .map(|f| {
            let mut uses = BTreeSet::new();
            for field in f.kind.fields() {
                if !matches!(field, Field::Name | Field::Save) {
                    rigel_model::env::placeholders(f.get(*field), &mut uses);
                }
            }
            FlowStep {
                name: f.get(Field::Name).to_owned(),
                uses,
                passes: parse_saves(f.get(Field::Save))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| s.var)
                    .collect(),
            }
        })
        .collect()
}

/// Write the test (the same code path as MCP `create_cross_test`). `Ok`: the written
/// paths; `Err`: why nothing was written.
pub fn write(root: &Path, spec: &CrossTestSpec) -> Result<Vec<String>, String> {
    match rigel_assure::author::create_cross_test(root, spec) {
        Ok(v) => Ok(v["collection_paths"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| p.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()),
        Err(v) => Err(match v.get("problems").and_then(Value::as_array) {
            Some(ps) if !ps.is_empty() => ps
                .iter()
                .map(|p| {
                    format!(
                        "{}: {}",
                        p.get("file").and_then(Value::as_str).unwrap_or(""),
                        p.get("message").and_then(Value::as_str).unwrap_or("")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
            _ => v
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("not written")
                .to_owned(),
        }),
    }
}

// ------------------------------------------------------------------ UI state

/// One step's inputs.
pub struct StepUi {
    /// What the step does.
    pub kind: StepKind,
    /// One input per [`Field::ALL`].
    pub inputs: Vec<Entity<InputState>>,
}

/// The open wizard.
pub struct Wizard {
    /// Collection root.
    pub root: PathBuf,
    /// Folder the test goes in (collection-relative, empty: the root).
    pub parent: String,
    /// The test's name (its folder is the slug).
    pub name: Entity<InputState>,
    /// The steps.
    pub steps: Vec<StepUi>,
    /// HTTP items of the collection: (path, name, method, url), offered as step sources.
    pub items: Vec<(String, String, String, String)>,
    /// Connection names: (name, family folder).
    pub conns: Vec<(String, String)>,
    /// The step whose "Use a saved request" list is open.
    pub picking: Option<usize>,
    /// Why the last write failed.
    pub error: Option<String>,
    /// Names a step uses that nothing gives a value (checked before Create writes).
    pub unset: Vec<Unset>,
    /// The steps list's scroll ("Pick a step to pass it" scrolls to a step).
    pub scroll: gpui::ScrollHandle,
    _subs: Vec<Subscription>,
}

impl Wizard {
    /// What was typed, per step.
    pub fn fields(&self, cx: &gpui::App) -> Vec<StepFields> {
        self.steps
            .iter()
            .map(|s| {
                let mut f = StepFields {
                    kind: s.kind,
                    ..Default::default()
                };
                for (i, input) in s.inputs.iter().enumerate() {
                    f.set(Field::ALL[i], input.read(cx).value().to_string());
                }
                f
            })
            .collect()
    }

    /// The spec for what was typed.
    pub fn spec(&self, cx: &gpui::App) -> Result<CrossTestSpec, String> {
        to_spec(&self.parent, &self.name.read(cx).value(), &self.fields(cx))
    }
}

/// Connection names in the project around `root`: (name, family folder).
fn list_connections(root: &Path) -> Vec<(String, String)> {
    let project = rigel_model::project::find_project(root).unwrap_or_else(|| root.to_path_buf());
    let mut out = Vec::new();
    for fam in ["databases", "messaging"] {
        let dir = project
            .join(rigel_model::project::CONNECTIONS_DIR)
            .join(fam);
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .collect();
        names.sort();
        out.extend(names.into_iter().map(|n| (n, fam.to_owned())));
    }
    out
}

impl AppView {
    fn wizard_input(
        &self,
        f: Field,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let input = cx.new(|cx| {
            let st = InputState::new(window, cx).placeholder(f.label().1);
            if f.multi() { st.multi_line(true) } else { st }
        });
        let sub = cx.subscribe(&input, |_this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        (input, sub)
    }

    fn wizard_step(
        &self,
        kind: StepKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (StepUi, Vec<Subscription>) {
        let mut inputs = Vec::new();
        let mut subs = Vec::new();
        for f in Field::ALL {
            let (i, s) = self.wizard_input(f, window, cx);
            inputs.push(i);
            subs.push(s);
        }
        (StepUi { kind, inputs }, subs)
    }

    /// Open the wizard for a new cross test in folder `parent` of the open collection.
    pub(crate) fn open_cross_wizard(
        &mut self,
        parent: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = self.ws.as_ref() else {
            self.toast("Open a project first", cx);
            return;
        };
        let root = ws.root.clone();
        let items = ws
            .index
            .requests()
            .into_iter()
            .filter(|r| {
                let m = r.method.to_ascii_uppercase();
                ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"].contains(&m.as_str())
            })
            .take(200)
            .map(|r| {
                (
                    r.path.clone(),
                    r.name.clone(),
                    r.method.clone(),
                    r.url.clone(),
                )
            })
            .collect();
        let name =
            cx.new(|cx| InputState::new(window, cx).placeholder("Checkout creates an order"));
        let mut subs = vec![
            cx.subscribe(&name, |_this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        let (first, s) = self.wizard_step(StepKind::Http, window, cx);
        subs.extend(s);
        self.assure.wizard = Some(Wizard {
            conns: list_connections(&root),
            root,
            parent,
            name,
            steps: vec![first],
            items,
            picking: None,
            error: None,
            unset: Vec::new(),
            scroll: gpui::ScrollHandle::new(),
            _subs: subs,
        });
        cx.notify();
    }

    /// Close the wizard (Esc). True when it was open.
    pub(crate) fn close_cross_wizard(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.assure.wizard.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    fn wizard_add_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (step, subs) = self.wizard_step(StepKind::Db, window, cx);
        if let Some(w) = self.assure.wizard.as_mut()
            && w.steps.len() < 50
        {
            w.steps.push(step);
            w._subs.extend(subs);
        }
        cx.notify();
    }

    fn wizard_set(
        &mut self,
        step: usize,
        f: Field,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self
            .assure
            .wizard
            .as_ref()
            .and_then(|w| w.steps.get(step))
            .map(|s| s.inputs[f.ix()].clone())
        else {
            return;
        };
        input.update(cx, |s, cx| s.set_value(value, window, cx));
        cx.notify();
    }

    fn wizard_use_item(
        &mut self,
        step: usize,
        item: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((path, name, method, url)) = self
            .assure
            .wizard
            .as_ref()
            .and_then(|w| w.items.get(item))
            .cloned()
        else {
            return;
        };
        let body = self
            .ws
            .as_ref()
            .and_then(|ws| rigel_workspace::load_request(&ws.root.join(&path)).ok())
            .and_then(|r| match r.body {
                rigel_model::Body::Json { text } => Some(text),
                _ => None,
            })
            .unwrap_or_default();
        self.wizard_set(step, Field::Name, name, window, cx);
        self.wizard_set(step, Field::Method, method.to_uppercase(), window, cx);
        self.wizard_set(step, Field::Url, url, window, cx);
        self.wizard_set(step, Field::Json, body, window, cx);
        if let Some(w) = self.assure.wizard.as_mut() {
            w.picking = None;
        }
        cx.notify();
    }

    /// Names the wizard's steps use that no earlier step passes and the active
    /// environment does not define.
    fn wizard_unset(&self, cx: &gpui::App) -> Vec<Unset> {
        let Some(w) = self.assure.wizard.as_ref() else {
            return Vec::new();
        };
        let env = self
            .ws
            .as_ref()
            .and_then(|ws| ws.active_env.and_then(|i| ws.envs.get(i)));
        let defined =
            |k: &str| env.is_some_and(|e| e.variables.iter().any(|v| v.enabled && v.key == k));
        crate::panels::env::flow::unset_values(&flow_steps(&w.fields(cx)), defined)
    }

    /// "Pick a step to pass it": scroll to step `step` (0-based) and focus its "Pass to
    /// next steps" field.
    fn wizard_focus_save(&mut self, step: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(w) = self.assure.wizard.as_ref() else {
            return;
        };
        w.scroll.scroll_to_item(step);
        if let Some(input) = w
            .steps
            .get(step)
            .map(|s| s.inputs[Field::Save.ix()].clone())
        {
            input.update(cx, |st, cx| st.focus(window, cx));
        }
        cx.notify();
    }

    /// Create: check for values nothing gives first (unless `anyway`), then write.
    fn wizard_create_checked(&mut self, anyway: bool, cx: &mut Context<Self>) {
        if !anyway {
            let unset = self.wizard_unset(cx);
            if let Some(w) = self.assure.wizard.as_mut() {
                w.unset = unset;
                if !w.unset.is_empty() {
                    cx.notify();
                    return;
                }
            }
        }
        self.wizard_create(cx);
    }

    fn wizard_create(&mut self, cx: &mut Context<Self>) {
        let Some(w) = self.assure.wizard.as_ref() else {
            return;
        };
        let root = w.root.clone();
        let res = w
            .spec(cx)
            .and_then(|spec| write(&root, &spec).map(|p| (spec, p)));
        match res {
            Ok((spec, paths)) => {
                self.assure.wizard = None;
                self.toast(
                    format!(
                        "Cross test written: {} ({} files)",
                        spec.folder,
                        paths.len()
                    ),
                    cx,
                );
                self.revalidate(cx);
            }
            Err(e) => {
                if let Some(w) = self.assure.wizard.as_mut() {
                    w.error = Some(e);
                }
            }
        }
        cx.notify();
    }

    /// The wizard dialog.
    pub(crate) fn render_cross_wizard(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // "Add to environment" opens the environment editor: the wizard waits (state kept)
        // until it closes.
        if self.env_panel.editor.is_some() {
            return None;
        }
        let w = self.assure.wizard.as_ref()?;
        let p = pal(cx);
        let preview = w
            .spec(cx)
            .and_then(|spec| rigel_assure::author::preview(&w.root, &spec));
        let field_row = |id: (&'static str, usize), f: Field, input: &Entity<InputState>| {
            let (label, _) = f.label();
            crate::qa::idiv(id)
                .flex()
                .items_start()
                .gap(s(8.))
                .child(
                    div()
                        .w(s(120.))
                        .flex_none()
                        .pt(s(5.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(s(6.))
                        .rounded(s(radius::M))
                        .border_1()
                        .border_color(p.c(p.border))
                        .bg(p.c(p.bg))
                        .when(f.multi(), |d| d.h(s(60.)))
                        .child(
                            Input::new(input)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false),
                        ),
                )
        };
        let chip = move |id: (&'static str, usize), text: String| {
            crate::qa::idiv(id)
                .px(s(6.))
                .py(s(1.))
                .rounded(s(radius::S))
                .border_1()
                .border_color(p.c(p.border))
                .cursor_pointer()
                .text_size(s(font::XS))
                .text_color(p.c(p.muted))
                .hover(move |h| h.bg(p.c(p.raised)))
                .child(text)
        };
        let mut steps = Vec::new();
        for (si, st) in w.steps.iter().enumerate() {
            let kinds = StepKind::ALL.iter().enumerate().map(|(ki, k)| {
                let on = *k == st.kind;
                let k = *k;
                crate::qa::idiv(("xw-kind", si * 10 + ki))
                    .px(s(8.))
                    .py(s(2.))
                    .rounded(s(radius::S))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .map(|d| {
                        if on {
                            d.bg(p.c(p.accent)).text_color(p.c(p.on_accent))
                        } else {
                            d.text_color(p.c(p.muted))
                                .hover(move |h| h.bg(p.c(p.raised)))
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(s) = this
                            .assure
                            .wizard
                            .as_mut()
                            .and_then(|w| w.steps.get_mut(si))
                        {
                            s.kind = k;
                        }
                        cx.notify();
                    }))
                    .child(k.label())
            });
            let mut rows = Vec::new();
            for (fi, f) in st.kind.fields().iter().enumerate() {
                rows.push(
                    field_row(("xw-field", si * 100 + fi), *f, &st.inputs[f.ix()])
                        .into_any_element(),
                );
                if *f == Field::Connection {
                    let fam = if st.kind == StepKind::Message {
                        "messaging"
                    } else {
                        "databases"
                    };
                    let chips = w
                        .conns
                        .iter()
                        .filter(|(_, f)| f == fam)
                        .enumerate()
                        .map(|(ci, (n, _))| {
                            let n2 = n.clone();
                            chip(("xw-conn", si * 100 + ci), n.clone()).on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.wizard_set(si, Field::Connection, n2.clone(), window, cx)
                                },
                            ))
                        })
                        .collect::<Vec<_>>();
                    if !chips.is_empty() {
                        rows.push(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(s(4.))
                                .pl(s(128.))
                                .children(chips)
                                .into_any_element(),
                        );
                    }
                }
            }
            let picking = w.picking == Some(si) && st.kind == StepKind::Http;
            let picker = picking.then(|| {
                div().flex().flex_wrap().gap(s(4.)).children(
                    w.items
                        .iter()
                        .take(40)
                        .enumerate()
                        .map(|(ii, (_, n, m, _))| {
                            chip(
                                ("xw-item", si * 1000 + ii),
                                format!("{} {n}", m.to_uppercase()),
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| this.wizard_use_item(si, ii, window, cx),
                            ))
                        }),
                )
            });
            let n_steps = w.steps.len();
            steps.push(
                crate::qa::idiv(("xw-step", si))
                    .flex()
                    .flex_col()
                    .gap(s(6.))
                    .p(s(10.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.border))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(6.))
                            .child(
                                div()
                                    .text_size(s(font::M))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("Step {}", si + 1)),
                            )
                            .children(kinds)
                            .child(div().flex_1())
                            .when(st.kind == StepKind::Http && !w.items.is_empty(), |d| {
                                d.child(
                                    chip(("xw-pick", si), "Use a saved request…".into()).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            if let Some(w) = this.assure.wizard.as_mut() {
                                                w.picking = (w.picking != Some(si)).then_some(si);
                                            }
                                            cx.notify();
                                        }),
                                    ),
                                )
                            })
                            .when(n_steps > 1, |d| {
                                d.child(
                                    crate::qa::idiv(("xw-remove", si))
                                        .cursor_pointer()
                                        .child(icon("x", 13.0, p.c(p.faint)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(w) = this.assure.wizard.as_mut()
                                                && si < w.steps.len()
                                            {
                                                w.steps.remove(si);
                                                w.picking = None;
                                            }
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .children(picker)
                    .children(rows)
                    .into_any_element(),
            );
        }
        let (preview_el, can_write) = match &preview {
            Ok(sum) => (
                div()
                    .flex()
                    .flex_col()
                    .gap(s(2.))
                    .children(crate::assure_ui::summary_rows(sum, p))
                    .into_any_element(),
                true,
            ),
            Err(e) => (
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(e.clone())
                    .into_any_element(),
                false,
            ),
        };
        // Values nothing gives (checked on Create): one line each, with the two fixes.
        let small = move |id: (&'static str, usize), text: &'static str| {
            button(id, text, None, BtnKind::Secondary, BtnSize::Sm, false, p)
        };
        let unset_box = (!w.unset.is_empty()).then(|| {
            let rows = w.unset.iter().enumerate().map(|(i, u)| {
                let name = u.name.clone();
                let before = u.step.checked_sub(2);
                crate::qa::idiv(("xw-unset", i))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(div().flex_1().child(u.message()))
                    .child(
                        small(("xw-unset-env", i), "Add to environment").on_click(cx.listener(
                            move |this, _, window, cx| this.create_variable(&name, window, cx),
                        )),
                    )
                    .children(before.map(|si| {
                        small(("xw-unset-step", i), "Pick a step to pass it").on_click(cx.listener(
                            move |this, _, window, cx| this.wizard_focus_save(si, window, cx),
                        ))
                    }))
            });
            crate::qa::idiv("xw-unset")
                .flex()
                .flex_col()
                .gap(s(6.))
                .p(s(8.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.err).opacity(0.6))
                .bg(p.c(p.err).opacity(0.06))
                .text_size(s(font::S))
                .text_color(p.c(p.text))
                .children(rows)
                .child(div().flex().justify_end().child(
                    small(("xw-create-anyway", 0), "Create anyway").on_click(
                        cx.listener(|this, _, _, cx| this.wizard_create_checked(true, cx)),
                    ),
                ))
        });
        let where_ = if w.parent.is_empty() {
            "the folder root".to_owned()
        } else {
            format!("`{}`", w.parent)
        };
        let card = crate::qa::idiv("xw-dialog")
            .flex()
            .flex_col()
            .gap(s(10.))
            .w(s(780.))
            .max_w_full()
            .max_h(gpui::relative(0.9))
            .p(s(18.))
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .child(icon("waypoints", 18.0, p.c(p.accent)))
                    .child(
                        div()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("New cross test"),
                    ),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(format!(
                        "A folder of numbered steps in {where_}, with Python checks you can read \
                         and edit. A value a step passes to the next steps is {{{{name}}}} in \
                         later steps."
                    )),
            )
            .child(field_row(("xw-name", 0), Field::Name, &w.name).into_any_element())
            .child(
                crate::qa::idiv("xw-body")
                    .flex()
                    .flex_col()
                    .gap(s(8.))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&w.scroll)
                    .children(steps)
                    .child(
                        div().child(
                            button(
                                "xw-add",
                                "Add step",
                                Some("plus"),
                                BtnKind::Secondary,
                                BtnSize::Sm,
                                false,
                                p,
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.wizard_add_step(window, cx)),
                            ),
                        ),
                    )
                    .child(
                        div()
                            .pt(s(6.))
                            .text_size(s(font::S))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("What this test will check"),
                    )
                    .child(crate::qa::idiv("xw-preview").child(preview_el)),
            )
            .children(unset_box)
            .children(w.error.clone().map(|e| {
                crate::qa::idiv("xw-error")
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(e)
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(s(8.))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .gap(s(6.))
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(kbd("Esc", p))
                            .child("cancels"),
                    )
                    .child(
                        button(
                            "xw-cancel",
                            "Cancel",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_cross_wizard(cx);
                        })),
                    )
                    .child(
                        button(
                            "xw-create",
                            "Create test",
                            Some("check"),
                            BtnKind::Primary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .when(!can_write, |b| b.opacity(0.5))
                        .on_click(
                            cx.listener(|this, _, _, cx| this.wizard_create_checked(false, cx)),
                        ),
                    ),
            );
        Some(
            deferred(
                crate::qa::idiv("xw-overlay")
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .occlude()
                    .bg(gpui::black().opacity(0.35))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(s(16.))
                    .child(card),
            )
            .with_priority(57)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http(name: &str) -> StepFields {
        let mut f = StepFields::default();
        f.set(Field::Name, name);
        f.set(Field::Method, "post");
        f.set(Field::Url, "{{base_url}}/orders");
        f.set(Field::Json, "{\"sku\": \"A-1\"}");
        f.set(Field::Status, "201");
        f.set(Field::Save, "order_id = id");
        f
    }

    fn db() -> StepFields {
        let mut f = StepFields {
            kind: StepKind::Db,
            ..Default::default()
        };
        f.set(Field::Name, "Order row");
        f.set(Field::Connection, "orders-db");
        f.set(Field::Sql, "SELECT status, total FROM orders WHERE id = $1");
        f.set(Field::Params, "{{order_id}}");
        f.set(Field::Rows, "1");
        f.set(
            Field::Expect,
            "status = \"NEW\"; total = 42; id = {{order_id}}",
        );
        f
    }

    fn msg() -> StepFields {
        let mut f = StepFields {
            kind: StepKind::Message,
            ..Default::default()
        };
        f.set(Field::Name, "Order event");
        f.set(Field::Source, "kafka:order-events");
        f.set(Field::Connection, "events");
        f.set(Field::MatchPath, "$.order_id");
        f.set(Field::MatchValue, "{{order_id}}");
        f.set(Field::Timeout, "5000");
        f.set(Field::Expect, "type = OrderCreated");
        f
    }

    fn files(dir: &Path) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    out.push((
                        p.strip_prefix(dir).unwrap().display().to_string(),
                        std::fs::read_to_string(&p).unwrap(),
                    ));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn typed_fields_become_the_mcp_spec() {
        let spec = to_spec(
            "flows",
            "Checkout order",
            &[http("Create order"), db(), msg()],
        )
        .unwrap();
        assert_eq!(spec.folder, "flows/checkout-order");
        let s = &spec.steps;
        assert_eq!(s[0].method.as_deref(), Some("POST"));
        assert_eq!(s[0].json, Some(serde_json::json!({"sku": "A-1"})));
        assert_eq!(s[0].save.as_ref().unwrap()[0].var, "order_id");
        let e = s[1].expect.as_ref().unwrap();
        assert_eq!(e[0].equals, Some(serde_json::json!("NEW")));
        assert_eq!(e[1].equals, Some(serde_json::json!(42)));
        assert_eq!(e[2].equals_var.as_deref(), Some("order_id"));
        let m = s[2].matcher.as_ref().unwrap();
        assert_eq!(m.json_value.as_deref(), Some("{{order_id}}"));
        assert_eq!(s[2].timeout_ms, Some(5000));
        assert!(to_spec("", "", &[]).is_err());
        assert!(parse_expects("just words").is_err());
    }

    #[test]
    fn steps_pass_values_and_unset_ones_are_named() {
        assert_eq!(Field::Save.label().0, "Pass to next steps");
        // Step 1 passes order_id; step 2 uses it; step 3 uses a name nothing gives.
        let mut third = msg();
        third.set(Field::MatchValue, "{{shipment_id}}");
        let steps = flow_steps(&[http("Create order"), db(), third]);
        assert!(steps[0].passes.contains("order_id"));
        assert!(steps[1].uses.contains("order_id"));
        let unset = crate::panels::env::flow::unset_values(&steps, |k| k == "base_url");
        assert_eq!(
            crate::panels::env::flow::unset_message(&unset),
            "`shipment_id` is used in step 3 but nothing gives it a value"
        );
        // Without step 1's "Pass to next steps", step 2's order_id has no value.
        let mut first = http("Create order");
        first.set(Field::Save, "");
        let unset = crate::panels::env::flow::unset_values(&flow_steps(&[first, db()]), |k| {
            k == "base_url"
        });
        assert_eq!(
            unset[0].message(),
            "`order_id` is used in step 2 but nothing gives it a value"
        );
    }

    /// The wizard writes exactly what MCP `create_cross_test` writes for the same spec.
    #[test]
    fn wizard_writes_the_same_files_as_create_cross_test() {
        let make = || {
            let d = tempfile::tempdir().unwrap();
            std::fs::write(d.path().join("rigel.toml"), "name = \"c\"\nformat = 1\n").unwrap();
            d
        };
        let (a, b) = (make(), make());
        let steps = [http("Create order"), db(), msg()];
        let spec = to_spec("", "Checkout", &steps).unwrap();
        let written = write(a.path(), &spec).unwrap();
        assert_eq!(written.len(), 3, "{written:?}");
        // The MCP path: the JSON a client sends, deserialized into the shared spec type.
        let json = serde_json::json!({
            "folder": "checkout",
            "name": "Checkout",
            "steps": [
                {"type": "http", "name": "Create order", "method": "POST",
                 "url": "{{base_url}}/orders", "json": {"sku": "A-1"}, "expect_status": 201,
                 "save": [{"var": "order_id", "path": "id"}]},
                {"type": "db", "name": "Order row", "connection": "orders-db",
                 "sql": "SELECT status, total FROM orders WHERE id = $1",
                 "params": ["{{order_id}}"], "expect_rows": 1,
                 "expect": [{"path": "status", "equals": "NEW"}, {"path": "total", "equals": 42},
                            {"path": "id", "equals_var": "order_id"}]},
                {"type": "message", "name": "Order event", "source": "kafka:order-events",
                 "connection": "events", "timeout_ms": 5000,
                 "match": {"json_path": "$.order_id", "json_value": "{{order_id}}"},
                 "expect": [{"path": "type", "equals": "OrderCreated"}]}
            ]
        });
        let mcp: CrossTestSpec = serde_json::from_value(json).unwrap();
        assert_eq!(mcp, spec);
        rigel_assure::author::create_cross_test(b.path(), &mcp).unwrap();
        assert_eq!(files(a.path()), files(b.path()));
    }
}
