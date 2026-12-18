//! `gpui` view for the Live Agent Activity drawer.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::prelude::*;
use gpui::{
    ClipboardItem, Context, Entity, EventEmitter, FontWeight, IntoElement, Subscription, Window,
    div,
};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_mcp::audit::AuditEntry;

use super::model::{
    AgentActivityModel, DecisionFilter, DecisionKind, EntryKey, classify_decision,
    decision_pill_label, format_bytes, format_duration, format_entry_for_agent, is_error,
    is_safe_relative_item_path, poll_log_incremental, relative_time,
};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{badge, empty_state_i, icon, icon_btn, pill, reset_link, switch, vscroll};

/// Poll interval while the drawer is open and Auto-refresh is enabled.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Events emitted by [`AgentActivityView`] for the host window to handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentActivityEvent {
    /// Open the referenced request path/name in the active workspace.
    OpenRequest(String),
    /// Show a transient toast notification in the host window.
    Toast(String),
}

/// Live Agent Activity view entity.
pub struct AgentActivityView {
    model: AgentActivityModel,
    shown: Vec<usize>,
    /// Stable identity of the expanded entry so refreshes never shift expansion.
    expanded: Option<EntryKey>,
    /// Indexed request paths and names in the active workspace (for the "Open" button).
    known_requests: HashSet<String>,
    /// Whether any workspace is currently open.
    has_workspace: bool,
    search: Entity<InputState>,
    _search_sub: Subscription,
    auto_refresh: bool,
    _poll: Option<gpui::Task<()>>,
    _reload_task: Option<gpui::Task<()>>,
    tz_offset_min: i32,
}

impl EventEmitter<AgentActivityEvent> for AgentActivityView {}

impl AgentActivityView {
    /// Create a view reading from `log_path`, triggering an immediate off-thread
    /// load and starting the 2-second background mtime poller while alive.
    pub fn new(
        log_path: PathBuf,
        tz_offset_min: i32,
        known_requests: HashSet<String>,
        has_workspace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter tool, request, client, or error…")
        });
        let search_sub = cx.subscribe(&search, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.model.filter.query = input.read(cx).value().to_string();
                this.rebuild(cx);
            }
        });

        let model = AgentActivityModel::new(log_path);
        let mut view = Self {
            model,
            shown: Vec::new(),
            expanded: None,
            known_requests,
            has_workspace,
            search,
            _search_sub: search_sub,
            auto_refresh: true,
            _poll: None,
            _reload_task: None,
            tz_offset_min,
        };
        view.refresh_now(cx);
        view.sync_poller(cx);
        view
    }

    /// Update the set of request paths/names available in the active workspace.
    pub fn set_known_requests(
        &mut self,
        known_requests: HashSet<String>,
        has_workspace: bool,
        cx: &mut Context<Self>,
    ) {
        self.known_requests = known_requests;
        self.has_workspace = has_workspace;
        cx.notify();
    }

    /// Force an immediate full reload on a background thread (never blocks UI).
    pub fn refresh_now(&mut self, cx: &mut Context<Self>) {
        let path = self.model.path().to_path_buf();
        let limit = self.model.limit();
        self._reload_task = Some(cx.spawn(async move |this, cx| {
            let update = cx
                .background_executor()
                .spawn(async move { poll_log_incremental(&path, limit, None) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(upd) = update
                    && this.model.apply_update(upd)
                {
                    this.rebuild(cx);
                } else {
                    cx.notify();
                }
            });
        }));
    }

    /// Toggle automatic background polling on or off.
    pub fn toggle_auto_refresh(&mut self, cx: &mut Context<Self>) {
        self.auto_refresh = !self.auto_refresh;
        self.sync_poller(cx);
        cx.notify();
    }

    fn sync_poller(&mut self, cx: &mut Context<Self>) {
        if !self.auto_refresh {
            self._poll = None;
            return;
        }
        let path = self.model.path().to_path_buf();
        let limit = self.model.limit();
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let state = this.read_with(cx, |this, _| {
                    this.auto_refresh
                        .then(|| (this.model.cursor(), !this.model.entries().is_empty()))
                });
                let (cursor, has_entries) = match state {
                    Ok(Some(v)) => v,
                    Ok(None) => continue,
                    Err(_) => break,
                };
                let p = path.clone();
                let update = cx
                    .background_executor()
                    .spawn(async move { poll_log_incremental(&p, limit, cursor) })
                    .await;
                let keep_going = this
                    .update(cx, |this, cx| {
                        if let Some(upd) = update
                            && this.model.apply_update(upd)
                        {
                            this.rebuild(cx);
                            return;
                        }
                        // Refresh displayed relative timestamps (e.g. "12s ago") periodically.
                        if has_entries {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        // Clear client filter if that client disappeared from the window.
        if let Some(selected) = &self.model.filter.client {
            let still_present = self
                .model
                .entries()
                .iter()
                .any(|e| e.client.eq_ignore_ascii_case(selected));
            if !still_present {
                self.model.filter.client = None;
            }
        }
        self.shown = self.model.filtered_indices();
        if let Some(exp) = &self.expanded
            && !self.model.entries().iter().any(|e| EntryKey::of(e) == *exp)
        {
            self.expanded = None;
        }
        cx.notify();
    }

    fn can_open_request(&self, req: &str) -> bool {
        if !self.has_workspace || req.trim().is_empty() {
            return false;
        }
        self.known_requests.contains(req) || is_safe_relative_item_path(req).is_some()
    }

    fn copy_entry(&self, entry: &AuditEntry, cx: &mut Context<Self>) {
        let packet = format_entry_for_agent(entry);
        cx.write_to_clipboard(ClipboardItem::new_string(packet));
        cx.emit(AgentActivityEvent::Toast(
            "Copied agent activity snippet to clipboard".into(),
        ));
    }

    fn render_header(&self, p: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let summary = self.model.summary();
        let calls_label = if summary.total == 1 {
            "1 call".to_owned()
        } else {
            format!("{} calls", summary.total)
        };
        let denied_label = format!("{} denied", summary.denied);
        let errors_label = format!("{} errors", summary.errors);
        let sessions_label = if summary.sessions == 1 {
            "1 session".to_owned()
        } else {
            format!("{} sessions", summary.sessions)
        };

        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(6.))
            .px(s(12.))
            .py(s(8.))
            .bg(p.c(p.chrome))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(icon("bot", 15.0, p.c(p.accent)))
                    .child(
                        div()
                            .text_size(s(font::M))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child("Agent Activity"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(6.))
                            .child(
                                div()
                                    .text_size(s(font::XS))
                                    .text_color(if self.auto_refresh {
                                        p.c(p.ok)
                                    } else {
                                        p.c(p.faint)
                                    })
                                    .child(if self.auto_refresh { "Live" } else { "Paused" }),
                            )
                            .child(
                                switch("agent-activity-auto", self.auto_refresh, p).on_click(
                                    cx.listener(|this, _, _, cx| this.toggle_auto_refresh(cx)),
                                ),
                            ),
                    )
                    .child(
                        icon_btn(
                            "agent-activity-refresh",
                            "@refresh-cw",
                            format!("Refresh ({})", self.model.path().display()),
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_now(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(s(6.))
                    .child(badge(calls_label, p.c(p.info)))
                    .child(badge(
                        denied_label,
                        p.c(if summary.denied > 0 { p.err } else { p.faint }),
                    ))
                    .child(badge(
                        errors_label,
                        p.c(if summary.errors > 0 { p.warn } else { p.faint }),
                    ))
                    .when(summary.sessions > 0, |d| {
                        d.child(badge(sessions_label, p.c(p.muted)))
                    }),
            )
    }

    fn render_filters(&self, p: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let all_on =
            self.model.filter.decision == DecisionFilter::All && !self.model.filter.errors_only;
        let denied_on =
            self.model.filter.decision == DecisionFilter::Denied && !self.model.filter.errors_only;
        let errors_on = self.model.filter.errors_only;
        let allowed_on =
            self.model.filter.decision == DecisionFilter::Allowed && !self.model.filter.errors_only;
        let confirmed_on = self.model.filter.decision == DecisionFilter::Confirmed
            && !self.model.filter.errors_only;

        let chip = |id: (&'static str, usize), label: &str, active: bool, accent: u32| {
            crate::qa::idiv(id)
                .px(s(8.))
                .py(s(3.))
                .rounded(s(radius::S))
                .cursor_pointer()
                .text_size(s(font::XS))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .border_1()
                .border_color(p.c(if active { accent } else { p.border }))
                .bg(if active {
                    p.c(accent).opacity(0.14)
                } else {
                    gpui::Hsla::transparent_black()
                })
                .text_color(p.c(if active { accent } else { p.muted }))
                .child(label.to_owned())
        };

        let clients = self.model.clients();
        let active_client = self.model.filter.client.clone();

        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(6.))
            .px(s(12.))
            .py(s(8.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .h(s(30.))
                    .px(s(8.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.border))
                    .bg(p.c(p.panel))
                    .child(icon("search", 13.0, p.c(p.faint)))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false)
                                .cleanable(true),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(s(6.))
                    .child(
                        chip(("agent-chip", 0), "All", all_on, p.accent).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.model.filter.decision = DecisionFilter::All;
                                this.model.filter.errors_only = false;
                                this.rebuild(cx);
                            },
                        )),
                    )
                    .child(
                        chip(("agent-chip", 1), "Denied", denied_on, p.err).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.model.filter.decision = DecisionFilter::Denied;
                                this.model.filter.errors_only = false;
                                this.rebuild(cx);
                            },
                        )),
                    )
                    .child(
                        chip(("agent-chip", 2), "Errors", errors_on, p.warn).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.model.filter.errors_only = !this.model.filter.errors_only;
                                if this.model.filter.errors_only {
                                    this.model.filter.decision = DecisionFilter::All;
                                }
                                this.rebuild(cx);
                            },
                        )),
                    )
                    .child(
                        chip(("agent-chip", 3), "Allowed", allowed_on, p.ok).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.model.filter.decision = DecisionFilter::Allowed;
                                this.model.filter.errors_only = false;
                                this.rebuild(cx);
                            },
                        )),
                    )
                    .child(
                        chip(("agent-chip", 4), "Confirmed", confirmed_on, p.warn).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.model.filter.decision = DecisionFilter::Confirmed;
                                this.model.filter.errors_only = false;
                                this.rebuild(cx);
                            }),
                        ),
                    )
                    .when(!self.model.filter.is_default(), |d| {
                        d.child(reset_link("agent-activity-reset", p).on_click(cx.listener(
                            |this, _, window, cx| {
                                this.model.clear_filters();
                                this.search
                                    .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                                this.rebuild(cx);
                            },
                        )))
                    }),
            )
            .when(!clients.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(s(5.))
                        .child(
                            div()
                                .text_size(s(font::XS))
                                .text_color(p.c(p.faint))
                                .child("Client:"),
                        )
                        .child(
                            chip(("agent-client", 0), "All", active_client.is_none(), p.info)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.model.filter.client = None;
                                    this.rebuild(cx);
                                })),
                        )
                        .children(clients.into_iter().enumerate().map(|(ix, name)| {
                            let is_active = active_client
                                .as_deref()
                                .is_some_and(|c| c.eq_ignore_ascii_case(&name));
                            let target = name.clone();
                            chip(("agent-client", ix + 1), &name, is_active, p.info).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.model.filter.client = if this
                                        .model
                                        .filter
                                        .client
                                        .as_deref()
                                        .is_some_and(|c| c.eq_ignore_ascii_case(&target))
                                    {
                                        None
                                    } else {
                                        Some(target.clone())
                                    };
                                    this.rebuild(cx);
                                }),
                            )
                        })),
                )
            })
    }

    fn render_row(
        &self,
        row_ix: usize,
        entry: &AuditEntry,
        now_ms: u64,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let dec_kind = classify_decision(&entry.decision);
        let dec_color = match dec_kind {
            DecisionKind::Allowed => p.ok,
            DecisionKind::Denied => p.err,
            DecisionKind::Confirmed => p.warn,
        };
        let dec_label = decision_pill_label(&entry.decision);
        let when = relative_time(entry.ts_ms, now_ms, self.tz_offset_min);
        let client_display = if entry.client.trim().is_empty() {
            "mcp".to_owned()
        } else {
            entry.client.clone()
        };
        let label_tag = entry
            .label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case(&client_display))
            .map(str::to_owned);
        let req_str = entry
            .request
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(str::to_owned);
        let can_open = req_str.as_deref().is_some_and(|r| self.can_open_request(r));
        let has_error = is_error(entry);
        let key = EntryKey::of(entry);
        let expanded = self.expanded.as_ref() == Some(&key);
        let has_decision_detail = entry.decision.contains(':');

        let copy_entry = entry.clone();
        let open_req = req_str.clone();

        crate::qa::idiv(("agent-activity-row", row_ix))
            .flex()
            .flex_col()
            .gap(s(4.))
            .px(s(12.))
            .py(s(8.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .cursor_pointer()
            .when(expanded, |d| d.bg(p.c(p.raised).opacity(0.6)))
            .hover(move |st| st.bg(p.c(p.raised)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.expanded = if this.expanded.as_ref() == Some(&key) {
                    None
                } else {
                    Some(key.clone())
                };
                cx.notify();
            }))
            // Row 1: decision pill, tool name, client/label/env/status badges, timing & timestamp
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(s(6.))
                    .child(pill(dec_label, p.c(dec_color)))
                    .child(
                        div()
                            .font_family(font::MONO)
                            .text_size(s(font::S))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child(entry.tool.clone()),
                    )
                    .child(badge(client_display, p.c(p.accent)))
                    .children(label_tag.map(|lbl| badge(lbl, p.c(p.muted))))
                    .children(
                        entry
                            .env
                            .as_deref()
                            .filter(|e| !e.trim().is_empty())
                            .map(|e| badge(e.to_owned(), p.c(p.violet))),
                    )
                    .children(
                        entry
                            .status
                            .map(|code| badge(code.to_string(), p.c(p.status(code)))),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .flex_none()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(format_duration(entry.duration_ms))
                            .child(format_bytes(entry.bytes_returned))
                            .child(when),
                    ),
            )
            // Row 2: request path + Open / Copy actions
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(font::MONO)
                            .text_size(s(font::XS))
                            .text_color(if req_str.is_some() {
                                p.c(p.muted)
                            } else {
                                p.c(p.faint)
                            })
                            .child(req_str.unwrap_or_else(|| {
                                if has_decision_detail {
                                    entry.decision.clone()
                                } else {
                                    "—".to_owned()
                                }
                            })),
                    )
                    .children((can_open && open_req.is_some()).then(|| {
                        let req = open_req.unwrap_or_default();
                        icon_btn(
                            ("agent-row-open", row_ix),
                            "@external-link Open",
                            "Open request tab",
                            p,
                        )
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            cx.emit(AgentActivityEvent::OpenRequest(req.clone()));
                        }))
                    }))
                    .child(
                        icon_btn(
                            ("agent-row-copy", row_ix),
                            "@copy Copy",
                            "Copy secret-safe summary for AI agent",
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.copy_entry(&copy_entry, cx);
                        })),
                    ),
            )
            // Optional decision detail when request was also present
            .when(has_decision_detail && entry.request.is_some(), |d| {
                d.child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(dec_color))
                        .truncate()
                        .child(entry.decision.clone()),
                )
            })
            // Visible error preview (already redacted on ingest; full text when expanded)
            .when(has_error, |d| {
                let err_text = entry.error.clone().unwrap_or_default();
                d.child(
                    div()
                        .px(s(8.))
                        .py(s(4.))
                        .rounded(s(radius::S))
                        .bg(p.c(p.err).opacity(0.10))
                        .border_1()
                        .border_color(p.c(p.err).opacity(0.28))
                        .font_family(font::MONO)
                        .text_size(s(font::XS))
                        .text_color(p.c(p.err))
                        .when(!expanded, |e| e.line_clamp(2))
                        .child(err_text),
                )
            })
            // Expanded metadata footer
            .when(expanded, |d| {
                let mut meta_parts = Vec::new();
                if !entry.client_version.is_empty() {
                    meta_parts.push(format!("v{}", entry.client_version));
                }
                if !entry.session.is_empty() {
                    meta_parts.push(format!("session {}", entry.session));
                }
                meta_parts.push(format!("ts {}", entry.ts_ms));
                d.child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .font_family(font::MONO)
                        .child(meta_parts.join(" · ")),
                )
            })
    }
}

fn current_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Render for AgentActivityView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let now_ms = current_now_ms();
        let header = self.render_header(p, cx);
        let filters = self.render_filters(p, cx);

        let body = if self.shown.is_empty() {
            let (title, sub) = if self.model.entries().is_empty() {
                (
                    "No agent activity yet",
                    "Calls made by Claude Code, Cursor, Codex, or Antigravity via `rigel mcp` appear here live.",
                )
            } else {
                (
                    "No matching agent calls",
                    "Try clearing the search query or changing the client/decision filters.",
                )
            };
            empty_state_i("bot", title, sub, None, p).into_any_element()
        } else {
            let rows: Vec<_> = self
                .shown
                .iter()
                .enumerate()
                .filter_map(|(row_ix, &entry_ix)| {
                    let entry = self.model.entries().get(entry_ix)?;
                    Some(self.render_row(row_ix, entry, now_ms, p, cx))
                })
                .collect();
            let list = div().flex().flex_col().w_full().children(rows);
            vscroll("agent-activity-list", window, cx, list).into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(header)
            .child(filters)
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
    }
}
