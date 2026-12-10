//! Left navigation rail (ADR 0032): a vertical strip of icons at the far left of the
//! window, Postman style. It replaces the collection tabs in the title bar (ADR 0026).
//!
//! The top four items are sidebar sections: Collections (every collection of the open
//! project in one tree, `ws_view.rs`), Environments, Connections and History. Clicking one
//! shows it in the left sidebar; clicking the active one again collapses the sidebar (as
//! ⌘B does). Runs, Load tests and Mocks open their existing tool windows
//! (`panels/host.rs`); More lists the remaining tools; Settings at the bottom opens the
//! Rigel settings. Every item has a tooltip with its shortcut and is reachable with Tab
//! (Enter or Space activates it).

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, FontWeight, SharedString, Window, div, px, uniform_list};
use gpui_component::layer::deferred;
use gpui_component::scroll::ScrollableElement as _;

use crate::app::AppView;
use crate::exec::runtime;
use crate::panels::conn_window::list::{Folder, Row as ConnRow, kind_label};
use crate::panels::host::Tool;
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, icon_btn, label, menu_item, menu_sep};

/// Width of the rail (unscaled px).
pub const RAIL_W: f32 = 48.0;

/// A sidebar section of the rail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    /// Every collection of the open project in one tree.
    #[default]
    Collections,
    /// The project's environments; click one to select it.
    Environments,
    /// The project's saved connections.
    Connections,
    /// Requests sent this session.
    History,
}

impl Section {
    /// The sections, in rail order (the order of [`crate::actions::SECTION_KEYS`]).
    pub const ALL: [Section; 4] = [
        Section::Collections,
        Section::Environments,
        Section::Connections,
        Section::History,
    ];

    /// Display name.
    pub fn title(self) -> &'static str {
        match self {
            Section::Collections => "Collections",
            Section::Environments => "Environments",
            Section::Connections => "Connections",
            Section::History => "History",
        }
    }

    /// Icon name (`assets/icons`).
    pub fn icon(self) -> &'static str {
        match self {
            Section::Collections => "layers",
            Section::Environments => "globe",
            Section::Connections => "plug",
            Section::History => "history",
        }
    }

    /// Element id of its rail button.
    pub fn id(self) -> &'static str {
        match self {
            Section::Collections => "rail-collections",
            Section::Environments => "rail-environments",
            Section::Connections => "rail-connections",
            Section::History => "rail-history",
        }
    }
}

/// A tool with its own rail button: (tool, element id, icon, title, shortcut).
pub const RAIL_TOOLS: [(Tool, &str, &str, &str, &str); 4] = [
    (Tool::Runs, "rail-runs", "play", "Runs", "⌥⌘U"),
    (Tool::Load, "rail-load", "zap", "Load tests", "⌥⌘L"),
    (Tool::Mock, "rail-mocks", "server", "Mocks", "⌥⌘S"),
    (
        Tool::Services,
        "rail-services",
        "cloud",
        "Test services",
        "",
    ),
];

/// What a row of the More menu opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoreItem {
    /// A tool window.
    Tool(Tool),
    /// The Compare drawer.
    Compare,
    /// Coverage by service (`assure_ui.rs`).
    Coverage,
}

/// The More menu: (item, element id, icon, title, shortcut). The same tools as the View
/// menu, minus those with their own rail button.
pub const MORE_ITEMS: [(MoreItem, &str, &str, &str, &str); 14] = [
    (
        MoreItem::Tool(Tool::Database),
        "more-database",
        "database",
        "Database",
        "⌥⌘D",
    ),
    (
        MoreItem::Tool(Tool::Kafka),
        "more-kafka",
        "waypoints",
        "Kafka",
        "⌥⌘K",
    ),
    (
        MoreItem::Tool(Tool::Messaging),
        "more-messaging",
        "send",
        "Messaging",
        "⌥⌘Q",
    ),
    (
        MoreItem::Tool(Tool::Realtime),
        "more-realtime",
        "radio",
        "Realtime",
        "⌥⌘W",
    ),
    (
        MoreItem::Tool(Tool::Grpc),
        "more-grpc",
        "network",
        "gRPC",
        "⌥⌘G",
    ),
    (
        MoreItem::Tool(Tool::Proxy),
        "more-proxy",
        "repeat",
        "Proxy & interceptor",
        "⌥⌘P",
    ),
    (
        MoreItem::Tool(Tool::Inbox),
        "more-inbox",
        "inbox",
        "Capture inbox",
        "⌥⌘M",
    ),
    (
        MoreItem::Tool(Tool::NetCheck),
        "more-netcheck",
        "circle-check",
        "Network checks",
        "⌥⌘N",
    ),
    (
        MoreItem::Tool(Tool::NetLog),
        "more-netlog",
        "rows-2",
        "Network log",
        "⇧⌘L",
    ),
    (
        MoreItem::Tool(Tool::Safety),
        "more-safety",
        "shield-check",
        "Safety",
        "⌥⌘Y",
    ),
    (
        MoreItem::Tool(Tool::Spec),
        "more-spec",
        "book-open",
        "API design",
        "",
    ),
    (
        MoreItem::Tool(Tool::Console),
        "more-console",
        "terminal",
        "Console",
        "⌥⌘C",
    ),
    (
        MoreItem::Compare,
        "more-compare",
        "columns-2",
        "Compare…",
        "",
    ),
    (
        MoreItem::Coverage,
        "more-coverage",
        "chart-pie",
        "Coverage by service",
        "",
    ),
];

/// The project's connections as the Connections section lists them.
pub struct ConnList {
    /// The collection root they were listed for.
    pub root: PathBuf,
    /// Databases first, then messaging, storage and observability; no credentials.
    pub rows: Arc<Vec<ConnRow>>,
}

/// Navigation state of the window (the rail and its sections).
#[derive(Default)]
pub struct NavState {
    /// The section the sidebar shows.
    pub section: Section,
    /// The More menu is open.
    pub more_open: bool,
    /// The Connections section's list, once loaded.
    pub conns: Option<ConnList>,
    /// A connection listing is running for this root.
    conns_loading: Option<PathBuf>,
    history_scroll: gpui::UniformListScrollHandle,
}

/// The shortcut of rail tool `t` as shown in tooltips.
fn keys_of(t: Tool) -> &'static str {
    RAIL_TOOLS
        .iter()
        .find(|r| r.0 == t)
        .map(|r| r.4)
        .unwrap_or("")
}

/// `title (keys)`, or `title` when there are no keys.
fn with_keys(title: &str, keys: &str) -> String {
    if keys.is_empty() {
        title.to_owned()
    } else {
        format!("{title} ({keys})")
    }
}

/// Section heading of a non-collection section: label + title, then buttons.
fn section_head(title: &str, sub: String, buttons: Vec<AnyElement>, cx: &App) -> AnyElement {
    let p = pal(cx);
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_x(s(6.))
        .px(s(14.))
        .pt(s(10.))
        .pb(s(8.))
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(label(title, p).whitespace_nowrap())
                .child(
                    div()
                        .truncate()
                        .text_size(s(font::M))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.text))
                        .child(sub),
                ),
        )
        .child(div().flex().flex_none().gap(s(2.)).children(buttons))
        .into_any_element()
}

impl AppView {
    // ---- state -----------------------------------------------------------------

    /// Show `section` in the sidebar. Clicking the section already shown collapses the
    /// sidebar; any other click opens it on that section.
    pub fn rail_select(&mut self, section: Section, cx: &mut Context<Self>) {
        self.nav.more_open = false;
        if self.sidebar_open && self.nav.section == section {
            self.sidebar_open = false;
        } else {
            self.nav.section = section;
            self.sidebar_open = true;
            if section == Section::Connections {
                self.nav_load_conns(true, cx);
            }
        }
        cx.notify();
    }

    /// Show `section` (a shortcut or menu command): never collapses the sidebar.
    pub fn show_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if self.sidebar_open && self.nav.section == section {
            return;
        }
        self.sidebar_open = false;
        self.rail_select(section, cx);
    }

    /// Open (or close, when open) a tool window from the rail.
    pub fn rail_tool(&mut self, item: MoreItem, window: &mut Window, cx: &mut Context<Self>) {
        self.nav.more_open = false;
        match item {
            MoreItem::Tool(t) => self.toggle_tool(t, window, cx),
            MoreItem::Compare => self.toggle_compare(window, cx),
            MoreItem::Coverage => self.show_coverage(cx),
        }
        cx.notify();
    }

    /// List the project's connections in the background (`force`: also when listed).
    pub(crate) fn nav_load_conns(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(root) = self.ws.as_ref().map(|w| w.root.clone()) else {
            return;
        };
        let fresh = self.nav.conns.as_ref().is_some_and(|c| c.root == root);
        if (fresh && !force) || self.nav.conns_loading.as_ref() == Some(&root) {
            return;
        }
        self.nav.conns_loading = Some(root.clone());
        let r2 = root.clone();
        let job =
            runtime().spawn_blocking(move || crate::panels::conn_window::list::rows_of(&r2, &[]));
        cx.spawn(async move |this, cx| {
            let rows = job.await.unwrap_or_default();
            this.update(cx, |this, cx| {
                if this.nav.conns_loading.as_ref() == Some(&root) {
                    this.nav.conns_loading = None;
                }
                if this.ws.as_ref().is_some_and(|w| w.root == root) {
                    this.nav.conns = Some(ConnList {
                        root,
                        rows: Arc::new(rows),
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- the rail ----------------------------------------------------------------

    /// One rail button: icon, active marker, tooltip, keyboard focus.
    fn rail_btn(
        &self,
        id: &'static str,
        icon_name: &'static str,
        tip: String,
        on: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let p = pal(cx);
        crate::qa::idiv(id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(s(36.))
            .rounded(s(radius::M))
            .cursor_pointer()
            .border_1()
            .border_color(gpui::transparent_black())
            .tab_index(0)
            .focus(move |st| st.border_color(p.c(p.accent)))
            .tooltip(crate::ui::tip(tip))
            .map(|d| {
                if on {
                    d.bg(p.c(p.accent).opacity(0.14)).child(
                        div()
                            .absolute()
                            .left(s(-6.))
                            .top(s(8.))
                            .bottom(s(8.))
                            .w(s(3.))
                            .rounded_full()
                            .bg(p.c(p.accent)),
                    )
                } else {
                    d.hover(move |h| h.bg(p.c(p.raised)))
                }
            })
            .child(icon(
                icon_name,
                18.0,
                if on { p.c(p.accent) } else { p.c(p.muted) },
            ))
    }

    /// The rail, at the far left of the window below the title bar.
    pub fn render_rail(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let open = self.tools.open;
        let mut top: Vec<AnyElement> = Vec::new();
        for (n, sec) in Section::ALL.into_iter().enumerate() {
            let on = self.sidebar_open && self.nav.section == sec;
            let tip = format!(
                "{} ({})",
                sec.title(),
                crate::actions::section_keys_label(n)
            );
            top.push(
                self.rail_btn(sec.id(), sec.icon(), tip, on, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.rail_select(sec, cx)))
                    .into_any_element(),
            );
        }
        top.push(
            div()
                .w(s(24.))
                .h(px(1.))
                .my(s(4.))
                .bg(p.c(p.hairline))
                .into_any_element(),
        );
        for (tool, id, ic, title, _) in RAIL_TOOLS {
            let on = open == Some(tool);
            top.push(
                self.rail_btn(id, ic, with_keys(title, keys_of(tool)), on, cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.rail_tool(MoreItem::Tool(tool), window, cx)
                    }))
                    .into_any_element(),
            );
        }
        let more_on = self.nav.more_open
            || MORE_ITEMS.iter().any(|m| match m.0 {
                MoreItem::Tool(t) => open == Some(t),
                MoreItem::Compare => self.compare_panel.is_some(),
                MoreItem::Coverage => false,
            });
        let menu = self.nav.more_open.then(|| self.more_menu(cx));
        top.push(
            div()
                .relative()
                .child(
                    self.rail_btn("rail-more", "ellipsis", "More tools".into(), more_on, cx)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.nav.more_open = !this.nav.more_open;
                            cx.notify();
                        })),
                )
                .children(menu)
                .into_any_element(),
        );
        let settings_on = open == Some(Tool::AppSettings);
        crate::qa::idiv("rail")
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .justify_between()
            .w(s(RAIL_W))
            .h_full()
            .py(s(8.))
            .bg(p.c(p.chrome))
            .border_r_1()
            .border_color(p.c(p.hairline))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(s(4.))
                    .children(top),
            )
            .child(
                self.rail_btn(
                    "rail-settings",
                    "settings",
                    format!("Rigel settings ({},)", crate::ui::mod_key()),
                    settings_on,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.rail_tool(MoreItem::Tool(Tool::AppSettings), window, cx)
                })),
            )
            .into_any_element()
    }

    /// The More menu, to the right of its button.
    fn more_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let rows = MORE_ITEMS
            .iter()
            .enumerate()
            .flat_map(|(i, (item, id, ic, title, keys))| {
                let item = *item;
                // A line between the protocol clients, the capture tools and the rest.
                let sep = matches!(i, 5 | 9).then(|| menu_sep(p).into_any_element());
                let keys = (!keys.is_empty()).then(|| crate::ui::plat(keys));
                let row = menu_item(*id, Some(ic), title, keys.as_deref(), false, p)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.rail_tool(item, window, cx)),
                    )
                    .into_any_element();
                sep.into_iter().chain(std::iter::once(row))
            })
            .collect::<Vec<_>>();
        deferred(
            crate::qa::idiv("rail-more-menu")
                .absolute()
                .top(s(-4.))
                .left(s(42.))
                .w(s(250.))
                .p(s(4.))
                .rounded(s(radius::L))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.border))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.nav.more_open = false;
                    cx.notify();
                }))
                .child(div().px(s(8.)).py(s(4.)).child(label("More tools", p)))
                .children(rows),
        )
        .with_priority(20)
        .into_any_element()
    }

    // ---- sections ------------------------------------------------------------------

    /// The left sidebar for the current section.
    pub fn render_section(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let body = match self.nav.section {
            Section::Collections => {
                return if self.ws_mode() {
                    self.render_ws_sidebar(cx)
                } else {
                    self.render_sidebar(cx).into_any_element()
                };
            }
            Section::Environments => self.render_envs_section(cx),
            Section::Connections => self.render_conns_section(cx),
            Section::History => self.render_history_section(cx),
        };
        let p = pal(cx);
        crate::qa::idiv("section-panel")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.settings.sidebar_w * crate::theme::ui_scale()))
            .h_full()
            .bg(p.c(p.chrome))
            .border_r_1()
            .border_color(p.c(p.hairline))
            .child(body)
            .into_any_element()
    }

    /// Name of the open project (its manifest, else its folder).
    pub fn project_name(&self) -> Option<String> {
        let ws = self.ws.as_ref()?;
        let n = ws.project.name();
        if !n.trim().is_empty() {
            return Some(n);
        }
        Some(crate::open_ui::folder_name(&ws.project.project_root))
            .filter(|n| !n.is_empty())
            .or_else(|| Some(ws.index.collection_name.clone()))
    }

    fn render_envs_section(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let Some(ws) = &self.ws else {
            return div().into_any_element();
        };
        let project = self.project_name().unwrap_or_default();
        let rows: Vec<AnyElement> = ws
            .envs
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let on = ws.active_env == Some(i);
                let chosen = self.env_panel.colors.get(&e.name).copied().or_else(|| {
                    e.color
                        .as_deref()
                        .and_then(crate::panels::env::color::EnvColor::parse)
                });
                let color = crate::panels::env::color::effective(&e.name, chosen);
                let vars = e.variables.iter().filter(|v| v.enabled).count();
                crate::qa::idiv(("nav-env", i))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .h(s(crate::theme::row_h() + 2.))
                    .px(s(8.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .text_size(s(font::M))
                    .tab_index(0)
                    .map(|d| {
                        if on {
                            d.bg(p.c(p.raised)).text_color(p.c(p.text))
                        } else {
                            d.text_color(p.c(p.muted))
                                .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                        }
                    })
                    .tooltip(crate::ui::tip(if on {
                        format!("{} (selected)", e.name)
                    } else {
                        format!("Use {} for every collection of the project", e.name)
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_env(Some(i), cx)))
                    .child(
                        div()
                            .flex_none()
                            .size(s(8.))
                            .rounded_full()
                            .bg(match color {
                                Some(c) => c.hsla(p),
                                None => p.c(p.faint),
                            }),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(e.name.clone()))
                    .child(
                        div()
                            .flex_none()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(vars.to_string()),
                    )
                    .child(
                        div()
                            .w(s(14.))
                            .flex_none()
                            .children(on.then(|| icon("check", 14.0, p.c(p.accent)))),
                    )
                    .into_any_element()
            })
            .collect();
        let empty = rows.is_empty();
        let edit = icon_btn("nav-env-edit", "@pencil", "Edit environments", p)
            .on_click(cx.listener(|this, _, w, cx| this.open_env_editor(w, cx)))
            .into_any_element();
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(section_head("Environments", project, vec![edit], cx))
            .child(
                div()
                    .id("nav-env-list")
                    .flex_1()
                    .min_h_0()
                    .px(s(6.))
                    .overflow_y_scroll()
                    .children(rows)
                    .when(empty, |d| {
                        d.child(
                            div()
                                .p(s(14.))
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child("No environments yet."),
                        )
                    }),
            )
            .child(
                div().px(s(10.)).py(s(8.)).child(
                    button(
                        "nav-env-manage",
                        "Edit environments…",
                        Some("sliders-horizontal"),
                        BtnKind::Secondary,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .w_full()
                    .on_click(cx.listener(|this, _, w, cx| this.open_env_editor(w, cx))),
                ),
            )
            .into_any_element()
    }

    fn render_conns_section(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let root = self.ws.as_ref().map(|w| w.root.clone());
        if self
            .nav
            .conns
            .as_ref()
            .is_none_or(|c| Some(&c.root) != root.as_ref())
        {
            self.nav_load_conns(false, cx);
        }
        let project = self.project_name().unwrap_or_default();
        let list = self
            .nav
            .conns
            .as_ref()
            .filter(|c| Some(&c.root) == root.as_ref())
            .map(|c| c.rows.clone());
        let mut body: Vec<AnyElement> = Vec::new();
        match &list {
            None => body.push(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .p(s(14.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(crate::open_ui::spinner(
                        "nav-conns-wait",
                        12.0,
                        p.c(p.faint),
                    ))
                    .child("Listing connections…")
                    .into_any_element(),
            ),
            Some(rows) if rows.is_empty() => body.push(
                div()
                    .p(s(14.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("No saved connections. Add one in the Connections window.")
                    .into_any_element(),
            ),
            Some(rows) => {
                let mut last: Option<Folder> = None;
                for (i, r) in rows.iter().enumerate() {
                    if last != Some(r.folder) {
                        last = Some(r.folder);
                        body.push(
                            div()
                                .px(s(8.))
                                .pt(s(if i == 0 { 2. } else { 10. }))
                                .pb(s(4.))
                                .child(label(folder_title(r.folder), p))
                                .into_any_element(),
                        );
                    }
                    let tip = if r.endpoint.is_empty() {
                        format!("{} ({})", r.name, kind_label(&r.kind))
                    } else {
                        format!("{} ({}) — {}", r.name, kind_label(&r.kind), r.endpoint)
                    };
                    body.push(
                        crate::qa::idiv(("nav-conn", i))
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .h(s(crate::theme::row_h() + 2.))
                            .px(s(8.))
                            .rounded(s(radius::M))
                            .cursor_pointer()
                            .tab_index(0)
                            .text_size(s(font::M))
                            .text_color(p.c(p.text))
                            .hover(move |h| h.bg(p.c(p.raised)))
                            .tooltip(crate::ui::tip(tip))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.tools.open != Some(Tool::Connections) {
                                    this.toggle_tool(Tool::Connections, window, cx);
                                }
                            }))
                            .child(icon(
                                folder_icon(r.folder),
                                14.0,
                                if r.problem.is_some() {
                                    p.c(p.err)
                                } else {
                                    p.c(p.muted)
                                },
                            ))
                            .child(div().flex_1().min_w_0().truncate().child(r.name.clone()))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(kind_label(&r.kind)),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        let open = icon_btn(
            "nav-conn-open",
            "@external-link",
            "Open the Connections window",
            p,
        )
        .on_click(cx.listener(|this, _, w, cx| {
            if this.tools.open != Some(Tool::Connections) {
                this.toggle_tool(Tool::Connections, w, cx);
            }
        }))
        .into_any_element();
        let refresh = icon_btn("nav-conn-refresh", "@refresh-cw", "Refresh", p)
            .on_click(cx.listener(|this, _, _, cx| this.nav_load_conns(true, cx)))
            .into_any_element();
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(section_head(
                "Connections",
                project,
                vec![refresh, open],
                cx,
            ))
            .child(
                div()
                    .id("nav-conn-list")
                    .flex_1()
                    .min_h_0()
                    .px(s(6.))
                    .pb(s(6.))
                    .overflow_y_scroll()
                    .children(body),
            )
            .into_any_element()
    }

    fn render_history_section(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let n = self.history.len();
        let list = uniform_list(
            "nav-history-rows",
            n,
            cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                let p = pal(cx);
                this.history
                    .iter_newest()
                    .enumerate()
                    .skip(range.start)
                    .take(range.len())
                    .map(|(ix, e)| {
                        let id = e.id;
                        let (status, ok) = match (&e.response, &e.error) {
                            (Some(r), _) => (r.status.to_string(), r.status < 400),
                            (None, Some(_)) => ("Error".to_owned(), false),
                            (None, None) => (String::new(), true),
                        };
                        let url: SharedString = e.url.clone().into();
                        crate::qa::idiv(("nav-hist", ix))
                            .flex()
                            .items_center()
                            .gap(s(6.))
                            .h(s(crate::theme::row_h()))
                            .px(s(8.))
                            .rounded(s(radius::M))
                            .cursor_pointer()
                            .text_size(s(font::S))
                            .text_color(p.c(p.text))
                            .hover(move |h| h.bg(p.c(p.raised)))
                            .tooltip(crate::ui::tip(url.clone()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.reopen_history(id, window, cx)
                            }))
                            .child(crate::sidebar::method_badge(&e.request.method, p, 34.))
                            .child(div().flex_1().min_w_0().truncate().child(url))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(s(font::XS))
                                    .text_color(if ok { p.c(p.faint) } else { p.c(p.err) })
                                    .child(status),
                            )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.nav.history_scroll.clone())
        .size_full();
        let full = icon_btn(
            "nav-hist-open",
            "@external-link",
            "Open full history (⇧⌘Y)",
            p,
        )
        .on_click(cx.listener(|this, _, w, cx| {
            if this.tools.open != Some(Tool::History) {
                this.toggle_tool(Tool::History, w, cx);
            }
        }))
        .into_any_element();
        let sub = match n {
            0 => "Nothing sent yet".to_owned(),
            1 => "1 request this session".to_owned(),
            n => format!("{n} requests this session"),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(section_head("History", sub, vec![full], cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .px(s(6.))
                    .pb(s(6.))
                    .child(list)
                    .when(n == 0, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .right_0()
                                .p(s(14.))
                                .text_size(s(font::S))
                                .text_color(p.c(p.muted))
                                .child("Requests you send show here."),
                        )
                    })
                    .vertical_scrollbar(&self.nav.history_scroll),
            )
            .into_any_element()
    }

    /// Open history entry `id` in a new request tab.
    pub fn reopen_history(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(req) = self.history.get(id).map(|e| e.request.clone()) else {
            return;
        };
        let ix = self.tabs.len();
        self.open_new_tab(req);
        self.activate(ix, window, cx);
        cx.notify();
    }
}

/// Group heading of a connection folder.
fn folder_title(f: Folder) -> &'static str {
    use rigel_model::connection::Family;
    match f {
        Folder::Databases => "Databases",
        Folder::Service(Family::Messaging) => "Messaging",
        Folder::Service(Family::Storage) => "Storage",
        Folder::Service(Family::Observability) => "Observability",
    }
}

/// Icon of a connection folder.
fn folder_icon(f: Folder) -> &'static str {
    use rigel_model::connection::Family;
    match f {
        Folder::Databases => "database",
        Folder::Service(Family::Messaging) => "send",
        Folder::Service(Family::Storage) => "package",
        Folder::Service(Family::Observability) => "chart-pie",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_match_their_keys() {
        assert_eq!(Section::ALL.len(), crate::actions::SECTION_KEYS.len());
        for (i, s) in Section::ALL.into_iter().enumerate() {
            assert_eq!(Section::ALL.iter().position(|x| *x == s), Some(i));
        }
    }

    #[test]
    fn every_rail_icon_exists() {
        let a = crate::assets::Assets;
        let names = Section::ALL
            .iter()
            .map(|s| s.icon())
            .chain(RAIL_TOOLS.iter().map(|t| t.2))
            .chain(MORE_ITEMS.iter().map(|m| m.2))
            .chain(["ellipsis", "settings"]);
        for n in names {
            let path = format!("icons/{n}.svg");
            assert!(
                gpui::AssetSource::load(&a, &path).ok().flatten().is_some(),
                "{path} is embedded"
            );
        }
    }

    #[test]
    fn more_menu_has_no_rail_tool_twice() {
        for (t, ..) in RAIL_TOOLS {
            assert!(!MORE_ITEMS.iter().any(|m| m.0 == MoreItem::Tool(t)));
        }
    }
}
