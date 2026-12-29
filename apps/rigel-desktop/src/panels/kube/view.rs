//! Drawing the Kubernetes window.

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Div, FontWeight, IntoElement, SharedString, Stateful, Window, div,
    uniform_list,
};
use gpui_component::input::InputState;
use rigel_k8s::sanitize::{clean, visible};
use rigel_k8s::{LocalProgram, PodDetail, SourceKind, format_age};

use super::model::{LineKind, Lines, empty_text, filter_pods, without_cli_advice};
use super::{Change, Dialog, KubeView, LINE_H, Picker, PodTab, Tab};
use crate::panels::traffic::{field, field_flex, kv, mono, section, td, th, thead};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, badge, button, empty_state_i, icon, segmented, tab};

type Cx<'a> = Context<'a, KubeView>;

/// Said wherever programs are approved: more than the command is part of the approval.
const TRUSTED_WITH: &str = "Your approval also covers where the credentials go: the server, the \
                            proxy and the TLS settings (certificate checking, server name and \
                            certificate authority). A change to any of them asks again.";

/// Why a control for exec, shell and port-forward is off.
const EXEC_OFF: &str = "Exec and port-forward are off for this profile. Turn on \"Allow exec\" \
                        above to run commands, open a shell or forward ports.";

/// A labelled button that runs `run`; dimmed and inert when `enabled` is false.
#[allow(clippy::too_many_arguments)]
fn act(
    id: impl Into<gpui::ElementId>,
    text: &str,
    icon_name: Option<&str>,
    kind: BtnKind,
    enabled: bool,
    p: Palette,
    cx: &mut Cx<'_>,
    run: impl Fn(&mut KubeView, &mut Window, &mut Cx<'_>) + 'static,
) -> Stateful<Div> {
    let b = button(id, text, icon_name, kind, BtnSize::Sm, false, p).flex_none();
    if enabled {
        b.on_click(cx.listener(move |v, _, window, cx| run(v, window, cx)))
    } else {
        b.opacity(0.45).cursor_default()
    }
}

/// A checkbox with its label.
fn check(
    id: impl Into<gpui::ElementId>,
    text: &str,
    on: bool,
    p: Palette,
    cx: &mut Cx<'_>,
    run: impl Fn(&mut KubeView, &mut Cx<'_>) + 'static,
) -> Stateful<Div> {
    crate::qa::idiv(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(s(6.))
        .h(s(24.))
        .px(s(4.))
        .rounded(s(radius::S))
        .cursor_pointer()
        .border_1()
        .border_color(gpui::transparent_black())
        .tab_index(0)
        .focus(move |st| st.border_color(p.c(p.accent)))
        .text_size(s(font::S))
        .text_color(p.c(p.text))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(s(14.))
                .rounded(s(3.))
                .border_1()
                .border_color(p.c(if on { p.accent } else { p.border }))
                .when(on, |d| d.child(icon("check", 11., p.c(p.accent)))),
        )
        .child(text.to_owned())
        .on_click(cx.listener(move |v, _, _, cx| run(v, cx)))
}

fn line_of(text: impl Into<SharedString>, color: u32, p: Palette) -> Div {
    div()
        .w_full()
        .min_w_0()
        .text_size(s(font::S))
        .text_color(p.c(color))
        .child(text.into())
}

fn row_div(id: impl Into<gpui::ElementId>, p: Palette) -> Stateful<Div> {
    crate::qa::idiv(id)
        .flex()
        .w_full()
        .items_center()
        .h(s(crate::theme::row_h()))
        .border_b_1()
        .border_color(p.c(p.hairline))
}

fn status_color(status: &str, p: Palette) -> u32 {
    match status {
        "Running" | "Succeeded" | "Completed" => p.ok,
        "Pending" | "Terminating" | "ContainerCreating" | "PodInitializing" => p.warn,
        _ => p.err,
    }
}

/// A scrolling column of a dialog: as tall as its content, shrinking when the window is small.
fn shrinking_scroll(id: &'static str) -> Stateful<Div> {
    crate::qa::idiv(id)
        .flex()
        .flex_col()
        .flex_shrink()
        .min_h_0()
        .overflow_y_scroll()
}

/// A scrolling column that takes the remaining height.
fn scroll(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
}

impl KubeView {
    fn bar(&self, p: Palette, cx: &mut Cx<'_>) -> Div {
        let picker = |id: &'static str,
                      what: Picker,
                      title: &str,
                      value: Option<String>,
                      enabled: bool,
                      cx: &mut Cx<'_>| {
            let text = format!("{title}: {}", value.as_deref().unwrap_or("choose"));
            act(
                id,
                &text,
                Some("chevrons-up-down"),
                BtnKind::Secondary,
                enabled,
                p,
                cx,
                move |v, w, cx| v.pick(what, w, cx),
            )
            .max_w(s(300.))
            .overflow_hidden()
            .whitespace_nowrap()
        };
        let current = self
            .profiles
            .iter()
            .find(|x| Some(&x.name) == self.profile.as_ref());
        let namespace = self.session.as_ref().map(|s| s.namespace().to_owned());
        let mut bar = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .gap(s(8.))
            .px(s(12.))
            .py(s(8.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(picker(
                "kube-profile",
                Picker::Profile,
                "Profile",
                self.profile.clone(),
                !self.profiles.is_empty(),
                cx,
            ))
            .child(picker(
                "kube-context",
                Picker::Context,
                "Context",
                self.context.as_deref().map(clean),
                !self.contexts.is_empty(),
                cx,
            ))
            .child(picker(
                "kube-namespace",
                Picker::Namespace,
                "Namespace",
                namespace,
                self.session.is_some(),
                cx,
            ))
            .child(act(
                "kube-refresh",
                "Refresh",
                Some("refresh-cw"),
                BtnKind::Secondary,
                self.profile.is_some(),
                p,
                cx,
                |v, _, cx| {
                    v.refresh(cx);
                    v.reload_pod(cx);
                },
            ))
            .child(div().flex_1());
        if let Some(info) = current {
            let (exec, write) = (info.allow_exec, info.allow_write);
            let name = info.name.clone();
            if info.source == SourceKind::Linked {
                bar = bar.child(badge("linked file", p.c(p.muted)));
            }
            bar = bar
                .child(check(
                    "kube-allow-exec",
                    "Allow exec",
                    exec,
                    p,
                    cx,
                    move |v, cx| v.set_permissions(Some(!exec), None, cx),
                ))
                .child(check(
                    "kube-allow-write",
                    "Allow changes",
                    write,
                    p,
                    cx,
                    move |v, cx| v.set_permissions(None, Some(!write), cx),
                ))
                .child(act(
                    "kube-remove",
                    "Remove",
                    Some("trash-2"),
                    BtnKind::Ghost,
                    true,
                    p,
                    cx,
                    move |v, _, cx| {
                        v.dialog = Some(Dialog::Remove(name.clone()));
                        cx.notify();
                    },
                ));
        }
        bar.child(act(
            "kube-add",
            "Add profile",
            Some("plus"),
            BtnKind::Secondary,
            true,
            p,
            cx,
            |v, w, cx| v.show_add(w, cx),
        ))
    }

    fn banners(&self, p: Palette) -> Vec<Div> {
        let banner = |text: String, color: u32| {
            line_of(text, color, p)
                .flex_none()
                .px(s(12.))
                .py(s(4.))
                .border_b_1()
                .border_color(p.c(p.hairline))
        };
        let mut out: Vec<Div> = self
            .warnings
            .iter()
            .map(|w| banner(format!("Warning: {w}"), p.warn))
            .collect();
        match &self.notice {
            Some(Ok(t)) => out.push(banner(t.clone(), p.ok)),
            Some(Err(t)) => out.push(banner(t.clone(), p.err)),
            None => {}
        }
        out
    }

    fn list_tabs(&self, p: Palette, cx: &mut Cx<'_>) -> Div {
        let mut row = div()
            .flex()
            .flex_none()
            .items_center()
            .px(s(8.))
            .border_b_1()
            .border_color(p.c(p.hairline));
        for t in Tab::ALL {
            let (id, title) = match t {
                Tab::Pods => ("kube-tab-pods", "Pods"),
                Tab::Deployments => ("kube-tab-deployments", "Deployments"),
                Tab::Services => ("kube-tab-services", "Services"),
                Tab::Events => ("kube-tab-events", "Events"),
                Tab::Forwards => ("kube-tab-forwards", "Port forwards"),
            };
            let count = (t == Tab::Forwards).then_some(self.forwards.len());
            row = row.child(
                tab(id, title, self.tab == t, count, p)
                    .on_click(cx.listener(move |v, _, _, cx| v.show_tab(t, cx))),
            );
        }
        row
    }

    fn filters(&self, p: Palette, cx: &mut Cx<'_>) -> Div {
        let pods = self.tab == Tab::Pods;
        div()
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .gap(s(8.))
            .px(s(12.))
            .py(s(6.))
            .when(pods, |d| d.child(field(&self.inputs.filter, 260., p)))
            .child(field(&self.inputs.selector, 260., p))
            .child(line_of("Enter applies the selector.", p.faint, p).w_auto())
            .child(div().flex_1())
            .when(pods, |d| {
                d.child(act(
                    "kube-selector-logs",
                    "Logs of selector",
                    Some("file-text"),
                    BtnKind::Secondary,
                    self.session.is_some(),
                    p,
                    cx,
                    |v, _, cx| v.open_selector_logs(cx),
                ))
            })
    }

    fn list_state<T>(
        table: &super::Table<T>,
        what: &str,
        selector: &str,
        p: Palette,
    ) -> Option<AnyElement> {
        let text = if let Some(e) = &table.error {
            return Some(
                div()
                    .p(s(12.))
                    .child(line_of(e.clone(), p.err, p))
                    .into_any_element(),
            );
        } else if table.loading && table.rows.is_empty() {
            format!("Loading {what}…")
        } else if table.loaded && table.rows.is_empty() {
            empty_text(what, selector)
        } else {
            return None;
        };
        Some(
            div()
                .p(s(12.))
                .child(line_of(text, p.muted, p))
                .into_any_element(),
        )
    }

    fn truncated(shown: bool, p: Palette) -> Option<Div> {
        shown.then(|| {
            line_of(
                "Showing the first 5,000 only. Narrow the list with a label selector.",
                p.warn,
                p,
            )
            .flex_none()
            .px(s(12.))
            .py(s(3.))
        })
    }

    fn pod_table(&self, p: Palette, cx: &mut Cx<'_>) -> Div {
        let filter = self.inputs.filter.read(cx).value().to_string();
        let shown = filter_pods(&self.pods.rows, &filter);
        let header = thead(p)
            .child(th("Name", None, p))
            .child(th("Status", Some(150.), p))
            .child(th("Ready", Some(56.), p))
            .child(th("Restarts", Some(70.), p))
            .child(th("Age", Some(52.), p))
            .child(th("Node", Some(180.), p))
            .child(th("", Some(90.), p));
        let none_match = !self.pods.rows.is_empty() && shown.is_empty();
        let count = shown.len();
        let rows = uniform_list(
            "kube-pods",
            count,
            cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                let p = pal(cx);
                let write = v.session.as_ref().is_some_and(|s| s.permissions().write);
                range
                    .filter_map(|i| {
                        let r = v.pods.rows.get(*shown.get(i)?)?;
                        let (name, delete) = (r.name.clone(), r.name.clone());
                        Some(
                            row_div(("kube-pod", i), p)
                                .cursor_pointer()
                                .hover(move |h| h.bg(p.c(p.raised)))
                                .on_click(
                                    cx.listener(move |v, _, _, cx| v.open_pod(name.clone(), cx)),
                                )
                                .child(td(r.name.clone(), None, p.c(p.text)).truncate())
                                .child(
                                    td(
                                        r.status.clone(),
                                        Some(150.),
                                        p.c(status_color(&r.status, p)),
                                    )
                                    .truncate(),
                                )
                                .child(td(
                                    format!("{}/{}", r.ready, r.containers),
                                    Some(56.),
                                    p.c(p.text),
                                ))
                                .child(td(r.restarts.to_string(), Some(70.), p.c(p.text)))
                                .child(td(format_age(r.age_seconds), Some(52.), p.c(p.muted)))
                                .child(
                                    td(
                                        r.node.clone().unwrap_or_else(|| "-".into()),
                                        Some(180.),
                                        p.c(p.muted),
                                    )
                                    .truncate(),
                                )
                                .child(div().w(s(90.)).flex_none().px(s(4.)).child(act(
                                    ("kube-delete-pod", i),
                                    "Delete",
                                    None,
                                    BtnKind::Ghost,
                                    write,
                                    p,
                                    cx,
                                    move |v, w, cx| {
                                        // The row under the button must not open too.
                                        cx.stop_propagation();
                                        v.ask(Change::DeletePod(delete.clone()), w, cx)
                                    },
                                ))),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(self.pod_scroll.clone())
        .flex_1()
        .min_h_0();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(header)
            .children(Self::list_state(
                &self.pods,
                "pods",
                &self.listed_selector,
                p,
            ))
            .children(none_match.then(|| {
                div()
                    .p(s(12.))
                    .child(line_of("No pod matches the filter.", p.muted, p))
            }))
            .child(rows)
            .children(Self::truncated(self.pods.truncated, p))
    }

    fn deployment_table(&self, p: Palette, cx: &mut Cx<'_>) -> Div {
        let header = thead(p)
            .child(th("Name", Some(240.), p))
            .child(th("Ready", Some(70.), p))
            .child(th("Up to date", Some(80.), p))
            .child(th("Available", Some(80.), p))
            .child(th("Age", Some(52.), p))
            .child(th("Images", None, p))
            .child(th("", Some(150.), p));
        let rows = uniform_list(
            "kube-deployments",
            self.deployments.rows.len(),
            cx.processor(|v, range: std::ops::Range<usize>, _, cx| {
                let p = pal(cx);
                let write = v.session.as_ref().is_some_and(|s| s.permissions().write);
                range
                    .filter_map(|i| {
                        let r = v.deployments.rows.get(i)?;
                        let (restart, scale) = (r.name.clone(), r.name.clone());
                        Some(
                            row_div(("kube-deployment", i), p)
                                .child(td(r.name.clone(), Some(240.), p.c(p.text)).truncate())
                                .child(td(
                                    format!("{}/{}", r.ready, r.desired),
                                    Some(70.),
                                    p.c(if r.ready == r.desired { p.ok } else { p.warn }),
                                ))
                                .child(td(r.up_to_date.to_string(), Some(80.), p.c(p.text)))
                                .child(td(r.available.to_string(), Some(80.), p.c(p.text)))
                                .child(td(format_age(r.age_seconds), Some(52.), p.c(p.muted)))
                                .child(td(r.images.join(", "), None, p.c(p.muted)).truncate())
                                .child(
                                    div()
                                        .flex()
                                        .w(s(150.))
                                        .flex_none()
                                        .gap(s(4.))
                                        .px(s(4.))
                                        .child(act(
                                            ("kube-restart", i),
                                            "Restart",
                                            None,
                                            BtnKind::Ghost,
                                            write,
                                            p,
                                            cx,
                                            move |v, w, cx| {
                                                v.ask(Change::Restart(restart.clone()), w, cx)
                                            },
                                        ))
                                        .child(act(
                                            ("kube-scale", i),
                                            "Scale",
                                            None,
                                            BtnKind::Ghost,
                                            write,
                                            p,
                                            cx,
                                            move |v, w, cx| {
                                                v.ask(Change::Scale(scale.clone()), w, cx)
                                            },
                                        )),
                                ),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(self.list_scroll.clone())
        .flex_1()
        .min_h_0();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(header)
            .children(Self::list_state(
                &self.deployments,
                "deployments",
                &self.listed_selector,
                p,
            ))
            .child(rows)
            .children(Self::truncated(self.deployments.truncated, p))
    }

    fn service_table(&self, p: Palette, cx: &mut Cx<'_>) -> Div {
        let header = thead(p)
            .child(th("Name", None, p))
            .child(th("Type", Some(100.), p))
            .child(th("Cluster IP", Some(130.), p))
            .child(th("External", Some(200.), p))
            .child(th("Ports", Some(200.), p))
            .child(th("Age", Some(52.), p));
        let rows = uniform_list(
            "kube-services",
            self.services.rows.len(),
            cx.processor(|v, range: std::ops::Range<usize>, _, cx| {
                let p = pal(cx);
                let dash = |s: String| if s.is_empty() { "-".to_owned() } else { s };
                range
                    .filter_map(|i| {
                        let r = v.services.rows.get(i)?;
                        Some(
                            row_div(("kube-service", i), p)
                                .child(td(r.name.clone(), None, p.c(p.text)).truncate())
                                .child(td(r.kind.clone(), Some(100.), p.c(p.text)))
                                .child(
                                    td(
                                        r.cluster_ip.clone().unwrap_or_else(|| "-".into()),
                                        Some(130.),
                                        p.c(p.muted),
                                    )
                                    .truncate(),
                                )
                                .child(
                                    td(dash(r.external.join(", ")), Some(200.), p.c(p.muted))
                                        .truncate(),
                                )
                                .child(
                                    td(dash(r.ports.join(", ")), Some(200.), p.c(p.text))
                                        .truncate(),
                                )
                                .child(td(format_age(r.age_seconds), Some(52.), p.c(p.muted))),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(self.list_scroll.clone())
        .flex_1()
        .min_h_0();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(header)
            .children(Self::list_state(
                &self.services,
                "services",
                &self.listed_selector,
                p,
            ))
            .child(rows)
            .children(Self::truncated(self.services.truncated, p))
    }

    fn event_table(&self, p: Palette, cx: &mut Cx<'_>) -> Div {
        let header = thead(p)
            .child(th("Seen", Some(52.), p))
            .child(th("Type", Some(76.), p))
            .child(th("Reason", Some(150.), p))
            .child(th("Object", Some(230.), p))
            .child(th("Message", None, p));
        let rows = uniform_list(
            "kube-events",
            self.events.rows.len(),
            cx.processor(|v, range: std::ops::Range<usize>, _, cx| {
                let p = pal(cx);
                range
                    .filter_map(|i| {
                        let r = v.events.rows.get(i)?;
                        let color = if r.kind == "Warning" { p.warn } else { p.text };
                        let full: SharedString = r.message.clone().into();
                        Some(
                            row_div(("kube-event", i), p)
                                .tooltip(crate::ui::tip(full))
                                .child(td(format_age(r.last_seen_seconds), Some(52.), p.c(p.muted)))
                                .child(td(r.kind.clone(), Some(76.), p.c(color)))
                                .child(td(r.reason.clone(), Some(150.), p.c(p.text)).truncate())
                                .child(td(r.object.clone(), Some(230.), p.c(p.muted)).truncate())
                                .child(td(r.message.clone(), None, p.c(p.text)).truncate()),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(self.list_scroll.clone())
        .flex_1()
        .min_h_0();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(header)
            .children(Self::list_state(&self.events, "events", "", p))
            .child(rows)
            .children(Self::truncated(self.events.truncated, p))
    }

    fn forward_list(&self, p: Palette, cx: &mut Cx<'_>) -> AnyElement {
        if self.forwards.is_empty() {
            return empty_state_i(
                "plug",
                "No port forwards",
                "Open a pod and forward one of its ports to 127.0.0.1. Forwards keep running while this window is closed.",
                None,
                p,
            )
            .into_any_element();
        }
        let mut list = scroll("kube-forward-list").p(s(12.)).gap(s(8.));
        for (i, f) in self.forwards.iter().enumerate() {
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(10.))
                    .p(s(10.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.border))
                    .child(badge("running", p.c(p.ok)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(line_of(
                                format!("{} to port {}", f.local, f.remote),
                                p.text,
                                p,
                            ))
                            .child(line_of(
                                format!(
                                    "Profile {}: {}. Connections: {}",
                                    f.profile, f.target, f.connections
                                ),
                                p.muted,
                                p,
                            ))
                            .children(f.error.clone().map(|e| line_of(e, p.err, p))),
                    )
                    .child(act(
                        ("kube-stop-forward", i),
                        "Stop",
                        Some("square"),
                        BtnKind::Secondary,
                        true,
                        p,
                        cx,
                        move |v, _, cx| v.stop_forward(i, cx),
                    )),
            );
        }
        list.into_any_element()
    }

    // ---- the pod pane ------------------------------------------------------------

    fn pod_view(&self, p: Palette, cx: &mut Cx<'_>) -> Div {
        let Some(pane) = &self.pod else {
            return div();
        };
        let title = match (&pane.name, &pane.selector) {
            (Some(n), _) => n.clone(),
            (None, Some(sel)) => format!("Pods matching {sel}"),
            (None, None) => String::new(),
        };
        let write = self.session.as_ref().is_some_and(|s| s.permissions().write);
        let mut head = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(s(8.))
            .px(s(12.))
            .py(s(4.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(act(
                "kube-back",
                "Back",
                Some("arrow-left"),
                BtnKind::Ghost,
                true,
                p,
                cx,
                |v, _, cx| v.close_pod(cx),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(s(font::M))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            );
        if let Some(name) = pane.name.clone() {
            for (t, id, text) in [
                (PodTab::Details, "kube-pod-details", "Details"),
                (PodTab::Logs, "kube-pod-logs", "Logs"),
                (PodTab::Exec, "kube-pod-exec", "Exec"),
            ] {
                head = head.child(
                    tab(id, text, pane.tab == t, None, p)
                        .on_click(cx.listener(move |v, _, _, cx| v.show_pod_tab(t, cx))),
                );
            }
            head = head.child(act(
                "kube-delete-open-pod",
                "Delete pod",
                Some("trash-2"),
                BtnKind::Danger,
                write,
                p,
                cx,
                move |v, w, cx| v.ask(Change::DeletePod(name.clone()), w, cx),
            ));
        }
        let containers: Vec<String> = pane
            .detail
            .iter()
            .flat_map(|d| &d.details)
            .map(|c| c.name.clone())
            .collect();
        let picker = (containers.len() > 1 && pane.tab != PodTab::Details).then(|| {
            let mut row = div()
                .flex()
                .flex_wrap()
                .flex_none()
                .items_center()
                .gap(s(6.))
                .px(s(12.))
                .py(s(4.))
                .child(section("Container", p));
            for (i, c) in containers.into_iter().enumerate() {
                let on = pane.container.as_ref() == Some(&c);
                let kind = if on {
                    BtnKind::Primary
                } else {
                    BtnKind::Secondary
                };
                let choose = c.clone();
                row = row.child(act(
                    ("kube-container", i),
                    &c,
                    None,
                    kind,
                    true,
                    p,
                    cx,
                    move |v, _, cx| v.choose_container(choose.clone(), cx),
                ));
            }
            if pane.container.is_none() {
                row = row.child(line_of("Using the pod's default.", p.faint, p).w_auto());
            }
            row
        });
        let body = match pane.tab {
            PodTab::Details => self.details(p, cx),
            PodTab::Logs => self.log_view(p, cx),
            PodTab::Exec => self.exec_view(p, cx),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(head)
            .children(picker)
            .child(body)
    }

    fn details(&self, p: Palette, cx: &mut Cx<'_>) -> AnyElement {
        let Some(pane) = &self.pod else {
            return div().into_any_element();
        };
        if let Some(e) = &pane.error {
            return div()
                .p(s(12.))
                .child(line_of(e.clone(), p.err, p))
                .into_any_element();
        }
        let Some(d) = &pane.detail else {
            return div()
                .p(s(12.))
                .child(line_of("Loading the pod…", p.muted, p))
                .into_any_element();
        };
        let exec = self.session.as_ref().is_some_and(|s| s.permissions().exec);
        let forward = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(s(4.))
            .child(section("Port forward", p))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(s(8.))
                    .child(line_of("Local port", p.muted, p).w_auto())
                    .child(field(&self.inputs.local_port, 90., p))
                    .child(line_of("Pod port", p.muted, p).w_auto())
                    .child(field(&self.inputs.remote_port, 90., p))
                    .child(act(
                        "kube-forward",
                        "Forward",
                        Some("plug"),
                        BtnKind::Secondary,
                        exec,
                        p,
                        cx,
                        |v, _, cx| v.start_forward(cx),
                    )),
            )
            .children((!exec).then(|| line_of(EXEC_OFF, p.muted, p)));
        scroll("kube-details")
            .p(s(12.))
            .gap(s(10.))
            .child(summary(d, p))
            .child(forward)
            .children(containers(d, p))
            .child(events(d, p))
            .into_any_element()
    }

    fn line_list(&self, id: &'static str, exec: bool, cx: &mut Cx<'_>) -> AnyElement {
        let count = if exec {
            self.exec.lines.len()
        } else {
            self.logs.lines.len()
        };
        let list = uniform_list(
            id,
            count,
            cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                let p = pal(cx);
                let lines: &Lines = if exec { &v.exec.lines } else { &v.logs.lines };
                let selected = (!exec)
                    .then(|| v.logs.selected.and_then(|n| v.logs.lines.position(n)))
                    .flatten();
                range
                    .filter_map(|i| {
                        let l = lines.get(i)?;
                        let color = match l.kind {
                            LineKind::Plain => p.text,
                            LineKind::Matched => p.accent,
                            LineKind::Stderr => p.err,
                            LineKind::Note => p.faint,
                        };
                        Some(
                            crate::qa::idiv((id, i))
                                .flex()
                                .w_full()
                                .items_center()
                                .gap(s(8.))
                                .h(s(LINE_H))
                                .px(s(12.))
                                .font_family(font::MONO)
                                .text_size(s(font::S))
                                .when(selected == Some(i), |d| d.bg(p.c(p.raised)))
                                .when(!exec, |d| {
                                    d.cursor_pointer().on_click(cx.listener(move |v, _, _, cx| {
                                        let number = v.logs.lines.number(i);
                                        v.logs.selected =
                                            (v.logs.selected != Some(number)).then_some(number);
                                        cx.notify();
                                    }))
                                })
                                .children(l.prefix.clone().map(|x| {
                                    div()
                                        .w(s(170.))
                                        .flex_none()
                                        .truncate()
                                        .text_color(p.c(p.info))
                                        .child(x)
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(p.c(color))
                                        .child(l.text.clone()),
                                ),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(self.line_scroll.clone())
        .flex_1()
        .min_h_0();
        list.into_any_element()
    }

    fn log_view(&self, p: Palette, cx: &mut Cx<'_>) -> AnyElement {
        let running = self.logs.running;
        let (follow, previous, ignore) =
            (self.logs.follow, self.logs.previous, self.logs.ignore_case);
        let labelled = |text: &str, input: &gpui::Entity<InputState>, w: f32| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(s(6.))
                .child(line_of(text.to_owned(), p.muted, p).w_auto())
                .child(field(input, w, p))
        };
        let controls = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .gap(s(10.))
            .px(s(12.))
            .py(s(6.))
            .child(labelled("Since", &self.inputs.since, 90.))
            .child(labelled("Last", &self.inputs.tail, 80.))
            .child(labelled("Grep", &self.inputs.grep, 200.))
            .child(check(
                "kube-ignore-case",
                "Ignore case",
                ignore,
                p,
                cx,
                |v, cx| {
                    v.logs.ignore_case = !v.logs.ignore_case;
                    v.start_logs(cx)
                },
            ))
            .child(check("kube-follow", "Follow", follow, p, cx, |v, cx| {
                v.logs.follow = !v.logs.follow;
                v.start_logs(cx)
            }))
            .child(check(
                "kube-previous",
                "Previous run",
                previous,
                p,
                cx,
                |v, cx| {
                    v.logs.previous = !v.logs.previous;
                    v.start_logs(cx)
                },
            ))
            .child(act(
                "kube-logs-start",
                "Reload",
                Some("refresh-cw"),
                BtnKind::Primary,
                true,
                p,
                cx,
                |v, _, cx| v.start_logs(cx),
            ))
            .child(act(
                "kube-logs-stop",
                "Stop",
                Some("square"),
                BtnKind::Secondary,
                running,
                p,
                cx,
                |v, _, cx| v.stop_logs(cx),
            ))
            .child(act(
                "kube-logs-copy",
                "Copy",
                Some("copy"),
                BtnKind::Ghost,
                self.logs.lines.len() > 0,
                p,
                cx,
                |v, _, cx| v.copy_logs(cx),
            ));
        let status = if running {
            "Reading…".to_owned()
        } else if self.logs.lines.len() == 0 {
            "No lines.".to_owned()
        } else {
            format!("{} lines.", self.logs.lines.len())
        };
        let dropped = self.logs.lines.dropped();
        let status = if dropped > 0 {
            format!("{status} {dropped} older lines were dropped to limit memory.")
        } else {
            status
        };
        let full = self
            .logs
            .selected
            .and_then(|n| self.logs.lines.position(n))
            .and_then(|i| self.logs.lines.get(i))
            .map(|l| l.plain());
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(controls)
            .children(
                self.logs
                    .error
                    .clone()
                    .map(|e| line_of(e, p.err, p).flex_none().px(s(12.))),
            )
            .child(self.line_list("kube-log-lines", false, cx))
            .children(full.map(|t| {
                div()
                    .id("kube-log-full")
                    .flex_none()
                    .max_h(s(120.))
                    .overflow_y_scroll()
                    .px(s(12.))
                    .py(s(6.))
                    .border_t_1()
                    .border_color(p.c(p.border))
                    .child(mono(t, p))
            }))
            .child(
                line_of(
                    format!("{status} Click a line to see all of it."),
                    p.faint,
                    p,
                )
                .flex_none()
                .px(s(12.))
                .py(s(3.)),
            )
            .into_any_element()
    }

    fn exec_view(&self, p: Palette, cx: &mut Cx<'_>) -> AnyElement {
        let allowed = self.session.as_ref().is_some_and(|s| s.permissions().exec);
        let running = self.exec.running;
        let result = self.exec.result.as_ref().map(|r| match r {
            Ok(code) => (
                format!("Exit code {code}"),
                if *code == 0 { p.ok } else { p.err },
            ),
            Err(e) => (e.clone(), p.err),
        });
        let shell = self.shell_command();
        let offered = matches!(shell, Some(Ok(_)));
        let intro = if cfg!(windows) {
            "Rigel has no built-in terminal. For an interactive shell, copy this command into PowerShell:"
        } else {
            "Rigel has no built-in terminal. For an interactive shell, copy this command into a terminal:"
        };
        let shell = match shell {
            Some(Ok(command)) => mono(command, p),
            Some(Err(why)) => line_of(why, p.err, p),
            None => div(),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(8.))
                    .px(s(12.))
                    .py(s(6.))
                    .child(field_flex(&self.inputs.command, p))
                    .child(act(
                        "kube-run",
                        "Run",
                        Some("play"),
                        BtnKind::Primary,
                        allowed && !running,
                        p,
                        cx,
                        |v, _, cx| v.run_command(cx),
                    ))
                    .child(act(
                        "kube-run-stop",
                        "Disconnect",
                        Some("square"),
                        BtnKind::Secondary,
                        running,
                        p,
                        cx,
                        |v, _, cx| v.stop_command(cx),
                    )),
            )
            .child(
                line_of(
                    if allowed {
                        "Runs without a shell. For pipes or variables use: sh -c '...'"
                    } else {
                        EXEC_OFF
                    },
                    p.muted,
                    p,
                )
                .flex_none()
                .px(s(12.)),
            )
            .children(result.map(|(t, c)| line_of(t, c, p).flex_none().px(s(12.)).py(s(4.))))
            .children((self.exec.lines.dropped() > 0).then(|| {
                line_of("Earlier output was dropped to limit memory.", p.warn, p)
                    .flex_none()
                    .px(s(12.))
            }))
            .child(self.line_list("kube-exec-lines", true, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(s(4.))
                    .px(s(12.))
                    .py(s(8.))
                    .border_t_1()
                    .border_color(p.c(p.hairline))
                    .child(line_of(intro, p.muted, p))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .child(shell.flex_1())
                            .child(act(
                                "kube-copy-shell",
                                "Copy shell command",
                                Some("copy"),
                                BtnKind::Secondary,
                                allowed && offered,
                                p,
                                cx,
                                |v, _, cx| v.copy_shell_command(cx),
                            )),
                    ),
            )
            .into_any_element()
    }

    // ---- dialogs -------------------------------------------------------------------

    fn dialog_view(&self, p: Palette, cx: &mut Cx<'_>) -> Option<AnyElement> {
        let dialog = self.dialog.as_ref()?;
        let title = |t: &str| {
            div()
                .flex_none()
                .text_size(s(font::L))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(p.text))
                .child(t.to_owned())
        };
        let cancel = |cx: &mut Cx<'_>| {
            act(
                "kube-cancel",
                "Cancel",
                None,
                BtnKind::Secondary,
                true,
                p,
                cx,
                |v, _, cx| {
                    v.dismiss(cx);
                },
            )
        };
        let buttons = |items: Vec<Stateful<Div>>| {
            div()
                .flex()
                .flex_none()
                .justify_end()
                .gap(s(8.))
                .children(items)
        };
        let body: Vec<AnyElement> = match dialog {
            Dialog::Pick(what) => self.picker(*what, p, cx),
            Dialog::Add => {
                let form = self.add;
                let target = cx.entity().downgrade();
                vec![
                    title("Add a Kubernetes profile").into_any_element(),
                    section("Name", p).into_any_element(),
                    div()
                        .flex()
                        .flex_none()
                        .child(field_flex(&self.inputs.name, p))
                        .into_any_element(),
                    section("Kubeconfig file", p).into_any_element(),
                    div()
                        .flex()
                        .flex_none()
                        .gap(s(8.))
                        .child(field_flex(&self.inputs.path, p))
                        .child(act(
                            "kube-browse",
                            "Choose…",
                            Some("folder-open"),
                            BtnKind::Secondary,
                            true,
                            p,
                            cx,
                            |v, w, cx| v.browse(w, cx),
                        ))
                        .into_any_element(),
                    div()
                        .flex()
                        .flex_none()
                        .child(segmented(
                            "kube-add-source",
                            &["Import a copy", "Link to the file"],
                            usize::from(form.link),
                            p,
                            move |i, _, cx| {
                                target
                                    .update(cx, |v, cx| {
                                        v.add.link = i == 1;
                                        cx.notify();
                                    })
                                    .ok();
                            },
                        ))
                        .into_any_element(),
                    line_of(
                        if form.link {
                            "The file is read on every use; only its path is stored."
                        } else {
                            "An encrypted copy is stored in Rigel's secrets vault, outside any project."
                        },
                        p.muted,
                        p,
                    )
                    .into_any_element(),
                    check("kube-add-exec", "Allow exec, shell and port-forward", form.allow_exec, p, cx, |v, cx| {
                        v.add.allow_exec = !v.add.allow_exec;
                        cx.notify();
                    })
                    .into_any_element(),
                    check("kube-add-write", "Allow changes (restart, scale, delete)", form.allow_write, p, cx, |v, cx| {
                        v.add.allow_write = !v.add.allow_write;
                        cx.notify();
                    })
                    .into_any_element(),
                    buttons(vec![
                        cancel(cx),
                        act(
                            "kube-add-continue",
                            "Continue",
                            None,
                            BtnKind::Primary,
                            true,
                            p,
                            cx,
                            |v, _, cx| v.continue_add(cx),
                        ),
                    ])
                    .into_any_element(),
                ]
            }
            Dialog::Review {
                prepared,
                path,
                name,
            } => {
                let runs = !prepared.programs.is_empty();
                let mut review = shrinking_scroll("kube-review").gap(s(8.)).child(
                    mono(format!("File: {}", visible(&path.display().to_string())), p).flex_none(),
                );
                for w in &prepared.warnings {
                    review = review.child(line_of(format!("Warning: {w}"), p.warn, p).flex_none());
                }
                if runs {
                    review = review
                        .child(line_of(TRUSTED_WITH, p.muted, p).flex_none())
                        .children(programs(&prepared.programs, None, p));
                }
                vec![
                    title(&if runs {
                        format!("\"{name}\" runs programs on your computer")
                    } else {
                        format!("Add \"{name}\"?")
                    })
                    .into_any_element(),
                    review.into_any_element(),
                    buttons(vec![
                        cancel(cx),
                        act(
                            "kube-allow-add",
                            if runs {
                                "Allow these programs and add"
                            } else {
                                "Add anyway"
                            },
                            None,
                            BtnKind::Primary,
                            true,
                            p,
                            cx,
                            |v, _, cx| v.confirm_add(cx),
                        ),
                    ])
                    .into_any_element(),
                ]
            }
            Dialog::Approve {
                name,
                programs: list,
                approved,
                warnings,
            } => vec![
                title(&format!("Allow \"{name}\" to run these programs?")).into_any_element(),
                line_of(
                    "This kubeconfig runs programs on your computer to sign in. Entries marked \"not yet approved\" are new or changed since you approved them.",
                    p.muted,
                    p,
                )
                .into_any_element(),
                shrinking_scroll("kube-approve")
                    .gap(s(8.))
                    .children(warnings.iter().enumerate().map(|(i, w)| {
                        line_of(format!("Warning: {w}"), p.warn, p)
                            .flex_none()
                            .debug_selector(move || format!("kube-approve-warning-{i}"))
                    }))
                    .child(line_of(TRUSTED_WITH, p.muted, p).flex_none())
                    .children(programs(list, Some(approved), p))
                    .into_any_element(),
                buttons(vec![
                    cancel(cx),
                    act(
                        "kube-approve-run",
                        "Allow these programs",
                        None,
                        BtnKind::Primary,
                        true,
                        p,
                        cx,
                        |v, _, cx| v.approve(cx),
                    ),
                ])
                .into_any_element(),
            ],
            Dialog::Remove(name) => vec![
                title(&format!("Remove profile \"{name}\"?")).into_any_element(),
                line_of(
                    "Rigel forgets the profile, deletes its stored copy and stops its port forwards. A linked file is not touched.",
                    p.muted,
                    p,
                )
                .into_any_element(),
                buttons(vec![
                    cancel(cx),
                    act(
                        "kube-remove-confirm",
                        "Remove",
                        None,
                        BtnKind::Danger,
                        true,
                        p,
                        cx,
                        |v, _, cx| v.confirm_remove(cx),
                    ),
                ])
                .into_any_element(),
            ],
            Dialog::Confirm { session, change } => {
                let (head, note, go) = match change {
                    Change::DeletePod(n) => (
                        format!("Delete pod {n}?"),
                        "Its controller, if it has one, starts a new pod.",
                        "Delete",
                    ),
                    Change::Restart(n) => (
                        format!("Restart deployment {n}?"),
                        "Its pods are replaced a few at a time.",
                        "Restart",
                    ),
                    Change::Scale(n) => (
                        format!("Scale deployment {n}"),
                        "Set the number of replicas. 0 stops every pod.",
                        "Scale",
                    ),
                };
                let mut body = vec![
                    title(&head).into_any_element(),
                    line_of(
                        format!(
                            "Profile {}, context {}, namespace {}.",
                            self.profile.as_deref().unwrap_or("-"),
                            clean(session.context()),
                            session.namespace()
                        ),
                        p.text,
                        p,
                    )
                    .into_any_element(),
                    line_of(note, p.muted, p).into_any_element(),
                ];
                if matches!(change, Change::Scale(_)) {
                    body.push(
                        div()
                            .flex()
                            .flex_none()
                            .child(field(&self.inputs.replicas, 120., p))
                            .into_any_element(),
                    );
                }
                body.push(
                    buttons(vec![
                        cancel(cx),
                        act(
                            "kube-confirm",
                            go,
                            None,
                            BtnKind::Danger,
                            true,
                            p,
                            cx,
                            |v, _, cx| v.confirm_change(cx),
                        ),
                    ])
                    .into_any_element(),
                );
                body
            }
        };
        let card = crate::qa::idiv("kube-dialog")
            .flex()
            .flex_col()
            .gap(s(10.))
            .w(s(640.))
            .max_w(gpui::relative(0.94))
            .max_h(gpui::relative(0.92))
            .p(s(16.))
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .children(body)
            .children(
                self.dialog_error
                    .clone()
                    .map(|e| line_of(e, p.err, p).flex_none()),
            );
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::black().opacity(0.4))
                .child(card)
                .into_any_element(),
        )
    }

    fn picker(&self, what: Picker, p: Palette, cx: &mut Cx<'_>) -> Vec<AnyElement> {
        let title = match what {
            Picker::Profile => "Choose a profile",
            Picker::Context => "Choose a context",
            Picker::Namespace => "Choose a namespace",
        };
        let choices = self.choices(what, cx);
        let count = choices.len();
        let typed = self.inputs.pick.read(cx).value().trim().to_owned();
        // A cluster may forbid listing namespaces: any name can be typed.
        let custom = (what == Picker::Namespace && !typed.is_empty() && !choices.contains(&typed))
            .then(|| typed.clone());
        let contexts: Vec<(String, String)> = if what == Picker::Context {
            self.contexts
                .iter()
                .map(|c| (c.raw_name.clone(), c.server.clone()))
                .collect()
        } else {
            Vec::new()
        };
        let list = uniform_list(
            "kube-choices",
            count,
            cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                let p = pal(cx);
                range
                    .filter_map(|i| {
                        let name = choices.get(i)?.clone();
                        let server = contexts.iter().find(|c| c.0 == name).map(|c| c.1.clone());
                        let value = name.clone();
                        Some(
                            row_div(("kube-choice", i), p)
                                .cursor_pointer()
                                .gap(s(10.))
                                .px(s(8.))
                                .tab_index(0)
                                .hover(move |h| h.bg(p.c(p.raised)))
                                .focus(move |h| h.bg(p.c(p.raised)))
                                .on_click(
                                    cx.listener(move |v, _, _, cx| {
                                        v.choose(what, value.clone(), cx)
                                    }),
                                )
                                .child(td(clean(&name), None, p.c(p.text)).truncate())
                                .children(
                                    server.map(|s2| td(s2, Some(260.), p.c(p.faint)).truncate()),
                                ),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(self.pick_scroll.clone())
        .h(s((count.clamp(1, 10) as f32) * crate::theme::row_h()));
        let mut out = vec![
            div()
                .flex_none()
                .text_size(s(font::L))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title)
                .into_any_element(),
            div()
                .flex()
                .flex_none()
                .child(field_flex(&self.inputs.pick, p))
                .into_any_element(),
            list.into_any_element(),
        ];
        if let Some(note) = self
            .namespaces_note
            .clone()
            .filter(|_| what == Picker::Namespace)
        {
            out.push(line_of(note, p.muted, p).into_any_element());
        }
        if let Some(name) = custom {
            let value = name.clone();
            out.push(
                act(
                    "kube-use-typed",
                    &format!("Use namespace {name}"),
                    None,
                    BtnKind::Primary,
                    true,
                    p,
                    cx,
                    move |v, _, cx| v.choose_namespace(value.clone(), cx),
                )
                .into_any_element(),
            );
        }
        out.push(
            div()
                .flex()
                .flex_none()
                .justify_end()
                .child(act(
                    "kube-cancel",
                    "Cancel",
                    None,
                    BtnKind::Secondary,
                    true,
                    p,
                    cx,
                    |v, _, cx| {
                        v.dismiss(cx);
                    },
                ))
                .into_any_element(),
        );
        out
    }
}

/// The programs a kubeconfig runs, exactly as they will run.
/// `approved` marks which entries of a saved profile still need approval.
fn programs(list: &[LocalProgram], approved: Option<&[String]>, p: Palette) -> Vec<Div> {
    list.iter()
        .enumerate()
        .map(|(i, program)| {
            let mut d = div()
                .debug_selector(move || format!("kube-program-{i}"))
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(3.))
                .p(s(10.))
                .rounded(s(radius::M))
                .bg(p.c(p.bg))
                .border_1()
                .border_color(p.c(p.hairline))
                .children(approved.map(|known| {
                    let (text, color) = if known.contains(&program.fingerprint) {
                        ("approved before", p.muted)
                    } else {
                        ("not yet approved", p.warn)
                    };
                    div().flex().child(badge(text, p.c(color)))
                }))
                .child(line_of(
                    format!("User {}, for {}:", program.user, program.server),
                    p.muted,
                    p,
                ))
                .child(mono(program.command_line(), p));
            for e in &program.env {
                d = d.child(mono(format!("with {e}"), p));
            }
            for name in &program.drop_env {
                d = d.child(mono(format!("without {name}"), p));
            }
            if let Some(proxy) = &program.proxy {
                d = d.child(line_of(
                    format!("Its credentials are sent through the proxy {proxy}"),
                    p.warn,
                    p,
                ));
            }
            d
        })
        .collect()
}

fn summary(d: &PodDetail, p: Palette) -> Div {
    let pod = &d.pod;
    let or_dash = |s: &Option<String>| s.clone().unwrap_or_else(|| "-".into());
    let pairs = |m: &std::collections::BTreeMap<String, String>| {
        m.iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(s(3.))
        .child(kv("Status", pod.status.clone(), p))
        .child(kv("Ready", format!("{}/{}", pod.ready, pod.containers), p))
        .child(kv("Restarts", pod.restarts.to_string(), p))
        .child(kv("Age", format_age(pod.age_seconds), p))
        .child(kv("Node", or_dash(&pod.node), p))
        .child(kv("Pod IP", or_dash(&d.ip), p))
        .child(kv("Account", or_dash(&d.service_account), p))
        .child(kv("Owner", or_dash(&d.owner), p));
    for (title, value) in [
        ("Labels", pairs(&d.labels)),
        ("Annotations", pairs(&d.annotations)),
        ("Conditions", d.conditions.join(", ")),
        ("Volumes", d.volumes.join(", ")),
    ] {
        if !value.is_empty() {
            out = out.child(kv(title, value, p));
        }
    }
    out
}

fn containers(d: &PodDetail, p: Palette) -> Vec<Div> {
    d.details
        .iter()
        .map(|c| {
            let kind = if c.init {
                "Init container"
            } else {
                "Container"
            };
            let mut out = div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(3.))
                .child(section(&format!("{kind} {}", c.name), p))
                .child(kv("Image", c.image.clone(), p))
                .child(kv("State", c.state.clone(), p))
                .child(kv("Restarts", c.restarts.to_string(), p));
            for (title, values) in [
                ("Ports", &c.ports),
                // Names and sources only: the library never returns values.
                ("Env", &c.env),
                ("Requests", &c.requests),
                ("Limits", &c.limits),
            ] {
                if !values.is_empty() {
                    out = out.child(kv(title, values.join(", "), p));
                }
            }
            out
        })
        .collect()
}

fn events(d: &PodDetail, p: Palette) -> Div {
    let mut out = div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(s(3.))
        .child(section("Events", p));
    if let Some(e) = &d.events_error {
        return out.child(line_of(without_cli_advice(e), p.err, p));
    }
    if d.events.is_empty() {
        return out.child(line_of("No events.", p.muted, p));
    }
    for e in &d.events {
        let color = if e.kind == "Warning" { p.warn } else { p.text };
        out = out.child(line_of(
            format!(
                "{}  {}  {}: {} (x{})",
                format_age(e.last_seen_seconds),
                e.kind,
                e.reason,
                e.message,
                e.count
            ),
            color,
            p,
        ));
    }
    out
}

impl Render for KubeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let body: AnyElement = if self.profiles.is_empty() && self.tab != Tab::Forwards {
            let add = act(
                "kube-add-first",
                "Add profile",
                Some("plus"),
                BtnKind::Primary,
                true,
                p,
                cx,
                |v, w, cx| v.show_add(w, cx),
            );
            empty_state_i(
                "cloud",
                "Add a Kubernetes profile",
                "Choose a kubeconfig file. It is stored outside your project and is read-only until you allow more.",
                Some(add.into_any_element()),
                p,
            )
            .into_any_element()
        } else {
            let content: AnyElement = if self.tab == Tab::Forwards {
                self.forward_list(p, cx)
            } else if self.connecting {
                div()
                    .p(s(12.))
                    .child(line_of("Connecting…", p.muted, p))
                    .into_any_element()
            } else if self.session.is_none() {
                let text = self
                    .error
                    .clone()
                    .unwrap_or_else(|| "Choose a profile to connect.".into());
                div()
                    .p(s(12.))
                    .child(line_of(
                        text,
                        if self.error.is_some() { p.err } else { p.muted },
                        p,
                    ))
                    .into_any_element()
            } else if self.pod.is_some() {
                self.pod_view(p, cx).into_any_element()
            } else {
                let table = match self.tab {
                    Tab::Pods => self.pod_table(p, cx),
                    Tab::Deployments => self.deployment_table(p, cx),
                    Tab::Services => self.service_table(p, cx),
                    Tab::Events | Tab::Forwards => self.event_table(p, cx),
                };
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .when(self.tab != Tab::Events, |d| d.child(self.filters(p, cx)))
                    .child(table)
                    .into_any_element()
            };
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(self.list_tabs(p, cx))
                .child(content)
                .into_any_element()
        };
        let dialog = self.dialog_view(p, cx);
        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .text_color(p.c(p.text))
            .child(self.bar(p, cx))
            .children(self.banners(p))
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
            .children(dialog)
    }
}
