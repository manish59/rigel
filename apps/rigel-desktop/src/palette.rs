//! Command palette (⌘K / ⌘⇧P): fuzzy search over every shell command.

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, IntoElement, KeyDownEvent, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::layer::deferred;

use crate::app::AppView;
use crate::model::fuzzy;
use crate::panels::host::Tool;
use crate::panels::protocols::realtime::model::Kind as RealtimeKind;
use crate::panels::safety::Section;
use crate::theme::{font, pal, radius, s};
use crate::ui::kbd;

type Run = fn(&mut AppView, &mut Window, &mut Context<AppView>);

/// One palette command.
pub struct Cmd {
    /// Title shown (and searched).
    pub title: &'static str,
    /// Shortcut hint (`secondary` shown as ⌘/Ctrl).
    pub keys: &'static str,
    /// What it does.
    pub run: Run,
}

/// Every shell command. Add new ones here to expose them in the palette.
pub const COMMANDS: &[Cmd] = &[
    Cmd {
        title: "Toggle compact / comfortable density",
        keys: "",
        run: |_, _, cx| {
            use crate::theme::{Density, density, set_density};
            set_density(if density() == Density::Compact {
                Density::Comfortable
            } else {
                Density::Compact
            });
            cx.notify();
        },
    },
    Cmd {
        title: "New project…",
        keys: "",
        run: |a, w, cx| a.open_new_project(w, cx),
    },
    Cmd {
        title: "New folder…",
        keys: "",
        run: |a, w, cx| a.open_new_collection(w, cx),
    },
    Cmd {
        title: "Just try a request: blank scratch request (no project)",
        keys: "",
        run: |a, w, cx| a.just_start(w, cx),
    },
    Cmd {
        title: "Open project…",
        keys: "secondary-O",
        run: |a, w, cx| a.pick_folder(w, cx),
    },
    Cmd {
        title: "Edit environments and variables…",
        keys: "",
        run: |a, w, cx| a.open_env_editor(w, cx),
    },
    Cmd {
        title: "New request",
        keys: "secondary-N",
        run: |a, w, cx| {
            let f = a.default_folder();
            a.new_request_in(&f, w, cx)
        },
    },
    Cmd {
        title: "New folder",
        keys: "secondary-shift-N",
        run: |a, _, cx| {
            let f = a.default_folder();
            a.new_folder_in(&f, cx)
        },
    },
    Cmd {
        title: "New scratch request tab",
        keys: "secondary-T",
        run: |a, w, cx| a.new_scratch(w, cx),
    },
    Cmd {
        title: "Runner: run the project or a folder…",
        keys: "secondary-alt-R",
        run: |a, w, cx| a.toggle_tool(Tool::Runner, w, cx),
    },
    Cmd {
        title: "Runs: saved runs and history",
        keys: "secondary-alt-U",
        run: |a, w, cx| a.toggle_tool(Tool::Runs, w, cx),
    },
    Cmd {
        title: "Load test: performance test a request, folder or project",
        keys: "secondary-alt-L",
        run: |a, w, cx| a.toggle_tool(Tool::Load, w, cx),
    },
    Cmd {
        title: "History: show sent requests",
        keys: "secondary-shift-Y",
        run: |a, w, cx| a.toggle_tool(Tool::History, w, cx),
    },
    Cmd {
        title: "Agent Activity: live MCP tool calls",
        keys: "",
        run: |a, w, cx| a.toggle_tool(Tool::AgentActivity, w, cx),
    },
    Cmd {
        title: "Console: show",
        keys: "secondary-alt-C",
        run: |a, w, cx| a.toggle_tool(Tool::Console, w, cx),
    },
    Cmd {
        title: "Folder settings…",
        keys: "",
        run: |a, w, cx| a.toggle_tool(Tool::Settings, w, cx),
    },
    Cmd {
        title: "Capture: open inbox",
        keys: "secondary-alt-M",
        run: |a, w, cx| a.toggle_tool(Tool::Inbox, w, cx),
    },
    Cmd {
        title: "Kubernetes: pods, logs and port forwards",
        keys: "",
        run: |a, w, cx| a.toggle_tool(Tool::Kubernetes, w, cx),
    },
    Cmd {
        title: "Mock: open servers",
        keys: "secondary-alt-S",
        run: |a, w, cx| a.toggle_tool(Tool::Mock, w, cx),
    },
    Cmd {
        title: "Proxy: open interceptor",
        keys: "secondary-alt-P",
        run: |a, w, cx| a.toggle_tool(Tool::Proxy, w, cx),
    },
    Cmd {
        title: "Show hidden folders…",
        keys: "",
        run: |a, _, cx| a.open_hidden_folders(cx),
    },
    Cmd {
        title: "Preview request",
        keys: "secondary-shift-enter",
        run: |a, w, cx| a.open_preview(w, cx),
    },
    Cmd {
        title: "Network log: show every request sent",
        keys: "secondary-shift-L",
        run: |a, w, cx| a.toggle_tool(Tool::NetLog, w, cx),
    },
    Cmd {
        title: "Requirements: list and traceability",
        keys: "",
        run: |a, w, cx| a.toggle_tool(Tool::Requirements, w, cx),
    },
    Cmd {
        title: "Protocol: run",
        keys: "",
        run: |a, w, cx| {
            if a.tools.open != Some(Tool::Requirements) {
                a.toggle_tool(Tool::Requirements, w, cx);
            }
            if a.tools.open == Some(Tool::Requirements) {
                a.tools
                    .requirements
                    .update(cx, |v, cx| v.open_run_dialog(w, cx));
            }
        },
    },
    Cmd {
        title: "Network: open checks",
        keys: "secondary-alt-N",
        run: |a, w, cx| a.toggle_tool(Tool::NetCheck, w, cx),
    },
    Cmd {
        title: "Examples: show saved examples",
        keys: "",
        run: |a, w, cx| a.toggle_tool(Tool::Examples, w, cx),
    },
    Cmd {
        title: "Import…",
        keys: "secondary-shift-I",
        run: |a, w, cx| a.toggle_tool(Tool::Import, w, cx),
    },
    Cmd {
        title: "Export folder…",
        keys: "secondary-shift-E",
        run: |a, w, cx| a.toggle_tool(Tool::Export, w, cx),
    },
    Cmd {
        title: "Generate code for this request…",
        keys: "secondary-shift-C",
        run: |a, w, cx| a.toggle_tool(Tool::Codegen, w, cx),
    },
    Cmd {
        title: "API: edit an OpenAPI spec…",
        keys: "",
        run: |a, w, cx| a.open_spec(crate::panels::spec::Tab::Editor, w, cx),
    },
    Cmd {
        title: "API: lint problems and rules",
        keys: "",
        run: |a, w, cx| a.open_spec(crate::panels::spec::Tab::Problems, w, cx),
    },
    Cmd {
        title: "API: compare spec versions (breaking changes)",
        keys: "",
        run: |a, w, cx| a.open_spec(crate::panels::spec::Tab::Diff, w, cx),
    },
    Cmd {
        title: "API: generate tests from a spec…",
        keys: "",
        run: |a, w, cx| a.open_spec(crate::panels::spec::Tab::Tests, w, cx),
    },
    Cmd {
        title: "API: generate documentation site…",
        keys: "",
        run: |a, w, cx| a.open_spec(crate::panels::spec::Tab::Docs, w, cx),
    },
    Cmd {
        title: "API: contract testing",
        keys: "",
        run: |a, w, cx| a.open_spec(crate::panels::spec::Tab::Contract, w, cx),
    },
    Cmd {
        title: "Settings…",
        keys: "secondary-,",
        run: |a, w, cx| a.toggle_tool(Tool::AppSettings, w, cx),
    },
    Cmd {
        title: "Copy request as cURL",
        keys: "",
        run: |a, _, cx| a.copy_active_as_curl(cx),
    },
    Cmd {
        title: "Git: toggle panel",
        keys: "",
        run: |a, w, cx| a.toggle_git_panel(w, cx),
    },
    Cmd {
        title: "Git: review changes (semantic diff, staging)",
        keys: "",
        run: |a, _, cx| a.open_vcs(crate::panels::vcs::Tab::Changes, None, cx),
    },
    Cmd {
        title: "Git: merge and resolve conflicts",
        keys: "",
        run: |a, _, cx| a.open_vcs(crate::panels::vcs::Tab::Merge, None, cx),
    },
    Cmd {
        title: "GitHub: open pull requests in browser",
        keys: "",
        run: |a, _, cx| {
            let Some(root) = a.ws.as_ref().map(|w| w.root.clone()) else {
                return;
            };
            cx.spawn(async move |_, cx| {
                let url = cx
                    .background_executor()
                    .spawn(async move {
                        rigel_vcs::Repo::open(&root)
                            .ok()
                            .and_then(|r| r.remote_url())
                            .as_deref()
                            .and_then(crate::panels::vcs::model::github_pulls_url)
                    })
                    .await;
                if let Some(u) = url {
                    cx.update(|cx| cx.open_url(&u)).ok();
                }
            })
            .detach();
        },
    },
    Cmd {
        title: "Cookies: manage",
        keys: "",
        run: |a, w, cx| a.toggle_cookies(w, cx),
    },
    Cmd {
        title: "Compare: responses and requests",
        keys: "",
        run: |a, w, cx| a.toggle_compare(w, cx),
    },
    Cmd {
        title: "GitHub: sign in",
        keys: "",
        run: |a, w, cx| a.toggle_github_signin(w, cx),
    },
    Cmd {
        title: "GitHub: browse repositories",
        keys: "",
        run: |a, w, cx| a.toggle_github_repos(w, cx),
    },
    Cmd {
        title: "Save response as example",
        keys: "",
        run: |a, _, cx| a.save_response_as_example(cx),
    },
    Cmd {
        title: "Send request",
        keys: "secondary-Enter",
        run: |a, w, cx| a.send(w, cx),
    },
    Cmd {
        title: "Cancel request",
        keys: "secondary-.",
        run: |a, _, cx| a.cancel(cx),
    },
    Cmd {
        title: "Save request",
        keys: "secondary-S",
        run: |a, w, cx| a.save(w, cx),
    },
    Cmd {
        title: "Save all",
        keys: "secondary-alt-S",
        run: |a, w, cx| a.save_everything(w, cx),
    },
    Cmd {
        title: "Save request as…",
        keys: "secondary-shift-S",
        run: |a, w, cx| a.start_save_as(w, cx),
    },
    Cmd {
        title: "Close tab",
        keys: "secondary-W",
        run: |a, w, cx| {
            let ix = a.active;
            a.close_tab(ix, false, w, cx)
        },
    },
    Cmd {
        title: "Pin / unpin tab",
        keys: "",
        run: |a, _, cx| {
            let ix = a.active;
            a.toggle_pin(ix, cx)
        },
    },
    Cmd {
        title: "Next tab",
        keys: "ctrl-Tab",
        run: |a, w, cx| a.step_tab(1, w, cx),
    },
    Cmd {
        title: "Previous tab",
        keys: "ctrl-shift-Tab",
        run: |a, w, cx| a.step_tab(-1, w, cx),
    },
    Cmd {
        title: "Focus URL bar",
        keys: "secondary-L",
        run: |a, w, cx| a.url_input.update(cx, |s, cx| s.focus(w, cx)),
    },
    Cmd {
        title: "Filter requests",
        keys: "secondary-shift-F",
        run: |a, w, cx| a.filter.update(cx, |s, cx| s.focus(w, cx)),
    },
    Cmd {
        title: "Cycle theme (System / Light / Dark)",
        keys: "",
        run: |a, w, cx| a.cycle_theme(w, cx),
    },
    Cmd {
        title: "Toggle sidebar",
        keys: "secondary-B",
        run: |a, _, cx| {
            a.sidebar_open = !a.sidebar_open;
            cx.notify()
        },
    },
    Cmd {
        title: "Toggle request/response layout",
        keys: "secondary-\\",
        run: |a, _, cx| a.toggle_split(cx),
    },
    Cmd {
        title: "Find in response",
        keys: "secondary-F",
        run: |a, w, cx| a.find_in_response(w, cx),
    },
    Cmd {
        title: "Copy response",
        keys: "",
        run: |a, _, cx| a.with_response(cx, |r, cx| r.copy(cx)),
    },
    Cmd {
        title: "Save response to file…",
        keys: "",
        run: |a, _, cx| a.with_response(cx, |r, cx| r.save(cx)),
    },
    Cmd {
        title: "Zoom in (editor and viewer)",
        keys: "secondary-=",
        run: |a, _, cx| a.zoom_editor(1, cx),
    },
    Cmd {
        title: "Zoom out (editor and viewer)",
        keys: "secondary--",
        run: |a, _, cx| a.zoom_editor(-1, cx),
    },
    Cmd {
        title: "Reset editor zoom",
        keys: "secondary-0",
        run: |a, _, cx| a.zoom_editor(0, cx),
    },
    Cmd {
        title: "UI scale up",
        keys: "secondary-shift-=",
        run: |a, _, cx| a.zoom_ui(1, cx),
    },
    Cmd {
        title: "UI scale down",
        keys: "secondary-shift--",
        run: |a, _, cx| a.zoom_ui(-1, cx),
    },
    Cmd {
        title: "Reset UI scale",
        keys: "",
        run: |a, _, cx| a.zoom_ui(0, cx),
    },
    Cmd {
        title: "Revalidate the project from disk",
        keys: "",
        run: |a, _, cx| a.revalidate(cx),
    },
    Cmd {
        title: "Import cURL from clipboard",
        keys: "",
        run: |a, w, cx| a.import_curl_clipboard(w, cx),
    },
    Cmd {
        title: "Show welcome screen",
        keys: "",
        run: |a, _, cx| a.close_workspace(cx),
    },
    Cmd {
        title: "Safety: policy, explain a run, approvals",
        keys: "secondary-alt-Y",
        run: |a, w, cx| a.open_safety(Section::Policy, w, cx),
    },
    Cmd {
        title: "Safety: trusted folders",
        keys: "",
        run: |a, w, cx| a.open_safety(Section::Trust, w, cx),
    },
    Cmd {
        title: "Safety: secret references",
        keys: "",
        run: |a, w, cx| a.open_safety(Section::Secrets, w, cx),
    },
    Cmd {
        title: "Safety: scan for committed secrets",
        keys: "",
        run: |a, w, cx| a.open_safety(Section::Scan, w, cx),
    },
    Cmd {
        title: "Safety: plugins",
        keys: "",
        run: |a, w, cx| a.open_safety(Section::Plugins, w, cx),
    },
    Cmd {
        title: "Safety: OAuth tokens",
        keys: "",
        run: |a, w, cx| a.open_safety(Section::Tokens, w, cx),
    },
    Cmd {
        title: "Connections: list and test every saved connection",
        keys: "",
        run: |a, _w, cx| a.show_section(crate::rail::Section::Connections, cx),
    },
    Cmd {
        title: "Database: manage connections",
        keys: "secondary-alt-D",
        run: |a, w, cx| a.toggle_tool(Tool::Database, w, cx),
    },
    Cmd {
        title: "New WebSocket tab",
        keys: "secondary-alt-W",
        run: |a, w, cx| a.new_realtime(RealtimeKind::WebSocket, w, cx),
    },
    Cmd {
        title: "New WebSocket request",
        keys: "",
        run: |a, w, cx| a.new_realtime(RealtimeKind::WebSocket, w, cx),
    },
    Cmd {
        title: "New Socket.IO request",
        keys: "",
        run: |a, w, cx| a.new_realtime(RealtimeKind::SocketIo, w, cx),
    },
    Cmd {
        title: "New SSE stream",
        keys: "",
        run: |a, w, cx| a.new_realtime(RealtimeKind::Sse, w, cx),
    },
    Cmd {
        title: "New GraphQL subscription",
        keys: "",
        run: |a, w, cx| a.new_realtime(RealtimeKind::GraphQl, w, cx),
    },
    Cmd {
        title: "New gRPC request",
        keys: "secondary-alt-G",
        run: |a, w, cx| a.new_scratch_kind(rigel_model::RequestKind::Grpc, None, w, cx),
    },
    Cmd {
        title: "New Kafka request",
        keys: "secondary-alt-K",
        run: |a, w, cx| a.new_scratch_kind(rigel_model::RequestKind::Kafka, None, w, cx),
    },
    Cmd {
        title: "New message request (Redis, MQTT, AMQP, NATS, SQS…)",
        keys: "secondary-alt-Q",
        run: |a, w, cx| a.new_scratch_kind(rigel_model::RequestKind::Message, None, w, cx),
    },
    Cmd {
        title: "New database query",
        keys: "",
        run: |a, w, cx| a.new_scratch_kind(rigel_model::RequestKind::Db, None, w, cx),
    },
    Cmd {
        title: "Report a problem…",
        keys: "",
        run: |a, w, cx| a.open_report(rigel_diag::issue::Kind::Bug, false, w, cx),
    },
    Cmd {
        title: "Request a feature…",
        keys: "",
        run: |a, w, cx| a.open_report(rigel_diag::issue::Kind::Feature, false, w, cx),
    },
    Cmd {
        title: "About Rigel",
        keys: "",
        run: |a, _, cx| a.open_about(cx),
    },
    Cmd {
        title: "Quit Rigel",
        keys: "secondary-Q",
        run: |a, _, cx| a.request_quit(cx),
    },
];

/// A palette row: a command from [`COMMANDS`] or a collection tab.
struct Entry {
    title: gpui::SharedString,
    keys: &'static str,
    run: Go,
}

/// What a palette row does.
enum Go {
    /// Run a command from [`COMMANDS`].
    Cmd(Run),
    /// Open a recent project.
    Project(std::path::PathBuf),
}

/// Palette state.
pub struct PaletteState {
    /// Query input.
    pub input: Entity<InputState>,
    /// Highlighted result.
    pub sel: usize,
    _sub: Subscription,
}

use gpui::Entity;

impl AppView {
    /// Open the palette.
    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Type a command…"));
        let sub = cx.subscribe_in(
            &input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    if let Some(p) = &mut this.palette {
                        p.sel = 0;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.run_selected(window, cx),
                _ => {}
            },
        );
        input.update(cx, |s, cx| s.focus(window, cx));
        self.palette = Some(PaletteState {
            input,
            sel: 0,
            _sub: sub,
        });
        cx.notify();
    }

    /// Close the palette and return focus to the app.
    pub fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_some() {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    fn matches(&self, cx: &gpui::App) -> Vec<Entry> {
        let q = self
            .palette
            .as_ref()
            .map(|p| p.input.read(cx).value().to_string())
            .unwrap_or_default();
        // "Open project <name>", one per recent project (see `coll_tabs.rs`).
        let here = self.ws.as_ref().map(|w| w.project.project_root.clone());
        let switch = self
            .settings
            .recent_projects
            .iter()
            .filter(|r| here.as_ref() != Some(*r))
            .take(8)
            .map(|r| Entry {
                title: format!("Open project {}", crate::open_ui::folder_name(r)).into(),
                keys: "",
                run: Go::Project(r.clone()),
            });
        let mut v: Vec<(u32, Entry)> = COMMANDS
            .iter()
            .map(|c| Entry {
                title: c.title.into(),
                keys: c.keys,
                run: Go::Cmd(c.run),
            })
            .chain(switch)
            .filter_map(|e| fuzzy(&q, &e.title).map(|s| (s, e)))
            .collect();
        v.sort_by_key(|(s, _)| *s);
        v.into_iter().map(|(_, c)| c).collect()
    }

    fn run_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.matches(cx);
        let sel = self.palette.as_ref().map(|p| p.sel).unwrap_or(0);
        let Some(cmd) = list.into_iter().nth(sel) else {
            return;
        };
        self.close_palette(window, cx);
        match cmd.run {
            Go::Cmd(run) => run(self, window, cx),
            Go::Project(root) => self.open_workspace_folder(root, window, cx),
        }
    }

    /// Render the palette overlay.
    pub fn render_palette(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let input = self.palette.as_ref()?.input.clone();
        let sel = self.palette.as_ref()?.sel;
        let list = self.matches(cx);
        let n = list.len();
        let rows = list.into_iter().enumerate().take(12).map(|(i, c)| {
            let on = i == sel;
            crate::qa::idiv(("cmd", i))
                .flex()
                .items_center()
                .justify_between()
                .h(s(32.))
                .px(s(12.))
                .rounded(s(radius::M))
                .cursor_pointer()
                .text_size(s(font::M))
                .when(on, |d| d.bg(p.c(p.raised)).text_color(p.c(p.text)))
                .when(!on, |d| d.text_color(p.c(p.muted)))
                .hover(move |h| h.bg(p.c(p.raised)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(ps) = &mut this.palette {
                        ps.sel = i;
                    }
                    this.run_selected(window, cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(10.))
                        .child(crate::ui::icon(
                            cmd_icon(&c.title),
                            15.0,
                            if on { p.c(p.accent) } else { p.c(p.faint) },
                        ))
                        .child(div().child(c.title.clone())),
                )
                .child(div().flex().gap(s(4.)).children(shortcut_chips(c.keys, p)))
        });
        Some(
            deferred(
                div()
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .occlude()
                    .bg(gpui::black().opacity(0.35))
                    .flex()
                    .justify_center()
                    .pt(s(90.))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.close_palette(window, cx)),
                    )
                    .capture_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                        let key = e.keystroke.key.as_str();
                        match key {
                            "down" | "up" => {
                                if let Some(ps) = &mut this.palette {
                                    let last = n.min(12).saturating_sub(1);
                                    ps.sel = if key == "down" {
                                        (ps.sel + 1).min(last)
                                    } else {
                                        ps.sel.saturating_sub(1)
                                    };
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }
                            "escape" => {
                                cx.stop_propagation();
                                this.close_palette(window, cx);
                            }
                            _ => {}
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(s(560.))
                            .h_auto()
                            .max_h(s(480.))
                            .rounded(s(radius::L + 3.))
                            .bg(p.c(p.panel))
                            .border_1()
                            .border_color(p.c(p.border))
                            .shadow_lg()
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation()
                            })
                            .child(
                                div()
                                    .h(s(46.))
                                    .px(s(16.))
                                    .flex()
                                    .items_center()
                                    .gap(s(10.))
                                    .border_b_1()
                                    .border_color(p.c(p.hairline))
                                    .text_size(s(font::L))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(crate::ui::icon("search", 17.0, p.c(p.faint)))
                                    .child(
                                        Input::new(&input)
                                            .appearance(false)
                                            .bordered(false)
                                            .focus_bordered(false),
                                    ),
                            )
                            .child(
                                crate::qa::idiv("palette-list")
                                    .flex()
                                    .flex_col()
                                    .p(s(6.))
                                    .overflow_y_scroll()
                                    .children(rows)
                                    .when(n > 12, |d| {
                                        d.child(
                                            div()
                                                .px(s(12.))
                                                .py(s(6.))
                                                .text_size(s(font::XS))
                                                .text_color(p.c(p.faint))
                                                .child(format!(
                                                    "Showing 12 of {n} commands. Type to narrow."
                                                )),
                                        )
                                    })
                                    .when(n == 0, |d| {
                                        d.child(
                                            div()
                                                .p(s(14.))
                                                .text_color(p.c(p.muted))
                                                .child("No matching commands"),
                                        )
                                    }),
                            ),
                    ),
            )
            .with_priority(80)
            .into_any_element(),
        )
    }

    /// Switch to the next/previous tab.
    pub fn step_tab(&mut self, dir: i32, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len() as i32;
        if n > 0 {
            let ix = (self.active as i32 + dir).rem_euclid(n) as usize;
            self.activate(ix, window, cx);
        }
    }

    /// Run `f` on the active tab's response view.
    pub fn with_response(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(
            &mut crate::panels::response::ResponseView,
            &mut Context<crate::panels::response::ResponseView>,
        ),
    ) {
        if let Some(l) = self.active_live() {
            l.resp.clone().update(cx, |r, cx| f(r, cx));
        }
    }

    /// Open find in the response viewer.
    pub fn find_in_response(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(l) = self.active_live() {
            l.resp.clone().update(cx, |r, cx| r.find(window, cx));
        }
    }
}

/// Icon for a palette command, from keywords in its title.
fn cmd_icon(title: &str) -> &'static str {
    let t = title.to_lowercase();
    let has = |k: &str| t.contains(k);
    if has("report a problem") {
        "bug"
    } else if has("request a feature") {
        "wand-sparkles"
    } else if has("send") {
        "send"
    } else if has("import") {
        "import"
    } else if has("export") {
        "upload"
    } else if has("setting") || has("preferences") {
        "settings"
    } else if has("theme") || has("dark") || has("light") {
        "sun"
    } else if has("folder") {
        "folder-plus"
    } else if has("tab") {
        "panel-top"
    } else if has("request") {
        "file-plus"
    } else if has("agent") {
        "bot"
    } else if has("history") {
        "history"
    } else if has("database") || has("sql") {
        "database"
    } else if has("kafka") || has("queue") {
        "layers"
    } else if has("runner") || has("run") {
        "play"
    } else if has("console") || has("terminal") {
        "terminal"
    } else if has("cookie") {
        "cookie"
    } else if has("environment") || has("env") {
        "globe"
    } else if has("find") || has("search") {
        "search"
    } else if has("copy") {
        "copy"
    } else if has("save") {
        "save"
    } else if has("zoom") {
        "maximize"
    } else if has("websocket") || has("realtime") || has("sse") {
        "plug"
    } else if has("grpc") {
        "server"
    } else if has("trust") {
        "shield-check"
    } else if has("branch") || has("git") {
        "git-branch"
    } else {
        "command"
    }
}

fn shortcut_chips(keys: &str, p: crate::theme::Palette) -> Vec<gpui::Div> {
    if keys.is_empty() {
        return vec![];
    }
    keys.replace("--", "-−")
        .split('-')
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .into_iter()
        .map(|k| {
            let t = match k.as_str() {
                "secondary" => crate::ui::mod_key().trim_end_matches('+').to_owned(),
                "shift" if cfg!(target_os = "macos") => "⇧".into(),
                "shift" => "Shift".into(),
                "alt" if cfg!(target_os = "macos") => "⌥".into(),
                "alt" => "Alt".into(),
                "ctrl" if cfg!(target_os = "macos") => "⌃".into(),
                "ctrl" => "Ctrl".into(),
                "Enter" if cfg!(target_os = "macos") => "↵".into(),
                o => o.to_owned(),
            };
            kbd(&t, p)
        })
        .collect()
}
