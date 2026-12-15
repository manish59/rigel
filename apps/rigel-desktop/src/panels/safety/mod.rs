//! Safety window: policy, workspace trust, secret references, secret scan,
//! plugins and cached OAuth tokens. One sheet with a tab per area; the logic
//! lives in `policy`, `secrets` and `scan` (pure, tested), the screens in
//! `view_*`.
//!
//! The view lives for the whole session (like the Inbox) so a send blocked by
//! policy can leave its prompt here for the Policy tab to show.

mod app;
pub(crate) mod connect;
mod demo;
pub(crate) mod policy;
pub mod scan;
pub mod secrets;
#[cfg(test)]
mod tests;
mod view_plugins;
mod view_policy;
mod view_scan;
mod view_secrets;
mod view_tokens;
mod view_trust;

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, IntoElement, SharedString, Window, div,
};
use gpui_component::input::{Input, InputState};
use rigel_engine::auth::TokenCache;

pub use self::policy::{BlockRow, apply_run_safety, blocks, enforced, guard};
use crate::exec::runtime;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, empty_state_i, icon_btn, segmented};

/// The areas of the window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    /// Policy rules, explain a run, approvals.
    Policy,
    /// Trusted folders.
    Trust,
    /// Secret references.
    Secrets,
    /// Secret scan.
    Scan,
    /// Plugin manager.
    Plugins,
    /// Cached OAuth tokens.
    Tokens,
}

impl Section {
    const ALL: [Section; 6] = [
        Section::Policy,
        Section::Trust,
        Section::Secrets,
        Section::Scan,
        Section::Plugins,
        Section::Tokens,
    ];

    fn label(self) -> &'static str {
        match self {
            Section::Policy => "Policy",
            Section::Trust => "Trusted folders",
            Section::Secrets => "Secrets",
            Section::Scan => "Secret scan",
            Section::Plugins => "Plugins",
            Section::Tokens => "OAuth tokens",
        }
    }

    /// Name used by `RIGEL_OPEN_TOOL`.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "safety" | "policy" => Section::Policy,
            "trust" => Section::Trust,
            "secrets" => Section::Secrets,
            "scan" => Section::Scan,
            "plugins" => Section::Plugins,
            "oauth-tokens" | "tokens" => Section::Tokens,
            _ => return None,
        })
    }
}

/// What the app tells the window about the open collection.
#[derive(Clone, Default)]
pub struct Ctx {
    /// Collection root.
    pub root: Option<PathBuf>,
    /// Collection name.
    pub collection: Option<String>,
    /// The collection is trusted (full mode).
    pub trusted: bool,
    /// Active environment.
    pub env: Option<String>,
    /// All environment names.
    pub envs: Vec<String>,
    /// The app's OAuth token cache.
    pub tokens: Option<Arc<TokenCache>>,
}

/// What the window asks of the app.
pub enum SafetyEvent {
    /// Close the window.
    Close,
    /// Trust for the open collection may have changed: re-read it.
    TrustChanged,
    /// Send the active request again with confirmations approved.
    ApproveAndResend,
}

/// A one-line result, `true` when it is an error.
pub(crate) type Note = Option<(String, bool)>;

/// The Safety window.
pub struct SafetyView {
    section: Section,
    ctx: Ctx,
    policy: view_policy::State,
    trust: view_trust::State,
    secrets: view_secrets::State,
    scan: view_scan::State,
    plugins: view_plugins::State,
    tokens: view_tokens::State,
    /// The next send is approved (set by the enforcement prompt, taken by the app).
    approve_next: bool,
    /// The Policy tab must re-read its file on the next render (opened by a block).
    stale: bool,
}

impl EventEmitter<SafetyEvent> for SafetyView {}

impl SafetyView {
    /// Create the (empty) window state.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            section: Section::Policy,
            ctx: Ctx::default(),
            policy: view_policy::State::new(window, cx),
            trust: view_trust::State::default(),
            secrets: view_secrets::State::new(window, cx),
            scan: view_scan::State::new(window, cx),
            plugins: view_plugins::State::default(),
            tokens: view_tokens::State::default(),
            approve_next: false,
            stale: false,
        }
    }

    /// Show `section` for the collection described by `ctx`.
    pub fn open(
        &mut self,
        section: Section,
        ctx: Ctx,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ctx = ctx;
        self.show(section, window, cx);
    }

    /// Switch to `section` and refresh what it shows.
    pub fn show(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.section = section;
        self.stale = false;
        self.forget();
        match section {
            Section::Policy => self.load_policy(window, cx),
            Section::Trust => self.load_trust(cx),
            Section::Secrets => self.load_secrets(window, cx),
            Section::Scan => {}
            Section::Plugins => self.load_plugins(cx),
            Section::Tokens => self.load_tokens(cx),
        }
        cx.notify();
    }

    /// Keep the context current (the trust state may change under the window).
    pub fn set_ctx(&mut self, ctx: Ctx, cx: &mut Context<Self>) {
        self.ctx = ctx;
        cx.notify();
    }

    /// A send was blocked: show why in the Policy tab.
    pub fn show_block(&mut self, rows: Vec<BlockRow>, cx: &mut Context<Self>) {
        self.section = Section::Policy;
        self.policy.block = rows;
        self.stale = true;
        cx.notify();
    }

    /// The sends the policy refused, for tests.
    #[cfg(test)]
    pub fn block_rows(&self) -> &[BlockRow] {
        &self.policy.block
    }

    /// True once if the user approved the blocked send.
    pub fn take_approval(&mut self) -> bool {
        std::mem::take(&mut self.approve_next)
    }

    /// Run `job` on a blocking thread, then `done` on the UI thread.
    fn blocking<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let h = runtime().spawn_blocking(job);
        cx.spawn(async move |this, cx| {
            if let Ok(v) = h.await {
                this.update(cx, |t, cx| done(t, v, cx)).ok();
            }
        })
        .detach();
    }

    /// Run the future `fut` on the tokio runtime, then `done` on the UI thread.
    fn spawn_async<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        fut: impl std::future::Future<Output = T> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let h = runtime().spawn(fut);
        cx.spawn(async move |this, cx| {
            if let Ok(v) = h.await {
                this.update(cx, |t, cx| done(t, v, cx)).ok();
            }
        })
        .detach();
    }
}

// ---- shared widgets -----------------------------------------------------------

/// A bordered single-line text box: 32 px high, definite width (`None` fills).
pub(crate) fn field_box(p: Palette, e: &Entity<InputState>, w: Option<f32>) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .flex_none()
        .h(s(32.))
        .when_some(w, |d, w| d.w(s(w)))
        .when(w.is_none(), |d| d.flex_1().min_w_0())
        .px(s(8.))
        .rounded(s(radius::M))
        .bg(p.c(p.panel))
        .border_1()
        .border_color(p.c(p.border))
        .text_size(s(font::M))
        .child(
            Input::new(e)
                .appearance(false)
                .bordered(false)
                .focus_bordered(false),
        )
}

/// Uppercase caption above a control.
pub(crate) fn caption(text: &str, p: Palette) -> gpui::Div {
    div()
        .text_size(s(font::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.faint))
        .child(text.to_uppercase())
}

/// A text input state with a placeholder and an initial value.
pub(crate) fn input(
    window: &mut Window,
    cx: &mut gpui::App,
    placeholder: &str,
    value: &str,
) -> Entity<InputState> {
    let (ph, v) = (placeholder.to_owned(), value.to_owned());
    cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(v))
}

/// A text input whose text is hidden.
pub(crate) fn secret_input(
    window: &mut Window,
    cx: &mut gpui::App,
    placeholder: &str,
) -> Entity<InputState> {
    let ph = placeholder.to_owned();
    cx.new(|cx| InputState::new(window, cx).placeholder(ph).masked(true))
}

/// Current text of an input.
pub(crate) fn text(e: &Entity<InputState>, cx: &gpui::App) -> String {
    e.read(cx).value().to_string()
}

/// Replace the text of an input.
pub(crate) fn set_text(
    e: &Entity<InputState>,
    value: &str,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let v = value.to_owned();
    e.update(cx, |s, cx| s.set_value(v, window, cx));
}

/// A one-line status message: green when fine, red on error.
pub(crate) fn note_line(note: &Note, p: Palette) -> Option<AnyElement> {
    note.as_ref().map(|(m, err)| {
        div()
            .flex()
            .items_center()
            .gap(s(6.))
            .text_size(s(font::S))
            .text_color(p.c(if *err { p.err } else { p.ok }))
            .child(crate::ui::icon(
                if *err { "circle-x" } else { "circle-check" },
                14.0,
                p.c(if *err { p.err } else { p.ok }),
            ))
            .child(SharedString::from(m.clone()))
            .into_any_element()
    })
}

/// A table header cell of fixed (`Some`) or flexible width.
pub(crate) fn th(text: &str, w: Option<f32>, p: Palette) -> gpui::Div {
    div()
        .when_some(w, |d, w| d.w(s(w)).flex_none())
        .when(w.is_none(), |d| d.flex_1().min_w_0())
        .child(caption(text, p))
}

/// A table cell of fixed (`Some`) or flexible width.
pub(crate) fn td(w: Option<f32>) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(s(6.))
        .overflow_hidden()
        .when_some(w, |d, w| d.w(s(w)).flex_none())
        .when(w.is_none(), |d| d.flex_1().min_w_0())
        .text_size(s(font::M))
}

/// A small secondary button.
pub(crate) fn small_btn(
    id: impl Into<gpui::ElementId>,
    label: &str,
    icon_name: Option<&str>,
    kind: BtnKind,
    p: Palette,
) -> gpui::Stateful<gpui::Div> {
    button(id, label, icon_name, kind, BtnSize::Sm, false, p)
}

impl Render for SafetyView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        if std::mem::take(&mut self.stale) {
            self.load_policy(window, cx);
        }
        let cur = Section::ALL
            .iter()
            .position(|x| *x == self.section)
            .unwrap_or(0);
        let labels: Vec<&str> = Section::ALL.iter().map(|x| x.label()).collect();
        let this = cx.entity();
        let tabs = segmented("safety-tabs", &labels, cur, p, move |i, w, cx| {
            this.update(cx, |v, cx| v.show(Section::ALL[i], w, cx));
        });
        let body = match self.section {
            Section::Policy => self.render_policy(p, window, cx),
            Section::Trust => self.render_trust(p, window, cx),
            Section::Secrets => self.render_secrets(p, window, cx),
            Section::Scan => self.render_scan(p, window, cx),
            Section::Plugins => self.render_plugins(p, window, cx),
            Section::Tokens => self.render_tokens(p, window, cx),
        };
        crate::qa::idiv("safety")
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(p.c(p.bg))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(s(12.))
                    .h(s(44.))
                    .px(s(14.))
                    .bg(p.c(p.chrome))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .child(crate::ui::icon("shield-check", 16.0, p.c(p.muted)))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Safety"),
                    )
                    .child(tabs)
                    .child(div().flex_1())
                    .child(
                        icon_btn("safety-close", "@x", "Close (Esc)", p)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SafetyEvent::Close))),
                    ),
            )
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
    }
}

/// Centered "open a collection" state for sections that need one.
pub(crate) fn needs_collection(what: &str, p: Palette) -> AnyElement {
    empty_state_i(
        "folder-open",
        "No project open",
        &format!("Open a project to {what}."),
        None,
        p,
    )
    .into_any_element()
}
