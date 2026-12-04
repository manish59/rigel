//! Authorization panel: a type picker (Inherit, None and every
//! `rigel_model::Auth` scheme) with one form per scheme.
//!
//! Form logic lives in `auth/form.rs` and inherit resolution in
//! `auth/inherit.rs` (both unit tested); this file is the thin gpui view.
//! Switching type keeps the previous scheme's values in memory until the tab
//! (and so this entity) closes.

use std::collections::{HashMap, HashSet};

use gpui::prelude::*;
use gpui::{AnyView, App, Context, Entity, IntoElement, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_model::Auth;

use super::{PanelCtx, PanelDef};
use crate::model::{Draft, DraftEvent, Segment, var_segments};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::icon_btn;

mod fetch;
pub(crate) mod form;
mod inherit;

use form::{FieldKind, FieldSpec, KINDS, Kind};

/// Width of the label column in the auth form.
const LABEL_W: f32 = 150.0;
/// Maximum width of a field in the auth form.
const FIELD_MAX_W: f32 = 460.0;
/// Width of the scheme select and its menu.
const PICKER_W: f32 = 260.0;
// `chain_for` is for whoever knows the request path (wired by the lead).
pub use inherit::{Ancestor, chain_for, resolve};

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "auth",
    title: "Authorization",
    badge: |r| {
        (!r.auth.is_inherit() && !matches!(r.auth, rigel_model::Auth::None)).then(|| "•".to_owned())
    },
    build,
};

fn build(ctx: &PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
    let draft = ctx.draft.clone();
    let (root, src) = (ctx.root.clone(), ctx.src.clone());
    cx.new(|cx| {
        let mut panel = AuthPanel::new(draft, window, cx);
        panel.load_inherit_chain(root, src, cx);
        panel
    })
    .into()
}

/// State of the OAuth 2.0 "Get new token" action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TokenState {
    Idle,
    Fetching,
    Done(TokenDone),
    Failed(String),
}

/// A token fetched by "Get new token" and stored in the app's token cache.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TokenDone {
    /// The access token (shown masked until revealed).
    pub token: String,
    /// A refresh token was stored too.
    pub refresh: bool,
    /// Lifetime when fetched.
    pub expires_in: Option<std::time::Duration>,
}

impl std::fmt::Debug for TokenDone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TokenDone({})", shorten(&self.token, false))
    }
}

impl From<rigel_engine::auth::oauth2::NewToken> for TokenDone {
    fn from(t: rigel_engine::auth::oauth2::NewToken) -> Self {
        Self {
            refresh: t.has_refresh_token,
            expires_in: t.expires_in,
            token: t.access_token,
        }
    }
}

struct FieldInput {
    spec: FieldSpec,
    input: Option<Entity<InputState>>,
    _sub: Option<Subscription>,
}

/// The Authorization panel entity.
pub struct AuthPanel {
    draft: Entity<Draft>,
    kind: Kind,
    /// Values of schemes the user switched away from.
    memory: HashMap<Kind, Auth>,
    fields: Vec<FieldInput>,
    revealed: HashSet<&'static str>,
    chain: Vec<Ancestor>,
    token: TokenState,
    token_revealed: bool,
    /// The compact type dropdown is open (narrow windows).
    picker_open: bool,
    /// Optional fields expanded.
    advanced_open: bool,
    _sub: Subscription,
}

impl AuthPanel {
    fn new(draft: Entity<Draft>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sub = cx.subscribe_in(
            &draft,
            window,
            |this: &mut Self, _, ev: &DraftEvent, window, cx| {
                if *ev == DraftEvent::Edited {
                    this.resync(window, cx);
                }
            },
        );
        let kind = Kind::of(&draft.read(cx).request.auth);
        let mut this = Self {
            draft,
            kind,
            memory: HashMap::new(),
            fields: Vec::new(),
            revealed: HashSet::new(),
            chain: Vec::new(),
            token: TokenState::Idle,
            token_revealed: false,
            // Screenshot runs open the scheme menu.
            picker_open: std::env::var_os("RIGEL_DEMO_AUTH_MENU").is_some(),
            advanced_open: false,
            _sub: sub,
        };
        this.rebuild(window, cx);
        this
    }

    /// Read the request's ancestors (collection and folders) off the UI thread
    /// and show where an inherited auth comes from.
    fn load_inherit_chain(
        &mut self,
        root: Option<std::path::PathBuf>,
        src: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (Some(root), Some(src)) = (root, src) else {
            return;
        };
        let job = crate::exec::runtime().spawn_blocking(move || {
            let c = crate::exec::skeleton(&root, Some(&src));
            chain_for(&c, &src)
        });
        cx.spawn(async move |this, cx| {
            if let Ok(chain) = job.await {
                this.update(cx, |this, cx| this.set_inherit_chain(chain, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Give the panel the request's ancestors (root first) so Inherit can show
    /// where the auth comes from (see [`chain_for`]).
    pub fn set_inherit_chain(&mut self, chain: Vec<Ancestor>, cx: &mut Context<Self>) {
        self.chain = chain;
        cx.notify();
    }

    fn auth(&self, cx: &Context<Self>) -> Auth {
        self.draft.read(cx).request.auth.clone()
    }

    /// The draft changed under us (another writer): follow it.
    fn resync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let a = self.auth(cx);
        let changed = Kind::of(&a) != self.kind
            || self.fields.iter().any(|f| {
                f.input
                    .as_ref()
                    .is_some_and(|i| i.read(cx).value().as_ref() != form::get(&a, f.spec.id))
                    && f.spec.kind != FieldKind::Number
                    && f.spec.kind != FieldKind::List
            });
        if changed {
            self.kind = Kind::of(&a);
            self.rebuild(window, cx);
        }
    }

    /// Recreate the input entities for the current auth value.
    fn rebuild(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let auth = self.auth(cx);
        let specs = form::fields(&auth);
        let mut out = Vec::with_capacity(specs.len());
        for spec in specs {
            let text_like = matches!(
                spec.kind,
                FieldKind::Text | FieldKind::Secret | FieldKind::Number | FieldKind::List
            );
            if !text_like {
                out.push(FieldInput {
                    spec,
                    input: None,
                    _sub: None,
                });
                continue;
            }
            let secret = spec.kind == FieldKind::Secret;
            let masked = secret && !self.revealed.contains(spec.id);
            let value = form::get(&auth, spec.id);
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(spec.hint)
                    .masked(masked)
            });
            input.update(cx, |st, cx| st.set_value(value, window, cx));
            crate::widgets::var_complete::attach_input(&input, window, cx);
            let id = spec.id;
            let sub = cx.subscribe(&input, move |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.commit_text(id, cx);
                }
            });
            out.push(FieldInput {
                spec,
                input: Some(input),
                _sub: Some(sub),
            });
        }
        self.fields = out;
        cx.notify();
    }

    fn write(&mut self, auth: Auth, cx: &mut Context<Self>) {
        if self.draft.read(cx).request.auth == auth {
            return;
        }
        self.draft.update(cx, |d, cx| {
            d.request.auth = auth;
            d.dirty = true;
            cx.emit(DraftEvent::Edited);
            cx.notify();
        });
    }

    /// A text input changed: push it into the draft.
    fn commit_text(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let Some(f) = self.fields.iter().find(|f| f.spec.id == id) else {
            return;
        };
        let Some(input) = &f.input else { return };
        let text = input.read(cx).value().to_string();
        let spec = f.spec;
        let mut auth = self.auth(cx);
        if form::set(&mut auth, &spec, &text) {
            self.write(auth, cx);
        }
    }

    /// A choice or toggle changed. Choices can change which fields exist.
    fn commit_value(
        &mut self,
        id: &'static str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(spec) = self.fields.iter().find(|f| f.spec.id == id).map(|f| f.spec) else {
            return;
        };
        let mut auth = self.auth(cx);
        if form::set(&mut auth, &spec, text) {
            self.write(auth, cx);
            self.rebuild(window, cx);
        }
    }

    fn set_kind(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        if kind == self.kind {
            return;
        }
        let current = self.auth(cx);
        self.memory.insert(Kind::of(&current), current);
        let next = self.memory.remove(&kind).unwrap_or_else(|| kind.blank());
        self.kind = kind;
        self.token = TokenState::Idle;
        self.write(next, cx);
        self.rebuild(window, cx);
    }

    fn toggle_reveal(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let now_revealed = if self.revealed.remove(id) {
            false
        } else {
            self.revealed.insert(id);
            true
        };
        if let Some(input) = self
            .fields
            .iter()
            .find(|f| f.spec.id == id)
            .and_then(|f| f.input.clone())
        {
            input.update(cx, |st, cx| st.set_masked(!now_revealed, window, cx));
        }
        cx.notify();
    }

    /// "Get new token": the app resolves the auth with the active variables,
    /// runs the grant and stores the token where Send finds it (see
    /// `fetch.rs`); this panel only shows the progress.
    fn get_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.auth(cx), Auth::OAuth2(_)) || self.token == TokenState::Fetching {
            return;
        }
        window.dispatch_action(Box::new(crate::actions::GetOAuthToken), cx);
    }

    /// Show the state of a token fetch (set by the app).
    pub(crate) fn set_token_state(&mut self, state: TokenState, cx: &mut Context<Self>) {
        if state == TokenState::Fetching {
            self.token_revealed = false;
        }
        self.token = state;
        cx.notify();
    }

    /// The state of the last token fetch.
    pub(crate) fn token_state(&self) -> &TokenState {
        &self.token
    }
}

/// `**** (N chars)` for display unless revealed: a token is a secret.
fn shorten(token: &str, reveal: bool) -> String {
    if reveal {
        return token.to_owned();
    }
    format!("**** ({} chars)", token.chars().count())
}

/// "expires in 59 min", "expires in 45 s", or a note that there is no expiry.
fn expiry_text(d: Option<std::time::Duration>) -> String {
    match d.map(|d| d.as_secs()) {
        None => "No expiry given".into(),
        Some(s) if s >= 3600 => format!("Expires in {} h {} min", s / 3600, (s % 3600) / 60),
        Some(s) if s >= 60 => format!("Expires in {} min", s / 60),
        Some(s) => format!("Expires in {s} s"),
    }
}

fn chip(
    id: impl Into<gpui::ElementId>,
    text: &str,
    on: bool,
    p: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .h(s(26.))
        .px(s(10.))
        .rounded(s(radius::M))
        .border_1()
        .border_color(if on { p.c(p.accent) } else { p.c(p.border) })
        .when(on, |d| d.bg(p.c(p.raised)).text_color(p.c(p.text)))
        .text_size(s(font::S))
        .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
        .cursor_pointer()
        .hover(move |st| st.bg(p.c(p.raised)).text_color(p.c(p.text)))
        .focus(move |st| st.border_color(p.c(p.accent)))
        .tab_index(0)
        .child(text.to_owned())
}

impl Render for AuthPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Another writer (restore, import) may have changed the scheme.
        if Kind::of(&self.draft.read(cx).request.auth) != self.kind {
            self.resync(window, cx);
        }
        let p = pal(cx);
        let auth = self.auth(cx);

        let mut body = div().w_full().flex().flex_col().flex_none().gap(s(10.));
        match self.kind {
            Kind::Inherit => {
                let r = resolve(&self.chain);
                let text = if self.chain.is_empty() {
                    "Uses the nearest parent folder or collection auth when sending.".to_owned()
                } else {
                    r.summary()
                };
                body = body.child(
                    div()
                        .text_size(s(font::M))
                        .text_color(p.c(p.muted))
                        .child(text),
                );
            }
            Kind::None => {
                body = body.child(
                    div()
                        .text_size(s(font::M))
                        .text_color(p.c(p.muted))
                        .child("No authorization is sent, even if a parent sets one."),
                );
            }
            _ => {
                if form::secrets_blank(&auth) {
                    body = body.child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.warn))
                            .child("Secret fields are empty."),
                    );
                }
                // Required fields first; optional ones behind "Advanced" unless one is set.
                let (mut basic, mut advanced) = (Vec::new(), Vec::new());
                for (i, f) in self.fields.iter().enumerate() {
                    let el = self.render_field(i, f, &auth, p, cx);
                    if form::is_optional(&auth, f.spec.id) {
                        advanced.push((el, !form::get(&auth, f.spec.id).is_empty()));
                    } else {
                        basic.push(el);
                    }
                }
                body = body.children(basic);
                if !advanced.is_empty() {
                    let open = self.advanced_open || advanced.iter().any(|(_, set)| *set);
                    let n = advanced.len();
                    body = body.child(
                        div()
                            .id("auth-advanced")
                            .flex()
                            .items_center()
                            .gap(s(6.))
                            .mt(s(4.))
                            .pl(s(LABEL_W + 16.))
                            .cursor_pointer()
                            .text_size(s(font::S))
                            .text_color(p.c(p.accent))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.advanced_open = !open;
                                cx.notify();
                            }))
                            .child(if open {
                                "▾  Hide advanced options".to_owned()
                            } else {
                                format!("▸  Advanced options ({n})")
                            }),
                    );
                    if open {
                        body = body.children(advanced.into_iter().map(|(el, _)| el));
                    }
                }
                if let Auth::OAuth2(_) = auth {
                    body = body.child(self.render_oauth(p, cx));
                }
            }
        }

        let picker = self.render_picker(p, cx);
        crate::ui::vscroll(
            "auth-scroll",
            window,
            cx,
            div()
                .id("auth-panel")
                .w_full()
                .flex()
                .flex_col()
                .p(s(14.))
                .gap(s(10.))
                .max_w(s(LABEL_W + 16. + FIELD_MAX_W + 28.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(s(16.))
                        .child(
                            div()
                                .w(s(LABEL_W))
                                .flex_none()
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child("Auth type"),
                        )
                        .child(div().flex_1().min_w_0().child(picker)),
                )
                .child(div().flex_none().h(s(1.)).bg(p.c(p.border)))
                .child(body),
        )
    }
}

impl AuthPanel {
    /// The scheme select: a fixed-width trigger and a floating menu over the page.
    fn render_picker(&self, p: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let open = self.picker_open;
        let cur = self.kind;
        let trigger = div()
            .id("auth-kind-menu")
            .flex()
            .items_center()
            .gap(s(8.))
            .w(s(PICKER_W))
            .h(s(32.))
            .px(s(10.))
            .rounded(s(radius::M))
            .border_1()
            .border_color(if open { p.c(p.accent) } else { p.c(p.border) })
            .bg(p.c(p.panel))
            .cursor_pointer()
            .hover(move |h| h.border_color(p.c(p.accent)))
            .text_size(s(font::M))
            .text_color(p.c(p.text))
            .on_click(cx.listener(|this, _, _, cx| {
                this.picker_open = !this.picker_open;
                cx.notify();
            }))
            .child(crate::ui::icon("shield-check", 15.0, p.c(p.muted)))
            .child(div().flex_1().truncate().child(cur.label()))
            .child(crate::ui::icon("chevrons-up-down", 14.0, p.c(p.muted)));
        let menu = open.then(|| {
            let mut list = div()
                .absolute()
                .top(s(36.))
                .left(gpui::px(0.))
                .w(s(PICKER_W))
                .p(s(4.))
                .rounded(s(radius::L))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.border))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.picker_open = false;
                    cx.notify();
                }));
            for (i, k) in KINDS.iter().copied().enumerate() {
                // Inherit and None are about where auth comes from; the rest are schemes.
                if i == 2 {
                    list = list.child(crate::ui::menu_sep(p));
                }
                let check = (k == cur).then_some("check");
                list = list.child(
                    crate::ui::menu_item(("auth-kind", i), check, k.label(), None, false, p)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.picker_open = false;
                            this.set_kind(k, window, cx);
                        })),
                );
            }
            gpui::deferred(list).with_priority(10)
        });
        div()
            .relative()
            .flex_none()
            .w(s(PICKER_W))
            .child(trigger)
            .children(menu)
            .into_any_element()
    }

    /// One form row: label column on the left, a width-capped control on the right.
    fn render_field(
        &self,
        i: usize,
        f: &FieldInput,
        auth: &Auth,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let spec = f.spec;
        let is_bool = spec.kind == FieldKind::Bool;
        div()
            .flex()
            .flex_none()
            .w_full()
            .items_start()
            .gap(s(16.))
            .child(
                div()
                    .w(s(LABEL_W))
                    .flex_none()
                    .pt(s(7.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .when(!is_bool, |d| d.child(spec.label)),
            )
            .child(
                div()
                    .w(s(FIELD_MAX_W))
                    .flex_shrink()
                    .min_w(s(220.))
                    .when(is_bool, |d| d.pt(s(6.)))
                    .child(self.render_control(i, f, auth, p, cx)),
            )
            .into_any_element()
    }

    fn render_control(
        &self,
        i: usize,
        f: &FieldInput,
        auth: &Auth,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let spec = f.spec;
        match spec.kind {
            FieldKind::Choice(choices) => {
                let cur = form::get(auth, spec.id);
                let chips = choices.iter().enumerate().map(|(j, (val, lab))| {
                    let val = *val;
                    chip(("auth-choice", i * 100 + j), lab, val == cur, p).on_click(cx.listener(
                        move |this, _, window, cx| this.commit_value(spec.id, val, window, cx),
                    ))
                });
                div()
                    .pt(s(2.))
                    .flex()
                    .flex_wrap()
                    .gap(s(6.))
                    .children(chips)
                    .into_any_element()
            }
            FieldKind::Bool => {
                let on = form::get(auth, spec.id) == "true";
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .id(("auth-bool", i))
                            .size(s(16.))
                            .flex_none()
                            .rounded(s(4.))
                            .border_1()
                            .border_color(if on { p.c(p.accent) } else { p.c(p.faint) })
                            .when(on, |d| d.bg(p.c(p.accent)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(s(10.))
                            .text_color(p.c(p.on_accent))
                            .tab_index(0)
                            .focus(move |st| st.border_color(p.c(p.text)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.commit_value(
                                    spec.id,
                                    if on { "false" } else { "true" },
                                    window,
                                    cx,
                                )
                            }))
                            .child(if on { "✓" } else { "" }),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(spec.label),
                    )
                    .into_any_element()
            }
            _ => {
                let Some(input) = &f.input else {
                    return div().into_any_element();
                };
                let secret = spec.kind == FieldKind::Secret;
                let shown = self.revealed.contains(spec.id);
                let text = input.read(cx).value().to_string();
                let vars: Vec<String> = var_segments(&text)
                    .into_iter()
                    .filter_map(|sg| match sg {
                        Segment::Var(_, n) => Some(n),
                        Segment::Text(_) => None,
                    })
                    .collect();
                // Every text field is the same box: full column width, 32 px tall.
                // A secret's reveal toggle sits inside the box so it keeps that width.
                let reveal = secret.then(|| {
                    div()
                        .id(("auth-reveal", i))
                        .flex_none()
                        .size(s(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(s(radius::S))
                        .cursor_pointer()
                        .hover(move |h| h.bg(p.c(p.raised)))
                        .tooltip(crate::ui::tip(if shown {
                            "Hide value"
                        } else {
                            "Reveal value"
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_reveal(spec.id, window, cx)
                        }))
                        .child(crate::ui::icon(
                            if shown { "eye-off" } else { "eye" },
                            15.0,
                            p.c(p.muted),
                        ))
                });
                let row = div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(s(4.))
                    .h(s(32.))
                    .pl(s(8.))
                    .pr(s(if secret { 4. } else { 8. }))
                    .rounded(s(radius::M))
                    .bg(p.c(p.panel))
                    .border_1()
                    .border_color(p.c(p.border))
                    .font_family(font::MONO)
                    .text_size(s(font::S + 0.5))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(input)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false),
                        ),
                    )
                    .children(reveal);
                let mut col = div().flex().flex_col().gap(s(4.)).child(row);
                if !vars.is_empty() {
                    col = col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(s(6.))
                            .font_family(font::MONO)
                            .text_size(s(font::XS))
                            .children(vars.into_iter().map(move |n| {
                                div()
                                    .text_color(p.c(p.accent))
                                    .child(format!("{{{{{n}}}}}"))
                            })),
                    );
                }
                col.into_any_element()
            }
        }
    }

    fn render_oauth(&self, p: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let fetching = self.token == TokenState::Fetching;
        let button = div()
            .id("auth-get-token")
            .flex()
            .items_center()
            .h(s(28.))
            .px(s(12.))
            .rounded(s(radius::M))
            .bg(p.c(p.accent))
            .text_color(p.c(p.on_accent))
            .text_size(s(font::S))
            .tab_index(0)
            .when(fetching, |d| d.opacity(0.6))
            .when(!fetching, |d| {
                d.cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| this.get_token(window, cx)))
            })
            .child(if fetching {
                "Waiting for token…"
            } else {
                "Get new token"
            });
        let mut col = div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .pl(s(LABEL_W + 16.))
            .child(div().flex().child(button.flex_none()));
        match &self.token {
            TokenState::Idle | TokenState::Fetching => {}
            TokenState::Failed(e) => {
                col = col.child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.err))
                        .child(e.clone()),
                );
            }
            TokenState::Done(t) => {
                let shown = self.token_revealed;
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(
                            div()
                                .font_family(font::MONO)
                                .text_size(s(font::S))
                                .text_color(p.c(p.ok))
                                .child(shorten(&t.token, shown)),
                        )
                        .child(
                            icon_btn(
                                "auth-token-reveal",
                                if shown { "Hide" } else { "Show" },
                                "Reveal token",
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.token_revealed = !this.token_revealed;
                                cx.notify();
                            })),
                        ),
                );
                col = col.child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(format!(
                            "Stored for this collection (in memory only). Send uses it until it expires, then {}. {}.",
                            if t.refresh {
                                "refreshes it with the refresh token"
                            } else {
                                "fetches a new one"
                            },
                            expiry_text(t.expires_in)
                        )),
                );
            }
        }
        col.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{expiry_text, shorten};
    use std::time::Duration;

    #[test]
    fn expiry_is_readable() {
        assert_eq!(expiry_text(None), "No expiry given");
        assert_eq!(
            expiry_text(Some(Duration::from_secs(45))),
            "Expires in 45 s"
        );
        assert_eq!(
            expiry_text(Some(Duration::from_secs(3570))),
            "Expires in 59 min"
        );
        assert_eq!(
            expiry_text(Some(Duration::from_secs(7260))),
            "Expires in 2 h 1 min"
        );
    }

    #[test]
    fn token_display_is_shortened_until_revealed() {
        let t = "abcdefghijklmnopqrstuvwxyz";
        assert_eq!(shorten(t, true), t);
        assert_eq!(shorten(t, false), "**** (26 chars)");
        assert_eq!(shorten("short", false), "**** (5 chars)");
    }
}
