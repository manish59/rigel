//! Collection and folder settings sheet: Overview, Auth, Variables, Scripts,
//! Hooks and Network tabs.
//!
//! The request panels (authorization, scripts, network settings) are reused
//! as they are: they edit a throwaway [`Draft`], and [`model`] folds it back
//! into `rigel.toml` / `folder.toml` on save.

pub mod fixtures;
pub mod model;

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{AnyView, Context, Entity, EventEmitter, FontWeight, IntoElement, Window, div};
use gpui_component::input::{Input, InputState};

use super::request::{PanelCtx, auth, scripts, settings};
use crate::exec::runtime;
use crate::model::Draft;
use crate::theme::{font, pal, radius, s};
use crate::ui::label;
use model::{Settings, Target};

/// What the sheet tells its host.
pub enum CollSettingsEvent {
    /// Saved to disk (name and the target, so the host can refresh).
    Saved(Target, String),
    /// Close the sheet.
    Close,
    /// Close and open the variables editor.
    EditVariables,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Auth,
    Variables,
    Scripts,
    Hooks,
    Fixtures,
    Network,
}

impl Tab {
    fn title(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Auth => "Auth",
            Tab::Variables => "Variables",
            Tab::Scripts => "Scripts",
            Tab::Hooks => "Setup / teardown",
            Tab::Fixtures => "Fixtures",
            Tab::Network => "Network",
        }
    }
}

/// The settings sheet entity.
pub struct CollSettingsView {
    root: PathBuf,
    target: Target,
    base: Settings,
    main: Entity<Draft>,
    hooks: Entity<Draft>,
    name: Entity<InputState>,
    description: Entity<InputState>,
    auth: AnyView,
    scripts: AnyView,
    hook_scripts: AnyView,
    network: AnyView,
    fixtures: Entity<fixtures::FixturesView>,
    tab: Tab,
    status: Option<String>,
    saving: bool,
}

impl EventEmitter<CollSettingsEvent> for CollSettingsView {}

impl CollSettingsView {
    /// Build the sheet for loaded `settings`.
    pub fn new(
        root: PathBuf,
        target: Target,
        settings: Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (main_req, hooks_req) = model::to_drafts(&settings);
        let main = cx.new(|_| Draft::new(main_req, false));
        let hooks = cx.new(|_| Draft::new(hooks_req, false));
        let ctx = |d: &Entity<Draft>| PanelCtx {
            draft: d.clone(),
            root: Some(root.clone()),
            src: None,
        };
        let auth = (auth::DEF.build)(&ctx(&main), window, cx);
        let scripts = (scripts::DEF.build)(&ctx(&main), window, cx);
        let hook_scripts = scripts::build_labeled(&ctx(&hooks), ("Setup", "Teardown"), window, cx);
        let network = (settings::DEF.build)(&ctx(&main), window, cx);
        let fixtures = cx.new(|_| fixtures::FixturesView::new(root.clone()));
        let name_text = settings.name.clone();
        let desc_text = settings.description.clone();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name_text));
        let description = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("What this collection is for")
                .default_value(desc_text)
        });
        let is_collection = target == Target::Collection;
        Self {
            root,
            target,
            base: settings,
            main,
            hooks,
            name,
            description,
            auth,
            scripts,
            hook_scripts,
            network,
            fixtures,
            tab: if std::env::var("RIGEL_DEMO_SETTINGS").is_ok_and(|v| v == "fixtures")
                && is_collection
            {
                Tab::Fixtures
            } else {
                Tab::Overview
            },
            status: None,
            saving: false,
        }
    }

    fn tabs(&self) -> Vec<Tab> {
        match self.target {
            Target::Collection => vec![
                Tab::Overview,
                Tab::Auth,
                Tab::Variables,
                Tab::Scripts,
                Tab::Hooks,
                Tab::Fixtures,
                Tab::Network,
            ],
            Target::Folder(_) => vec![Tab::Overview, Tab::Auth, Tab::Scripts, Tab::Hooks],
        }
    }

    /// The settings as currently edited.
    fn edited(&self, cx: &Context<Self>) -> Settings {
        let mut base = self.base.clone();
        base.name = self.name.read(cx).value().to_string();
        base.description = self.description.read(cx).value().to_string();
        model::from_drafts(
            &base,
            &self.main.read(cx).request,
            &self.hooks.read(cx).request,
        )
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let edited = self.edited(cx);
        let (root, target) = (self.root.clone(), self.target.clone());
        self.saving = true;
        self.status = Some("Saving…".into());
        cx.notify();
        let (r2, t2, e2) = (root, target.clone(), edited.clone());
        let job = runtime().spawn_blocking(move || model::save(&r2, &t2, &e2));
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                this.saving = false;
                match res {
                    Ok(()) => {
                        this.base = edited.clone();
                        this.status = Some("Saved".into());
                        cx.emit(CollSettingsEvent::Saved(target, edited.name.clone()));
                    }
                    Err(e) => this.status = Some(format!("Cannot save: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn overview(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = pal(cx);
        let boxed = |input: &Entity<InputState>| {
            div()
                .rounded(s(radius::S))
                .border_1()
                .border_color(p.c(p.border))
                .px(s(6.))
                .child(Input::new(input).appearance(false).bordered(false))
        };
        let mut col = div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .p(s(14.))
            .child(label("Name", p))
            .child(boxed(&self.name));
        if self.target == Target::Collection {
            col = col
                .child(label("Description", p))
                .child(boxed(&self.description));
        } else {
            col = col.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Auth and scripts set here apply to every request in this folder."),
            );
        }
        col.into_any_element()
    }

    fn variables(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = pal(cx);
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .p(s(14.))
            .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                "Collection variables live in rigel.toml and are edited in the \
                         environments editor, next to globals and environments. Secret \
                         values stay in the keychain and are never written to the file.",
            ))
            .child(
                div()
                    .id("coll-vars")
                    .flex()
                    .items_center()
                    .w(s(180.))
                    .h(s(28.))
                    .px(s(12.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .bg(p.c(p.accent))
                    .text_color(p.c(p.on_accent))
                    .text_size(s(font::S))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(CollSettingsEvent::EditVariables)))
                    .child("Edit variables…"),
            )
            .into_any_element()
    }
}

impl Render for CollSettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let mut bar = div()
            .flex()
            .items_center()
            .gap(s(4.))
            .px(s(10.))
            .h(s(34.))
            .flex_none()
            .border_b_1()
            .border_color(p.c(p.border));
        for (ix, t) in self.tabs().into_iter().enumerate() {
            let on = self.tab == t;
            bar = bar.child(
                div()
                    .id(("coll-tab", ix))
                    .px(s(10.))
                    .h(s(26.))
                    .flex()
                    .items_center()
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .font_weight(if on {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
                    .when(on, |d| d.bg(p.c(p.raised)))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = t;
                        cx.notify();
                    }))
                    .child(t.title()),
            );
        }
        let body: gpui::AnyElement = match self.tab {
            Tab::Overview => self.overview(cx),
            Tab::Auth => div()
                .p(s(14.))
                .size_full()
                .child(self.auth.clone())
                .into_any_element(),
            Tab::Variables => self.variables(cx),
            Tab::Scripts => div()
                .p(s(14.))
                .size_full()
                .child(self.scripts.clone())
                .into_any_element(),
            Tab::Hooks => div()
                .flex()
                .flex_col()
                .size_full()
                .p(s(14.))
                .gap(s(6.))
                .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                    "Setup runs before the requests below; teardown runs after them, \
                             even when they fail.",
                ))
                .child(div().flex_1().min_h_0().child(self.hook_scripts.clone()))
                .into_any_element(),
            Tab::Fixtures => div()
                .size_full()
                .child(self.fixtures.clone())
                .into_any_element(),
            Tab::Network => div()
                .flex()
                .flex_col()
                .size_full()
                .p(s(14.))
                .gap(s(6.))
                .child(div().text_size(s(font::S)).text_color(p.c(p.muted)).child(
                    "Proxy, TLS and HTTP version apply to every request. Timeout and \
                             redirect options are per request.",
                ))
                .child(div().flex_1().min_h_0().child(self.network.clone()))
                .into_any_element(),
        };
        let footer = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .px(s(12.))
            .h(s(40.))
            .flex_none()
            .border_t_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex_1()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(self.status.clone().unwrap_or_default()),
            )
            .child(
                div()
                    .id("coll-close")
                    .px(s(12.))
                    .h(s(26.))
                    .flex()
                    .items_center()
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(CollSettingsEvent::Close)))
                    .child("Close"),
            )
            .child(
                div()
                    .id("coll-save")
                    .px(s(14.))
                    .h(s(26.))
                    .flex()
                    .items_center()
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .bg(p.c(p.accent))
                    .text_color(p.c(p.on_accent))
                    .text_size(s(font::S))
                    .font_weight(FontWeight::MEDIUM)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                    .child("Save"),
            );
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(bar)
            .child(div().flex_1().min_h_0().overflow_hidden().child(body))
            .child(footer)
    }
}
