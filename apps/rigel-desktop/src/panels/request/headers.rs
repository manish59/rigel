//! Headers panel: a key/value table (enable toggle, description, bulk edit)
//! plus a read-only preview of the headers Rigel adds on its own.

use std::collections::BTreeSet;

use gpui::Focusable as _;
use gpui::prelude::*;
use gpui::{AnyView, App, Context, Entity, IntoElement, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_app_core::state::bulk::{from_bulk, to_bulk};
use rigel_app_core::state::headers::{
    AutoHeader, AutoHeaderSource, AutoHeaderState, PreviewInput, auto_headers,
};
use rigel_model::{KeyValue, Request, RequestSettings};
use rigel_script::VariableScopes;

use super::suggest;
use super::{PanelCtx, PanelDef, count_badge};
use crate::model::{Draft, DraftEvent};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{KvCol, icon_btn, kv_col, kv_header, label};

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "headers",
    title: "Headers",
    badge: |r| count_badge(r.headers.iter().filter(|h| h.enabled).count()),
    build,
};

fn build(ctx: &PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
    let draft = ctx.draft.clone();
    cx.new(|cx| HeadersPanel::new(draft, window, cx)).into()
}

// ---- pure logic -------------------------------------------------------------

/// One editable table row, as plain strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RowData {
    pub enabled: bool,
    pub key: String,
    pub value: String,
    pub description: String,
}

/// Build the stored headers from table rows. Blank descriptions are dropped.
pub(crate) fn rows_to_headers(rows: &[RowData]) -> Vec<KeyValue> {
    rows.iter()
        .map(|r| KeyValue {
            key: r.key.clone(),
            value: r.value.clone(),
            enabled: r.enabled,
            description: (!r.description.trim().is_empty()).then(|| r.description.clone()),
        })
        .collect()
}

/// Table rows for stored headers.
pub(crate) fn headers_to_rows(headers: &[KeyValue]) -> Vec<RowData> {
    headers
        .iter()
        .map(|h| RowData {
            enabled: h.enabled,
            key: h.key.clone(),
            value: h.value.clone(),
            description: h.description.clone().unwrap_or_default(),
        })
        .collect()
}

/// Headers Rigel adds by itself for this request (User-Agent, Content-Type,
/// Content-Length, Host, auth...). Variables are not resolved here.
pub(crate) fn auto_preview(req: &Request) -> Vec<AutoHeader> {
    let vars = VariableScopes::default();
    let disabled: BTreeSet<String> = req
        .settings
        .disabled_auto_headers
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    auto_headers(&PreviewInput {
        request: req,
        auth: &req.auth,
        vars: &vars,
        cookies: None,
        disabled: &disabled,
    })
}

/// Turn an automatic header off (or back on) for this request.
pub(crate) fn set_auto_disabled(settings: &mut RequestSettings, name: &str, disabled: bool) {
    let list = &mut settings.disabled_auto_headers;
    list.retain(|h| !h.eq_ignore_ascii_case(name));
    if disabled {
        list.push(name.to_owned());
    }
}

fn source_label(s: AutoHeaderSource) -> &'static str {
    match s {
        AutoHeaderSource::Url => "URL",
        AutoHeaderSource::Transport => "client",
        AutoHeaderSource::Body => "body",
        AutoHeaderSource::Auth => "auth",
        AutoHeaderSource::Cookies => "cookies",
    }
}

// ---- panel ------------------------------------------------------------------

struct Row {
    enabled: bool,
    key: Entity<InputState>,
    value: Entity<InputState>,
    desc: Entity<InputState>,
    _subs: [Subscription; 3],
}

/// The Headers panel entity.
pub struct HeadersPanel {
    draft: Entity<Draft>,
    rows: Vec<Row>,
    bulk: Option<Entity<InputState>>,
    bulk_sub: Option<Subscription>,
    show_auto: bool,
    presets_open: bool,
    auto: Vec<AutoHeader>,
    auto_stale: bool,
    writing: bool,
    _sub: Subscription,
}

impl HeadersPanel {
    fn new(draft: Entity<Draft>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sub = cx.subscribe_in(
            &draft,
            window,
            |this: &mut Self, _, ev: &DraftEvent, window, cx| {
                if *ev == DraftEvent::Edited && !this.writing {
                    this.auto_stale = true;
                    if this.bulk.is_none() {
                        this.rebuild(window, cx);
                    }
                    cx.notify();
                }
            },
        );
        let mut this = Self {
            draft,
            rows: Vec::new(),
            bulk: None,
            bulk_sub: None,
            show_auto: true,
            presets_open: false,
            auto: Vec::new(),
            auto_stale: true,
            writing: false,
            _sub: sub,
        };
        this.rebuild(window, cx);
        this
    }

    fn rebuild(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let data = headers_to_rows(&self.draft.read(cx).request.headers);
        // Skip when the table already shows this content (keeps focus).
        if self.table_data(cx) == data {
            return;
        }
        self.rows = data.iter().map(|d| self.make_row(d, window, cx)).collect();
    }

    fn make_row(&self, d: &RowData, window: &mut Window, cx: &mut Context<Self>) -> Row {
        let mk = |ph: &'static str, text: &str, window: &mut Window, cx: &mut Context<Self>| {
            let text = text.to_owned();
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(ph));
            input.update(cx, |s, cx| s.set_value(text, window, cx));
            let sub = cx.subscribe(&input, |this: &mut Self, _, ev: &InputEvent, cx| {
                match ev {
                    InputEvent::Change => this.commit(cx),
                    // The suggestion strip follows the focused cell.
                    InputEvent::Focus | InputEvent::Blur => cx.notify(),
                    _ => {}
                }
            });
            (input, sub)
        };
        let (key, s1) = mk("Header", &d.key, window, cx);
        let (value, s2) = mk("Value", &d.value, window, cx);
        let (desc, s3) = mk("Description", &d.description, window, cx);
        Row {
            enabled: d.enabled,
            key,
            value,
            desc,
            _subs: [s1, s2, s3],
        }
    }

    fn table_data(&self, cx: &App) -> Vec<RowData> {
        self.rows
            .iter()
            .map(|r| RowData {
                enabled: r.enabled,
                key: r.key.read(cx).value().to_string(),
                value: r.value.read(cx).value().to_string(),
                description: r.desc.read(cx).value().to_string(),
            })
            .collect()
    }

    fn write(&mut self, headers: Vec<KeyValue>, cx: &mut Context<Self>) {
        if self.draft.read(cx).request.headers == headers {
            return;
        }
        self.writing = true;
        self.draft.update(cx, |d, cx| {
            d.request.headers = headers;
            d.dirty = true;
            cx.emit(DraftEvent::Edited);
            cx.notify();
        });
        self.writing = false;
        self.auto_stale = true;
    }

    /// Push the table's content into the draft.
    fn commit(&mut self, cx: &mut Context<Self>) {
        let headers = rows_to_headers(&self.table_data(cx));
        self.write(headers, cx);
        cx.notify();
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.make_row(
            &RowData {
                enabled: true,
                key: String::new(),
                value: String::new(),
                description: String::new(),
            },
            window,
            cx,
        );
        let key = row.key.clone();
        self.rows.push(row);
        self.commit(cx);
        key.update(cx, |s, cx| s.focus(window, cx));
    }

    fn remove_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.rows.len() {
            self.rows.remove(ix);
            self.commit(cx);
        }
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.enabled = !r.enabled;
            self.commit(cx);
        }
    }

    fn toggle_bulk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bulk.take().is_some() {
            self.bulk_sub = None;
            self.rebuild(window, cx);
        } else {
            let text = to_bulk(&self.draft.read(cx).request.headers);
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .multi_line(true)
                    .placeholder("Header: value (prefix a line with // to disable it)")
            });
            input.update(cx, |st, cx| st.set_value(text, window, cx));
            self.bulk_sub = Some(cx.subscribe(
                &input,
                |this: &mut Self, input, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let text = input.read(cx).value().to_string();
                        let old = this.draft.read(cx).request.headers.clone();
                        this.write(from_bulk(&text, &old), cx);
                        cx.notify();
                    }
                },
            ));
            self.bulk = Some(input);
        }
        cx.notify();
    }

    /// Put a suggestion into a cell. A chosen name moves on to the value.
    fn apply_suggestion(
        &mut self,
        ix: usize,
        name_col: bool,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = self.rows.get(ix) else { return };
        let (target, next) = if name_col {
            (r.key.clone(), Some(r.value.clone()))
        } else {
            (r.value.clone(), None)
        };
        let text = text.to_owned();
        target.update(cx, |st, cx| st.set_value(text, window, cx));
        self.commit(cx);
        if let Some(n) = next {
            n.update(cx, |st, cx| st.focus(window, cx));
        }
    }

    fn apply_preset(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preset) = suggest::PRESETS.get(ix) else {
            return;
        };
        let merged = suggest::apply_preset(&self.draft.read(cx).request.headers, preset);
        self.write(merged, cx);
        self.presets_open = false;
        self.rebuild(window, cx);
        cx.notify();
    }

    fn set_auto(&mut self, name: &str, disabled: bool, cx: &mut Context<Self>) {
        self.writing = true;
        self.draft.update(cx, |d, cx| {
            set_auto_disabled(&mut d.request.settings, name, disabled);
            d.dirty = true;
            cx.emit(DraftEvent::Edited);
            cx.notify();
        });
        self.writing = false;
        self.auto_stale = true;
        cx.notify();
    }
}

fn text_button(
    id: impl Into<gpui::ElementId>,
    text: &'static str,
    p: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .h(s(28.))
        .px(s(10.))
        .rounded(s(radius::M))
        .border_1()
        .border_color(p.c(p.border))
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .cursor_pointer()
        .hover(move |st| st.bg(p.c(p.raised)).text_color(p.c(p.text)))
        .focus(move |st| st.border_color(p.c(p.accent)))
        .tab_index(0)
        .child(text)
}

impl Render for HeadersPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        if self.show_auto && self.auto_stale {
            self.auto = auto_preview(&self.draft.read(cx).request);
            self.auto_stale = false;
        }

        let body = if let Some(bulk) = &self.bulk {
            div()
                .flex_1()
                .min_h(s(120.))
                .p(s(8.))
                .rounded(s(radius::M))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.border))
                .font_family(font::MONO)
                .text_size(s(font::S + 0.5))
                .child(
                    Input::new(bulk)
                        .h_full()
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false),
                )
                .into_any_element()
        } else {
            let rows: Vec<_> = self
                .rows
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let on = r.enabled;
                    // Suggestions for whichever of this row's name/value is focused.
                    let key_focus = r.key.read(cx).focus_handle(cx).is_focused(window);
                    let val_focus = r.value.read(cx).focus_handle(cx).is_focused(window);
                    let key_text = r.key.read(cx).value().to_string();
                    let sugg: Vec<&'static str> = if key_focus {
                        suggest::name_suggestions(&key_text, 8)
                    } else if val_focus {
                        let v = r.value.read(cx).value().to_string();
                        suggest::value_suggestions(&key_text, &v, 8)
                    } else {
                        Vec::new()
                    };
                    let strip = (!sugg.is_empty()).then(|| {
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(s(4.))
                            .pl(s(24.))
                            .py(s(3.))
                            .child(
                                div()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(if key_focus { "Names" } else { "Values" }),
                            )
                            .children(sugg.into_iter().enumerate().map(|(si, text)| {
                                div()
                                    .id(("hdr-sug", i * 16 + si))
                                    .px(s(7.))
                                    .h(s(20.))
                                    .flex()
                                    .items_center()
                                    .rounded(s(10.))
                                    .bg(p.c(p.raised))
                                    .border_1()
                                    .border_color(p.c(p.border))
                                    .font_family(font::MONO)
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.muted))
                                    .cursor_pointer()
                                    .hover(move |st| {
                                        st.text_color(p.c(p.text)).border_color(p.c(p.accent))
                                    })
                                    .on_mouse_down(
                                        gpui::MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.apply_suggestion(i, key_focus, text, window, cx)
                                        }),
                                    )
                                    .child(text)
                            }))
                    });
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(s(8.))
                                .h(s(34.))
                                .child(
                                    div()
                                        .id(("hdr-on", i))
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
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| this.toggle(i, cx)),
                                        )
                                        .child(if on { "✓" } else { "" }),
                                )
                                .child(cell(&r.key, on, p, KvCol::Key, true))
                                .child(cell(&r.value, on, p, KvCol::Value, false))
                                .child(cell(&r.desc, on, p, KvCol::Desc, false))
                                .child(icon_btn(("hdr-del", i), "✕", "Remove", p).on_click(
                                    cx.listener(move |this, _, _, cx| this.remove_row(i, cx)),
                                )),
                        )
                        .children(strip)
                })
                .collect();
            let table = div().flex().flex_col().children(rows);
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(s(80.))
                .child(kv_header(
                    &[
                        (KvCol::Key, "Header"),
                        (KvCol::Value, "Value"),
                        (KvCol::Desc, "Description"),
                    ],
                    p,
                ))
                .child(div().flex_1().min_h_0().child(crate::ui::vscroll(
                    "hdr-scroll",
                    window,
                    cx,
                    table,
                )))
                .into_any_element()
        };

        let bulk_on = self.bulk.is_some();
        let auto_on = self.show_auto;
        let auto_rows = self.auto.iter().enumerate().map(|(i, h)| {
            let state = h.state;
            let name = h.name.clone();
            let active = state == AutoHeaderState::Active;
            div()
                .flex()
                .items_center()
                .gap(s(10.))
                .h(s(26.))
                .text_size(s(font::S))
                .font_family(font::MONO)
                .when(!active, |d| d.opacity(0.55))
                .child(
                    div()
                        .w(s(150.))
                        .flex_none()
                        .text_color(p.c(p.text))
                        .child(h.name.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_color(p.c(p.muted))
                        .child(h.value.clone()),
                )
                .child(
                    div()
                        .w(s(64.))
                        .flex_none()
                        .text_color(p.c(p.faint))
                        .child(source_label(h.source)),
                )
                .child(match state {
                    AutoHeaderState::Overridden => div()
                        .w(s(80.))
                        .flex_none()
                        .text_color(p.c(p.warn))
                        .child("overridden")
                        .into_any_element(),
                    _ => text_button(
                        ("auto-toggle", i),
                        if active { "Turn off" } else { "Turn on" },
                        p,
                    )
                    .h(s(22.))
                    .w(s(80.))
                    .flex_none()
                    .justify_center()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_auto(&name, active, cx);
                    }))
                    .into_any_element(),
                })
        });

        div()
            .flex()
            .flex_col()
            .size_full()
            .p(s(14.))
            .gap(s(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(label("Headers", p))
                    .child(
                        div()
                            .flex()
                            .gap(s(6.))
                            .when(!bulk_on, |d| {
                                d.child(text_button("hdr-add", "+ Add header", p).on_click(
                                    cx.listener(|this, _, window, cx| this.add_row(window, cx)),
                                ))
                                .child(
                                    text_button("hdr-presets", "Presets ▾", p).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.presets_open = !this.presets_open;
                                            cx.notify();
                                        }),
                                    ),
                                )
                            })
                            .child(
                                text_button(
                                    "hdr-bulk",
                                    if bulk_on {
                                        "Key-value edit"
                                    } else {
                                        "Bulk edit"
                                    },
                                    p,
                                )
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.toggle_bulk(window, cx)),
                                ),
                            ),
                    ),
            )
            .children((self.presets_open && !bulk_on).then(|| {
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child("Add headers:"),
                    )
                    .children(suggest::PRESETS.iter().enumerate().map(|(pi, pr)| {
                        text_button(("hdr-preset", pi), pr.name, p)
                            .h(s(24.))
                            .tooltip(crate::ui::tip(
                                pr.headers
                                    .iter()
                                    .map(|(k, v)| format!("{k}: {v}"))
                                    .collect::<Vec<_>>()
                                    .join("; "),
                            ))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_preset(pi, window, cx)
                            }))
                    }))
            }))
            .child(body)
            .child(
                div()
                    .id("hdr-auto-head")
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .mt(s(8.))
                    .cursor_pointer()
                    .tab_index(0)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_auto = !this.show_auto;
                        this.auto_stale = true;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(if auto_on { "▾" } else { "▸" }),
                    )
                    .child(label("Automatic headers", p))
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child("added when the request is sent"),
                    ),
            )
            .when(auto_on, |d| {
                d.child(
                    div()
                        .id("hdr-auto")
                        .flex()
                        .flex_col()
                        .max_h(s(260.))
                        .overflow_y_scroll()
                        .children(auto_rows),
                )
            })
    }
}

fn cell(
    input: &Entity<InputState>,
    on: bool,
    p: Palette,
    col: KvCol,
    mono: bool,
) -> impl IntoElement {
    kv_col(div(), col)
        .h(s(30.))
        .px(s(8.))
        .rounded(s(radius::M))
        .bg(p.c(p.panel))
        .border_1()
        .border_color(p.c(p.border))
        .text_size(s(font::S + 0.5))
        .when(mono, |d| d.font_family(font::MONO))
        .when(!on, |d| d.opacity(0.55))
        .child(
            Input::new(input)
                .appearance(false)
                .bordered(false)
                .focus_bordered(false),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{Auth, Body};

    fn req() -> Request {
        Request::new("r", "POST", "https://api.example.com:443/v1/x?y=1")
    }

    fn find<'a>(v: &'a [AutoHeader], n: &str) -> Option<&'a AutoHeader> {
        v.iter().find(|h| h.name.eq_ignore_ascii_case(n))
    }

    #[test]
    fn rows_round_trip_with_descriptions() {
        let hs = vec![
            KeyValue {
                key: "Accept".into(),
                value: "application/json".into(),
                enabled: true,
                description: Some("what we take".into()),
            },
            KeyValue {
                key: "X-Off".into(),
                value: "1".into(),
                enabled: false,
                description: None,
            },
        ];
        assert_eq!(rows_to_headers(&headers_to_rows(&hs)), hs);
        let mut rows = headers_to_rows(&hs);
        rows[0].description = "  ".into();
        assert_eq!(rows_to_headers(&rows)[0].description, None);
    }

    #[test]
    fn bulk_text_round_trip_keeps_descriptions_and_disabled() {
        let hs = vec![
            KeyValue {
                key: "A".into(),
                value: "1".into(),
                enabled: true,
                description: Some("d".into()),
            },
            KeyValue {
                key: "B".into(),
                value: "2".into(),
                enabled: false,
                description: None,
            },
        ];
        let text = to_bulk(&hs);
        assert_eq!(text, "A: 1\n// B: 2");
        assert_eq!(from_bulk(&text, &hs), hs);
    }

    #[test]
    fn auto_headers_for_json_post() {
        let mut r = req();
        r.body = Body::Json {
            text: "{\"a\":1}".into(),
        };
        let a = auto_preview(&r);
        assert_eq!(find(&a, "Host").unwrap().value, "api.example.com");
        assert_eq!(find(&a, "Content-Type").unwrap().value, "application/json");
        assert_eq!(find(&a, "Content-Length").unwrap().value, "7");
        assert!(find(&a, "User-Agent").unwrap().value.starts_with("Rigel/"));
        assert!(find(&a, "Authorization").is_none());
    }

    #[test]
    fn user_header_overrides_and_auth_adds() {
        let mut r = req();
        r.body = Body::Json { text: "{}".into() };
        r.headers
            .push(KeyValue::new("content-type", "text/x-custom"));
        r.auth = Auth::Bearer {
            token: "secret".into(),
        };
        let a = auto_preview(&r);
        assert_eq!(
            find(&a, "Content-Type").unwrap().state,
            AutoHeaderState::Overridden
        );
        let auth = find(&a, "Authorization").unwrap();
        assert!(!auth.value.contains("secret"));
        assert_eq!(auth.source, AutoHeaderSource::Auth);
    }

    #[test]
    fn disabling_auto_headers_is_case_insensitive_and_reversible() {
        let mut r = req();
        set_auto_disabled(&mut r.settings, "User-Agent", true);
        set_auto_disabled(&mut r.settings, "user-agent", true);
        assert_eq!(r.settings.disabled_auto_headers.len(), 1);
        let a = auto_preview(&r);
        assert_eq!(
            find(&a, "User-Agent").unwrap().state,
            AutoHeaderState::Disabled
        );
        set_auto_disabled(&mut r.settings, "USER-AGENT", false);
        assert!(r.settings.disabled_auto_headers.is_empty());
        let a = auto_preview(&r);
        assert_eq!(
            find(&a, "User-Agent").unwrap().state,
            AutoHeaderState::Active
        );
    }

    #[test]
    fn headers_survive_model_roundtrip() {
        let mut r = req();
        r.headers = vec![KeyValue {
            key: "X-A".into(),
            value: "{{v}}".into(),
            enabled: false,
            description: Some("note".into()),
        }];
        let back: Request = toml::from_str(&toml::to_string(&r).unwrap()).unwrap();
        assert_eq!(back.headers, r.headers);
    }
}
